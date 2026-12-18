# Keep the desktop dependency graph separate from the portable kit.
# Reuse the repository toolchain and the per-workspace test path metadata.
{
  self,
  burrow,
  pkgs,
  deny,
}:
let
  shell = burrow.lib.project {
    inherit self;
    rust = {
      dir = "shell";
      nativeBuildInputs = p: [ p.pkg-config ];
      buildInputs = p: [
        p.libxkbcommon
        p.udev
        p.vulkan-loader
        p.wayland
      ];
    };
  };
  softwareVulkan = pkgs.makeSetupHook { name = "kit-software-vulkan"; } (
    pkgs.writeText "kit-software-vulkan.sh" ''
      kitDisplayTests() (
        unset DISPLAY WAYLAND_DISPLAY WGPU_ADAPTER_NAME WGPU_ADAPTER_NAME_SECONDARY
        XDG_RUNTIME_DIR=$(mktemp -d)
        export XDG_RUNTIME_DIR
        export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache"
        export VK_DRIVER_FILES="${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json"
        export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.vulkan-loader ]}"
        test -r "$VK_DRIVER_FILES"
        cargoWithProfile test --locked --offline -p kit-bevy-host --test display -- --ignored --test-threads=1
      )
      postCheckHooks+=(kitDisplayTests)
    ''
  );
  checks = shell.checks.${pkgs.stdenv.hostPlatform.system};
  shellTests = pkgs.lib.mapAttrs' (
    name: check:
    pkgs.lib.nameValuePair "shell-test-${pkgs.lib.removePrefix "rust-test-" name}" (
      if name == "rust-test-kit-bevy-host" then
        check.overrideAttrs (old: {
          nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ softwareVulkan ];
        })
      else
        check
    )
  ) (pkgs.lib.filterAttrs (name: _: pkgs.lib.hasPrefix "rust-test-" name) checks);
in
assert builtins.hasAttr "rust-test-kit-bevy-host" checks;
{
  shell-deny = deny (self + "/shell");
  shell-fmt = checks.rust-fmt;
  shell-clippy = checks.rust-clippy;
  shell-package-sources = checks.rust-package-sources;
}
// shellTests
