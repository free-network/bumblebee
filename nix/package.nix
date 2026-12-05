{ lib, rustPlatform, git }:

rustPlatform.buildRustPackage {
  pname = "bumblebee";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      ../migrations
      ../contracts
      ../status-page
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  # tests drive real git against file:// remotes
  nativeCheckInputs = [ git ];

  meta = {
    description = "Mirror git repositories between GitHub and Hive";
    license = lib.licenses.mit;
    mainProgram = "bumblebee";
  };
}
