//! Look and feel: page layout, styles and the components pages share (Dioxus, rendered on the server).

use axum::response::Html;
use dioxus::prelude::*;

use crate::db::{self, Mirror};

pub fn page(title: &str, user: Option<&str>, body: Element) -> Html<String> {
    let html = dioxus_ssr::render_element(rsx! {
        head {
            meta { charset: "utf-8" }
            meta { name: "viewport", content: "width=device-width, initial-scale=1" }
            meta { name: "color-scheme", content: "light dark" }
            title { "{title} · Bumblebee" }
            link { rel: "icon", href: "data:image/svg+xml,<svg xmlns=%22http://www.w3.org/2000/svg%22 viewBox=%220 0 100 100%22><text y=%22.9em%22 font-size=%2290%22>🐝</text></svg>" }
            style { {CSS} }
        }
        body {
            header { class: "top",
                div { class: "wrap bar",
                    a { href: "/", class: "brand", span { class: "logo", "🐝" } "Bumblebee" }
                    span { class: "tag", "GitHub ↔ Hive" }
                    div { class: "spacer" }
                    if let Some(login) = user {
                        span { class: "who", "@{login}" }
                        form { method: "post", action: "/logout", button { class: "btn ghost small", "Sign out" } }
                    }
                }
            }
            main { class: "wrap", {body} }
            footer { class: "wrap muted small",
                "Mirrors branches and tags between GitHub and "
                a { href: "https://github.com/holdmylatte/hive", "Hive" }
                " on Freenet."
            }
            script { {JS} }
        }
    });
    Html(format!("<!doctype html><html lang=\"en\">{html}</html>"))
}

/// Progress of the add-a-mirror wizard: 1 GitHub, 2 Hive, 3 options.
pub fn steps(current: u8) -> Element {
    let names = ["GitHub repository", "Hive repository", "How to sync"];
    rsx! {
        ol { class: "steps",
            for (i, name) in names.iter().enumerate() {
                li { class: if (i as u8) + 1 < current { "done" } else if (i as u8) + 1 == current { "now" } else { "" },
                    span { class: "dot", "{i + 1}" }
                    "{name}"
                }
            }
        }
    }
}

