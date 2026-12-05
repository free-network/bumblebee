use anyhow::Result;
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::FromRow;
use std::path::Path;

pub async fn open(path: &Path) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new().max_connections(4).connect_with(opts).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    GithubToHive,
    HiveToGithub,
    Both,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::GithubToHive => "github_to_hive",
            Direction::HiveToGithub => "hive_to_github",
            Direction::Both => "both",
        }
    }
    pub fn arrow(self) -> &'static str {
        match self {
            Direction::GithubToHive => "github → hive",
            Direction::HiveToGithub => "hive → github",
            Direction::Both => "github ↔ hive",
        }
    }
}

impl std::str::FromStr for Direction {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "github_to_hive" | "github-to-hive" => Direction::GithubToHive,
            "hive_to_github" | "hive-to-github" => Direction::HiveToGithub,
            "both" => Direction::Both,
            _ => anyhow::bail!("direction must be github_to_hive, hive_to_github or both, not {s:?}"),
        })
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Mirror {
    pub id: i64,
    pub owner_github_id: Option<i64>,
    pub github_repo: String,
    pub installation_id: Option<i64>,
    pub github_url: Option<String>,
    pub hive_url: String,
    pub direction: String,
    pub force: bool,
    pub public: bool,
    pub github_private: bool,
    pub river_invite: Option<String>,
    pub river_room: Option<String>,
    pub paused: Option<String>,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub branches: String,
    pub branch_list: Option<String>,
    pub river_commits: bool,
    pub river_tags: bool,
}

/// Which branches a mirror syncs. Tags always sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Branches {
    All,
    /// The default branch (GitHub's HEAD, else Hive's), looked up every sync.
    Primary,
    List(Vec<String>),
}

impl Branches {
    pub fn kind(&self) -> &'static str {
        match self {
            Branches::All => "all",
            Branches::Primary => "primary",
            Branches::List(_) => "list",
        }
    }
    pub fn list(&self) -> Option<String> {
        match self {
            Branches::List(v) => Some(v.join(",")),
            _ => None,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            Branches::All => "all branches".into(),
            Branches::Primary => "primary branch".into(),
            Branches::List(v) => v.join(", "),
        }
    }
}

impl std::str::FromStr for Branches {
    type Err = anyhow::Error;
    /// `all`, `primary`, or a comma-separated list of branch names.
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.trim() {
            "all" => Branches::All,
            "primary" | "default" => Branches::Primary,
            list => {
                let names: Vec<String> = list.split(',').map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect();
                anyhow::ensure!(!names.is_empty(), "name at least one branch, or use all or primary");
                for n in &names {
                    anyhow::ensure!(
                        gix::validate::reference::name_partial(n.as_str().into()).is_ok() && !n.starts_with("refs/"),
                        "not a branch name: {n:?}"
                    );
                }
                Branches::List(names)
            }
        })
    }
}

impl Mirror {
    pub fn branches(&self) -> Branches {
        match (self.branches.as_str(), &self.branch_list) {
            ("primary", _) => Branches::Primary,
            ("list", Some(l)) => l.parse().unwrap_or(Branches::List(Vec::new())),
            ("list", None) => Branches::List(Vec::new()),
            _ => Branches::All,
        }
    }

    pub fn direction(&self) -> Direction {
        // the CHECK constraint keeps this valid
        self.direction.parse().expect("direction checked by the schema")
    }
}

pub struct NewMirror<'a> {
    pub owner_github_id: Option<i64>,
    pub github_repo: &'a str,
    pub installation_id: Option<i64>,
    pub github_url: Option<&'a str>,
    pub hive_url: &'a str,
    pub direction: Direction,
    pub force: bool,
    pub public: bool,
    pub github_private: bool,
    pub paused: Option<&'a str>,
    pub branches: Branches,
}

