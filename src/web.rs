//! The web UI (Dioxus, rendered on the server) and the GitHub webhook.

use anyhow::Context;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tower_sessions::cookie::SameSite;
use tower_sessions::session_store::ExpiredDeletion;
use tower_sessions::{Expiry, Session, SessionManagerLayer};
use tower_sessions_sqlx_store::SqliteStore;

use crate::app::App;
use crate::db::{self, Direction, Mirror};
use crate::ui;

const USER: &str = "user";
const OAUTH_STATE: &str = "oauth_state";

#[derive(Clone, Serialize, Deserialize)]
struct SessionUser {
    id: i64,
    login: String,
    token: String,
}

pub fn router(app: Arc<App>) -> Router {
    let secure = app.cfg.public_url.as_deref().is_some_and(|u| u.starts_with("https://"));
    // the table comes from our migrations (0003), so the store's own migrate() isn't called
    let store = SqliteStore::new(app.db.clone());
    tokio::spawn(store.clone().continuously_delete_expired(std::time::Duration::from_secs(3600)));
    let sessions = SessionManagerLayer::new(store)
        .with_expiry(Expiry::OnInactivity(tower_sessions::cookie::time::Duration::days(30)))
        .with_secure(secure)
        // Lax: the OAuth callback is a cross-site navigation; cross-site POSTs still carry no cookie
        .with_same_site(SameSite::Lax);
    Router::new()
        .route("/", get(index))
        .route("/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/logout", post(logout))
        .route("/new", get(new_github))
        .route("/new/hive", get(new_hive))
        .route("/new/options", get(new_options))
        .route("/mirrors", post(create_mirror))
        .route("/mirrors/{id}/sync", post(sync_mirror))
        .route("/mirrors/{id}/delete", post(delete_mirror))
        .route("/mirrors/{id}/check", post(check_mirror))
        .route("/mirrors/{id}/river", post(river_mirror))
        .route("/mirrors/{id}/branches", post(branches_mirror))
        .route("/webhook", post(webhook))
        .route("/healthz", get(|| async { "ok" }))
        .layer(sessions)
        .with_state(app)
}

struct AppError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(e: E) -> Self {
        AppError(e.into())
    }
}

/// Raised for pages that need a signed-in user; answered with a redirect to sign in.
#[derive(Debug)]
struct NeedsSignIn;

impl std::fmt::Display for NeedsSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sign in first")
    }
}

impl std::error::Error for NeedsSignIn {}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if self.0.is::<NeedsSignIn>() {
            return Redirect::to("/login").into_response();
        }
        tracing::warn!("request failed: {:#}", self.0);
        let body = ui::page("Something went wrong", None, rsx! {
            section { class: "card wizard",
                h1 { "Something went wrong" }
                p { class: "note bad", "{self.0:#}" }
                div { a { class: "btn ghost", href: "/", "← Back to your mirrors" } }
            }
        });
        (StatusCode::BAD_REQUEST, body).into_response()
    }
}

type Res<T> = Result<T, AppError>;

async fn user(session: &Session) -> Res<Option<SessionUser>> {
    Ok(session.get::<SessionUser>(USER).await?)
}

async fn require_user(session: &Session) -> Res<SessionUser> {
    user(session).await?.ok_or_else(|| AppError(NeedsSignIn.into()))
}

async fn owned_mirror(app: &App, session: &Session, id: i64) -> Res<Mirror> {
    let u = require_user(session).await?;
    let m = db::mirror(&app.db, id).await?.context("no such mirror")?;
    if m.owner_github_id != Some(u.id) {
        return Err(anyhow::anyhow!("that mirror isn't yours").into());
    }
    Ok(m)
}

