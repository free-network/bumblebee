//! Hive: addresses, this instance's identity and repository maintainers.

use anyhow::{bail, Result};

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
}
