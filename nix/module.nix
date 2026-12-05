self:
{ config, lib, pkgs, ... }:

let
  cfg = config.services.bumblebee;
  toml = pkgs.formats.toml { };
  credDir = "/run/credentials/bumblebee.service";
  settings = lib.recursiveUpdate cfg.settings (lib.optionalAttrs (cfg.github != null) {
    github = {
      app_id = cfg.github.appId;
      client_id = cfg.github.clientId;
      client_secret_file = "${credDir}/github-client-secret";
      private_key_file = "${credDir}/github-private-key";
      webhook_secret_file = "${credDir}/github-webhook-secret";
    };
  });
  configFile = toml.generate "bumblebee.toml" (lib.filterAttrsRecursive (_: v: v != null) settings);
  # the CLI (mirror add/list, sync, check) with this config; run it as the bumblebee user
  cli = pkgs.writeShellScriptBin "bumblebee" ''
    exec ${lib.getExe cfg.package} --config ${configFile} "$@"
  '';
in
{
  options.services.bumblebee = {
    enable = lib.mkEnableOption "Bumblebee, a GitHub ↔ Hive mirror";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.bumblebee;
      defaultText = lib.literalExpression "bumblebee.packages.\${system}.bumblebee";
    };

    hiveHelper = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.hive-helper;
      defaultText = lib.literalExpression "bumblebee.packages.\${system}.hive-helper";
      description = ''
        Installer for Hive's git helper, run as `<it> <node> <dir>` when the helper is
        missing; Bumblebee then keeps it current with `git hive update`. null: manage
        git-remote-hive yourself (put it in /var/lib/bumblebee/bin or on PATH).
      '';
    };

    github = lib.mkOption {
      default = null;
      description = "The GitHub App users sign in with. Without it, mirrors are added with the CLI only.";
      type = lib.types.nullOr (lib.types.submodule {
        options = {
          appId = lib.mkOption { type = lib.types.ints.positive; };
          clientId = lib.mkOption { type = lib.types.str; };
          clientSecretFile = lib.mkOption { type = lib.types.path; };
          privateKeyFile = lib.mkOption { type = lib.types.path; description = "The App's private key (PEM)."; };
          webhookSecretFile = lib.mkOption { type = lib.types.path; };
        };
      });
    };

    settings = lib.mkOption {
      description = "bumblebee.toml; see README.md.";
      default = { };
      type = lib.types.submodule {
        freeformType = toml.type;
        options = {
          listen = lib.mkOption { type = lib.types.str; default = "127.0.0.1:8470"; };
          public_url = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            description = "Where users and GitHub reach this instance (OAuth callback, webhooks).";
          };
          node = lib.mkOption { type = lib.types.str; default = "127.0.0.1:7509"; description = "The Freenet node, host:port."; };
          poll_interval = lib.mkOption { type = lib.types.str; default = "5m"; };
          status_page.enable = lib.mkOption { type = lib.types.bool; default = false; };
        };
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [{
      assertion = cfg.github == null || cfg.settings.public_url != null;
      message = "services.bumblebee.github needs services.bumblebee.settings.public_url";
    }];

    services.bumblebee.settings = {
      state_dir = lib.mkDefault "/var/lib/bumblebee";
      hive_helper = {
        dir = lib.mkDefault "/var/lib/bumblebee/bin";
        installer = lib.mkIf (cfg.hiveHelper != null) (lib.mkDefault (lib.getExe cfg.hiveHelper));
      };
    };
    environment.systemPackages = [ cli ];

    users.users.bumblebee = { isSystemUser = true; group = "bumblebee"; home = "/var/lib/bumblebee"; };
    users.groups.bumblebee = { };

    systemd.services.bumblebee = {
      description = "Bumblebee GitHub ↔ Hive mirror";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      path = [ pkgs.git ];
      environment.HOME = "/var/lib/bumblebee";
      serviceConfig = {
        ExecStart = "${lib.getExe cfg.package} --config ${configFile} serve";
        User = "bumblebee";
        Group = "bumblebee";
        StateDirectory = "bumblebee";
        StateDirectoryMode = "0700";
        LoadCredential = lib.optionals (cfg.github != null) [
          "github-client-secret:${cfg.github.clientSecretFile}"
          "github-private-key:${cfg.github.privateKeyFile}"
          "github-webhook-secret:${cfg.github.webhookSecretFile}"
        ];
        Restart = "on-failure";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectControlGroups = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
      };
    };
  };
}
