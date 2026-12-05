//! One sync run of one mirror: fetch both sides, plan every ref, push, record.

use anyhow::Result;
use sqlx::SqlitePool;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::db::{self, Branches, Mirror, RefState};
use crate::git::{self, Env, PushRef, Remotes};
use crate::plan::{self, Action, Side};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Branch moved or was created; commits new to the target (at most a few) and their count.
    Commits { shown: Vec<(String, String)>, total: usize },
    Tag,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub name: String,
    pub to: Side,
    pub change: Change,
}

#[derive(Debug, Default)]
pub struct Report {
    pub events: Vec<Event>,
    pub conflicts: Vec<(String, String)>,
    /// Pushes the target refused.
    pub errors: Vec<(String, String)>,
}

const SHOWN_COMMITS: usize = 5;

pub async fn sync(db: &SqlitePool, env: &Env, repos_dir: &Path, m: &Mirror, remotes: &Remotes) -> Result<Report> {
    let repo = repos_dir.join(format!("{}.git", m.id));
    git::ensure_bare(&repo)?;
    git::fetch(&repo, env, remotes, Side::Github).await?;
    git::fetch(&repo, env, remotes, Side::Hive).await?;

    // branches this mirror covers (None: all); tags always
    let selected: Option<Vec<String>> = match m.branches() {
        Branches::All => None,
        Branches::List(names) => Some(names),
        Branches::Primary => {
            let gh = git::default_branch(env, remotes, Side::Github).await?;
            let primary = match gh {
                Some(b) => b,
                None => git::default_branch(env, remotes, Side::Hive)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("neither side has a default branch (HEAD) to follow"))?,
            };
            Some(vec![primary])
        }
    };
    let previous: BTreeMap<String, RefState> =
        db::ref_states(db, m.id).await?.into_iter().map(|s| (s.name.clone(), s)).collect();
    let (direction, force) = (m.direction(), m.force);
    let repo2 = repo.clone();
    let planned = tokio::task::spawn_blocking(move || -> Result<_> {
        let gh = git::read_refs(&repo2, Side::Github)?;
        let hv = git::read_refs(&repo2, Side::Hive)?;
        let local = git::Local::open(&repo2)?;
        let covered = |name: &str| {
            name.starts_with("refs/tags/")
                || selected.as_ref().is_none_or(|s| s.iter().any(|b| name.strip_prefix("refs/heads/") == Some(b.as_str())))
        };
        let names: BTreeSet<&String> = gh.keys().chain(hv.keys()).filter(|n| covered(n)).collect();
        let actions: Vec<(String, Action)> = names
            .into_iter()
            .map(|name| {
                let input = plan::Input {
                    is_tag: name.starts_with("refs/tags/"),
                    github: gh.get(name).map(String::as_str),
                    hive: hv.get(name).map(String::as_str),
                    synced: previous.get(name).and_then(|s| s.synced_sha.as_deref()),
                    direction,
                    force,
                };
                (name.clone(), plan::decide(&input, &mut |a, b| local.is_ancestor(a, b)))
            })
            .collect();
        Ok((gh, hv, actions, previous))
    })
    .await??;
    let (gh, hv, actions, previous) = planned;

    // one push per side
    let mut pushes: BTreeMap<&'static str, (Side, Vec<PushRef>)> = BTreeMap::new();
    for (name, a) in &actions {
        let (side, r) = match a {
            Action::Push { to, sha, expect, force } => {
                (*to, PushRef { name: name.clone(), sha: Some(sha.clone()), expect: expect.clone(), force: *force })
            }
            Action::Delete { on, expect } => {
                (*on, PushRef { name: name.clone(), sha: None, expect: Some(expect.clone()), force: false })
            }
            _ => continue,
        };
        pushes.entry(side.name()).or_insert_with(|| (side, Vec::new())).1.push(r);
    }
    let mut landed: BTreeMap<String, std::result::Result<(), String>> = BTreeMap::new();
    for (side, refs) in pushes.values() {
        landed.extend(git::push(&repo, env, remotes, *side, refs).await?);
    }

    let mut report = Report::default();
    let mut states = Vec::new();
    let mut moved: Vec<(String, Side, Option<String>)> = Vec::new();
    for (name, action) in actions {
        let (mut g, mut h) = (gh.get(&name).cloned(), hv.get(&name).cloned());
        let prev_synced = previous.get(&name).and_then(|s| s.synced_sha.clone());
        let mut status = "ok";
        match &action {
            Action::Push { to, sha, .. } | Action::Delete { on: to, expect: sha } => match &landed[&name] {
                Ok(()) => {
                    let new = matches!(action, Action::Push { .. }).then(|| sha.clone());
                    match to {
                        Side::Github => g = new.clone(),
                        Side::Hive => h = new.clone(),
                    }
                    moved.push((name.clone(), *to, new));
                }
                Err(why) => {
                    status = "error";
                    report.errors.push((name.clone(), format!("{}: {why}", to.name())));
                }
            },
            Action::Conflict(why) => {
                status = "conflict";
                report.conflicts.push((name.clone(), why.to_string()));
            }
            Action::InSync | Action::Leave => {}
        }
        if g.is_none() && h.is_none() {
            continue; // gone everywhere: forget it
        }
        let synced_sha = if g == h { g.clone() } else { prev_synced };
        states.push(RefState { name, github_sha: g, hive_sha: h, synced_sha, status: status.into() });
    }
    db::store_ref_states(db, m.id, &states).await?;

    // what changed, for announcements
    let target_refs = |side: Side| -> Vec<String> {
        match side {
            Side::Github => gh.values().cloned().collect(),
            Side::Hive => hv.values().cloned().collect(),
        }
    };
    let (gh_known, hv_known) = (target_refs(Side::Github), target_refs(Side::Hive));
    let repo2 = repo.clone();
    report.events = tokio::task::spawn_blocking(move || -> Result<Vec<Event>> {
        let local = git::Local::open(&repo2)?;
        moved
            .into_iter()
            .map(|(name, to, new)| {
                let change = match new {
                    None => Change::Deleted,
                    Some(_) if name.starts_with("refs/tags/") => Change::Tag,
                    Some(sha) => {
                        let known = if to == Side::Github { &gh_known } else { &hv_known };
                        let (shown, total) = local.new_commits(&sha, known.iter().map(String::as_str), SHOWN_COMMITS)?;
                        Change::Commits { shown, total }
                    }
                };
                Ok(Event { name, to, change })
            })
            .collect()
    })
    .await??;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Direction, NewMirror};
    use std::process::Command as StdCommand;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    struct World {
        _tmp: tempfile::TempDir,
        root: std::path::PathBuf,
        db: SqlitePool,
        env: Env,
        remotes: Remotes,
    }

    impl World {
        async fn new() -> World {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_path_buf();
            for side in ["github", "hive"] {
                sh(&root, &["init", "-q", "--bare", "-b", "main", side]);
            }
            sh(&root, &["init", "-q", "-b", "main", "work"]);
            let db = db::open(&root.join("db.sqlite")).await.unwrap();
            let url = |s: &str| format!("file://{}", root.join(s).display());
            World {
                env: Env { hive_node: "127.0.0.1:1".into(), hive_device_key: root.join("device.key"), helper_dir: None },
                remotes: Remotes { github_url: url("github"), github_token: None, hive_url: url("hive") },
                db,
                root,
                _tmp: tmp,
            }
        }
        fn work(&self) -> std::path::PathBuf {
            self.root.join("work")
        }
        fn commit(&self, msg: &str) -> String {
            sh(&self.work(), &["commit", "-q", "--allow-empty", "-m", msg]);
            sh(&self.work(), &["rev-parse", "HEAD"])
        }
        fn push(&self, side: &str, spec: &str) {
            sh(&self.work(), &["push", "-q", "-f", &format!("../{side}"), spec]);
        }
        fn rev(&self, side: &str, r: &str) -> Option<String> {
            let out = StdCommand::new("git").args(["rev-parse", "--verify", "-q", r]).current_dir(self.root.join(side)).output().unwrap();
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        async fn mirror(&self, direction: Direction, force: bool) -> Mirror {
            let id = db::insert_mirror(
                &self.db,
                NewMirror {
                    owner_github_id: None,
                    github_repo: "o/r",
                    installation_id: None,
                    github_url: Some(&self.remotes.github_url),
                    hive_url: &self.remotes.hive_url,
                    direction,
                    force,
                    public: true,
                    github_private: false,
                    paused: None,
                    branches: db::Branches::All,
                },
            )
            .await
            .unwrap();
            db::mirror(&self.db, id).await.unwrap().unwrap()
        }
        async fn sync(&self, m: &Mirror) -> Report {
            sync(&self.db, &self.env, &self.root.join("repos"), m, &self.remotes).await.unwrap()
        }
    }

    #[tokio::test]
    async fn one_way_copies_branches_and_tags() {
        let w = World::new().await;
        let m = w.mirror(Direction::GithubToHive, false).await;
        let a = w.commit("first");
        w.commit("second");
        sh(&w.work(), &["tag", "-a", "v1", "-m", "v1"]);
        w.push("github", "main");
        w.push("github", "v1");
        let r = w.sync(&m).await;
        assert_eq!(w.rev("hive", "main"), w.rev("github", "main"));
        assert_eq!(w.rev("hive", "refs/tags/v1"), w.rev("github", "refs/tags/v1"));
        let main = r.events.iter().find(|e| e.name == "refs/heads/main").unwrap();
        assert_eq!(main.change, Change::Commits { shown: vec![(w.rev("github", "main").unwrap()[..7].into(), "second".into()), (a[..7].into(), "first".into())], total: 2 });
        assert!(r.events.iter().any(|e| e.name == "refs/tags/v1" && e.change == Change::Tag));

        // nothing new: nothing happens
        assert!(w.sync(&m).await.events.is_empty());

        // the hive side moving on its own is never copied back: a conflict
        sh(&w.work(), &["checkout", "-q", "-b", "side", &a]);
        w.commit("hive only");
        w.push("hive", "side:main");
        let r = w.sync(&m).await;
        assert_eq!(r.conflicts, vec![("refs/heads/main".into(), "target has commits the source doesn't".into())]);
        assert_ne!(w.rev("hive", "main"), w.rev("github", "main"));

        // deleting on the source deletes on the target (it was mirrored)
        sh(&w.work(), &["push", "-q", "../github", ":refs/tags/v1"]);
        let r = w.sync(&m).await;
        assert_eq!(w.rev("hive", "refs/tags/v1"), None);
        assert!(r.events.iter().any(|e| e.name == "refs/tags/v1" && e.change == Change::Deleted));
    }

    #[tokio::test]
    async fn forced_one_way_overwrites_target() {
        let w = World::new().await;
        let m = w.mirror(Direction::GithubToHive, true).await;
        let a = w.commit("base");
        w.push("github", "main");
        w.push("hive", "main");
        w.commit("github");
        w.push("github", "main");
        sh(&w.work(), &["checkout", "-q", "-b", "other", &a]);
        w.commit("hive");
        w.push("hive", "other:main");
        let r = w.sync(&m).await;
        assert!(r.conflicts.is_empty() && r.errors.is_empty(), "{r:?}");
        assert_eq!(w.rev("hive", "main"), w.rev("github", "main"));
    }

    #[tokio::test]
    async fn branch_selection() {
        let w = World::new().await;
        let mut m = w.mirror(Direction::GithubToHive, false).await;
        w.commit("base");
        w.push("github", "main");
        w.push("github", "main:refs/heads/feature");
        w.push("github", "main:refs/heads/release");
        sh(&w.root.join("github"), &["symbolic-ref", "HEAD", "refs/heads/main"]);

        db::set_branches(&w.db, m.id, &Branches::Primary).await.unwrap();
        m = db::mirror(&w.db, m.id).await.unwrap().unwrap();
        w.sync(&m).await;
        assert!(w.rev("hive", "refs/heads/main").is_some());
        assert_eq!(w.rev("hive", "refs/heads/feature"), None);

        db::set_branches(&w.db, m.id, &"release".parse().unwrap()).await.unwrap();
        m = db::mirror(&w.db, m.id).await.unwrap().unwrap();
        w.sync(&m).await;
        assert!(w.rev("hive", "refs/heads/release").is_some());
        assert_eq!(w.rev("hive", "refs/heads/feature"), None);
        // main is out of the selection now: left alone, not deleted
        assert!(w.rev("hive", "refs/heads/main").is_some());
    }

    #[tokio::test]
    async fn both_ways() {
        let w = World::new().await;
        let m = w.mirror(Direction::Both, false).await;
        w.commit("base");
        w.push("github", "main");
        w.sync(&m).await;
        assert_eq!(w.rev("hive", "main"), w.rev("github", "main"));

        // hive moves: copied to github
        w.commit("on hive");
        w.push("hive", "main");
        let r = w.sync(&m).await;
        assert_eq!(w.rev("github", "main"), w.rev("hive", "main"));
        assert_eq!(r.events[0].to, Side::Github);

        // a branch made on github, then deleted on hive after it synced: deleted on github too
        w.push("github", "main:refs/heads/feature");
        w.sync(&m).await;
        assert!(w.rev("hive", "refs/heads/feature").is_some());
        sh(&w.work(), &["push", "-q", "../hive", ":refs/heads/feature"]);
        w.sync(&m).await;
        assert_eq!(w.rev("github", "refs/heads/feature"), None);

        // both move: conflict, nothing pushed, and it stays a conflict
        let base = w.rev("github", "main").unwrap();
        w.commit("github side");
        w.push("github", "main");
        sh(&w.work(), &["checkout", "-q", "-b", "h", &base]);
        w.commit("hive side");
        w.push("hive", "h:main");
        let r = w.sync(&m).await;
        assert_eq!(r.conflicts.len(), 1);
        let states = db::ref_states(&w.db, m.id).await.unwrap();
        assert_eq!(states.iter().find(|s| s.name == "refs/heads/main").unwrap().status, "conflict");
    }
}
