{
  description = "Bumblebee: mirror git repositories between GitHub and Hive";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAll (pkgs: rec {
        bumblebee = pkgs.callPackage ./nix/package.nix { };
        hive-helper = pkgs.callPackage ./nix/hive-helper.nix { };
        default = bumblebee;
      });

      nixosModules.default = import ./nix/module.nix self;

      checks = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system: {
        vm = import ./nix/test.nix { inherit self; pkgs = nixpkgs.legacyPackages.${system}; };
      });

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.bumblebee ];
          packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer sqlx-cli git ];
        };
      });
    };
}
