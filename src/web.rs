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
use tower_sessions::{MemoryStore, Session, SessionManagerLayer};

use crate::app::App;
use crate::db::{self, Direction, Mirror};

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
    // ponytail: in-memory sessions, users sign in again after a restart
    let sessions = SessionManagerLayer::new(MemoryStore::default())
        .with_secure(secure)
        // Lax: the OAuth callback is a cross-site navigation; cross-site POSTs still carry no cookie
        .with_same_site(SameSite::Lax);
    Router::new()
        .route("/", get(index))
        .route("/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/logout", post(logout))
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

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::warn!("request failed: {:#}", self.0);
        let body = page("Error", rsx! {
            p { class: "error", "{self.0:#}" }
            a { href: "/", "Back" }
        });
        (StatusCode::BAD_REQUEST, body).into_response()
    }
}

type Res<T> = Result<T, AppError>;

async fn user(session: &Session) -> Res<Option<SessionUser>> {
    Ok(session.get::<SessionUser>(USER).await?)
}

async fn require_user(session: &Session) -> Res<SessionUser> {
    user(session).await?.ok_or_else(|| AppError(anyhow::anyhow!("sign in first")))
}

async fn owned_mirror(app: &App, session: &Session, id: i64) -> Res<Mirror> {
    let u = require_user(session).await?;
    let m = db::mirror(&app.db, id).await?.context("no such mirror")?;
    if m.owner_github_id != Some(u.id) {
        return Err(anyhow::anyhow!("that mirror isn't yours").into());
    }
    Ok(m)
}

fn page(title: &str, body: Element) -> Html<String> {
    let html = dioxus_ssr::render_element(rsx! {
        head {
            meta { charset: "utf-8" }
            meta { name: "viewport", content: "width=device-width, initial-scale=1" }
            title { "{title} · Bumblebee" }
            style { {CSS} }
        }
        body {
            header {
                a { href: "/", class: "brand", "🐝 Bumblebee" }
                span { class: "muted", " GitHub ↔ Hive mirrors" }
            }
            main { {body} }
        }
    });
    Html(format!("<!doctype html><html lang=\"en\">{html}</html>"))
}

