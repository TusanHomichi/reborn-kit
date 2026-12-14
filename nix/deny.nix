# Each workspace has its own lockfile and licence policy. Cargo metadata
# needs every member manifest and an offline source for every dependency.
{ burrow, pkgs }:
src:
let
  vendored = (burrow.inputs.crane.mkLib pkgs).vendorCargoDeps { inherit src; };
in
pkgs.runCommand "deny"
  {
    nativeBuildInputs = [
      pkgs.cargo
      pkgs.cargo-deny
    ];
    passthru.testFiles = [ ];
  }
  ''
    export HOME=$TMPDIR CARGO_HOME=$TMPDIR/cargo
    mkdir -p "$CARGO_HOME"
    cp ${vendored}/config.toml "$CARGO_HOME/config.toml"
    cp -r ${src} "$TMPDIR/src"
    chmod -R u+w "$TMPDIR/src"
    cd "$TMPDIR/src"
    cargo deny --offline --frozen check licenses sources
    touch "$out"
  ''
