//! Transport goes through the git CLI: Hive's `git-remote-hive` is a git remote
//! helper, which only git itself can load. Everything read locally uses gix.

use anyhow::{bail, Context, Result};
use base64::Engine;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::process::Command;

use crate::plan::Side;

/// Where and how git reaches the two sides of one mirror.
pub struct Remotes {
    pub github_url: String,
    /// GitHub App installation token, sent as an HTTP header (never in a URL or argv).
    pub github_token: Option<String>,
    pub hive_url: String,
}

/// Settings git needs for every run, from the instance config.
#[derive(Clone)]
pub struct Env {
    pub hive_node: String,
    pub hive_device_key: PathBuf,
    /// Searched before PATH, for Hive's helper.
    pub helper_dir: Option<PathBuf>,
}

impl Env {
    pub fn new(cfg: &crate::config::Config) -> Env {
        Env { hive_node: cfg.node.clone(), hive_device_key: cfg.hive_device_key(), helper_dir: Some(cfg.hive_helper_dir()) }
    }
}

pub fn ns(side: Side) -> &'static str {
    match side {
        Side::Github => "refs/bb/github/",
        Side::Hive => "refs/bb/hive/",
    }
}

impl Remotes {
    fn url(&self, side: Side) -> &str {
        match side {
            Side::Github => &self.github_url,
            Side::Hive => &self.hive_url,
        }
    }
}

