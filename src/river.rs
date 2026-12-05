//! Announces what a sync moved to a River room (Freenet group chat), one message per sync run.

use anyhow::{Context, Result};
use ed25519_dalek::VerifyingKey;
use riverctl::api::ApiClient;
use sqlx::SqlitePool;
use std::path::Path;

use crate::db::{self, Mirror};
use crate::plan::Side;
use crate::sync::{Change, Event};

const NICKNAME: &str = "bumblebee";

/// What to announce: branch changes (new commits, deleted branches) and/or tags.
#[derive(Debug, Clone, Copy)]
pub struct Kinds {
    pub commits: bool,
    pub tags: bool,
}

/// `[owner/repo] main +3 (github → hive)` lines, or None when nothing worth announcing moved.
pub fn message(repo: &str, events: &[Event], kinds: Kinds) -> Option<String> {
    let wanted: Vec<&Event> = events
        .iter()
        .filter(|e| if e.name.starts_with("refs/tags/") { kinds.tags } else { kinds.commits })
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let mut out = format!("[{repo}]");
    for e in wanted {
        let (from, to) = match e.to {
            Side::Hive => ("github", "hive"),
            Side::Github => ("hive", "github"),
        };
        let short = e.name.strip_prefix("refs/heads/").or_else(|| e.name.strip_prefix("refs/tags/")).unwrap_or(&e.name);
        match &e.change {
            Change::Commits { shown, total } => {
                out += &format!("\n{short} +{total} ({from} → {to})");
                for (sha, subject) in shown {
                    out += &format!("\n  {sha} {subject}");
                }
                if *total > shown.len() {
                    out += &format!("\n  … and {} more", total - shown.len());
                }
            }
            Change::Tag => out += &format!("\ntag {short} ({from} → {to})"),
            Change::Deleted => out += &format!("\n{short} deleted on {to} (gone from {from})"),
        }
    }
    Some(out)
}

/// Joins the mirror's room on first use (from its invite code) and posts `text`.
pub async fn announce(db: &SqlitePool, node: &str, state_dir: &Path, m: &Mirror, text: String) -> Result<()> {
    let url = format!("ws://{node}/v1/contract/command?encodingProtocol=native");
    let store = state_dir.join("river");
    std::fs::create_dir_all(&store)?;
    let client = ApiClient::new(&url, riverctl::config::Config::default(), Some(&store.to_string_lossy()))
        .await
        .context("connecting to the Freenet node for River")?;
    let room = match (&m.river_room, &m.river_invite) {
        (Some(room), _) => parse_room(room)?,
        (None, Some(invite)) => {
            let (room, _) = client.accept_invitation(invite, NICKNAME).await.context("accepting the River invite")?;
            // the invite is single-use: keep the room, drop the code
            db::set_river(db, m.id, None, Some(&bs58::encode(room.as_bytes()).into_string())).await?;
            room
        }
        (None, None) => return Ok(()),
    };
    client.send_message(&room, text).await.context("posting to River")?;
    Ok(())
}

fn parse_room(room: &str) -> Result<VerifyingKey> {
    let bytes: [u8; 32] = bs58::decode(room)
        .into_vec()?
        .try_into()
        .map_err(|_| anyhow::anyhow!("a River room key is 32 bytes"))?;
    Ok(VerifyingKey::from_bytes(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_message_per_run() {
        let all = Kinds { commits: true, tags: true };
        assert_eq!(message("o/r", &[], all), None);
        let events = vec![
            Event {
                name: "refs/heads/main".into(),
                to: Side::Hive,
                change: Change::Commits { shown: vec![("abc1234".into(), "Fix x".into())], total: 3 },
            },
            Event { name: "refs/tags/v1.2".into(), to: Side::Hive, change: Change::Tag },
            Event { name: "refs/heads/old".into(), to: Side::Github, change: Change::Deleted },
        ];
        assert_eq!(
            message("o/r", &events, all).unwrap(),
            "[o/r]\nmain +3 (github → hive)\n  abc1234 Fix x\n  … and 2 more\ntag v1.2 (github → hive)\nold deleted on github (gone from hive)"
        );
        // each kind on its own
        assert_eq!(message("o/r", &events, Kinds { commits: false, tags: true }).unwrap(), "[o/r]\ntag v1.2 (github → hive)");
        assert_eq!(
            message("o/r", &events, Kinds { commits: true, tags: false }).unwrap(),
            "[o/r]\nmain +3 (github → hive)\n  abc1234 Fix x\n  … and 2 more\nold deleted on github (gone from hive)"
        );
        assert_eq!(message("o/r", &events, Kinds { commits: false, tags: false }), None);
    }

    #[test]
    fn room_keys() {
        let k = bs58::encode(ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key().as_bytes()).into_string();
        assert!(parse_room(&k).is_ok());
        assert!(parse_room("abc").is_err());
    }
}
