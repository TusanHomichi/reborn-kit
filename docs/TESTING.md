# Testing

## What the suites prove

- **Tiled 1.10 primitives** (`kit-tiled/tests/tiled.rs`, `parity.rs`,
  `alloc_bounds.rs` and `kit-test-consumers/tests/tiled.rs`) cover format
  and GID constants, `TiledProperty` wire defaults and duplicate-before-type
  lookups, `decode_tilelayer_data` check priority and CSV edge cases,
  zero-copy array decoding and bounded allocation under oversized headers,
  and parity against independent reference policies.
- **Hot reload path filtering** (`kit-watch/tests/watch.rs`, `parity.rs`
  and `kit-test-consumers/tests/watch.rs`) checks shared ignore rules,
  client-specific filename exclusions, non-UTF-8 paths, root-relative
  filtering beneath ignored ancestors, atomic renames and outside-root
  paths against independent reference policies and property invariants.
- **Viewport sizing** (`kit-viewport/tests/viewport.rs`, `parity.rs` and
  `kit-test-consumers/tests/viewport.rs`) checks integer and continuous
  scaling against independent calculations. Cases include adjacent floats
  at the integer fit boundary, non-square pixels, short maps and half-pixel
  camera positions. Each client tests its own aspect modes and margins.
- **Clocked replay** (`kit-oracle/tests/lockstep.rs`) pairs synthetic hosts
  with independently generated lag schedules. Assertions cover wrapping,
  stalls, missing inputs, clock jumps, failed reads, one-time setup and
  early termination. The consumer test in `kit-test-consumers/tests/oracle.rs`
  locates a changed pixel across two different host frame counts.
- **Capture output** (`kit-io/tests/output.rs` and the module tests)
  rejects existing files, directories and links, races writers to one
  target and injects a partial write and a competing publication.
  [Mount tests](../crates/kit-io/tests/mounts.rs) cover multiple inputs,
  chained links, overlapping outputs and a name claimed after preflight.
- **Frame checks** (`kit-oracle/tests/frames.rs`): region comparisons agree
  with an independent walk over complete synthetic images. Wrong sizes,
  empty crops, overflowing coordinates, shifted sample numbers and altered
  channels fail. A known SHA-256 vector fixes the wire bytes. A separate
  schema validator and the receipt reader check malformed records.
- **Engine laws** (`kit-pack/tests/laws.rs`, `fuzz_nopanic.rs`): over
  generated packs, apply∘diff is the identity, composition is
  deterministic and independent edits commute or conflict; the byte and
  value entry points never panic.
- **Semantics** (`semantics.rs`, `deletes.rs`, `replace.rs`, `defaults.rs`,
  `encodings.rs`, `conflicts.rs`, `patch_edges.rs`): engine rules by
  example, each asserting the typed error and path the rule promises.
- **Loader** (`loader.rs`, `post_merge.rs`, `content_api.rs`, `reload.rs`,
  `byte_order_marks.rs`, `assets.rs`): each file parsed once, lazy
  documents untouched until asked for, errors located in the file an
  author fixes, post-merge constraints only over a whole merged state,
  assets resolved through the content and unordered replacements refused,
  and discovery across several places.
- **Compact families** (`compact_family.rs`, `compact_alloc.rs`) compare
  typed and JSON reads, patch ordering, diagnostics and reloads with
  ordinary eager storage. A counting allocator checks retained bytes
  and peak allocation on the same dense documents in both modes.
- **What a game checks** (`consumer_rules.rs`, `family_refs.rs`): row
  counts of every composed table, nested ones included; budgets over
  nested tables, lists, sets and several tables; the game's rules; and
  references to family members, each at `load`, `doc`, `check` and
  reload where it applies, blamed on the pack that wrote inside the
  failing row or table and located in its patch.
- **Shorthand codecs** (`nested_codecs.rs`, `codec_schemas.rs`): codecs
  at nested sites (including nullable structs, tables and rows) in eager,
  lazy and merged-directory documents and in rows added under `$add`, every
  refusal located at the member the author wrote and blamed on its pack; the
  codec-aware patch schema equals the engine's without codecs and agrees
  with the loader on shorthands used, misused and misplaced.
- **Keys and extras** (`text_keys.rs`, `root_extras.rs`): text keys agree
  byte by byte across the atom check, the parser and both schemas, never
  join a composite key, and load, patch, diff, conflict and locate with
  escaped pointers; root extras round-trip, survive a `$replace`, drop on
  variant switches and whole-replaced lists, keep apply∘diff the identity
  where expressible, and are refused by patches, patch schemas and
  code-written replacements.
- **Lazy documents and families** (`lazy_refs.rs`, `lazy_conflicts.rs`,
  `open_families.rs`, `footprint.rs`): references out of lazy documents
  checked when they compose, unordered conflicts refused at `load` without
  parsing a lazy base, mod-added family members, and a property test that
  whatever the mount-time conflict check refuses, composition refuses too.
