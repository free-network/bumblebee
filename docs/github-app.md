# Creating Bumblebee's GitHub App

Each Bumblebee instance needs its own GitHub App. Users sign in with it, and its
installation tokens push to the repositories it's installed on. The development
App is `bumblebee-development`. Create a separate App for production, so the
production keys and callback URLs never mix with local ones.

## 1. Create the App

GitHub → Settings → Developer settings → GitHub Apps → **New GitHub App**
(for an organization: the org's Settings → Developer settings → GitHub Apps).

| Field | Value |
|---|---|
| GitHub App name | `bumblebee` (prod) / `bumblebee-development` (dev) |
| Homepage URL | the instance's `public_url` |
| Callback URL | `<public_url>/auth/callback`. It must match `public_url` exactly (scheme, host, port). |
| Expire user authorization tokens | on (the token only lives in the session) |
| Request user authorization (OAuth) during installation | off. Users sign in from Bumblebee's page. |
| Enable Device Flow | off |
| Setup URL | empty |
| Webhook: Active | on |
| Webhook URL | `<public_url>/webhook` |
| Webhook secret | a fresh random value: `openssl rand -hex 32` |
| Where can this GitHub App be installed? | **Any account**, so anyone can mirror their own repositories |

GitHub accepts plain `http` callback URLs for loopback addresses only. For a
local instance use `http://127.0.0.1:8470/auth/callback`; GitHub can't reach a
local webhook, so either untick **Active** (polling every `poll_interval` still
syncs) or point it at a tunnel.

## 2. Permissions

Repository permissions:

| Permission | Access | Why |
|---|---|---|
| Contents | Read and write | fetch and push branches and tags |
| Workflows | Read and write | GitHub rejects any push that adds or changes `.github/workflows/*` without it, so a mirrored commit touching CI would fail |
| Metadata | Read-only | required by GitHub; set automatically |

Leave everything else at **No access**. Actions isn't needed: it covers workflow
runs and artifacts, not workflow files. No organization or account permissions
are needed either; listing the user's installations works with the sign-in
token alone.

Subscribe to events: **Push**, **Create**, **Delete**. These are the events that
move refs. Bumblebee ignores everything else.

## 3. Keys

On the App's page after creating it:

1. Note the **App ID** and the **Client ID**.
2. **Generate a new client secret** and save it to a file.
3. **Generate a private key** (a `.pem` download).
4. Save the webhook secret from step 1 to a file.

Keep all three files readable by the service only.

## 4. Configure Bumblebee

NixOS:

```nix
services.bumblebee = {
  enable = true;
  settings.public_url = "https://bumblebee.example";
  github = {
    appId = 123456;
    clientId = "Iv23li...";
    clientSecretFile = "/run/secrets/bumblebee/github-client-secret";
    privateKeyFile = "/run/secrets/bumblebee/github-private-key.pem";
    webhookSecretFile = "/run/secrets/bumblebee/github-webhook-secret";
  };
};
```

The module passes the files to the service with systemd `LoadCredential`, so
they can stay root-only (agenix, sops-nix, …).

Elsewhere (`bumblebee.toml`):

```toml
public_url = "https://bumblebee.example"

[github]
app_id = 123456
client_id = "Iv23li..."
client_secret_file = "/path/to/github-client-secret"
private_key_file = "/path/to/github-private-key.pem"
webhook_secret_file = "/path/to/github-webhook-secret"
```

`bumblebee check` confirms the files are readable. At startup, `serve` checks
the private key by fetching the App (`GET /app`) and fails if it can't.

## 5. Changing permissions later

If you change an existing App's permissions, every installation has to approve
the change (the account's Settings → Applications → the App → **Review
request**). Until it does, installation tokens keep the old permissions. For
example, pushes touching workflow files keep failing until Workflows is approved.