async fn index(State(app): State<Arc<App>>, session: Session) -> Res<Html<String>> {
    let Some(u) = user(&session).await? else {
        return Ok(landing(&app));
    };
    let mut cards = Vec::new();
    for m in db::mirrors_of(&app.db, u.id).await? {
        let conflicts: Vec<String> = db::ref_states(&app.db, m.id)
            .await?
            .into_iter()
            .filter(|s| s.status == "conflict")
            .map(|s| s.name.trim_start_matches("refs/heads/").trim_start_matches("refs/tags/").to_string())
            .collect();
        let when = ago(m.last_sync_at);
        cards.push((m, conflicts, when));
    }
    let identity = app.identity().await.map(str::to_string).map_err(|e| format!("{e:#}"));
    Ok(ui::page("Your mirrors", Some(&u.login), rsx! {
        div { class: "head",
            div {
                h1 { "Your mirrors" }
                p { class: "muted", "Branches and tags kept in step between GitHub and Hive." }
            }
            a { class: "btn big", href: "/new", "＋ Add a mirror" }
        }
        if cards.is_empty() {
            div { class: "card empty",
                div { class: "logo", "🐝" }
                h2 { "No mirrors yet" }
                p { class: "muted", "Pick a GitHub repository and a Hive repository, and Bumblebee keeps them in step." }
                a { class: "btn big", href: "/new", "Add your first mirror" }
            }
        } else {
            div { class: "grid",
                for (m, conflicts, when) in cards.iter() {
                    {ui::mirror_card(m, conflicts, when.clone())}
                }
            }
        }
        h2 { "Bumblebee's Hive key" }
        p { class: "muted small", "Mirrors into Hive need this key as a maintainer of the Hive repository (its Settings)." }
        {ui::key_box(&identity)}
    }))
}

fn landing(app: &App) -> Html<String> {
    ui::page("Welcome", None, rsx! {
        section { class: "card hero",
            h1 { "Keep GitHub and Hive in step." }
            p { class: "lead",
                "Bumblebee mirrors your repositories between GitHub and Hive, code collaboration on Freenet: "
                "branches and tags, one way or both ways."
            }
            div {
                if app.github.is_some() {
                    a { class: "btn big", href: "/login", "Sign in with GitHub" }
                } else {
                    p { class: "note warn", "GitHub sign-in isn't configured on this instance." }
                }
            }
        }
        div { class: "features",
            div { class: "card", b { "⇄ Both ways, safely" } span { class: "muted small", "Fast-forwards only. When both sides moved, the branch is left alone and shown as a conflict." } }
            div { class: "card", b { "🌿 Your choice of branches" } span { class: "muted small", "The primary branch, all of them, or a list. Tags always come along." } }
            div { class: "card", b { "📣 Announced on River" } span { class: "muted small", "New commits and tags posted to a River room, if you want." } }
        }
    })
}

/// "5 min ago" for a unix time.
fn ago(t: Option<i64>) -> String {
    let Some(t) = t else { return "never".into() };
    match db::now() - t {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86400 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86400),
    }
}

async fn admin_repos(app: &App, session: &Session, u: &SessionUser) -> Res<Vec<crate::github::Repo>> {
    let gh = app.github.as_ref().context("GitHub isn't configured")?;
    match gh.user_repos(&u.token).await {
        Ok(repos) => Ok(repos.into_iter().filter(|r| r.permissions.admin).collect()),
        // the sign-in token expired or was revoked: sign in again (GitHub skips the consent screen)
        Err(e) if is_unauthorized(&e) => {
            session.flush().await?;
            Err(AppError(NeedsSignIn.into()))
        }
        Err(e) => Err(e.into()),
    }
}

fn is_unauthorized(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<octocrab::Error>(),
        Some(octocrab::Error::GitHub { source, .. }) if source.status_code == StatusCode::UNAUTHORIZED
    )
}