/// git with per-run config passed through the environment (GIT_CONFIG_*), so
/// tokens never show up in `ps` or in the repository's config file.
pub fn command(env: &Env, extra: &[(String, String)]) -> Command {
    let mut cfg: Vec<(String, String)> = vec![("hive.node".into(), env.hive_node.clone())];
    cfg.extend_from_slice(extra);
    let mut c = Command::new("git");
    if let Some(dir) = &env.helper_dir {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(std::iter::once(dir.clone()).chain(std::env::split_paths(&rest)))
            .expect("helper dir contains no path separator");
        c.env("PATH", path);
    }
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("HIVE_DEVICE_KEY", &env.hive_device_key)
        .env("GIT_CONFIG_COUNT", cfg.len().to_string());
    for (i, (k, v)) in cfg.iter().enumerate() {
        c.env(format!("GIT_CONFIG_KEY_{i}"), k).env(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
    c.kill_on_drop(true);
    c
}

fn git(repo: &Path, env: &Env, remotes: &Remotes, side: Side) -> Command {
    let mut extra = Vec::new();
    if side == Side::Github {
        if let Some(tok) = &remotes.github_token {
            let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{tok}"));
            extra.push(("http.https://github.com/.extraheader".into(), format!("Authorization: Basic {basic}")));
        }
    }
    let mut c = command(env, &extra);
    c.arg("-C").arg(repo);
    c
}

pub async fn run(mut c: Command, what: &str) -> Result<String> {
    let out = c.output().await.with_context(|| format!("running git for {what}"))?;
    if !out.status.success() {
        bail!("git {what} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn ensure_bare(path: &Path) -> Result<()> {
    if !path.join("HEAD").exists() {
        std::fs::create_dir_all(path)?;
        gix::init_bare(path).with_context(|| format!("init {}", path.display()))?;
    }
    Ok(())
}

/// Fetches all branches and tags of `side` into its namespace, pruning what's gone.
pub async fn fetch(repo: &Path, env: &Env, remotes: &Remotes, side: Side) -> Result<()> {
    let ns = ns(side);
    let mut c = git(repo, env, remotes, side);
    c.args(["fetch", "--no-tags", "--prune", "--quiet", remotes.url(side)])
        .arg(format!("+refs/heads/*:{ns}heads/*"))
        .arg(format!("+refs/tags/*:{ns}tags/*"));
    run(c, &format!("fetch from {}", side.name())).await.map(drop)
}

/// The branch `side`'s HEAD points at, if it has one (an empty repository doesn't).
pub async fn default_branch(env: &Env, remotes: &Remotes, side: Side) -> Result<Option<String>> {
    let mut c = git(Path::new("."), env, remotes, side);
    c.args(["ls-remote", "--symref", remotes.url(side), "HEAD"]);
    let out = run(c, &format!("ls-remote {}", side.name())).await?;
    Ok(parse_symref(&out))
}

/// `ref: refs/heads/main\tHEAD` → `main`.
fn parse_symref(out: &str) -> Option<String> {
    out.lines()
        .find_map(|l| l.strip_prefix("ref: ")?.strip_suffix("\tHEAD")?.strip_prefix("refs/heads/"))
        .map(String::from)
}

pub struct PushRef {
    /// refs/heads/x or refs/tags/y
    pub name: String,
    /// None deletes.
    pub sha: Option<String>,
    /// The target's current sha (None: must not exist).
    pub expect: Option<String>,
    pub force: bool,
}

/// Pushes all of `refs` to `side` in one go; returns per ref whether it landed
/// (Err holds git's reason for that ref).
pub async fn push(
    repo: &Path,
    env: &Env,
    remotes: &Remotes,
    side: Side,
    refs: &[PushRef],
) -> Result<BTreeMap<String, std::result::Result<(), String>>> {
    let mut c = git(repo, env, remotes, side);
    c.args(["push", "--porcelain"]);
    for r in refs {
        c.arg(format!("--force-with-lease={}:{}", r.name, r.expect.as_deref().unwrap_or("")));
    }
    c.arg(remotes.url(side));
    for r in refs {
        let plus = if r.force { "+" } else { "" };
        c.arg(format!("{plus}{}:{}", r.sha.as_deref().unwrap_or(""), r.name));
    }
    // git exits non-zero when any ref is rejected; the porcelain lines still say which.
    let out = c.output().await.with_context(|| format!("running git push to {}", side.name()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let results = parse_porcelain(&stdout);
    if results.is_empty() && !out.status.success() {
        bail!("git push to {} failed: {}", side.name(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(refs
        .iter()
        .map(|r| {
            let res = results.get(&r.name).cloned().unwrap_or_else(|| {
                Err(format!("git didn't report this ref: {}", String::from_utf8_lossy(&out.stderr).trim()))
            });
            (r.name.clone(), res)
        })
        .collect())
}

/// `<flag>\t<from>:<to>\t<summary>` lines; flag `!` is a rejection.
fn parse_porcelain(out: &str) -> BTreeMap<String, std::result::Result<(), String>> {
    out.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let flag = parts.next()?;
            let refs = parts.next()?;
            let summary = parts.next().unwrap_or("").to_string();
            let to = refs.split_once(':')?.1.to_string();
            Some((to, if flag == "!" { Err(summary) } else { Ok(()) }))
        })
        .collect()
}

/// Refs of one side's namespace, as `refs/heads/x` / `refs/tags/y` → sha.
pub fn read_refs(repo: &Path, side: Side) -> Result<BTreeMap<String, String>> {
    let r = gix::open(repo)?;
    let prefix = ns(side);
    let mut out = BTreeMap::new();
    for reference in r.references()?.prefixed(prefix.trim_end_matches('/'))? {
        let reference = reference.map_err(|e| anyhow::anyhow!("{e}"))?;
        let name = reference.name().as_bstr().to_string();
        let Some(id) = reference.target().try_id().map(|id| id.to_owned()) else { continue };
        if let Some(rest) = name.strip_prefix(prefix) {
            out.insert(format!("refs/{rest}"), id.to_string());
        }
    }
    Ok(out)
}

/// Local access for ancestry checks and commit summaries.
pub struct Local(gix::Repository);

impl Local {
    pub fn open(repo: &Path) -> Result<Self> {
        let mut r = gix::open(repo)?;
        r.object_cache_size_if_unset(4 << 20);
        Ok(Local(r))
    }

    /// Is `a` an ancestor of (or equal to) `b`? Unknown objects count as no.
    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        let (Ok(a), Ok(b)) = (gix::ObjectId::from_hex(a.as_bytes()), gix::ObjectId::from_hex(b.as_bytes())) else {
            return false;
        };
        a == b || matches!(self.0.merge_base(a, b), Ok(Some(base)) if base.detach() == a)
    }

    /// Commits reachable from `new` but from none of `known`, newest first:
    /// (short sha, subject), at most `limit`, and the total.
    pub fn new_commits<'a>(
        &self,
        new: &str,
        known: impl IntoIterator<Item = &'a str>,
        limit: usize,
    ) -> Result<(Vec<(String, String)>, usize)> {
        let new = gix::ObjectId::from_hex(new.as_bytes())?;
        let hidden: Vec<gix::ObjectId> = known
            .into_iter()
            .filter_map(|k| gix::ObjectId::from_hex(k.as_bytes()).ok())
            // tags may point at non-commits; only commits can hide history
            .filter(|id| self.0.find_commit(*id).is_ok())
            .collect();
        let walk = self.0.rev_walk([new]).with_hidden(hidden);
        let mut shown = Vec::new();
        let mut total = 0;
        for info in walk.all()? {
            let info = info?;
            total += 1;
            if shown.len() < limit {
                let commit = info.object()?;
                let subject = commit.message()?.summary().to_string();
                shown.push((info.id.to_hex_with_len(7).to_string(), subject));
            }
        }
        Ok((shown, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain() {
        let out = "To file:///x\n*\tabc:refs/heads/new\t[new branch]\n!\tdef:refs/heads/main\t[rejected] (stale info)\n-\t:refs/tags/old\t[deleted]\nDone\n";
        let r = parse_porcelain(out);
        assert_eq!(r["refs/heads/new"], Ok(()));
        assert!(r["refs/heads/main"].is_err());
        assert_eq!(r["refs/tags/old"], Ok(()));
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn symref() {
        assert_eq!(parse_symref("ref: refs/heads/trunk\tHEAD\nabc\tHEAD\n").as_deref(), Some("trunk"));
        assert_eq!(parse_symref(""), None);
    }
}