- **Packs** (`manifest_and_spec.rs`, `share_and_saves.rs`): manifests and
  content specs refuse inconsistencies with located errors; what a pack
  touched decides its save scope and whether it may be shared.
- **Resolver** (`resolver_matrix.rs`, `resolver_edges.rs`): the matrix in
  [DESIGN.md](DESIGN.md#resolver) is generated from the resolver and must
  match the committed table; the edges file covers rules naming their own
  pack, no root, an unknown or duplicated root, mutual conflicts, broken
  packs keeping their entries, printed plan errors and rows of a plan that
  is not ready.
- **Schemas** (`schema_equiv.rs`): the generated Draft 2020-12 patch
  schemas and the runtime parser agree on generated valid patches and on
  single mutations of them, and on character sets through every character
  a regex class treats specially. A schema sees one file, so the
  merged-directory rule that a key belongs to one file, and row counts,
  are the loader's alone. `manifest_and_spec.rs` and the settings tests
  hold the `mod.json` and settings schemas to what decoding accepts.
- **Error enums** (doctests from `kit-pack/src/non_exhaustive/`): each
  `#[non_exhaustive]` enum's full variant list compiles inside the crate
  and fails to compile as a wildcard-free match outside it.
- **Consumers** (`kit-test-consumers`): three differently shaped games use
  only the public API, so a seam that leaks one game's shape fails to
  compile or to test for another. The roster game also states a name
  character set, a route-count bound and its own load rule, each checked
  through a pack that breaks it.
- **Settings** (`kit-settings/tests/settings.rs`, `edges.rs`): fail-closed
  loading, atomic saves, backups that never overwrite, and the migration
  chain, including versions outside it and a damaged file behind a symlink.
- **Diagnostics** (`kit-diag/tests/`): every string escape, `\u`
  escapes and surrogate pairs, strict decoding of unknown fields and
  malformed enums, and which serde shapes keep strictness and lenient
  reports (struct variants do; buffered shapes do not, see
  [DESIGN.md](DESIGN.md#decisions-taken-while-merging-the-spikes)).

## Mutation testing [local]

### Diagnostics in v0.4

The local run used `cargo-mutants` 27.1.0 and the `kit-diag` suite alone.
The same 378 mutations ran before and after extending the tests on
`09ca26b`. The new cases check diagnostic text, token spans, escaped
pointers, source lifetimes, collection size hints, numeric limits, nesting,
duplicate keys and spelling suggestions.

```sh
cargo mutants -p kit-diag --test-package kit-diag \
  --file 'crates/kit-diag/src/**/*.rs' --no-shuffle --timeout 20
```

| Suite | Caught | Missed | Did not compile | Timed out |
|---|---:|---:|---:|---:|
| Original | 260 | 51 | 62 | 5 |
| Extended | 306 | 5 | 62 | 5 |

The five timeouts change cursor movement while reading whitespace,
arrays, strings, escapes or digits. Each can stop the parser making
progress. The extended run gave each test command 20 seconds.

| Surviving mutation | What the tests can observe |
|---|---|
| Two changes to the duplicate index condition in `Parser::object` | They change when the index is built. Both lookup paths still report the same duplicate and first key, including at the size threshold. |
| Multiplication in place of `start + 1` in `Parser::number` | The error span ends at the greater of this value and the cursor. Every failing number has already consumed a sign or digit. |
| Division in place of `u32::MAX - 1` in `SourceMap::register` | Only reached when the number of registered files no longer fits in a `u32`. The suite does not allocate that many sources. |
| `<=` in place of `<` in the last tie-break in `closest` | It can pick a different occurrence of the same spelling. The hint promises a spelling, with no identity guarantee. |

A separate encoding regression used a malformed sequence after a
multibyte key. The old source map dropped the entire file and placed the
error at byte 0. The test now checks the first invalid byte, the retained
prefix and the rendered position with and without a byte-order mark.
The follow-up run limited to `source.rs` caught 22 of 28 mutations.
Five did not compile. Only the same `SourceMap::register` overflow case
above survived.

### Loader, pack seams and settings in v0.1

The original run covered 14 files. The v0.2 fixes also have
[targeted mutants](#targeted-mutants).

```sh
cargo mutants --test-workspace=true -j 2 \
  --file 'crates/kit-pack/src/loader/*.rs' --file crates/kit-pack/src/saves.rs \
  --file crates/kit-pack/src/share.rs --file crates/kit-pack/src/discovery.rs \
  --file crates/kit-pack/src/manifest.rs --file crates/kit-pack/src/report.rs \
  --file crates/kit-settings/src/load.rs --file crates/kit-settings/src/store.rs \
  --file crates/kit-settings/src/file.rs --file crates/kit-settings/src/migrate.rs
```

cargo-mutants 27.1.0, one local run [local]:

| Pass | Tested | Caught | Unviable | Missed | Timeouts |
|---|---:|---:|---:|---:|---:|
| Full run | 404 | 226 | 95 | 80 | 3 |
| `--iterate` after new tests | 131 | 99 | 13 | 16 | 3 |
| `--iterate` again | 19 | 5 | 0 | 10 | 4 |

Two of the first run's survivors were real defects, fixed with tests that
fail without the fix. The share audit never reported a resized grid (whole
grids are written with `$replace`, and the audit matched another patch
form). One pack could also edit a key from two files of a merged directory
and the last file won silently.

A timeout is a mutant that made a test hang (an unbounded backup-name
search), so the suite does notice it. The ten survivors left:

| Mutant | Why no test kills it |
|---|---|
| `Debug` for `OpenPack` and `Content` | Debug output is not a contract. |
| `compose_lazy` recomposes a composed document | Same base and same parsed patches give the same result; only time differs. |
| `resolve_target`: absolute link joined to its parent | `Path::join` with an absolute path returns that path. |
| `resolve_target`, `write_atomic`, `move_to_backup_with`: a non-`NotFound` metadata error taken as `NotFound` | A later step meets the same I/O error, so the save still fails and writes nothing. |
| `write_atomic`: no directory check | Loading already locks a directory at the path; renaming onto one fails with the same kind. |
| `write_atomic`: removing the temporary file after success too | The rename already moved it; the ignored removal error is the only effect. |
| `sync_dir` skipped | Skipping a sync that would succeed is unobservable; a failing one is injected and reported as a `SaveWarning` (`file.rs` and `store.rs` unit tests). |

### Targeted mutants

Each fix also reverts its own lines and runs its new tests against the
reverted code; every such mutant fails them except this equivalent one:

| Mutant | Why no test kills it |
|---|---|
| `diff`: no arm for a nullable written from null | The inner type's diff of a null base falls through to the same whole write. |

## Desktop checks

The [portable consumer](../crates/kit-test-consumers/tests/shell.rs) checks
that Cargo exposes the audio library in the desktop workspace with device
playback off and FLAC opt-in, even if a missing member would hide its tests.
The [audio tests](../shell/crates/kit-audio/tests/) pull samples directly
without opening a device. They split stereo pairs across reads, cross
several synthesis blocks at two rates, and check independent playback
cursors. Device conversion tests resample a 32 kHz stream to 48 kHz and
expand a looping mono effect into stereo. Small in-memory WAV files cover
decoding, disk looping, empty tracks and invalid sample rates. Synthetic
Ogg Vorbis and FLAC tones check two full loops against the buffered
decoder, including the first sample on the next pass. Run
`cargo test --manifest-path shell/Cargo.toml -p kit-audio --all-features`
to include the optional FLAC decoder.

### Desktop and software Vulkan tests

[CI](../.github/workflows/ci.yml) checks the [desktop workspace](../shell/Cargo.toml)
separately. It uses the same Rust toolchain as the portable crates and has its
own lockfile and license allowlist. On Linux, install pkg-config, development
files for ALSA, XKB, udev and Wayland, a Vulkan loader and Mesa Lavapipe.
The CI workflow lists the Ubuntu packages.

Run the ordinary tests from the repository root, including the optional
audio features. The second command runs the opt-in display tests headlessly
with a temporary cache. If the loader is outside the system search path, add
the directory containing `libvulkan.so.1` to `LD_LIBRARY_PATH` for the tests.
For a nonstandard driver installation, set `VK_DRIVER_FILES` to the absolute
path of its `lvp_icd*.json` first.

```sh
cargo test --manifest-path shell/Cargo.toml --workspace --all-features --locked
(
  set -eu
  lvp=
  for candidate in "${VK_DRIVER_FILES:-}" "${VK_ICD_FILENAMES:-}" \
      /etc/vulkan/icd.d/lvp_icd*.json /usr/local/share/vulkan/icd.d/lvp_icd*.json \
      /usr/share/vulkan/icd.d/lvp_icd*.json; do
    case "$candidate" in
      */lvp_icd*.json)
        if [ -f "$candidate" ] && [ -r "$candidate" ]; then
          lvp=$candidate
          break
        fi
        ;;
    esac
  done
  : "${lvp:?Set VK_DRIVER_FILES to the Mesa Lavapipe lvp_icd manifest}"
  export VK_DRIVER_FILES="$lvp" VK_ICD_FILENAMES="$lvp"
  unset DISPLAY WAYLAND_DISPLAY WGPU_ADAPTER_NAME WGPU_ADAPTER_NAME_SECONDARY
  XDG_RUNTIME_DIR=$(mktemp -d)
  trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
  export XDG_RUNTIME_DIR XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache"
  cargo test --manifest-path shell/Cargo.toml --locked -p kit-bevy-host \
    --test display -- --ignored --test-threads=1
)
```

The [display tests](../shell/crates/kit-bevy-host/tests/display.rs)
use small synthetic images with unaligned row widths. They exercise the
first keyboard edge before any preparation, exact RGB readback, image
replacement and clearing, and a forced render without advancing the
simulation. Negative controls include a wrong adapter, a changed pixel,
an invalid output texture and a clock that advanced during preparation.
Each game still needs to test its own controls and presentation.
