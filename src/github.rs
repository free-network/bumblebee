//! The GitHub App: user sign-in (OAuth web flow), installation tokens for git, webhooks.

use anyhow::{bail, Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use oauth2::basic::BasicClient;
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet, EndpointSet, RedirectUrl,
    TokenResponse, TokenUrl,
};
use octocrab::models::{AppId, InstallationId};
use octocrab::Octocrab;
use secrecy::ExposeSecret;
use serde::Deserialize;
use sha2::Sha256;

use crate::config::{read_secret, GithubConfig};

type OAuthClient = BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

pub struct Github {
    app: Octocrab,
    oauth: OAuthClient,
    http: oauth2::reqwest::Client,
    webhook_secret: String,
    pub slug: String,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub login: String,
    pub token: String,
}

/// A repository the signed-in user can mirror: the App is installed on it.
#[derive(Debug, Clone, Deserialize)]
pub struct Repo {
    pub full_name: String,
    pub private: bool,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(skip)]
    pub installation_id: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub admin: bool,
}

impl Github {
    pub async fn new(cfg: &GithubConfig, public_url: &str) -> Result<Self> {
        let pem = std::fs::read(&cfg.private_key_file)
            .with_context(|| format!("reading {}", cfg.private_key_file.display()))?;
        let key = octocrab::EncodingKey::from_rsa_pem(&pem).context("GitHub App private key")?;
        let app = Octocrab::builder().app(AppId(cfg.app_id), key).build()?;
        let slug = app.current().app().await.context("GitHub App: GET /app")?.slug.context("GitHub App has no slug")?;
        let oauth = BasicClient::new(ClientId::new(cfg.client_id.clone()))
            .set_client_secret(ClientSecret::new(read_secret(&cfg.client_secret_file)?))
            .set_auth_uri(AuthUrl::new("https://github.com/login/oauth/authorize".into())?)
            .set_token_uri(TokenUrl::new("https://github.com/login/oauth/access_token".into())?)
            .set_redirect_uri(RedirectUrl::new(format!("{}/auth/callback", public_url.trim_end_matches('/')))?);
        let http = oauth2::reqwest::ClientBuilder::new()
            // following redirects would open the token exchange to SSRF
            .redirect(oauth2::reqwest::redirect::Policy::none())
            .build()?;
        Ok(Github { app, oauth, http, webhook_secret: read_secret(&cfg.webhook_secret_file)?, slug })
    }

    pub fn install_url(&self) -> String {
        format!("https://github.com/apps/{}/installations/new", self.slug)
    }

    /// Where to send the browser, and the CSRF state to check on the way back.
    pub fn authorize_url(&self) -> (String, String) {
        let (url, state) = self.oauth.authorize_url(CsrfToken::new_random).url();
        (url.to_string(), state.secret().clone())
    }

    pub async fn finish_login(&self, code: String) -> Result<User> {
        let token = self
            .oauth
            .exchange_code(AuthorizationCode::new(code))
            .request_async(&self.http)
            .await
            .context("exchanging the OAuth code")?
            .access_token()
            .secret()
            .clone();
        let me = Octocrab::builder().user_access_token(token.clone()).build()?.current().user().await?;
        Ok(User { id: me.id.0 as i64, login: me.login, token })
    }

    /// Repositories where the App is installed and the user can see them.
    pub async fn user_repos(&self, user_token: &str) -> Result<Vec<Repo>> {
        #[derive(Deserialize)]
        struct Installations {
            installations: Vec<Installation>,
        }
        #[derive(Deserialize)]
        struct Installation {
            id: i64,
        }
        #[derive(Deserialize)]
        struct Repos {
            repositories: Vec<Repo>,
        }
        let crab = Octocrab::builder().user_access_token(user_token.to_string()).build()?;
        let inst: Installations = crab.get("/user/installations?per_page=100", None::<&()>).await?;
        let mut out = Vec::new();
        for i in inst.installations {
            for page in 1.. {
                let r: Repos = crab
                    .get(format!("/user/installations/{}/repositories?per_page=100&page={page}", i.id), None::<&()>)
                    .await?;
                let n = r.repositories.len();
                out.extend(r.repositories.into_iter().map(|mut repo| {
                    repo.installation_id = i.id;
                    repo
                }));
                if n < 100 {
                    break;
                }
            }
        }
        out.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        Ok(out)
    }

    /// A short-lived token git can push with.
    pub async fn installation_token(&self, installation_id: i64) -> Result<String> {
        let (_, token) = self.app.installation_and_token(InstallationId(installation_id as u64)).await?;
        Ok(token.expose_secret().to_string())
    }

    /// Checks `X-Hub-Signature-256` over the raw body.
    pub fn verify_webhook(&self, signature: Option<&str>, body: &[u8]) -> Result<()> {
        verify_signature(&self.webhook_secret, signature, body)
    }
}

fn verify_signature(secret: &str, signature: Option<&str>, body: &[u8]) -> Result<()> {
    let Some(hex_sig) = signature.and_then(|s| s.strip_prefix("sha256=")) else {
        bail!("missing X-Hub-Signature-256");
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    mac.update(body);
    // constant-time comparison
    mac.verify_slice(&hex::decode(hex_sig)?).map_err(|_| anyhow::anyhow!("bad webhook signature"))
}

/// The repository a webhook is about, for the events that move refs.
pub fn webhook_repo(event: &str, body: &[u8]) -> Option<String> {
    if !matches!(event, "push" | "create" | "delete") {
        return None;
    }
    #[derive(Deserialize)]
    struct Payload {
        repository: R,
    }
    #[derive(Deserialize)]
    struct R {
        full_name: String,
    }
    serde_json::from_slice::<Payload>(body).ok().map(|p| p.repository.full_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_signature() {
        // from GitHub's docs: secret "It's a Secret to Everybody", body "Hello, World!"
        let sig = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        verify_signature("It's a Secret to Everybody", Some(sig), b"Hello, World!").unwrap();
        assert!(verify_signature("It's a Secret to Everybody", Some(sig), b"Hello, World?").is_err());
        assert!(verify_signature("x", None, b"").is_err());
    }

    #[test]
    fn webhook_events() {
        let body = br#"{"ref":"refs/heads/main","repository":{"full_name":"o/r"}}"#;
        assert_eq!(webhook_repo("push", body).as_deref(), Some("o/r"));
        assert_eq!(webhook_repo("issues", body), None);
    }
}
