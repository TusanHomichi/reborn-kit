# reborn-kit

**reborn-kit** is an MIT-licensed shared Rust library suite for clean-room
retro game engine reimplementations. It provides game-agnostic building blocks
shared across independent engines without duplicating modding, schema,
diagnostic, or persistence logic.

## Workspace layout

- `crates/kit-diag`: spanned JSON parser (duplicate members rejected), JSON Pointers, source-located diagnostics, closest-match hints, strict and lenient decoding.
- `crates/kit-io`: private directories and complete files published without replacement.
- `crates/kit-oracle`: input replay across independent clocks, exact RGB24 region comparisons and SHA-256 frame receipts.
- `crates/kit-pack`: one patch engine (`diff`/`apply` with tested laws, opt-in provenance, Draft 2020-12 schemas), `mod.json` manifests, pack sources and discovery, the content spec and its single loader (lazy documents, hot reload, located errors), shorthand codecs, the load-order resolver, save isolation and the shareability guard.
- `crates/kit-settings`: one versioned `settings.json`, typed migrations, a compile-time write lock, fail-closed loading and atomic saves.
- `crates/kit-tiled`: shared Tiled 1.10 constants, custom property lookups, and bounded tile-layer data decoding.
- `crates/kit-viewport`: dependency-free viewport fit scaling, pixel-aspect sizing and camera-axis clamping.
- `crates/kit-watch`: dependency-free hot-reload path and path-list filtering.
- `crates/kit-test-consumers`: three differently shaped games written against the public API only, proving the seams (never shipped).

Design and decisions: [docs/DESIGN.md](docs/DESIGN.md). What the tests prove
and mutation results: [docs/TESTING.md](docs/TESTING.md). Local measurements on
real packs: [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

The separate [desktop workspace](shell/) contains
[`kit-bevy-host`](shell/crates/kit-bevy-host/), which drives a Bevy app one
input step at a time and reads pixels back from the display target;
[`kit-bevy-shell`](shell/crates/kit-bevy-shell/), which provides the pure-Rust
5×7 bitmap pixel TrueType font synthesizer and Bevy `PixelFont` resource;
[`kit-audio`](shell/crates/kit-audio/), which turns synthesized frames, short
effects and streaming tracks into audio sources a desktop client can play; and
[`kit-watch-notify`](shell/crates/kit-watch-notify/), a Bevy-free recursive
directory watcher built on `notify` and `kit-watch`.
See [offscreen rendering](docs/DESIGN.md#offscreen-rendering),
[desktop shell utilities](docs/DESIGN.md#desktop-shell-utilities), and the
[software Vulkan tests](docs/TESTING.md#desktop-checks). The portable
workspace has no Bevy dependency.

## License boundary

All shipped crates under `crates/` are MIT-licensed with permissive-only
dependencies enforced by `deny.toml` (`cargo deny check licenses sources`).
Dev-only emulator backends live outside the shipped workspace.

## Build and test

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check licenses sources
```
