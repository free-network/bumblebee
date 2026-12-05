# Installs the newest release of Hive's git helper (git-remote-hive / git-hive).
# Hive publishes it, with an install.sh that pins each file's SHA-256, in its tools
# web container; that container's address is fixed by Hive's tools key, so this
# always reaches the current release. Nothing here pins a version.
#
#   hive-helper-install [<node host:port>] [<dir>]    defaults: 127.0.0.1:7509, ~/.local/bin
#
# The binaries are statically linked: no nix-ld needed.
{ writeShellApplication, runtimeShell, curl, coreutils }:

writeShellApplication {
  name = "hive-helper-install";
  runtimeInputs = [ curl coreutils ];
  text = ''
    node=''${1:-127.0.0.1:7509}
    dir=''${2:-$HOME/.local/bin}
    base="http://$node/v1/contract/web/Dj6zU2SM7SBGk6SsrHEP4o5NtQqi6tN4yiBUuY68thJn"
    mkdir -p "$dir"
    script=$(mktemp)
    trap 'rm -f "$script"' EXIT
    # a node that hasn't had Hive's tools yet fetches them while asked: a few tries
    curl -fsS --retry 3 --retry-delay 5 -o "$script" "$base/install.sh"
    # install.sh is POSIX sh; run it with this script's own shell (services have no `sh` on PATH)
    BIN="$dir" ${runtimeShell} "$script" "$base"
  '';
}
