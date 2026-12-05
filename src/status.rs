//! The public status page on Freenet: a signed web container (freenet-shared's
//! web-container-contract) holding index.html and data.json, republished after syncs.

use anyhow::{bail, Context, Result};
use byteorder::{BigEndian, WriteBytesExt};
use ed25519_dalek::{Signature, Signer, SigningKey};
use freenet_stdlib::client_api::{ClientRequest, ContractRequest, ContractResponse, HostResponse, WebApi};
use freenet_stdlib::prelude::*;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::db;

/// Built from freenet-shared at 0a03cbe and committed: the contract key is a hash
/// of this code, so a rebuild with another toolchain would move every page.
pub const CONTRACT_WASM: &[u8] = include_bytes!("../contracts/web_container_contract.wasm");
const INDEX_HTML: &[u8] = include_bytes!("../status-page/index.html");

#[derive(Serialize, Deserialize)]
struct Metadata {
    version: u32,
    signature: Signature,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Data {
    pub updated_at: i64,
    /// The Hive key repository owners add as a maintainer.
    pub hive_key: Option<String>,
    pub mirrors: Vec<MirrorData>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct MirrorData {
    pub github: String,
    pub hive: String,
    pub direction: &'static str,
    pub last_sync_at: Option<i64>,
    pub state: &'static str,
    pub conflicts: Vec<String>,
}

pub fn load_or_create_key(path: &Path) -> Result<SigningKey> {
    if path.exists() {
        let text = std::fs::read_to_string(path)?;
        let bytes: [u8; 32] = hex::decode(text.trim())?.try_into().map_err(|_| anyhow::anyhow!("key must be 32 bytes"))?;
        return Ok(SigningKey::from_bytes(&bytes));
    }
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private(path, &hex::encode(key.to_bytes()))?;
    tracing::info!("made a new status page key at {}", path.display());
    Ok(key)
}

#[cfg(unix)]
fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &Path, text: &str) -> Result<()> {
    // ponytail: relies on the state directory's ACLs on Windows
    Ok(std::fs::write(path, text)?)
}

pub fn params(key: &SigningKey) -> Vec<u8> {
    key.verifying_key().to_bytes().to_vec()
}

pub fn contract_key(key: &SigningKey) -> ContractKey {
    ContractKey::from_params_and_code(Parameters::from(params(key)), ContractCode::from(CONTRACT_WASM))
}

/// `http://<node>/v1/contract/web/<id>/`
pub fn page_url(node: &str, key: &SigningKey) -> String {
    format!("http://{node}/v1/contract/web/{}/", contract_key(key).id())
}

pub async fn collect(db: &SqlitePool, hive_key: Option<String>) -> Result<Data> {
    let mut mirrors = Vec::new();
    for m in db::mirrors(db).await? {
        if !m.public || m.github_private {
            continue;
        }
        let conflicts: Vec<String> = db::ref_states(db, m.id)
            .await?
            .into_iter()
            .filter(|s| s.status != "ok")
            .map(|s| s.name)
            .collect();
        let state = match (&m.paused, &m.last_error, conflicts.is_empty(), m.last_sync_at) {
            (Some(_), ..) => "paused",
            (None, Some(_), ..) => "error",
            (None, None, false, _) => "conflict",
            (None, None, true, None) => "pending",
            (None, None, true, Some(_)) => "ok",
        };
        mirrors.push(MirrorData {
            github: m.github_repo.clone(),
            hive: m.hive_url.clone(),
            direction: m.direction().as_str(),
            last_sync_at: m.last_sync_at,
            state,
            conflicts,
        });
    }
    Ok(Data { updated_at: db::now(), hive_key, mirrors })
}

/// The contract state: `[u64 meta len][cbor {version, signature}][u64 web len][tar.xz]`,
/// signed over `version (BE) ‖ tar.xz`, as freenet-shared's web-container-tool does.
pub fn build_state(key: &SigningKey, version: u32, data_json: &[u8]) -> Result<Vec<u8>> {
    let mut xz = xz2::write::XzEncoder::new(Vec::new(), 6);
    {
        let mut tar = tar::Builder::new(&mut xz);
        for (name, bytes) in [("index.html", INDEX_HTML), ("data.json", data_json)] {
            let mut h = tar::Header::new_gnu();
            h.set_size(bytes.len() as u64);
            h.set_mode(0o644);
            h.set_mtime(0);
            h.set_cksum();
            tar.append_data(&mut h, name, bytes)?;
        }
        tar.finish()?;
    }
    let web = xz.finish()?;
    let mut message = version.to_be_bytes().to_vec();
    message.extend_from_slice(&web);
    let meta = Metadata { version, signature: key.sign(&message) };
    let mut meta_bytes = Vec::new();
    ciborium::ser::into_writer(&meta, &mut meta_bytes)?;
    let mut state = Vec::with_capacity(16 + meta_bytes.len() + web.len());
    state.write_u64::<BigEndian>(meta_bytes.len() as u64)?;
    state.extend_from_slice(&meta_bytes);
    state.write_u64::<BigEndian>(web.len() as u64)?;
    state.extend_from_slice(&web);
    Ok(state)
}

/// PUT the state (the contract merges it by version) and wait for the node to accept it.
pub async fn put(node: &str, key: &SigningKey, state: Vec<u8>) -> Result<()> {
    let url = format!("ws://{node}/v1/contract/command?encodingProtocol=native");
    let (ws, _) = tokio_tungstenite::connect_async(&url).await.with_context(|| format!("connecting to {url}"))?;
    let mut api = WebApi::start(ws);
    let contract = ContractContainer::from(ContractWasmAPIVersion::V1(WrappedContract::new(
        Arc::new(ContractCode::from(CONTRACT_WASM)),
        Parameters::from(params(key)),
    )));
    let want = contract_key(key);
    api.send(ClientRequest::ContractOp(ContractRequest::Put {
        contract,
        state: WrappedState::new(state),
        related_contracts: Default::default(),
        subscribe: false,
        blocking_subscribe: false,
    }))
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let resp = tokio::time::timeout_at(deadline, api.recv()).await.context("no answer to the PUT in 120 s")??;
        match resp {
            HostResponse::ContractResponse(ContractResponse::PutResponse { key }) if key.id() == want.id() => {
                return Ok(());
            }
            // a multiplexed connection may carry other answers first
            _ => continue,
        }
    }
}

