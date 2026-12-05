//! The running service: one sync at a time per mirror, a few in parallel, polling + webhooks.

use anyhow::{Context, Result};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

use crate::config::Config;
use crate::db::{self, Mirror};
use crate::git::{self, Remotes};
use crate::github::Github;
use crate::{hive, river, sync};

pub const UNAUTHORIZED: &str = "not a maintainer of the Hive repository yet";

pub struct App {
    pub cfg: Config,
    pub db: SqlitePool,
    pub env: git::Env,
    pub github: Option<Github>,
    repos_dir: PathBuf,
    locks: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    slots: Semaphore,
    identity: tokio::sync::OnceCell<String>,
    /// Fired after each sync; the status page republishes.
    pub status_dirty: tokio::sync::Notify,
}

impl App {
    pub async fn new(cfg: Config, db: SqlitePool) -> Result<Arc<App>> {
        let github = match &cfg.github {
            Some(g) => {
                let url = cfg.public_url.as_deref().context("github needs public_url (OAuth callback, webhooks)")?;
                Some(Github::new(g, url).await?)
            }
            None => None,
        };
        let state = cfg.state_dir();
        Ok(Arc::new(App {
            env: git::Env::new(&cfg),
            repos_dir: state.join("repos"),
            slots: Semaphore::new(cfg.concurrency.max(1)),
            locks: Mutex::default(),
            identity: tokio::sync::OnceCell::new(),
            status_dirty: tokio::sync::Notify::new(),
            github,
            db,
            cfg,
        }))
    }

    /// Runs a sync in the background.
    pub fn trigger(self: &Arc<Self>, mirror_id: i64) {
        let app = self.clone();
        tokio::spawn(async move {
            if let Err(e) = app.sync_now(mirror_id).await {
                tracing::error!(mirror = mirror_id, "sync failed: {e:#}");
            }
        });
    }

    pub async fn sync_now(&self, mirror_id: i64) -> Result<Option<sync::Report>> {
        let lock = self.locks.lock().unwrap().entry(mirror_id).or_default().clone();
        let _one_per_mirror = lock.lock().await;
        let _slot = self.slots.acquire().await?;
        let Some(m) = db::mirror(&self.db, mirror_id).await? else { return Ok(None) };
        // paused for any reason but the Hive say-so stays paused; that one is re-checked every run
        if m.paused.as_deref().is_some_and(|p| p != UNAUTHORIZED) {
            return Ok(None);
        }
        let ok = match self.authorized(&m).await {
            Ok(ok) => ok,
            Err(e) => {
                // shown in the UI and on the status page, like any failed sync
                db::finish_sync(&self.db, m.id, Some(&format!("checking Hive maintainers: {e:#}"))).await?;
                self.status_dirty.notify_one();
                return Err(e);
            }
        };
        if ok != m.paused.is_none() {
            db::set_paused(&self.db, m.id, (!ok).then_some(UNAUTHORIZED)).await?;
        }
        if !ok {
            tracing::warn!(mirror = m.id, "paused: {UNAUTHORIZED}");
            return Ok(None);
        }
        let result = self.sync_mirror(&m).await;
        let error = match &result {
            Ok(r) if !r.errors.is_empty() => {
                Some(r.errors.iter().map(|(n, e)| format!("{n}: {e}")).collect::<Vec<_>>().join("; "))
            }
            Ok(_) => None,
            Err(e) => Some(format!("{e:#}")),
        };
        db::finish_sync(&self.db, m.id, error.as_deref()).await?;
        self.status_dirty.notify_one();
        let report = result?;
        tracing::info!(
            mirror = m.id,
            repo = %m.github_repo,
            changes = report.events.len(),
            conflicts = report.conflicts.len(),
            errors = report.errors.len(),
            "synced"
        );
        for (name, why) in &report.errors {
            tracing::warn!(mirror = m.id, "{name}: {why}");
        }
        if m.river_room.is_some() || m.river_invite.is_some() {
            let kinds = river::Kinds { commits: m.river_commits, tags: m.river_tags };
            if let Some(text) = river::message(&m.github_repo, &report.events, kinds) {
                // riverctl's futures aren't Send: run them on a blocking thread of their own
                let (db, node, dir, mirror) = (self.db.clone(), self.cfg.node.clone(), self.cfg.state_dir(), m.clone());
                let rt = tokio::runtime::Handle::current();
                let sent = tokio::task::spawn_blocking(move || {
                    rt.block_on(river::announce(&db, &node, &dir, &mirror, text))
                })
                .await?;
                // the sync itself succeeded; a chat hiccup only gets logged
                if let Err(e) = sent {
                    tracing::warn!(mirror = m.id, "River announcement failed: {e:#}");
                }
            }
        }
        Ok(Some(report))
    }

    /// The key Bumblebee pushes to Hive as; repository owners add it as a maintainer.
    pub async fn identity(&self) -> Result<&str> {
        Ok(self.identity.get_or_try_init(|| hive::identity(&self.env)).await?)
    }

    /// May Bumblebee push to the mirror's Hive repository? Mirrors that only
    /// read from Hive, and non-hive:// targets (tests, plain git), need no say-so.
    pub async fn authorized(&self, m: &Mirror) -> Result<bool> {
        if m.direction() == db::Direction::HiveToGithub || !m.hive_url.starts_with("hive://") {
            return Ok(true);
        }
        self.can_push(&m.hive_url).await
    }

    /// Is Bumblebee's key a maintainer of the Hive repository at `url`?
    pub async fn can_push(&self, url: &str) -> Result<bool> {
        let me = self.identity().await?;
        Ok(hive::maintainers(&self.env, url).await?.iter().any(|k| k == me))
    }

    async fn sync_mirror(&self, m: &Mirror) -> Result<sync::Report> {
        let remotes = self.remotes(m).await?;
        sync::sync(&self.db, &self.env, &self.repos_dir, m, &remotes).await
    }

    async fn remotes(&self, m: &Mirror) -> Result<Remotes> {
        let (github_url, github_token) = match (m.installation_id, &m.github_url) {
            (Some(inst), _) => {
                let gh = self.github.as_ref().context("mirror uses the GitHub App, which isn't configured")?;
                (format!("https://github.com/{}.git", m.github_repo), Some(gh.installation_token(inst).await?))
            }
            (None, Some(url)) => (url.clone(), None),
            (None, None) => anyhow::bail!("mirror {} has neither an installation nor a github url", m.id),
        };
        Ok(Remotes { github_url, github_token, hive_url: m.hive_url.clone() })
    }

    /// Every active mirror, every poll interval (Hive has no webhooks).
    pub async fn poll_forever(self: Arc<Self>) {
        let mut tick = tokio::time::interval(self.cfg.poll_interval);
        loop {
            tick.tick().await;
            match db::mirrors(&self.db).await {
                Ok(ms) => ms
                    .iter()
                    .filter(|m| m.paused.as_deref().is_none_or(|p| p == UNAUTHORIZED))
                    .for_each(|m| self.trigger(m.id)),
                Err(e) => tracing::error!("listing mirrors: {e:#}"),
            }
        }
    }
}
