mod app;
mod config;
mod db;
mod git;
mod github;
mod hive;
mod plan;
mod river;
mod status;
mod sync;
mod ui;
mod web;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Mirror git repositories between GitHub and Hive")]
struct Cli {
    /// Config file (TOML).
    #[arg(short, long, env = "BUMBLEBEE_CONFIG", default_value = "bumblebee.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service: web UI, webhooks and polling.
    Serve,
    /// Check the config, the database and the tools bumblebee needs.
    Check,
    /// Manage mirrors from the command line (the web UI does the same).
    #[command(subcommand)]
    Mirror(MirrorCmd),
    /// Sync one mirror now, or all active ones.
    Sync { id: Option<i64> },
}

#[derive(Subcommand)]
enum MirrorCmd {
    /// Add a mirror. Without --installation, --github-url is used as is.
    Add {
        /// owner/name on GitHub.
        github_repo: String,
        /// hive://<owner key>/<name>
        hive_url: String,
        #[arg(long, default_value = "both")]
        direction: db::Direction,
        /// One-way only: the source side always wins.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        installation: Option<i64>,
        #[arg(long)]
        github_url: Option<String>,
        /// Leave it off the status page.
        #[arg(long)]
        private: bool,
        /// all, primary (the default branch) or a comma-separated list. Tags always sync.
        #[arg(long, default_value = "all")]
        branches: db::Branches,
    },
    List,
    Remove { id: i64 },
    /// Which branches to sync: all, primary, or a comma-separated list.
    Branches { id: i64, branches: db::Branches },
    /// Announce this mirror's changes in a River room, and choose which.
    River {
        id: i64,
        /// Join this room (replaces the current one).
        invite: Option<String>,
        /// Announce new commits (and deleted branches).
        #[arg(long, action = clap::ArgAction::Set)]
        commits: Option<bool>,
        /// Announce tags made or deleted.
        #[arg(long, action = clap::ArgAction::Set)]
        tags: Option<bool>,
        /// Stop announcing (leaves the room setting empty).
        #[arg(long, conflicts_with_all = ["invite", "commits", "tags"])]
        stop: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        // colours only on a terminal, not in the journal
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into()))
        .init();
    let cli = Cli::parse();
    let cfg = config::Config::load(&cli.config)?;
    let state = cfg.state_dir();
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let db = db::open(&state.join("bumblebee.sqlite")).await?;

    match cli.command {
        Command::Serve => serve(cfg, db).await,
        Command::Check => check(&cfg),
        Command::Mirror(cmd) => mirror_cmd(&db, cmd).await,
        Command::Sync { id } => {
            let mirrors = match id {
                Some(id) => vec![db::mirror(&db, id).await?.with_context(|| format!("no mirror {id}"))?],
                None => db::mirrors(&db).await?.into_iter().filter(|m| m.paused.is_none()).collect(),
            };
            let env = git::Env::new(&cfg);
            for m in mirrors {
                let remotes = git::Remotes {
                    github_url: m.github_url.clone().with_context(|| format!("mirror {} has no github url", m.id))?,
                    github_token: None,
                    hive_url: m.hive_url.clone(),
                };
                let r = sync::sync(&db, &env, &state.join("repos"), &m, &remotes).await?;
                println!("mirror {}: {} changes, {} conflicts, {} errors", m.id, r.events.len(), r.conflicts.len(), r.errors.len());
                for (name, why) in r.conflicts.iter().chain(&r.errors) {
                    println!("  {name}: {why}");
                }
            }
            Ok(())
        }
    }
}

