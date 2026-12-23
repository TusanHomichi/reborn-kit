# Changelog

All notable changes to `reborn-kit` (both the portable root workspace and the
`shell/` desktop workspace, lockstep-versioned together) are documented here.

## [0.4.0] - 2026-12-23

First release of the expanded 12-crate workspace (`crates/*` + `shell/crates/*`),
spanning PRs #14 through #51 since `v0.3.6`.

### New Crates

- **`kit-io`** (#32, #34, #50): private directory creation (`0o700` under
  restrictive umasks), mounted-tree overlap checks (`MountedDir`,
  `fresh_dir_path`), exclusive no-replace publication (`publish_new`,
  `publish_new_with`), atomic staging and replacement (`StagedFile`,
  `stage_file`, `replace_atomic`, `sync_dir`), and cross-platform per-user /
  portable data path resolution (`paths::{HostOs, EnvDirs, user_data_dir,
  current_user_data_dir, portable_root}`).
- **`kit-oracle`** (#14, #15, #25, #31, #50): exact RGB24 region comparisons,
  SHA-256 frame receipts and streaming artifact hashing, held-input lockstep
  replay across independently clocked hosts (`by_boundary`, `by_counter`),
  `hex_lower`, binary PPM (`P6`) encoding (`encode_ppm`), and generic
  save-RAM / patched-scenario verification runners with redacted failure
  diagnostics (`verify::{compare_save_ram, verify_save_ram,
  verify_patched_scenario}`).
- **`kit-tiled`** (#24): shared Tiled 1.10 constants, typed custom property
  lookups, and bounded tile-layer data decoding.
- **`kit-viewport`** (#22, #51): dependency-free viewport fit scaling,
  pixel-aspect sizing, camera-axis clamping, centered integer/continuous
  pixel rectangles (`PixelRect`, `fit_rect`), and clamped initial window sizing
  (`window_pixels`).
- **`kit-watch`** (#23): dependency-free hot-reload path and path-list
  filtering (`WatchFilter`).
- **`kit-bevy-host`** (`shell/`, #27, #51): fixed-step Bevy 0.20.1 offscreen
  display target (`DisplayOutputTarget`), headless app setup, adapter policy
  verification, `KeyboardEdgeFeeder`, synchronous RGB24 readback
  (`OffscreenDriver`), in-place RGBA8 / LUT surface uploads
  (`upload_rgba8_to_rgba8_image`, `upload_rgba8_to_rgba8_image_with_lut`),
  `Rgb24Surface`, and `spawn_pixel_display`.
- **`kit-audio`** (`shell/`, #33, #46, #51): Bevy-free live stereo ring-buffer
  transport (`LiveAudioEngine`, `live_stereo_stream`), checked audio file/byte
  decoders, streaming external music, offline PCM analysis (`verify`), and PCM
  / WAV / offline-mixer utilities (`pcm::{I16_INV_SCALE, i16_stereo_to_f32,
  encode_wav_pcm16, encode_wav_pcm16_mono, linear_gain_percent,
  probe_offline_mix}`).
- **`kit-bevy-shell`** (`shell/`, #42, #46, #51): pure-Rust 5x7 bitmap pixel
  TrueType font synthesizer (`PixelFont`), optional Bevy audio asset wrappers
  (`audio` feature), and primary window configuration / quit-shortcut helpers
  (`window::{WindowSpec, quit_shortcut_pressed}`).
- **`kit-watch-notify`** (`shell/`, #42, #43, #46, #51): Bevy-free recursive
  directory watcher (`DirWatcher`, `DebouncedDirWatcher`) and stateful F5/F6 +
  debounced auto-reload controller (`HotReloadController`, `HotReloadAction`,
  `DEFAULT_DEBOUNCE_WINDOW`).

### Changed & Added in Existing Crates

- **`kit-diag`** (#21, #30, #48):
  - Required named fields in settings and pack records; located first invalid
    UTF-8 byte in registered sources; hardened decoder/parser boundaries under
    mutation testing.
  - Added line/column text diagnostics and source-snippet rendering
    (`text::{TextSpan, TextDiagnostic, TextReport, render_source_snippet,
    render_text_diagnostic}`), `Serialize` on `Severity`, and integer
    `suggest::{levenshtein, closest_case_insensitive}`.
- **`kit-pack`** (#16, #17, #18, #20, #28, #29, #47, #49):
  - Attributed byte overruns to the crossing layer, validated string budgets
    across slot classes, located layout errors at the offending file, validated
    dense file families lazily without retaining every document tree, and
    preserved saved choices when discovery encounters unreadable packs.
  - Added Draft 2020-12 JSON Schema to `Ty` derivation (`ty::{ty_from_schema,
    union_ty, SchemaDeriveOptions, DerivedTy, FloatScanner}`).
  - Added `PackManifest` builders and compact game-block serialization,
    `ResolvedPlan` summary/unreadable helpers (`first_unreadable`,
    `has_unreadable`, `effective_entries`, `entries_to_save`, `describe_plan`,
    `describe_adjustments`), editable `ModDraft`, editor scaffold helpers
    (`scaffold::{relative_posix_path, vscode_schema_settings,
    resolve_schema_root}`), and bulk schema generation/freshness checking
    (`schema::SchemaSet`).
- **`kit-settings`** (#19, #50):
  - Retried legacy root paths after discovery locates the pack.
  - Delegated atomic file persistence to `kit-io`, added `LockReason::Session`
    and `Store::{in_memory, lock, is_locked, is_dirty}`, preserved pending save
    errors across locking, and added the optional `schema` feature exposing
    `inline_game_schema` with schema-keyword-only `$ref` rebasing.

## [0.3.6] - 2026-12-11

- `kit-settings`: protect pack-dependent defaults on first launch (#13).

## [0.3.5] - 2026-12-11

- `kit-pack`: distinguish missing folders from broken links during discovery.

## [0.3.4] - 2026-12-11

- `kit-pack`: locate rejected fields in new document exports.

## [0.3.3] - 2026-12-11

- `kit-settings`: protect settings during incomplete pack discovery.

## [0.3.2] - 2026-12-11

- `kit-pack`: codec-aware diff and shareability, plus added document export.

## [0.3.1] - 2026-12-11

- `kit-pack`: nullable nested codec sites and pre-expand `shape_check`.

## [0.3.0] - 2026-12-11

- `reborn-kit` v0.3.0 milestone across `kit-diag`, `kit-pack`, and
  `kit-settings`.

## [0.2.0] - 2026-12-11

- Hardening, invalid-pack isolation, and consumer ergonomics across `kit-diag`,
  `kit-pack`, and `kit-settings`.

## [0.1.0] - 2026-12-11

- Initial release of `kit-diag`, `kit-pack`, and `kit-settings`.
