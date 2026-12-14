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
      testInputs = p: [
        (p.makeSetupHook { name = "kit-software-vulkan"; } (
          p.writeText "kit-software-vulkan.sh" ''
            kitDisplayTests() (
              unset DISPLAY WAYLAND_DISPLAY WGPU_ADAPTER_NAME WGPU_ADAPTER_NAME_SECONDARY
              XDG_RUNTIME_DIR=$(mktemp -d)
              export XDG_RUNTIME_DIR
              export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache"
              export VK_DRIVER_FILES="${p.mesa}/share/vulkan/icd.d/lvp_icd.${p.stdenv.hostPlatform.parsed.cpu.name}.json"
              export LD_LIBRARY_PATH="${p.lib.makeLibraryPath [ p.vulkan-loader ]}"
              test -r "$VK_DRIVER_FILES"
              cargoWithProfile test --locked --offline --workspace --test display -- --ignored --test-threads=1
            )
            postCheckHooks+=(kitDisplayTests)
          ''
        ))
      ];
    };
  };
  checks = shell.checks.${pkgs.stdenv.hostPlatform.system};
in
{
  shell-deny = deny (self + "/shell");
  shell-fmt = checks.rust-fmt;
  shell-clippy = checks.rust-clippy;
  shell-package-sources = checks.rust-package-sources;
  shell-test = checks.rust-test;
}
