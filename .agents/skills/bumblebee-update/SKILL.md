---
name: bumblebee-update
description: Update and operate the production Bumblebee (GitHub ↔ Hive mirror) on incus atlas:freenet-prod-mkg, served as bumblebee-mirror.dev. Build the system closure locally, copy only missing store paths into the container, switch, and verify. Also rotating its GitHub App secrets, reading its logs, its Hive key and status page. Triggers on: update prod bumblebee, deploy bumblebee, roll out a new bumblebee version, bumblebee-mirror.dev is down, check the prod mirrors, bumblebee prod logs, rotate the bumblebee GitHub App key, bumblebee Hive key on prod.
---

# bumblebee-update

Production runs in the incus container **`atlas:freenet-prod-mkg`** (remote
`atlas` = `https://atlas.si.plan.ai:8443`), next to the Freenet node,
clover-search, fedlink and maplesyrup. Its NixOS flake is
`nixosConfigurations.freenet-prod-mkg` in
[free-network/nixos-infra](https://github.com/free-network/nixos-infra),
checked out at `~/free-network-nixos-infra` and cloned to `/etc/nixos` in the
container. Bumblebee's part is `hosts/freenet-prod-mkg/bumblebee.nix`. The
flake input `bumblebee` follows `github:free-network/bumblebee` (branch `trunk`).

## What runs there

| Thing | What |
|---|---|
| `bumblebee.service` | `bumblebee serve`, user `bumblebee`, listens on `127.0.0.1:8470` only |
| `https://bumblebee-mirror.dev` | Cloudflare tunnel → `http://localhost:8470` (public hostname set in the Cloudflare dashboard, like fedlink's) |
| `/var/lib/bumblebee/` | `bumblebee.sqlite` (mirrors, ref states, sessions), `repos/<id>.git`, `bin/` (Hive's helper, kept current by Bumblebee itself), `hive/device.key` (**Bumblebee's Hive identity**), `status-page.key` (signs the status page) |
| `/var/lib/bumblebee-secrets/` | root-only, never in the store, passed via `LoadCredential`: `client-secret`, `private-key.pem`, `webhook-secret` of the GitHub App **bumblebee-mirror** (App ID 6071627) |

Prod's Hive key, which repository owners add as maintainer, is
`5v13BoEmv7BRQ3bDkhePKBMs2KRAa8cuGBkvEhRyacsR`. It's derived from
`hive/device.key`: losing that file changes the key, and every mirror into Hive
pauses until owners add the new one. Back it up together with `status-page.key`,
which fixes the status page's address.

## Update procedure

Build **locally**: the container has 4 GB RAM.

1. Push the Bumblebee change to `trunk` first, with tests green:
   `nix develop -c cargo test` and, for module changes,
   `nix build .#checks.x86_64-linux.vm`.
2. Update the lock and build the system closure:
   ```sh
   cd ~/free-network-nixos-infra && git pull
   nix flake lock --update-input bumblebee
   nix build .#nixosConfigurations.freenet-prod-mkg.config.system.build.toplevel -o /tmp/prod-system
   ```
   Keep `nixpkgs` on the revision the container already has (fewer paths to
   copy) unless an OS update is wanted.
3. Copy only the store paths the container lacks (`nix copy` has no incus
   transport):
   ```sh
   P=$(readlink -f /tmp/prod-system)
   nix-store -qR $P > /tmp/closure.txt
   incus exec atlas:freenet-prod-mkg -- sh -c 'while read p; do [ -e "$p" ] || echo "$p"; done' < /tmp/closure.txt > /tmp/missing.txt
   nix-store --export $(cat /tmp/missing.txt) | incus exec atlas:freenet-prod-mkg -- nix-store --import
   incus exec atlas:freenet-prod-mkg -- nix-store --verify-path $P
   ```
4. Switch:
   ```sh
   incus exec atlas:freenet-prod-mkg -- sh -c "nix-env -p /nix/var/nix/profiles/system --set $P && $P/bin/switch-to-configuration switch"
   ```
5. Commit and push nixos-infra, then update the container's checkout:
   `incus exec atlas:freenet-prod-mkg -- git -C /etc/nixos pull --ff-only`.
6. Verify (below).

A new migration in `migrations/` runs by itself at start. Migrations only move
forward, so roll back by switching to the previous system profile only if the
new one added no migration.

## Verify / operate

```sh
incus exec atlas:freenet-prod-mkg -- systemctl is-active bumblebee freenet-node
incus exec atlas:freenet-prod-mkg -- curl -sf http://127.0.0.1:8470/healthz
incus exec atlas:freenet-prod-mkg -- journalctl -u bumblebee -n 30 --no-pager -o cat
curl -sI https://bumblebee-mirror.dev/ | head -1                     # through the tunnel
```

The CLI as the service user (the module installs a `bumblebee` wrapper bound to the config):

```sh
incus exec atlas:freenet-prod-mkg -- runuser -u bumblebee -- bumblebee mirror list
incus exec atlas:freenet-prod-mkg -- runuser -u bumblebee -- bumblebee sync <id>
incus exec atlas:freenet-prod-mkg -- runuser -u bumblebee -- bumblebee check   # prints the status page URL
```

Hive key and helper version (as the service sees them):

```sh
incus exec atlas:freenet-prod-mkg -- sh -c 'runuser -u bumblebee -- env HOME=/var/lib/bumblebee HIVE_DEVICE_KEY=/var/lib/bumblebee/hive/device.key PATH=/var/lib/bumblebee/bin:/run/current-system/sw/bin git hive whoami; /var/lib/bumblebee/bin/git-hive version'
```

Mirror and ref state (read-only):

```sh
incus exec atlas:freenet-prod-mkg -- nix run nixpkgs#sqlite -- -readonly /var/lib/bumblebee/bumblebee.sqlite 'SELECT id, github_repo, direction, branches, river_commits, river_tags, paused, last_error FROM mirrors'
incus exec atlas:freenet-prod-mkg -- nix run nixpkgs#sqlite -- -readonly /var/lib/bumblebee/bumblebee.sqlite 'SELECT max(version) FROM _sqlx_migrations'   # applied migrations
```

## Rotating GitHub App secrets

In GitHub (Settings → Developer settings → GitHub Apps → bumblebee-mirror),
generate the new client secret or private key, or set a new webhook secret.
Then replace the file and restart:

```sh
incus file push --mode 0600 --uid 0 --gid 0 <file> atlas:freenet-prod-mkg/var/lib/bumblebee-secrets/<client-secret|private-key.pem|webhook-secret>
incus exec atlas:freenet-prod-mkg -- systemctl restart bumblebee
```

The App's settings are described in `docs/github-app.md`: callback
`https://bumblebee-mirror.dev/auth/callback`, webhook
`https://bumblebee-mirror.dev/webhook`, permissions Contents and Workflows
read & write, events Push/Create/Delete.

## Gotchas

- The container has no `nixpkgs` channel: `nix-shell -p …` fails; use `nix run nixpkgs#<pkg> -- …`.

- `bumblebee serve` fails at start if a GitHub secret file is missing or the
  private key can't fetch the App (`GET /app`). Check the journal first.
- The service has no `sh` on PATH; anything it runs must bring its own
  interpreter (the helper installer runs install.sh with its own shell).
- `/var/lib/bumblebee` is `0700 bumblebee`; read it as root or via
  `runuser -u bumblebee`.
- `git` run as root on the mirror repos refuses with "dubious ownership"; use
  `runuser -u bumblebee -- git -C /var/lib/bumblebee/repos/<id>.git …`.
- The status page republishes after syncs, at most once a minute. Don't run a
  second instance with the same `status-page.key` (two publishers race on versions).
- Sessions live in SQLite (30 days of inactivity), so a restart doesn't sign users out.
