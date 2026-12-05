# Bumblebee

GitHub ↔ Hive mirror; see [README.md](README.md) and [DESIGN.md](DESIGN.md).

- Build and test through the flake: `nix develop -c cargo test`, `nix build`, `nix build .#checks.x86_64-linux.vm`.
- Schema changes go through a new file in `migrations/`, never by editing an applied one.
- Production (bumblebee-mirror.dev on `atlas:freenet-prod-mkg`): [.agents/skills/bumblebee-update](.agents/skills/bumblebee-update/SKILL.md).
