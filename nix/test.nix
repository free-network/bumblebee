{ self, pkgs }:

pkgs.testers.runNixOSTest {
  name = "bumblebee";
  nodes.machine = {
    imports = [ self.nixosModules.default ];
    services.bumblebee = {
      enable = true;
      settings.poll_interval = "3s";
    };
    environment.systemPackages = [ pkgs.git pkgs.curl ];
  };

  testScript = ''
    machine.wait_for_unit("bumblebee.service")
    machine.wait_for_open_port(8470)
    machine.succeed("curl -sf http://127.0.0.1:8470/healthz")
    machine.succeed("curl -sf -o /tmp/index.html http://127.0.0.1:8470/ && grep -q Bumblebee /tmp/index.html")

    # two bare repositories stand in for GitHub and Hive; root inspects repos bumblebee owns
    machine.succeed("git config --system safe.directory '*'")
    machine.succeed(
      "mkdir -p /var/lib/bumblebee/m && cd /var/lib/bumblebee/m && git init -q --bare -b main gh.git && git init -q --bare -b main hive.git",
      "git init -q -b main /var/lib/bumblebee/m/work && cd /var/lib/bumblebee/m/work && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m first && git push -q ../gh.git main && git tag v1 && git push -q ../gh.git v1",
      "chown -R bumblebee:bumblebee /var/lib/bumblebee/m",
    )
    machine.succeed("sudo -u bumblebee bumblebee mirror add o/r file:///var/lib/bumblebee/m/hive.git --github-url file:///var/lib/bumblebee/m/gh.git --direction both")

    # the service's own polling picks it up
    machine.wait_until_succeeds("git -C /var/lib/bumblebee/m/hive.git rev-parse --verify -q refs/tags/v1", timeout=60)
    machine.succeed("test $(git -C /var/lib/bumblebee/m/hive.git rev-parse main) = $(git -C /var/lib/bumblebee/m/gh.git rev-parse main)")

    # and the other way round
    machine.succeed("cd /var/lib/bumblebee/m/work && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m second && git push -q ../hive.git main && chown -R bumblebee:bumblebee /var/lib/bumblebee/m")
    machine.wait_until_succeeds("test $(git -C /var/lib/bumblebee/m/gh.git rev-parse main) = $(git -C /var/lib/bumblebee/m/hive.git rev-parse main)", timeout=60)
    machine.succeed("sudo -u bumblebee bumblebee mirror list | grep -q 'o/r'")
  '';
}
