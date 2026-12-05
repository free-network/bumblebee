//! Hive: addresses, this instance's identity and repository maintainers.

use anyhow::{bail, Context, Result};
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use rmcp::ServiceExt;

use crate::git::{self, Env};

/// The key this instance pushes as: the user key it's paired with, else its own device key.
/// `git hive whoami` is CLI-only (no library), so it's run as a program.
pub async fn identity(env: &Env) -> Result<String> {
    let mut c = git::command(env, &[]);
    c.args(["hive", "whoami"]);
    let out = git::run(c, "hive whoami").await.context("is git-remote-hive / git-hive installed?")?;
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    let device = lines.next().context("git hive whoami printed nothing")?;
    Ok(lines.next().unwrap_or(device).to_string())
}

/// The keys allowed to push to a Hive repository: its owner and maintainers,
/// read through Hive's MCP server (`git hive mcp`, tool `repo`).
pub async fn maintainers(env: &Env, url: &str) -> Result<Vec<String>> {
    let (owner, name) = parse_url(url)?;
    let mut c = git::command(env, &[]);
    c.args(["hive", "mcp"]);
    let client = ().serve(TokioChildProcess::new(c)?).await.context("starting git hive mcp")?;
    let mut args = serde_json::Map::new();
    args.insert("repo".into(), format!("{owner}/{name}").into());
    let result = client.call_tool(CallToolRequestParams::new("repo").with_arguments(args)).await;
    client.cancel().await.ok();
    let result = result.context("Hive MCP: repo")?;
    let text: String = result.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.as_str()).collect();
    if result.is_error == Some(true) {
        bail!("Hive: {}", text.trim());
    }
    Ok(parse_maintainers(&text))
}

/// The `## Maintainers` section of the `repo` tool's answer: `- name `key``.
fn parse_maintainers(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|l| l.trim() != "## Maintainers")
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .filter(|l| l.trim_start().starts_with("- "))
        .filter_map(|l| {
            let end = l.rfind('`')?;
            let start = l[..end].rfind('`')?;
            Some(l[start + 1..end].to_string())
        })
        .collect()
}

pub fn helper_installed(dir: &std::path::Path) -> bool {
    dir.join(format!("git-remote-hive{}", std::env::consts::EXE_SUFFIX)).exists()
}

/// Keeps Hive's helper in `dir` installed and current: the installer when it's
/// missing (retried every 10 minutes, the node may not be up yet), else
/// `git hive update` once a day; the helper replaces itself with the newest
/// release on the node (pushes from older helpers can go missing).
pub async fn keep_helper_current(env: Env, node: String, dir: std::path::PathBuf, installer: Option<std::path::PathBuf>, update: bool) {
    loop {
        let wait = if !helper_installed(&dir) {
            match &installer {
                Some(inst) => {
                    // the installer is a shell script (Hive's install.sh): no library to call instead
                    let mut c = tokio::process::Command::new(inst);
                    c.arg(&node).arg(&dir).kill_on_drop(true);
                    match git::run(c, "hive helper install").await {
                        Ok(_) => tracing::info!("installed Hive's git helper in {}", dir.display()),
                        Err(e) => tracing::warn!("Hive's git helper isn't installed yet: {e:#}"),
                    }
                }
                None => tracing::warn!("Hive's git helper isn't in {} and no installer is configured", dir.display()),
            }
            if helper_installed(&dir) { 0 } else { 10 * 60 }
        } else if update {
            let mut c = git::command(&env, &[]);
            c.args(["hive", "update"]);
            match git::run(c, "hive update").await {
                Ok(out) => tracing::info!("hive helper: {}", out.trim()),
                Err(e) => tracing::warn!("hive helper not updated: {e:#}"),
            }
            24 * 60 * 60
        } else {
            return;
        };
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
}

/// `hive://<owner key>/<name>` → (owner key, name).
pub fn parse_url(url: &str) -> Result<(&str, &str)> {
    let Some(rest) = url.strip_prefix("hive://") else { bail!("a Hive address starts with hive://") };
    let Some((owner, name)) = rest.split_once('/') else { bail!("a Hive address is hive://<owner key>/<name>") };
    let name = name.trim_end_matches('/');
    let key_ok = (32..=64).contains(&owner.len()) && owner.chars().all(|c| c.is_ascii_alphanumeric());
    let name_ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !key_ok || !name_ok {
        bail!("not a Hive address: {url}");
    }
    Ok((owner, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            parse_url("hive://7J1fJevnSjgovwroYUD2HVz132QHJ3UfyC7fm2nQRd2v/hive").unwrap(),
            ("7J1fJevnSjgovwroYUD2HVz132QHJ3UfyC7fm2nQRd2v", "hive")
        );
        assert!(parse_url("https://x/y").is_err());
        assert!(parse_url("hive://7J1fJevnSjgovwroYUD2HVz132QHJ3UfyC7fm2nQRd2v/-x").is_err());
        assert!(parse_url("hive://short/x").is_err());
    }

    #[test]
    fn maintainers_section() {
        let text = "# me/app\n\n## Branches\n- main → `abc` (pushed by Ana)\n\n## Maintainers\n\n- Ana (owner) `AAAkey`\n- bumblebee `BBBkey`\n";
        assert_eq!(parse_maintainers(text), vec!["AAAkey", "BBBkey"]);
        assert!(parse_maintainers("## Branches\n- x `y`\n").is_empty());
    }
}