const CSS: &str = "
body{font:16px/1.5 system-ui,sans-serif;max-width:60rem;margin:0 auto;padding:1rem;color:#222;background:#fffdf5}
header{display:flex;align-items:baseline;gap:.5rem;border-bottom:2px solid #f5c518;margin-bottom:1rem;padding-bottom:.5rem}
.brand{font-weight:700;font-size:1.3rem;color:#222;text-decoration:none}
.muted{color:#666}.error{color:#b00020}.ok{color:#1b7f3b}.warn{color:#a15c00}
table{border-collapse:collapse;width:100%}td,th{text-align:left;padding:.35rem .5rem;border-bottom:1px solid #eee;vertical-align:top}
form.inline{display:inline}button,.button{background:#f5c518;border:1px solid #c9a000;border-radius:4px;padding:.3rem .7rem;cursor:pointer;color:#222;text-decoration:none;font:inherit}
label{display:block;margin:.4rem 0}input[type=text],select{width:100%;max-width:32rem;padding:.3rem;font:inherit}
code{background:#f3f0e0;padding:0 .25rem;border-radius:3px;word-break:break-all}
";

async fn index(State(app): State<Arc<App>>, session: Session) -> Res<Html<String>> {
    let Some(u) = user(&session).await? else {
        let signin = if app.github.is_some() {
            rsx! { a { class: "button", href: "/login", "Sign in with GitHub" } }
        } else {
            rsx! { p { class: "muted", "GitHub sign-in isn't configured on this instance." } }
        };
        return Ok(page("Welcome", rsx! {
            p { "Bumblebee keeps a GitHub repository and a Hive repository in step: branches and tags, one way or both ways." }
            {signin}
        }));
    };
    let gh = app.github.as_ref().context("GitHub isn't configured")?;
    let mirrors = db::mirrors_of(&app.db, u.id).await?;
    let repos: Vec<_> = gh.user_repos(&u.token).await?.into_iter().filter(|r| r.permissions.admin).collect();
    let identity = match app.identity().await {
        Ok(k) => rsx! { code { "{k}" } },
        Err(e) => rsx! { span { class: "error", "unknown ({e:#})" } },
    };
    Ok(page("Your mirrors", rsx! {
        p {
            "Signed in as "
            b { "{u.login}" }
            " "
            form { class: "inline", method: "post", action: "/logout", button { "Sign out" } }
        }
        h2 { "Mirrors" }
        if mirrors.is_empty() {
            p { class: "muted", "None yet." }
        } else {
            table {
                tr { th { "GitHub" } th { "" } th { "Hive" } th { "State" } th { "" } }
                for m in mirrors.iter() {
                    {mirror_row(m)}
                }
            }
        }
        h2 { "Add a mirror" }
        p {
            "To mirror into Hive, add Bumblebee's Hive key as a maintainer of your Hive repository (its Settings): "
            {identity}
        }
        if repos.is_empty() {
            p {
                "Install the Bumblebee app on the repositories you want to mirror first: "
                a { href: "{gh.install_url()}", "install on GitHub" }
                "."
            }
        } else {
            form { method: "post", action: "/mirrors",
                label { "GitHub repository"
                    select { name: "repo",
                        for r in repos.iter() {
                            option { value: "{r.full_name}", "{r.full_name}" if r.private { " (private)" } }
                        }
                    }
                }
                label { "Hive repository"
                    input { r#type: "text", name: "hive_url", placeholder: "hive://<owner key>/<name>", required: true }
                }
                label { "Direction"
                    select { name: "direction",
                        option { value: "both", "both ways" }
                        option { value: "github_to_hive", "GitHub → Hive" }
                        option { value: "hive_to_github", "Hive → GitHub" }
                    }
                }
                {branch_fields(&db::Branches::All)}
                label { input { r#type: "checkbox", name: "force" } " one-way only: the source always wins (force push)" }
                label { input { r#type: "checkbox", name: "public", checked: true } " list on the public status page (private repositories never are)" }
                button { "Add mirror" }
            }
            p { class: "muted",
                "Missing a repository? "
                a { href: "{gh.install_url()}", "Add it to the app's installation" }
                "."
            }
        }
    }))
}

fn mirror_row(m: &Mirror) -> Element {
    let state = match (&m.paused, &m.last_error, m.last_sync_at) {
        (Some(p), _, _) => rsx! { span { class: "warn", "paused: {p}" } },
        (None, Some(e), _) => rsx! { span { class: "error", "{e}" } },
        (None, None, Some(_)) => rsx! { span { class: "ok", "in sync" } },
        (None, None, None) => rsx! { span { class: "muted", "not synced yet" } },
    };
    rsx! {
        tr {
            td { a { href: "https://github.com/{m.github_repo}", "{m.github_repo}" } }
            td {
                "{m.direction().arrow()}" if m.force { " (forced)" }
                br {}
                details {
                    summary { class: "muted", "{m.branches().describe()}" }
                    form { method: "post", action: "/mirrors/{m.id}/branches",
                        {branch_fields(&m.branches())}
                        button { "Save" }
                    }
                }
            }
            td { code { "{m.hive_url}" } }
            td { {state} }
            td {
                if m.paused.is_some() {
                    form { class: "inline", method: "post", action: "/mirrors/{m.id}/check", button { "Check again" } }
                    " "
                }
                form { class: "inline", method: "post", action: "/mirrors/{m.id}/sync", button { "Sync now" } }
                " "
                form { class: "inline", method: "post", action: "/mirrors/{m.id}/delete", button { "Remove" } }
                form { method: "post", action: "/mirrors/{m.id}/river",
                    if m.river_room.is_some() || m.river_invite.is_some() {
                        span { class: "muted", "announcing on River " }
                        button { "Stop" }
                    } else {
                        input { r#type: "text", name: "invite", placeholder: "River invite code", required: true }
                        " "
                        button { "Announce on River" }
                    }
                }
            }
        }
    }
}

/// The branches choice; the list box only counts for "these branches".
fn branch_fields(current: &db::Branches) -> Element {
    let kind = current.kind();
    let list = current.list().unwrap_or_default();
    rsx! {
        label { "Branches"
            select { name: "branches",
                option { value: "all", selected: kind == "all", "all branches" }
                option { value: "primary", selected: kind == "primary", "primary branch only" }
                option { value: "list", selected: kind == "list", "these branches:" }
            }
        }
        label { input { r#type: "text", name: "branch_list", value: "{list}", placeholder: "main, release" } }
        p { class: "muted", "Tags always sync. Branches left out are left alone on both sides." }
    }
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
    let gh = app.github.as_ref().context("GitHub isn't configured")?;
    let direction: Direction = f.direction.parse()?;
    let force = f.force.is_some();
    if force && direction == Direction::Both {
        return Err(anyhow::anyhow!("force needs a one-way direction").into());
    }
    let hive_url = f.hive_url.trim();
    crate::hive::parse_url(hive_url)?;
    let branches = branches_from(&f.branches, f.branch_list.as_deref())?;
    // re-check on the server: the user must be an admin of a repo the App is installed on
    let repo = gh
        .user_repos(&u.token)
        .await?
        .into_iter()
        .find(|r| r.full_name == f.repo && r.permissions.admin)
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
}

async fn river_mirror(
    State(app): State<Arc<App>>,
    session: Session,
    Path(id): Path<i64>,
    Form(f): Form<RiverForm>,
) -> Res<Redirect> {
    let m = owned_mirror(&app, &session, id).await?;
    let invite = f.invite.as_deref().map(str::trim).filter(|s| !s.is_empty());
    // joined on the next sync that has something to say
    db::set_river(&app.db, m.id, invite, None).await?;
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
            paused: None,
            last_sync_at: None,
            last_error: Some("<script>x</script>".into()),
            branches: "list".into(),
            branch_list: Some("main,dev".into()),
        };
        let Html(html) = page("t", rsx! { table { {mirror_row(&m)} } });
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("/mirrors/3/sync"));
        assert!(html.contains("github → hive"));
        assert!(html.contains("&#60;script&#62;"), "{html}");
        assert!(!html.contains("<script>x"));
        assert!(html.contains("main, dev"));
        assert!(branches_from("list", Some("a, b")).is_ok());
        assert!(branches_from("list", Some("")).is_err());
        assert_eq!(branches_from("primary", Some("ignored")).unwrap(), db::Branches::Primary);
    }
}
