# Bumblebee — design

Mirrors git repositories between GitHub and [Hive](https://github.com/holdmylatte/hive) (code collaboration on Freenet).
One Rust binary: daemon, web UI and CLI. Rust because the neighbours (freenet-stdlib, freenet-shared's contracts, riverctl) are Rust crates linked directly.

**Scope:** code only (branches and tags). Pull requests are never synced. Issue sync is an open item (see end).

## What's reused instead of written

| Need | Use | Why |
|---|---|---|
| hive:// fetch/push | `git` + Hive's `git-remote-hive` | Remote helpers only work through the git CLI; gix/libgit2 can't load them. The one forced shell-out for transport. |
| Local ref math (ahead/behind, merge-base, new commits) | `gix` on a bare mirror repo | Decisions don't depend on parsing git's stdout |
| Hive identity / maintainers | `git hive whoami` (CLI-only) and `git hive mcp` via `rmcp`, tool `repo` | Hive's official interfaces |
| Hive helper install and updates | Hive's `install.sh` from its tools container (`hive-helper-install`), then `git hive update` | Always the newest release, SHA-256 checked by Hive's own script |
| GitHub sign-in and API | GitHub App: user OAuth (`oauth2`), installation tokens (`octocrab`), sessions (`tower-sessions`) | Per-repo access, webhooks, short-lived push tokens |
| Web | `axum` + Dioxus components rendered on the server (`dioxus-ssr`) | One binary, no wasm toolchain in the build |
| State | SQLite via `sqlx`, `sqlx::migrate!` | Migrations from day one |
| Status page | freenet-shared's `web-container-contract` (wasm committed), PUT through `freenet-stdlib` | Signed container served by any node |
| River | `riverctl` crate | Invite accept and message send without shelling out |

## Identity and authorization

- **Anyone** can sign in with GitHub and add mirrors.
- **GitHub side:** the user installs the Bumblebee GitHub App on the repo. Creating a mirror requires admin on it, checked again on the server.
- **Hive side:** Bumblebee pushes as its own Hive key: the helper's device key (`HIVE_DEVICE_KEY` in the state dir), or the user key that device is paired with. The user authorizes it by adding that key as a maintainer of **their** Hive repository. Only the repo's owner can add maintainers, so this also shows that the user controls the repo.
- Before every sync that may write to Hive, Bumblebee reads the maintainers through `git hive mcp` (`repo`). If its key isn't listed, the mirror pauses as `not a maintainer of the Hive repository yet` and is checked again on every poll and on "Check again". Hive → GitHub mirrors need no say-so.

## Components

1. **Auth and web UI:** `/login` → GitHub App OAuth → session, stored in SQLite (`tower-sessions-sqlx-store`, table from migration 0003) and kept for 30 days of inactivity. When GitHub rejects an expired sign-in token, the session is dropped and the user goes through `/login` again; GitHub skips the consent screen. The dashboard shows mirror cards with state, conflicts, branch selection, River and settings. A three-step wizard adds a mirror:
   1. Pick the GitHub repo. A filterable list shows admin repos with the app installed, plus "My repository isn't listed here" → the App's install page.
   2. Enter the Hive address. Bumblebee's key is shown with a copy button.
   3. Choose the direction, branches, force and status-page listing. This step also does a live check of whether Bumblebee can already push.
2. **Mirror engine:** one bare repo per mirror (`<state>/repos/<id>.git`, refs under `refs/bb/{github,hive}/`).
   - Triggers: GitHub `push`/`create`/`delete` webhooks (HMAC-checked), and polling every `poll_interval`, because Hive has no webhooks. Syncs are serialized per mirror and run in parallel up to `concurrency`.
   - Direction: `github_to_hive`, `hive_to_github` or `both`.
   - Branches: `all`, `primary` (the default branch, read from GitHub's `HEAD` on every sync, or Hive's if GitHub is empty), or an explicit list. Branches outside the selection are left alone on both sides. Tags always sync.
   - Branch rules: fast-forward only. If both sides moved and neither contains the other, the ref is a `conflict`: skipped, and shown in the UI and on the status page. A one-way mirror may set `force` (the source side always wins).
   - Tags: never moved. A tag that differs between the sides is a conflict, unless the mirror is forced one-way.
   - Deletions: in `both`, a ref missing on one side is deleted on the other only if the present side still has the last in-sync sha; otherwise it's copied back. In one-way mode, it's deleted on the target only if Bumblebee put it there and nobody moved it since (or the mirror is forced).
   - Pushes go one per side with `--force-with-lease` per ref; `--porcelain` reports the result per ref.
3. **Status page:** one web container per instance, signed with the instance's key, holding the static `index.html` and a generated `data.json`. `data.json` lists the public, non-private mirrors with state, conflicts and last sync, plus the Hive key to add. The container is republished after syncs, at most once a minute.
   - **Why not a separate data contract:** reading a separate contract from the page needs a Freenet JS client in the browser. Hive's comes from freenet-zig, which isn't available here, and the official one needs bundling. A re-signed container of a few KB costs about as much, and the page stays plain HTML.
   - The contract wasm is committed (`contracts/`), because the page's key is a hash of it.
4. **River announcer:** a mirror can hold a River invite code, and chooses what to announce, each on its own and changeable any time: new commits (branches that moved or were deleted) and tags (made or deleted). On the first announcement, Bumblebee accepts it and stores the room key. Each sync run posts one message per mirror covering new commits (up to 5, then "and N more"), tags and deletions. riverctl's futures aren't `Send`, so it runs on a blocking thread.
5. **NixOS module:** `services.bumblebee`, with a freeform `settings` TOML, `github` options for the App (secrets via `LoadCredential`) and `hiveHelper` (the installer). It runs as a static `bumblebee` user with `StateDirectory`, hardening, and a `bumblebee` CLI wrapper bound to the config. A VM test (`checks.<system>.vm`) runs the service against two local bare repos and watches it sync both ways.

## Data model

Migrations: `0001_init` (`users`, `mirrors`, `refs_state`, `status_page`), `0002_branch_selection` (`mirrors.branches`, `mirrors.branch_list`) and `0003_sessions` (`tower_sessions`) and `0004_river_kinds` (`mirrors.river_commits`, `mirrors.river_tags`).

## Open items

- **Issue sync:** GitHub → Hive can reuse `git hive import github --yes` (incremental, journaled; needs Bumblebee as an issue moderator too). Hive → GitHub would read via MCP `issues`/`thread` and post via octocrab, with a mapping table plus a `<!-- bumblebee:hive:<id> -->` marker against echo loops. Posting needs Bumblebee to be paired, and the MCP posting tools must post on the call when a program drives them.
- **Issue announcements on River:** these come with issue sync.
