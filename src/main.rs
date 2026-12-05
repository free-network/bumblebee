mod config;
mod db;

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
    /// Check the config, the database and the tools bumblebee needs.
    Check,
    /// Manage mirrors from the command line (the web UI does the same).
    #[command(subcommand)]
    Mirror(MirrorCmd),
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
    },
    List,
    Remove { id: i64 },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let cli = Cli::parse();
    let cfg = config::Config::load(&cli.config)?;
    let state = cfg.state_dir();
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let db = db::open(&state.join("bumblebee.sqlite")).await?;

    match cli.command {
        Command::Check => check(&cfg),
        Command::Mirror(cmd) => mirror_cmd(&db, cmd).await,
    }
}

fn check(cfg: &config::Config) -> Result<()> {
    println!("state dir: {}", cfg.state_dir().display());
    println!("database: ok");
    let git = std::process::Command::new("git").arg("--version").output().context("git isn't on PATH")?;
    print!("{}", String::from_utf8_lossy(&git.stdout));
    if let Some(gh) = &cfg.github {
        for f in [&gh.client_secret_file, &gh.private_key_file, &gh.webhook_secret_file] {
            config::read_secret(f)?;
        }
        println!("github app {}: secrets readable", gh.app_id);
    } else {
        println!("github: not configured (no web sign-in; mirrors use --github-url)");
    }
    Ok(())
}

async fn mirror_cmd(db: &sqlx::SqlitePool, cmd: MirrorCmd) -> Result<()> {
    match cmd {
        MirrorCmd::Add { github_repo, hive_url, direction, force, installation, github_url, private } => {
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
                },
            )
            .await?;
            println!("mirror {id} added");
        }
        MirrorCmd::List => {
            for m in db::mirrors(db).await? {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    m.id,
                    m.github_repo,
                    m.direction().arrow(),
                    m.hive_url,
                    m.paused.as_deref().or(m.last_error.as_deref()).unwrap_or("ok")
                );
            }
        }
        MirrorCmd::Remove { id } => db::delete_mirror(db, id).await?,
    }
    Ok(())
}