/// Wizard, step 1: which GitHub repository.
async fn new_github(State(app): State<Arc<App>>, session: Session) -> Res<Html<String>> {
    let u = require_user(&session).await?;
    let gh = app.github.as_ref().context("GitHub isn't configured")?;
    let repos = admin_repos(&app, &session, &u).await?;
    let install = gh.install_url();
    Ok(ui::page("Add a mirror", Some(&u.login), rsx! {
        h1 { "Add a mirror" }
        {ui::steps(1)}
        section { class: "card wizard",
            div {
                h2 { "Which GitHub repository?" }
                p { class: "muted small", "Repositories you administer where the Bumblebee app is installed." }
            }
            if repos.is_empty() {
                p { class: "note", "The app isn't installed on any repository you administer yet." }
            } else {
                input { r#type: "search", id: "repo-filter", placeholder: "Filter repositories…", autofocus: true }
                ul { class: "repos",
                    for r in repos.iter() {
                        li { "data-repo": "{r.full_name.to_lowercase()}",
                            a { href: "/new/hive?repo={r.full_name}",
                                span { b { "{r.full_name}" } }
                                span { class: "chip", if r.private { "private" } else { "public" } }
                            }
                        }
                    }
                }
            }
            div { class: "note small",
                b { "My repository isn't listed here. " }
                "Install the Bumblebee app on it (or add it to an existing installation), then come back to this page. "
                a { class: "btn small", href: "{install}", "Install on GitHub ↗" }
            }
            div { class: "nav", a { class: "btn ghost", href: "/", "Cancel" } }
        }
    }))
}

#[derive(Deserialize)]
struct WizardQuery {
    repo: String,
    hive_url: Option<String>,
}

/// Wizard, step 2: which Hive repository, and Bumblebee's key to add there.
async fn new_hive(State(app): State<Arc<App>>, session: Session, Query(q): Query<WizardQuery>) -> Res<Html<String>> {
    let u = require_user(&session).await?;
    let repo = admin_repos(&app, &session, &u).await?.into_iter().find(|r| r.full_name == q.repo).context("pick a repository from the list")?;
    Ok(hive_step(&app, &u, &repo.full_name, q.hive_url.as_deref().unwrap_or(""), None).await)
}

async fn hive_step(app: &App, u: &SessionUser, repo: &str, hive_url: &str, error: Option<String>) -> Html<String> {
    let identity = app.identity().await.map(str::to_string).map_err(|e| format!("{e:#}"));
    ui::page("Add a mirror", Some(&u.login), rsx! {
        h1 { "Add a mirror" }
        {ui::steps(2)}
        form { class: "card wizard", method: "get", action: "/new/options",
            input { r#type: "hidden", name: "repo", value: "{repo}" }
            div {
                h2 { "Which Hive repository?" }
                p { class: "muted small", "Mirroring " b { "{repo}" } ". Create the repository on Hive first if it doesn't exist yet." }
            }
            label { "Hive address"
                input { r#type: "text", name: "hive_url", value: "{hive_url}", placeholder: "hive://<owner key>/<name>", required: true, autofocus: true }
                span { class: "muted small", "As on the repository's Hive page, under Clone." }
            }
            if let Some(e) = error { p { class: "note bad small", "{e}" } }
            div {
                b { "Let Bumblebee push there" }
                p { class: "muted small", "In the Hive repository's Settings, add this key as a maintainer. Only needed when Bumblebee writes to Hive." }
                {ui::key_box(&identity)}
            }
            div { class: "nav",
                a { class: "btn ghost", href: "/new", "← Back" }
                button { class: "btn", "Next →" }
            }
        }
    })
}

/// Wizard, step 3: direction, branches, visibility; shows whether Bumblebee can push to Hive yet.
async fn new_options(State(app): State<Arc<App>>, session: Session, Query(q): Query<WizardQuery>) -> Res<Html<String>> {
    let u = require_user(&session).await?;
    let repo = admin_repos(&app, &session, &u).await?.into_iter().find(|r| r.full_name == q.repo).context("pick a repository from the list")?;
    let hive_url = q.hive_url.as_deref().unwrap_or("").trim().to_string();
    if let Err(e) = crate::hive::parse_url(&hive_url) {
        return Ok(hive_step(&app, &u, &repo.full_name, &hive_url, Some(format!("{e:#}"))).await);
    }
    let access = match app.can_push(&hive_url).await {
        Ok(true) => rsx! { p { class: "note ok small", "✓ Bumblebee is a maintainer there and can push." } },
        Ok(false) => rsx! { p { class: "note warn small", "Bumblebee isn't a maintainer of that Hive repository yet. Mirrors into Hive wait (paused) until you add its key; Hive → GitHub works right away." } },
        Err(e) => rsx! { p { class: "note warn small", "Couldn't check the Hive repository right now ({e:#}). You can go on; Bumblebee checks again before every sync." } },
    };
    Ok(ui::page("Add a mirror", Some(&u.login), rsx! {
        h1 { "Add a mirror" }
        {ui::steps(3)}
        form { class: "card wizard", method: "post", action: "/mirrors",
            input { r#type: "hidden", name: "repo", value: "{repo.full_name}" }
            input { r#type: "hidden", name: "hive_url", value: "{hive_url}" }
            div { class: "ends",
                b { "{repo.full_name}" }
                span { class: "arrow", "⇄" }
                code { "{hive_url}" }
            }
            {access}
            fieldset { class: "choices",
                legend { "Direction" }
                label { class: "choice", input { r#type: "radio", name: "direction", value: "both", checked: true }
                    b { "Both ways" } span { class: "muted small", "new commits on either side are copied to the other" } }
                label { class: "choice", input { r#type: "radio", name: "direction", value: "github_to_hive" }
                    b { "GitHub → Hive" } span { class: "muted small", "GitHub is the source; Hive follows" } }
                label { class: "choice", input { r#type: "radio", name: "direction", value: "hive_to_github" }
                    b { "Hive → GitHub" } span { class: "muted small", "Hive is the source; GitHub follows" } }
            }
            {ui::branch_fields(&db::Branches::All)}
            fieldset { class: "choices",
                legend { "Options" }
                label { class: "choice", input { r#type: "checkbox", name: "force" }
                    b { "Source always wins" } span { class: "muted small", "one-way only: force-pushes over changes made on the target" } }
                if repo.private {
                    p { class: "muted small", "Private repositories are never listed on the public status page." }
                } else {
                    label { class: "choice", input { r#type: "checkbox", name: "public", checked: true }
                        b { "List on the status page" } span { class: "muted small", "the public page on Freenet showing what's mirrored where" } }
                }
            }
            div { class: "nav",
                a { class: "btn ghost", href: "/new/hive?repo={repo.full_name}&hive_url={hive_url}", "← Back" }
                button { class: "btn big", "Create mirror" }
            }
        }
    }))
}

async fn login(State(app): State<Arc<App>>, session: Session) -> Res<Redirect> {
    let gh = app.github.as_ref().context("GitHub isn't configured")?;
    let (url, state) = gh.authorize_url();
    session.insert(OAUTH_STATE, state).await?;
    Ok(Redirect::to(&url))
}

#[derive(Deserialize)]
struct Callback {
    code: String,
    state: String,
}

async fn callback(State(app): State<Arc<App>>, session: Session, Query(q): Query<Callback>) -> Res<Redirect> {
    let gh = app.github.as_ref().context("GitHub isn't configured")?;
    let expected: Option<String> = session.remove(OAUTH_STATE).await?;
    if expected.as_deref() != Some(q.state.as_str()) {
        return Err(anyhow::anyhow!("sign-in expired or was tampered with; try again").into());
    }
    let u = gh.finish_login(q.code).await?;
    db::upsert_user(&app.db, u.id, &u.login).await?;
    session.cycle_id().await?; // no session fixation
    session.insert(USER, SessionUser { id: u.id, login: u.login, token: u.token }).await?;
    Ok(Redirect::to("/"))
}

async fn logout(session: Session) -> Res<Redirect> {
    session.flush().await?;
    Ok(Redirect::to("/"))
}

#[derive(Deserialize)]
struct NewMirrorForm {
    repo: String,
    hive_url: String,
    direction: String,
    force: Option<String>,
    public: Option<String>,
    branches: String,
    branch_list: Option<String>,
}

/// The form's branches choice: all, primary, or the listed ones.
fn branches_from(kind: &str, list: Option<&str>) -> anyhow::Result<db::Branches> {
    match kind {
        "list" => list.unwrap_or("").parse(),
        other => other.parse(),
    }
}

#[derive(Deserialize)]
struct BranchesForm {
    branches: String,
    branch_list: Option<String>,
}

async fn branches_mirror(
    State(app): State<Arc<App>>,
    session: Session,
    Path(id): Path<i64>,
    Form(f): Form<BranchesForm>,
) -> Res<Redirect> {
    let m = owned_mirror(&app, &session, id).await?;
    db::set_branches(&app.db, m.id, &branches_from(&f.branches, f.branch_list.as_deref())?).await?;
    app.trigger(m.id);
    Ok(Redirect::to("/"))
}

async fn create_mirror(State(app): State<Arc<App>>, session: Session, Form(f): Form<NewMirrorForm>) -> Res<Redirect> {
    let u = require_user(&session).await?;
    let direction: Direction = f.direction.parse()?;
    let force = f.force.is_some();
    if force && direction == Direction::Both {
        return Err(anyhow::anyhow!("force needs a one-way direction").into());
    }
    let hive_url = f.hive_url.trim();
    crate::hive::parse_url(hive_url)?;
    let branches = branches_from(&f.branches, f.branch_list.as_deref())?;
    // re-check on the server: the user must be an admin of a repo the App is installed on
    let repo = admin_repos(&app, &session, &u)
        .await?
        .into_iter()
        .find(|r| r.full_name == f.repo)
        .with_context(|| format!("you aren't an admin of {} or the app isn't installed there", f.repo))?;
    let id = db::insert_mirror(
        &app.db,
        db::NewMirror {
            owner_github_id: Some(u.id),
            github_repo: &repo.full_name,
            installation_id: Some(repo.installation_id),
            github_url: None,
            hive_url,
            direction,
            force,
            public: f.public.is_some() && !repo.private,
            github_private: repo.private,
            paused: None,
            branches,
        },
    )
    .await?;
    let m = db::mirror(&app.db, id).await?.context("mirror vanished")?;
    if app.authorized(&m).await? {
        app.trigger(id);
    } else {
        db::set_paused(&app.db, id, Some(crate::app::UNAUTHORIZED)).await?;
    }
    Ok(Redirect::to("/"))
}

async fn check_mirror(State(app): State<Arc<App>>, session: Session, Path(id): Path<i64>) -> Res<Redirect> {
    let m = owned_mirror(&app, &session, id).await?;
    if app.authorized(&m).await? {
        db::set_paused(&app.db, m.id, None).await?;
        app.trigger(m.id);
    }
    Ok(Redirect::to("/"))
}

async fn sync_mirror(State(app): State<Arc<App>>, session: Session, Path(id): Path<i64>) -> Res<Redirect> {
    let m = owned_mirror(&app, &session, id).await?;
    app.trigger(m.id);
    Ok(Redirect::to("/"))
}

async fn delete_mirror(State(app): State<Arc<App>>, session: Session, Path(id): Path<i64>) -> Res<Redirect> {
    let m = owned_mirror(&app, &session, id).await?;
    db::delete_mirror(&app.db, m.id).await?;
    Ok(Redirect::to("/"))
}

#[derive(Deserialize)]
struct RiverForm {
    invite: Option<String>,
    commits: Option<String>,
    tags: Option<String>,
    /// "save" or "stop"
    action: Option<String>,
}

async fn river_mirror(
    State(app): State<Arc<App>>,
    session: Session,
    Path(id): Path<i64>,
    Form(f): Form<RiverForm>,
) -> Res<Redirect> {
    let m = owned_mirror(&app, &session, id).await?;
    if f.action.as_deref() == Some("stop") {
        db::set_river(&app.db, m.id, None, None).await?;
        return Ok(Redirect::to("/"));
    }
    // a new invite replaces the room; joined on the next sync that has something to say
    if let Some(invite) = f.invite.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        db::set_river(&app.db, m.id, Some(invite), None).await?;
    }
    db::set_river_kinds(&app.db, m.id, f.commits.is_some(), f.tags.is_some()).await?;
    Ok(Redirect::to("/"))
}

async fn webhook(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> StatusCode {
    let Some(gh) = app.github.as_ref() else { return StatusCode::NOT_FOUND };
    let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    if let Err(e) = gh.verify_webhook(header("x-hub-signature-256"), &body) {
        tracing::warn!("webhook rejected: {e:#}");
        return StatusCode::UNAUTHORIZED;
    }
    let Some(repo) = crate::github::webhook_repo(header("x-github-event").unwrap_or(""), &body) else {
        return StatusCode::NO_CONTENT;
    };
    match db::mirrors_for_repo(&app.db, &repo).await {
        Ok(ms) => {
            ms.iter().filter(|m| m.installation_id.is_some()).for_each(|m| app.trigger(m.id));
            StatusCode::ACCEPTED
        }
        Err(e) => {
            tracing::error!("webhook: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_escapes() {
        let m = Mirror {
            id: 3,
            owner_github_id: Some(1),
            github_repo: "o/r".into(),
            installation_id: Some(9),
            github_url: None,
            hive_url: "hive://k/r".into(),
            direction: "github_to_hive".into(),
            force: true,
            public: true,
            github_private: false,
            river_invite: None,
            river_room: None,
            river_commits: true,
            river_tags: false,
            paused: None,
            last_sync_at: None,
            last_error: Some("<script>x</script>".into()),
            branches: "list".into(),
            branch_list: Some("main,dev".into()),
        };
        let Html(html) = ui::page("t", Some("me"), ui::mirror_card(&m, &["main".into()], "just now".into()));
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("/mirrors/3/sync"));
        assert!(html.contains("pill bad") && html.contains("Left alone because both sides differ"));
        assert!(html.contains("&#60;script&#62;"), "{html}");
        assert!(!html.contains("<script>x"));
        assert!(html.contains("main, dev"));
        // River choices: each a checkbox of its own, reflecting the mirror (commits on, tags off)
        assert!(html.contains(r#"name="commits" checked"#) || html.contains(r#"name="commits" checked="#), "{html}");
        assert!(html.contains(r#"name="tags""#) && !html.contains(r#"name="tags" checked"#));
        assert!(branches_from("list", Some("a, b")).is_ok());
        assert!(branches_from("list", Some("")).is_err());
        assert_eq!(branches_from("primary", Some("ignored")).unwrap(), db::Branches::Primary);
    }
}