/// The key a Hive repository's owner adds as maintainer, with a copy button.
pub fn key_box(identity: &Result<String, String>) -> Element {
    match identity {
        Ok(key) => rsx! {
            div { class: "keybox",
                code { id: "hive-key", "{key}" }
                button { class: "btn small", r#type: "button", "data-copy": "hive-key", "Copy" }
            }
        },
        Err(e) => rsx! { p { class: "note bad", "Bumblebee's Hive key isn't available: {e}" } },
    }
}

pub fn pill(m: &Mirror, conflicts: usize) -> Element {
    let (class, text) = match (&m.paused, &m.last_error, conflicts, m.last_sync_at) {
        (Some(p), ..) => ("pill warn", format!("paused: {p}")),
        (None, Some(_), ..) => ("pill bad", "error".to_string()),
        (None, None, n, _) if n > 0 => ("pill warn", format!("{n} conflict{}", if n == 1 { "" } else { "s" })),
        (None, None, _, Some(_)) => ("pill ok", "in sync".to_string()),
        (None, None, _, None) => ("pill", "waiting for first sync".to_string()),
    };
    rsx! { span { class: "{class}", "{text}" } }
}

pub fn mirror_card(m: &Mirror, conflicts: &[String], when: String) -> Element {
    let branches = m.branches();
    rsx! {
        article { class: "card mirror",
            div { class: "ends",
                a { class: "repo", href: "https://github.com/{m.github_repo}", span { class: "icon", "" } "{m.github_repo}" }
                span { class: "arrow", title: "{m.direction().arrow()}",
                    match m.direction() {
                        db::Direction::GithubToHive => "→",
                        db::Direction::HiveToGithub => "←",
                        db::Direction::Both => "⇄",
                    }
                }
                code { class: "repo hive", "{m.hive_url}" }
            }
            div { class: "meta",
                {pill(m, conflicts.len())}
                span { class: "chip", "{branches.describe()}" }
                if m.force { span { class: "chip warn", "forced" } }
                if m.river_room.is_some() || m.river_invite.is_some() {
                    span { class: "chip",
                        match (m.river_commits, m.river_tags) {
                            (true, true) => "River: commits, tags",
                            (true, false) => "River: commits",
                            (false, true) => "River: tags",
                            (false, false) => "River: nothing selected",
                        }
                    }
                }
                if !m.public || m.github_private { span { class: "chip", "not listed" } }
                span { class: "muted small", "last sync {when}" }
            }
            if let Some(e) = &m.last_error { p { class: "note bad small", "{e}" } }
            if !conflicts.is_empty() {
                p { class: "note warn small", "Left alone because both sides differ: " "{conflicts.join(\", \")}" }
            }
            if m.paused.as_deref() == Some(crate::app::UNAUTHORIZED) {
                p { class: "note warn small", "Add Bumblebee's Hive key as a maintainer of the Hive repository (its Settings), then check again." }
            }
            div { class: "actions",
                form { method: "post", action: "/mirrors/{m.id}/sync", button { class: "btn", "Sync now" } }
                if m.paused.is_some() {
                    form { method: "post", action: "/mirrors/{m.id}/check", button { class: "btn", "Check again" } }
                }
                details { class: "more",
                    summary { class: "btn ghost", "Settings" }
                    div { class: "panel",
                        form { method: "post", action: "/mirrors/{m.id}/branches",
                            {branch_fields(&branches)}
                            button { class: "btn", "Save branches" }
                        }
                        hr {}
                        form { method: "post", action: "/mirrors/{m.id}/river",
                            if m.river_room.is_some() || m.river_invite.is_some() {
                                p { class: "small",
                                    if m.river_room.is_some() { "Announcing in a River room." } else { "Joins the River room with the next announcement." }
                                }
                            } else {
                                label { "Announce in a River room"
                                    input { r#type: "text", name: "invite", placeholder: "River invite code", required: true }
                                }
                            }
                            {river_kinds(m)}
                            div { class: "actions",
                                if m.river_room.is_some() || m.river_invite.is_some() {
                                    button { class: "btn", name: "action", value: "save", "Save" }
                                    button { class: "btn ghost", name: "action", value: "stop", formnovalidate: true, "Stop announcing" }
                                } else {
                                    button { class: "btn", name: "action", value: "save", "Announce on River" }
                                }
                            }
                        }
                        hr {}
                        form { method: "post", action: "/mirrors/{m.id}/delete",
                            p { class: "small muted", "Removing stops the mirror; both repositories stay as they are." }
                            button { class: "btn danger", "Remove mirror" }
                        }
                    }
                }
            }
        }
    }
}

/// What a mirror announces on River, each on its own.
fn river_kinds(m: &Mirror) -> Element {
    rsx! {
        fieldset { class: "choices",
            legend { "Announce" }
            label { class: "choice", input { r#type: "checkbox", name: "commits", checked: m.river_commits }
                b { "New commits" } span { class: "muted small", "branches that moved or were deleted" } }
            label { class: "choice", input { r#type: "checkbox", name: "tags", checked: m.river_tags }
                b { "Tags" } span { class: "muted small", "tags made or deleted" } }
        }
    }
}

/// The branches choice; the list box only counts for "these branches".
pub fn branch_fields(current: &db::Branches) -> Element {
    let kind = current.kind();
    let list = current.list().unwrap_or_default();
    rsx! {
        fieldset { class: "choices",
            legend { "Branches" }
            label { class: "choice", input { r#type: "radio", name: "branches", value: "all", checked: kind == "all" }
                b { "All branches" } span { class: "muted small", "every branch on either side" } }
            label { class: "choice", input { r#type: "radio", name: "branches", value: "primary", checked: kind == "primary" }
                b { "Primary branch" } span { class: "muted small", "the default branch, followed if it's renamed" } }
            label { class: "choice", input { r#type: "radio", name: "branches", value: "list", checked: kind == "list" }
                b { "These branches" }
                input { r#type: "text", name: "branch_list", value: "{list}", placeholder: "main, release" } }
            p { class: "muted small", "Tags always sync. Branches left out are left alone on both sides." }
        }
    }
}

const JS: &str = r#"
document.addEventListener("click", (e) => {
  const b = e.target.closest("[data-copy]");
  if (!b) return;
  navigator.clipboard.writeText(document.getElementById(b.dataset.copy).textContent.trim());
  b.textContent = "Copied";
  setTimeout(() => (b.textContent = "Copy"), 1500);
});
const filter = document.getElementById("repo-filter");
if (filter) filter.addEventListener("input", () => {
  const q = filter.value.toLowerCase();
  for (const li of document.querySelectorAll("[data-repo]")) li.hidden = !li.dataset.repo.includes(q);
});
"#;

const CSS: &str = r#"
:root{--bg:#fffaf0;--fg:#1f1a10;--muted:#6f6656;--card:#fff;--line:#eee3c8;--honey:#f5b400;--honey-d:#c98f00;--ok:#1b7f3b;--warn:#a15c00;--bad:#b3261e;--code:#f6efdc}
@media (prefers-color-scheme:dark){:root{--bg:#17140e;--fg:#f3ecdc;--muted:#a99f8a;--card:#211d15;--line:#3a3325;--code:#2c261b;--ok:#5cc982;--warn:#f0b35a;--bad:#ff8a80}}
*{box-sizing:border-box}
body{margin:0;font:16px/1.55 system-ui,-apple-system,Segoe UI,sans-serif;color:var(--fg);background:var(--bg)}
body{background-image:radial-gradient(circle at 1px 1px,color-mix(in srgb,var(--honey) 18%,transparent) 1px,transparent 0);background-size:22px 22px}
a{color:inherit}
.wrap{max-width:62rem;margin:0 auto;padding:0 1.2rem}
header.top{background:color-mix(in srgb,var(--card) 85%,transparent);backdrop-filter:blur(6px);border-bottom:3px solid var(--honey);position:sticky;top:0;z-index:2}
.bar{display:flex;align-items:center;gap:.8rem;height:3.6rem}
.brand{display:flex;align-items:center;gap:.4rem;font-weight:800;font-size:1.25rem;text-decoration:none;letter-spacing:-.01em}
.logo{display:inline-grid;place-items:center;width:2rem;height:2rem;border-radius:.6rem;background:var(--honey);font-size:1.1rem}
.tag{font-size:.8rem;color:var(--muted);border:1px solid var(--line);border-radius:99px;padding:.05rem .55rem}
.spacer{flex:1}.who{color:var(--muted);font-size:.9rem}
main{padding:1.8rem 1.2rem 3rem}
footer{padding:1.5rem 1.2rem 2.5rem;border-top:1px solid var(--line)}
h1{font-size:1.8rem;margin:.2rem 0 .3rem;letter-spacing:-.02em}h2{font-size:1.2rem;margin:1.6rem 0 .6rem}
.lead{font-size:1.1rem;color:var(--muted);max-width:40rem}
.muted{color:var(--muted)}.small{font-size:.86rem}
code{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;background:var(--code);padding:.05rem .35rem;border-radius:.35rem;word-break:break-all;font-size:.88em}
.card{background:var(--card);border:1px solid var(--line);border-radius:1rem;padding:1.1rem 1.2rem;box-shadow:0 1px 0 var(--line),0 8px 24px -18px rgba(80,60,0,.35)}
.grid{display:grid;gap:1rem}
.hero{padding:2.4rem 2rem;display:grid;gap:1rem;background:linear-gradient(135deg,color-mix(in srgb,var(--honey) 22%,var(--card)),var(--card) 60%)}
.hero h1{font-size:2.3rem}
.features{display:grid;grid-template-columns:repeat(auto-fit,minmax(14rem,1fr));gap:1rem;margin-top:1rem}
.features .card b{display:block;margin-bottom:.2rem}
.btn{display:inline-flex;align-items:center;gap:.35rem;font:inherit;font-weight:600;font-size:.92rem;padding:.45rem .9rem;border-radius:.6rem;border:1px solid var(--honey-d);background:var(--honey);color:#1f1a10;cursor:pointer;text-decoration:none;line-height:1.2}
.btn:hover{filter:brightness(1.05)}.btn.big{font-size:1.05rem;padding:.7rem 1.2rem}
.btn.ghost{background:transparent;border-color:var(--line);color:var(--fg)}
.btn.danger{background:transparent;border-color:var(--bad);color:var(--bad)}
.btn.small{font-size:.8rem;padding:.25rem .6rem}
form{margin:0}
.head{display:flex;align-items:end;justify-content:space-between;gap:1rem;flex-wrap:wrap}
.mirror{display:grid;gap:.7rem}
.ends{display:flex;align-items:center;gap:.8rem;flex-wrap:wrap}
.repo{font-weight:700;text-decoration:none}.repo.hive{font-weight:500}
.arrow{display:inline-grid;place-items:center;width:2rem;height:2rem;border-radius:50%;background:var(--honey);color:#1f1a10;font-weight:800}
.meta{display:flex;gap:.45rem;align-items:center;flex-wrap:wrap}
.pill,.chip{font-size:.78rem;border-radius:99px;padding:.1rem .6rem;border:1px solid var(--line);white-space:nowrap}
.pill{font-weight:700}.pill.ok{color:var(--ok);border-color:currentColor}.pill.warn,.chip.warn{color:var(--warn);border-color:currentColor}.pill.bad{color:var(--bad);border-color:currentColor}
.note{margin:0;padding:.5rem .7rem;border-radius:.6rem;background:var(--code)}
.note.bad{color:var(--bad)}.note.warn{color:var(--warn)}.note.ok{color:var(--ok)}
.actions{display:flex;gap:.5rem;align-items:start;flex-wrap:wrap}
details.more{flex-basis:100%}details.more>summary{list-style:none;display:inline-flex}
details.more>summary::-webkit-details-marker{display:none}
.panel{margin-top:.7rem;display:grid;gap:.8rem;padding:1rem;border:1px dashed var(--line);border-radius:.8rem}
hr{border:0;border-top:1px solid var(--line);margin:0;width:100%}
label{display:grid;gap:.3rem;font-weight:600}
input[type=text],input[type=search]{font:inherit;padding:.55rem .7rem;border-radius:.6rem;border:1px solid var(--line);background:var(--bg);color:var(--fg);width:100%}
input:focus{outline:2px solid var(--honey);outline-offset:1px}
fieldset.choices{border:0;padding:0;margin:0;display:grid;gap:.45rem}
legend{font-weight:700;margin-bottom:.3rem}
.choice{display:grid;grid-template-columns:auto 1fr;gap:.1rem .6rem;align-items:center;font-weight:400;padding:.6rem .8rem;border:1px solid var(--line);border-radius:.7rem;cursor:pointer;background:var(--card)}
.choice:has(input:checked){border-color:var(--honey-d);box-shadow:0 0 0 2px color-mix(in srgb,var(--honey) 40%,transparent)}
.choice>span,.choice>input[type=text]{grid-column:2}
.steps{list-style:none;display:flex;gap:.4rem;padding:0;margin:0 0 1.2rem;flex-wrap:wrap}
.steps li{display:flex;align-items:center;gap:.4rem;color:var(--muted);font-size:.9rem;padding-right:.8rem}
.steps li+li::before{content:"";width:1.6rem;height:2px;background:var(--line);margin-right:.4rem}
.dot{display:inline-grid;place-items:center;width:1.6rem;height:1.6rem;border-radius:50%;border:2px solid var(--line);font-weight:700;font-size:.8rem}
.steps .now{color:var(--fg);font-weight:700}.steps .now .dot{background:var(--honey);border-color:var(--honey-d);color:#1f1a10}
.steps .done .dot{background:var(--ok);border-color:var(--ok);color:#fff}
.repos{list-style:none;padding:0;margin:.8rem 0 0;display:grid;gap:.4rem;max-height:28rem;overflow:auto}
.repos a{display:flex;justify-content:space-between;align-items:center;gap:.6rem;padding:.6rem .8rem;border:1px solid var(--line);border-radius:.7rem;text-decoration:none;background:var(--card)}
.repos a:hover{border-color:var(--honey-d)}
.keybox{display:flex;gap:.5rem;align-items:center;flex-wrap:wrap}.keybox code{font-size:.95rem;padding:.35rem .6rem}
.wizard{display:grid;gap:1.1rem}
.nav{display:flex;justify-content:space-between;gap:.6rem;flex-wrap:wrap;align-items:center}
.empty{text-align:center;padding:2.5rem 1rem}.empty .logo{width:3rem;height:3rem;font-size:1.6rem;margin-bottom:.6rem}
"#;
