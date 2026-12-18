{
  description = "reborn-kit: MIT-licensed, game-agnostic diagnostics, pack/mod composition and settings persistence for clean-room retro game engines";

  # Tracks burrow's main; `flake.lock` pins the commit (`nix flake update
  # burrow`).
  inputs.burrow.url = "git+https://github.com/FieldmouseWorks/burrow?shallow=1";

  # `nix develop` for the tools, `nix flake check` for the gate: rustfmt,
  # clippy, workspace tests on rust-toolchain.toml's toolchain, secrets scan,
  # offline Markdown link checking, and the licence and source allowlist
  # (deny.toml) over the vendored dependency graph.
  outputs =
    { self, burrow }:
    burrow.lib.project {
      inherit self;
      rust = { };
      packages = pkgs: [
        pkgs.lychee
        pkgs.mold
        pkgs.cargo-deny
      ];
      checks =
        pkgs:
        let
          deny = import ./nix/deny.nix { inherit burrow pkgs; };
        in
        {
          links = pkgs.runCommand "links" { nativeBuildInputs = [ pkgs.lychee ]; } ''
            export SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt
            cd ${self}
            lychee --offline --no-progress --include-fragments \
              --root-dir "$PWD" \
              './**/*.md'
            touch $out
          '';
          deny = deny self;
        }
        // pkgs.lib.optionalAttrs (builtins.pathExists (self + "/shell/Cargo.toml")) (
          import ./nix/shell.nix { inherit self burrow pkgs deny; }
        );
    };
}
