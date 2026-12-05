# 🐝 Bumblebee

Mirrors git repositories between GitHub and [Hive](https://github.com/holdmylatte/hive),
code collaboration on Freenet. Each mirror syncs branches and tags in one
direction or both. Users sign in with GitHub. A public status page on Freenet
lists what's mirrored where, and River rooms can be told about new commits and
tags.

## How it syncs

- One bare repository per mirror holds both sides (`refs/bb/github/*`, `refs/bb/hive/*`).
- Branches only fast-forward. If both sides moved, the branch is a **conflict**:
  it's left alone and shown in the UI and on the status page.
- Tags are never moved. A tag that differs between the sides is a conflict.
- Deletions follow the last in-sync state: a ref deleted on one side is deleted on
  the other only if that side hasn't moved since.
- A one-way mirror can be **forced**: the source side always wins.
- Pull requests and issues aren't synced.

GitHub pushes arrive as webhooks. Hive has none, so every mirror is also polled
every `poll_interval`.

## Hive access

Bumblebee pushes to Hive with its own Hive key: Hive's git helper's device key,
or the user key that device is paired with. To allow a mirror into your Hive
repository, add that key as a maintainer in the repository's Settings. The web
UI and the status page show the key. Until it's added, the mirror is paused, and
it's checked again on every poll.

Bumblebee keeps Hive's git helper (`git-remote-hive` / `git-hive`) in
`hive_helper.dir` (default `<state_dir>/bin`). When it's missing, Bumblebee runs
`hive_helper.installer`; after that, it runs `git hive update` daily. The flake's
`hive-helper` package is that installer: `hive-helper-install [<node>] [<dir>]`
runs Hive's own install.sh from your node, which checks each file's SHA-256, so it
always installs the newest release. The binaries are static, so no nix-ld is needed.

## Run it

```sh
nix develop            # rust toolchain, sqlx-cli, git
cargo run -- -c bumblebee.toml serve
```

`bumblebee.toml`:

```toml
listen = "127.0.0.1:8470"
public_url = "http://127.0.0.1:8470"   # OAuth callback and webhook base
state_dir = "state"                    # SQLite, mirror repos, keys
node = "127.0.0.1:7509"                # Freenet node
poll_interval = "5m"
concurrency = 4

[github]                               # optional: without it, no web sign-in
app_id = 123456
client_id = "Iv23li..."
client_secret_file = "secrets/client-secret"
private_key_file = "secrets/app.pem"
webhook_secret_file = "secrets/webhook-secret"

[hive_helper]
# dir = "state/bin"                    # where the helper lives (first on git's PATH)
installer = "/path/to/hive-helper-install"   # nix build .#hive-helper
auto_update = true                     # git hive update, daily

[status_page]
enable = false                         # true publishes to Freenet
# key_file = "state/status-page.key"   # made on first start
```

Setting up the GitHub App: [docs/github-app.md](docs/github-app.md).

## CLI

```sh
bumblebee check                                   # config, database, tools, status page URL
bumblebee mirror add owner/repo hive://<key>/<name> --installation <id> --direction both
bumblebee mirror add owner/repo hive://<key>/<name> --github-url https://… --direction github_to_hive --force
bumblebee mirror list
bumblebee mirror river <id> [<invite code>] [--commits true|false] [--tags true|false]
bumblebee mirror river <id> --stop                # stop announcing
bumblebee sync [<id>]                             # sync now
```

## Status page

With `status_page.enable`, Bumblebee publishes a web container
(freenet-shared's `web-container-contract`, committed in `contracts/`) holding
`status-page/index.html` and a generated `data.json` with the public mirrors.
It's republished at most once a minute after syncs. `bumblebee check` and the
log print its URL.

## NixOS

```nix
{
  inputs.bumblebee.url = "github:free-network/bumblebee";
  # in a NixOS configuration:
  imports = [ inputs.bumblebee.nixosModules.default ];
  services.bumblebee = {
    enable = true;
    settings = {
      public_url = "https://bumblebee.example";
      status_page.enable = true;
    };
    github = { appId = …; clientId = "…"; clientSecretFile = …; privateKeyFile = …; webhookSecretFile = …; };
  };
}
```

Run the CLI as the service user: `sudo -u bumblebee bumblebee mirror list`.

## Develop

```sh
nix develop -c cargo test          # unit tests + sync tests against local git repos
nix build                          # the package
nix build .#checks.x86_64-linux.vm # NixOS VM test: the service syncs both ways
```
