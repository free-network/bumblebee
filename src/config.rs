use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Base URL users and GitHub reach this instance at (OAuth callback, webhooks).
    pub public_url: Option<String>,
    /// Defaults to $STATE_DIRECTORY (systemd) or ./state.
    pub state_dir: Option<PathBuf>,
    #[serde(default = "default_poll", with = "humantime_serde")]
    pub poll_interval: Duration,
    /// Freenet node, host:port. Used for git's hive.node, the status page and River.
    #[serde(default = "default_node")]
    pub node: String,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    pub github: Option<GithubConfig>,
    #[serde(default)]
    pub status_page: StatusPageConfig,
    #[serde(default)]
    pub hive_helper: HiveHelperConfig,
}

/// Hive's git helper, kept in a directory Bumblebee owns so it can update it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HiveHelperConfig {
    /// Where the helper lives; put first on git's PATH. Defaults to <state_dir>/bin.
    pub dir: Option<PathBuf>,
    /// Program that installs the helper into `dir` when it's missing, called as
    /// `<installer> <node> <dir>` (the Nix package's `hive-helper-install`).
    pub installer: Option<PathBuf>,
    /// Keep it current: `git hive update` at start and then daily.
    #[serde(default = "yes")]
    pub auto_update: bool,
}

impl Default for HiveHelperConfig {
    fn default() -> Self {
        HiveHelperConfig { dir: None, installer: None, auto_update: true }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubConfig {
    pub app_id: u64,
    pub client_id: String,
    pub client_secret_file: PathBuf,
    pub private_key_file: PathBuf,
    pub webhook_secret_file: PathBuf,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusPageConfig {
    #[serde(default)]
    pub enable: bool,
    /// Ed25519 key signing the page's web container; made on first start when missing.
    /// Defaults to <state_dir>/status-page.key.
    pub key_file: Option<PathBuf>,
}

fn default_listen() -> String {
    "127.0.0.1:8470".into()
}
fn default_poll() -> Duration {
    Duration::from_secs(300)
}
fn default_node() -> String {
    "127.0.0.1:7509".into()
}
fn default_concurrency() -> usize {
    4
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.absolute()
    }

    /// Paths handed to git (which runs in each mirror's repo) must not be relative.
    fn absolute(mut self) -> Result<Self> {
        self.state_dir = Some(std::path::absolute(self.state_dir())?);
        let abs = |p: &mut Option<PathBuf>| -> Result<()> {
            if let Some(x) = p {
                *x = std::path::absolute(&*x)?;
            }
            Ok(())
        };
        abs(&mut self.hive_helper.dir)?;
        abs(&mut self.hive_helper.installer)?;
        Ok(self)
    }

    pub fn state_dir(&self) -> PathBuf {
        self.state_dir
            .clone()
            .or_else(|| std::env::var_os("STATE_DIRECTORY").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("state"))
    }

    pub fn status_key_file(&self) -> PathBuf {
        self.status_page.key_file.clone().unwrap_or_else(|| self.state_dir().join("status-page.key"))
    }

    pub fn hive_helper_dir(&self) -> PathBuf {
        self.hive_helper.dir.clone().unwrap_or_else(|| self.state_dir().join("bin"))
    }

    /// Hive's device key for this instance: its identity on Hive.
    pub fn hive_device_key(&self) -> PathBuf {
        self.state_dir().join("hive").join("device.key")
    }
}

pub fn read_secret(path: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_config_gets_defaults() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c.listen, "127.0.0.1:8470");
        assert_eq!(c.poll_interval, Duration::from_secs(300));
        assert!(c.github.is_none());
        let c: Config = toml::from_str("poll_interval = \"30s\"\n[status_page]\nenable = true").unwrap();
        assert_eq!(c.poll_interval, Duration::from_secs(30));
        assert!(c.status_page.enable);
        let c = c.absolute().unwrap();
        assert!(c.state_dir().is_absolute() && c.hive_helper_dir().is_absolute() && c.hive_device_key().is_absolute());
    }
}