async fn serve(cfg: config::Config, db: sqlx::SqlitePool) -> Result<()> {
    let listen = cfg.listen.clone();
    let status_key = cfg.status_page.enable.then(|| status::load_or_create_key(&cfg.status_key_file())).transpose()?;
    let app = app::App::new(cfg, db).await?;
    tokio::spawn(hive::keep_helper_current(
        app.env.clone(),
        app.cfg.node.clone(),
        app.cfg.hive_helper_dir(),
        app.cfg.hive_helper.installer.clone(),
        app.cfg.hive_helper.auto_update,
    ));
    tokio::spawn(app.clone().poll_forever());
    if let Some(key) = status_key {
        tokio::spawn(status::run(app.clone(), key));
    }
    let listener = tokio::net::TcpListener::bind(&listen).await.with_context(|| format!("listening on {listen}"))?;
    tracing::info!("listening on {listen}");
    axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    ctrl_c.await.ok();
}

fn check(cfg: &config::Config) -> Result<()> {
    println!("state dir: {}", cfg.state_dir().display());
    println!("database: ok");
    let git = std::process::Command::new("git").arg("--version").output().context("git isn't on PATH")?;
    print!("{}", String::from_utf8_lossy(&git.stdout));
    let mut v = std::process::Command::new("git");
    let env = git::Env::new(cfg);
    if let Some(dir) = &env.helper_dir {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        v.env("PATH", std::env::join_paths(std::iter::once(dir.clone()).chain(std::env::split_paths(&rest)))?);
    }
    match v.args(["hive", "version"]).output() {
        Ok(o) if o.status.success() => print!("hive helper: {}", String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or("?").to_owned() + "\n"),
        _ => println!("hive helper: not found (hive:// mirrors won't work): run hive-helper-install, or set hive_helper.installer"),
    }
    if let Some(gh) = &cfg.github {
        for f in [&gh.client_secret_file, &gh.private_key_file, &gh.webhook_secret_file] {
            config::read_secret(f)?;
        }
        println!("github app {}: secrets readable", gh.app_id);
    } else {
        println!("github: not configured (no web sign-in; mirrors use --github-url)");
    }
    if cfg.status_page.enable {
        let key = status::load_or_create_key(&cfg.status_key_file())?;
        println!("status page: {}", status::page_url(&cfg.node, &key));
    }
    Ok(())
}

async fn mirror_cmd(db: &sqlx::SqlitePool, cmd: MirrorCmd) -> Result<()> {
    match cmd {
        MirrorCmd::Add { github_repo, hive_url, direction, force, installation, github_url, private, branches } => {
            anyhow::ensure!(
                installation.is_some() || github_url.is_some(),
                "give --installation (GitHub App) or --github-url"
            );
            anyhow::ensure!(!(force && direction == db::Direction::Both), "--force needs a one-way direction");
            let id = db::insert_mirror(
                db,
                db::NewMirror {
                    owner_github_id: None,
                    github_repo: &github_repo,
                    installation_id: installation,
                    github_url: github_url.as_deref(),
                    hive_url: &hive_url,
                    direction,
                    force,
                    public: !private,
                    github_private: false,
                    paused: None,
                    branches,
                },
            )
            .await?;
            println!("mirror {id} added");
        }
        MirrorCmd::List => {
            for m in db::mirrors(db).await? {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    m.id,
                    m.github_repo,
                    m.direction().arrow(),
                    m.branches().describe(),
                    m.hive_url,
                    m.paused.as_deref().or(m.last_error.as_deref()).unwrap_or("ok")
                );
            }
        }
        MirrorCmd::Remove { id } => db::delete_mirror(db, id).await?,
        MirrorCmd::Branches { id, branches } => db::set_branches(db, id, &branches).await?,
        MirrorCmd::River { id, invite, commits, tags, stop } => {
            let m = db::mirror(db, id).await?.with_context(|| format!("no mirror {id}"))?;
            if stop {
                db::set_river(db, id, None, None).await?;
            } else {
                if let Some(invite) = invite.as_deref() {
                    db::set_river(db, id, Some(invite), None).await?;
                }
                db::set_river_kinds(db, id, commits.unwrap_or(m.river_commits), tags.unwrap_or(m.river_tags)).await?;
            }
        }
    }
    Ok(())
}
