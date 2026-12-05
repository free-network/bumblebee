# Bumblebee — plan

Mirrors git repositories between GitHub and [Hive](https://github.com/holdmylatte/hive) (code collaboration on Freenet).
One Rust binary (daemon + small web UI). Rust because the neighbours (freenet-stdlib, freenet-shared contracts, riverctl) are Rust crates we can link directly.

**v1 scope:** code only (branches + tags). Pull requests are never synced; issue sync is an open item (see end).

## What we reuse instead of writing

| Need | Use | Why |
|---|---|---|
| hive:// fetch/push | `git` + Hive's `git-remote-hive` helper | Remote helpers only work through the git CLI; gix/libgit2 can't load them. The one forced shell-out. |
| Local ref math (ahead/behind, merge-base) | `gix` on a bare mirror repo | Decisions don't depend on parsing git's stdout |
| Hive repo metadata (maintainers) | `git hive mcp` (stdio MCP) via `rmcp`, tool `repo` | Hive's official read API |
| GitHub sign-in + API | GitHub App (user OAuth + installation tokens) via `octocrab`; sessions via `tower-sessions` | Per-repo access, webhooks, short-lived push tokens; an OAuth app would need the broad `repo` scope |
| Web | `axum` | |
| State | SQLite via `sqlx`, `sqlx migrate` | Migrations from day one |
| Status page UI | `web-container-contract` + `deploy-tool` from `~/freenet-shared` (static app) | Existing signed web container and deploy flow |
| Status page data | `signed-shard-contract` (`publisher` feature: `params`, `sign_state`, `contract_key`) | Publisher-signed versioned blob, ≤4 MiB, highest version wins |
| Contract PUT/UPDATE from the daemon | `freenet-stdlib` `net` client (WebSocket API) | No `fdev` subprocess per sync |
| River | `riverctl` crate (has a `[lib]`) | Invite accept + message send without shelling out |

## Identity and authorization

- **Anyone** can sign in with GitHub and add mirrors.
- **GitHub side:** the user installs the Bumblebee GitHub App on the repo; mirror creation requires the user to have admin on it.
- **Hive side:** Bumblebee has one Hive identity (the host's node runs a Hive key, the service device is paired once with `git hive pair`). It only ever pushes to the **user's own** Hive repo. The user authorizes it by adding Bumblebee's Hive key as a maintainer of that repo.
- Mirror creation checks this through the MCP `repo` tool: Bumblebee's key must be in the repo's maintainers. Only the repo owner can add maintainers, so that check also proves the user controls the Hive repo. The UI shows the key to add, with a "check again" button. The engine runs the same check before every push. If the key has been removed, the mirror pauses with `unauthorized`.

## Components

1. **Auth (feature 1)**: `/login` → GitHub App user OAuth → session. Repo picker shows the repos where the App is installed and the user is an admin. A mirror pairs a GitHub repo with `hive://<owner key>/<name>`.
2. **Mirror engine (features 4, 5)**: one bare repo per mirror under `$STATE_DIRECTORY/repos/<id>.git`, with remotes `github` and `hive`.
   - Trigger: GitHub `push`/`create`/`delete` webhooks, plus polling Hive with `git ls-remote hive` every `pollInterval`, because Hive has no webhooks.
   - Each mirror has one direction: `github→hive`, `hive→github` or `both`.
   - Branches: fast-forward only. If both sides moved and neither contains the other, the ref is marked `conflict` and skipped, and the conflict shows in the UI and on the status page. A one-way mirror may set `force = true` (the source side always wins).
   - Tags: create-only; a tag that differs between the sides is a conflict and is never moved.
   - Deletions: propagated only in one-way mode, because in `both` a missing ref is ambiguous.
   - `refs/for/*` and `refs/pull/*` are excluded (no PR sync).
   - Mirrors run concurrently with a per-mirror lock (`tokio::sync::Mutex` keyed by mirror id).
3. **Freenet status page (feature 3)**: split into two contracts:
   - **UI**: a static page (`status-page/`, with a `deploy.toml` `type = "static"`) published once per release with `deploy-tool deploy`. It rarely changes and is shared by every Bumblebee instance.
   - **Data**: a `signed-shard-contract` instance, `params = bumblebee_publisher_vk ‖ "mirrors"`. The payload is `mirrors.json` with each public mirror's GitHub URL, hive:// address, direction, last sync, ref count and conflicts. The daemon signs it with `sign_state(key, "mirrors", version, json)`, version being a monotonic counter in SQLite, and PUTs it once, then UPDATEs it (debounced, ≤1/min).
   - The page gets the shard key in the URL fragment (`…/web/<ui key>/#<shard key>`), GETs and SUBSCRIBEs to it over the node's WebSocket API, and updates live. The daemon logs the full URL at startup, and it's shown in the web UI.
   - **Why split:** a sync only changes a few KB of JSON, so it updates the small data contract and never re-packs or re-signs the web container. Each instance publishes its own data under its own key, other tools can read the same shard, and the UI and the data have their own version histories.
   - Mirrors are public on the page unless the user unticks it. Private GitHub repos are never listed.
4. **River announcer (feature 6)**: a mirror can hold a River invite code. On first use Bumblebee runs `invite accept` and stores the room's owner key. After each sync run it sends **one** message per mirror per run, e.g. `[owner/repo] main +3 (github→hive) abc1234 Fix x · tag v1.2`, covering new commits on branches and new tags, from whichever side they came. Commit lists are capped at 5 lines plus "and N more".
5. **NixOS module (feature 2)**: `services.bumblebee`:
   ```nix
   services.bumblebee = {
     enable = true;
     listen = "127.0.0.1:8470";
     publicUrl = "https://bumblebee.example";          # OAuth callback + webhook URL
     github = { appId = 123; clientId = "Iv1..."; privateKeyFile = ...; clientSecretFile = ...; webhookSecretFile = ...; };
     hive.node = "127.0.0.1:7509";                       # node WebSocket/HTTP, also used as git's hive.node
     publisherKeyFile = ...;                             # ed25519 key for the status shard; generated on first start if absent
     pollInterval = "5m";
     statusPage.uiKey = "...";                           # web-container key of the released UI
   };
   ```
   The unit runs as `DynamicUser` with `StateDirectory=bumblebee` (repos, SQLite, the Hive device key via `XDG_CONFIG_HOME`) and gets secrets through `LoadCredential=`. `git` and `git-remote-hive` are on its `path`. The Freenet node is a separate service: the unit only has `after=`/`wants=` on it and doesn't bundle it.

## Data model (first migration)

`users`(github id, login) · `mirrors`(owner user, github repo, installation id, hive address, direction, force, public, river room, paused reason) · `refs_state`(mirror, ref, github sha, hive sha, status, updated) · `shard_version`(single row counter) · `sessions`.

## Build order (one commit per step)

1. Cargo skeleton, config, sqlx migrations, `bumblebee check`.
2. Mirror engine, one-way sync driven by a config file (no web). Tests use two local bare repos: a `file://` remote stands in for hive://.
3. Two-way sync + conflict detection; tests for ff / diverged / tag mismatch / one-way force / deletions.
4. GitHub App: sign-in, repo picker, webhooks, installation-token push.
5. Hive authorization check via MCP `repo` + pause on `unauthorized`.
6. Status page: shard publishing in the daemon + the static UI and its `deploy.toml`.
7. River announcer.
8. NixOS module + `nixosTest` (service up, a `file://` mirror syncs, the web UI answers).

## Open items (after v1)

- **Issue sync:** GitHub→Hive can reuse `git hive import github --yes` (incremental, journaled; needs Bumblebee as an issue moderator too). Hive→GitHub would read via MCP `issues`/`thread` and post via octocrab, with a mapping table + `<!-- bumblebee:hive:<id> -->` marker against echo loops. Before building it, confirm that the MCP `post_*` tools post on the call when a program drives them with no person to confirm, because Hive posts can't be deleted.
- **Issue announcements on River:** these come with issue sync, since that brings the readers for both sides.