/// Publishes once now, then again (at most once a minute) whenever `dirty` fires.
pub async fn run(app: Arc<crate::app::App>, key: SigningKey) {
    tracing::info!("status page: {}", page_url(&app.cfg.node, &key));
    loop {
        if let Err(e) = publish(&app, &key).await {
            tracing::warn!("status page not published: {e:#}");
        }
        app.status_dirty.notified().await;
        tokio::time::sleep(Duration::from_secs(60)).await; // coalesce a burst of syncs
    }
}

async fn publish(app: &crate::app::App, key: &SigningKey) -> Result<()> {
    let data = collect(&app.db, app.identity().await.ok().map(str::to_string)).await?;
    let json = serde_json::to_vec_pretty(&data)?;
    let version = db::next_status_version(&app.db).await?;
    if version == 0 {
        bail!("status page version overflowed");
    }
    put(&app.cfg.node, key, build_state(key, version, &json)?).await?;
    tracing::info!(version, mirrors = data.mirrors.len(), "status page published");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use byteorder::ReadBytesExt;
    use ed25519_dalek::Verifier;
    use std::io::{Cursor, Read};

    #[test]
    fn state_matches_the_contracts_format() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let state = build_state(&key, 3, br#"{"mirrors":[]}"#).unwrap();
        // the same checks web-container-contract's validate_state makes
        let mut c = Cursor::new(&state[..]);
        let meta_len = c.read_u64::<BigEndian>().unwrap();
        let mut meta = vec![0; meta_len as usize];
        c.read_exact(&mut meta).unwrap();
        let meta: Metadata = ciborium::de::from_reader(&meta[..]).unwrap();
        let web_len = c.read_u64::<BigEndian>().unwrap();
        let mut web = vec![0; web_len as usize];
        c.read_exact(&mut web).unwrap();
        assert_eq!(c.position() as usize, state.len());
        assert_eq!(meta.version, 3);
        let mut msg = 3u32.to_be_bytes().to_vec();
        msg.extend_from_slice(&web);
        key.verifying_key().verify(&msg, &meta.signature).unwrap();
        // and the archive holds the page and its data
        let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(&web[..]));
        let names: Vec<String> = tar.entries().unwrap().map(|e| e.unwrap().path().unwrap().display().to_string()).collect();
        assert_eq!(names, ["index.html", "data.json"]);
    }

    #[test]
    fn key_roundtrip_and_page_url() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k");
        let a = load_or_create_key(&path).unwrap();
        let b = load_or_create_key(&path).unwrap();
        assert_eq!(a.to_bytes(), b.to_bytes());
        assert!(page_url("127.0.0.1:7509", &a).starts_with("http://127.0.0.1:7509/v1/contract/web/"));
    }

    #[tokio::test]
    async fn data_lists_public_mirrors_only() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(&dir.path().join("db")).await.unwrap();
        for (repo, public, private) in [("o/pub", true, false), ("o/hidden", false, false), ("o/priv", true, true)] {
            db::insert_mirror(
                &pool,
                db::NewMirror {
                    owner_github_id: None,
                    github_repo: repo,
                    installation_id: None,
                    github_url: Some("file:///x"),
                    hive_url: "hive://k/r",
                    direction: db::Direction::Both,
                    force: false,
                    public,
                    github_private: private,
                    paused: None,
                    branches: db::Branches::All,
                },
            )
            .await
            .unwrap();
        }
        let d = collect(&pool, None).await.unwrap();
        assert_eq!(d.mirrors.len(), 1);
        assert_eq!(d.mirrors[0].github, "o/pub");
        assert_eq!(d.mirrors[0].state, "pending");
    }
}