pub async fn insert_mirror(db: &SqlitePool, m: NewMirror<'_>) -> Result<i64> {
    let id = sqlx::query(
        "INSERT INTO mirrors (owner_github_id, github_repo, installation_id, github_url, hive_url, direction, force, public, github_private, paused, branches, branch_list)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(m.owner_github_id)
    .bind(m.github_repo)
    .bind(m.installation_id)
    .bind(m.github_url)
    .bind(m.hive_url)
    .bind(m.direction.as_str())
    .bind(m.force)
    .bind(m.public)
    .bind(m.github_private)
    .bind(m.paused)
    .bind(m.branches.kind())
    .bind(m.branches.list())
    .execute(db)
    .await?
    .last_insert_rowid();
    Ok(id)
}

pub async fn mirror(db: &SqlitePool, id: i64) -> Result<Option<Mirror>> {
    Ok(sqlx::query_as("SELECT * FROM mirrors WHERE id = ?").bind(id).fetch_optional(db).await?)
}

pub async fn mirrors(db: &SqlitePool) -> Result<Vec<Mirror>> {
    Ok(sqlx::query_as("SELECT * FROM mirrors ORDER BY github_repo").fetch_all(db).await?)
}

pub async fn mirrors_of(db: &SqlitePool, github_id: i64) -> Result<Vec<Mirror>> {
    Ok(sqlx::query_as("SELECT * FROM mirrors WHERE owner_github_id = ? ORDER BY github_repo")
        .bind(github_id)
        .fetch_all(db)
        .await?)
}

pub async fn mirrors_for_repo(db: &SqlitePool, github_repo: &str) -> Result<Vec<Mirror>> {
    Ok(sqlx::query_as("SELECT * FROM mirrors WHERE lower(github_repo) = lower(?)")
        .bind(github_repo)
        .fetch_all(db)
        .await?)
}

pub async fn delete_mirror(db: &SqlitePool, id: i64) -> Result<()> {
    sqlx::query("DELETE FROM mirrors WHERE id = ?").bind(id).execute(db).await?;
    Ok(())
}

pub async fn set_branches(db: &SqlitePool, id: i64, b: &Branches) -> Result<()> {
    sqlx::query("UPDATE mirrors SET branches = ?, branch_list = ? WHERE id = ?")
        .bind(b.kind())
        .bind(b.list())
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_paused(db: &SqlitePool, id: i64, reason: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE mirrors SET paused = ? WHERE id = ?").bind(reason).bind(id).execute(db).await?;
    Ok(())
}

pub async fn set_river(db: &SqlitePool, id: i64, invite: Option<&str>, room: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE mirrors SET river_invite = ?, river_room = ? WHERE id = ?")
        .bind(invite)
        .bind(room)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Which changes the mirror announces on River.
pub async fn set_river_kinds(db: &SqlitePool, id: i64, commits: bool, tags: bool) -> Result<()> {
    sqlx::query("UPDATE mirrors SET river_commits = ?, river_tags = ? WHERE id = ?")
        .bind(commits)
        .bind(tags)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn finish_sync(db: &SqlitePool, id: i64, error: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE mirrors SET last_sync_at = ?, last_error = ? WHERE id = ?")
        .bind(now())
        .bind(error)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow, PartialEq, Eq)]
pub struct RefState {
    pub name: String,
    pub github_sha: Option<String>,
    pub hive_sha: Option<String>,
    pub synced_sha: Option<String>,
    pub status: String,
}

pub async fn ref_states(db: &SqlitePool, mirror_id: i64) -> Result<Vec<RefState>> {
    Ok(sqlx::query_as(
        "SELECT name, github_sha, hive_sha, synced_sha, status FROM refs_state WHERE mirror_id = ? ORDER BY name",
    )
    .bind(mirror_id)
    .fetch_all(db)
    .await?)
}

/// Replaces the mirror's ref table with `states` (refs gone from both sides drop out).
pub async fn store_ref_states(db: &SqlitePool, mirror_id: i64, states: &[RefState]) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM refs_state WHERE mirror_id = ?").bind(mirror_id).execute(&mut *tx).await?;
    for s in states {
        sqlx::query(
            "INSERT INTO refs_state (mirror_id, name, github_sha, hive_sha, synced_sha, status, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(mirror_id)
        .bind(&s.name)
        .bind(&s.github_sha)
        .bind(&s.hive_sha)
        .bind(&s.synced_sha)
        .bind(&s.status)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_user(db: &SqlitePool, github_id: i64, login: &str) -> Result<()> {
    sqlx::query("INSERT INTO users (github_id, login) VALUES (?, ?) ON CONFLICT(github_id) DO UPDATE SET login = excluded.login")
        .bind(github_id)
        .bind(login)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn next_status_version(db: &SqlitePool) -> Result<u32> {
    let (v,): (i64,) = sqlx::query_as("UPDATE status_page SET version = version + 1 WHERE id = 1 RETURNING version")
        .fetch_one(db)
        .await?;
    Ok(u32::try_from(v)?)
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrations_and_mirror_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir.path().join("db.sqlite")).await.unwrap();
        let id = insert_mirror(
            &db,
            NewMirror {
                owner_github_id: None,
                github_repo: "o/r",
                installation_id: None,
                github_url: Some("file:///x"),
                hive_url: "hive://k/r",
                direction: Direction::Both,
                force: false,
                public: true,
                github_private: false,
                paused: None,
                branches: "main, release".parse().unwrap(),
            },
        )
        .await
        .unwrap();
        let m = mirror(&db, id).await.unwrap().unwrap();
        assert_eq!(m.direction(), Direction::Both);
        assert_eq!(m.branches(), Branches::List(vec!["main".into(), "release".into()]));
        set_branches(&db, id, &Branches::Primary).await.unwrap();
        assert_eq!(mirror(&db, id).await.unwrap().unwrap().branches(), Branches::Primary);
        let m = mirror(&db, id).await.unwrap().unwrap();
        assert!(m.river_commits && m.river_tags);
        set_river_kinds(&db, id, false, true).await.unwrap();
        let m = mirror(&db, id).await.unwrap().unwrap();
        assert!(!m.river_commits && m.river_tags);
        assert!("a..b".parse::<Branches>().is_err());
        assert!(" , ".parse::<Branches>().is_err());
        assert_eq!(mirrors_for_repo(&db, "O/R").await.unwrap().len(), 1);
        assert_eq!(next_status_version(&db).await.unwrap(), 1);
        assert_eq!(next_status_version(&db).await.unwrap(), 2);
    }
}
