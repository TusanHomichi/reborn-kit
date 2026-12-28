# Design

reborn-kit v0.4: what each crate owns, the decisions behind it, and what is
left for the first games to adopt it. The code is the reference; this page is
the map and the reasons.

## Crates

| Crate | Owns | Depends on |
|---|---|---|
| `kit-diag` | Spanned JSON (duplicate members rejected, one leading byte-order mark dropped), JSON Pointers, located diagnostics, closest-match hints, strict and lenient decoding | serde, serde_json |
| `kit-expr` | Deterministic, bounded integer/boolean/string expression engine, `FormulaCatalog` override slots, priority-ordered `CompiledRuleTable`, Draft 2020-12 rule schemas | `kit-diag`, serde, serde_json |
| `kit-io` | Private directories and complete files published without replacement | rustix on Unix |
| `kit-oracle` | Host interfaces, input replay, RGB24 checks and frame receipts | serde, schemars, sha2 |
| `kit-pack` | The patch engine, pack manifests, sources and discovery, the content spec, the loader, shorthand codecs, the resolver, save isolation, the shareability guard | `kit-diag`, semver |
| `kit-runtime` | Deterministic 5-phase mod hook registry, replaceable subsystem provider registry, pack-order conflict classification, and capability-gated command buffers | `kit-pack`, `kit-state`, serde |
| `kit-script` | Deterministic, bounded cooperative coroutine VM and multi-coroutine scheduler with generic typed host opcodes and embedded `kit-expr` evaluation | `kit-expr`, `kit-pack`, serde |
| `kit-settings` | One versioned `settings.json`, typed migrations, `MigrationScan`, fail-closed persistence | `kit-diag`, `kit-io`, `kit-pack` (ids, catalog and mod entries) |
| `kit-state` | Namespaced `<pack_id>:<name>` mod save state sidecars, versioned per-module state with ordered migrations, crash-safe paired save transactions | `kit-diag`, `kit-io`, `kit-pack`, serde, serde_json |
| `kit-tiled` | Tiled 1.10 constants, custom property lookups, and bounded tile-layer data decoding | serde, serde_json |
| `kit-ui` | Data-driven UI themes & layouts with `UiTrustZone` overlay isolation, static WGSL shader override validation with fail-closed fallback, logical audio cue routing, and unified mod CLI reporting | `kit-diag`, `kit-pack`, semver, serde, serde_json, unicode-ident |
| `kit-viewport` | Uniform fit scaling, pixel-aspect sizing and camera-axis clamping | none |
| `kit-wasm` | Deterministic, fuel- and memory-bounded WebAssembly sandbox (`wasmi`, no WASI, `ResourceLimiter`, capability-gated host ABI, trap poisoning) for replaceable mod subsystems | `kit-pack`, `kit-runtime`, sha2, wasmi, wasmparser |
| `kit-watch` | Hot-reload path and path-list filtering with root-relative prefix stripping | none |
| `kit-test-consumers` | Three differently shaped games written against public API only (never shipped) | `kit-diag`, `kit-pack`, `kit-settings` and, in tests, `kit-expr`, `kit-io`, `kit-oracle`, `kit-runtime`, `kit-script`, `kit-state`, `kit-tiled`, `kit-ui`, `kit-viewport`, `kit-wasm`, `kit-watch` |

Nothing in a kit crate names a game. A game supplies a type model
(`PackSpec`), a placement (`ContentSpec`), a manifest extension
(`GameExt`), optional shorthand codecs, a presentation policy for saves,
and a settings block with its migration chain.

## Replay clocks

An `EmulatorBackend` names its producer and the boundary where each advance
stops. Adapters define held inputs, boot conditions, byte order and the
conversion to RGB24. A tool can require access to work RAM, live save RAM,
fixture writes, video, device snapshots or a trace independently. Each
capability is a trait, so a tool cannot silently accept an unavailable read.

The caller establishes the two starting points. For a clock based on a
counter, read the counter at its original width. A repeated value holds the
same input for another boundary. An increment consumes it, including a wrap.
A jump or a stall past the supplied limit stops verification. Use
`by_boundary` only when every host boundary consumes one input. Each side
can follow a different rule. The observer sees the ordinal and both absolute
frame numbers. It owns the state projection, masks and comparison policy.

Use `run_with_setup` to apply fixture writes once before either host sees
an input and to drain traces after both consume it. Hooks must leave both
clocks unchanged. On any failure discard the pair or establish fresh
anchors. A successful replay says nothing about unobserved frames.

## Frame verification

`kit-oracle` accepts complete, unscaled images in row-major RGB24. The caller
decodes its own source format, resolves screen coordinates and proves that
the renderer covered the region before comparison. The first mismatch uses
absolute coordinates even for a crop. Exact equality means every channel
agrees. RMSE is a separate measurement for diagnostics.

A `FrameReceipt` records a one-based `frame`, `width`, `height` and lowercase
`sha256` of all raw RGB bytes. Check the original file pin separately when
decoding an encoded image. Use `sha256_reader` on an open file to identify
large artifacts such as a producer executable without buffering the whole
file. The recording owns its clock, format version,
input hashes, producer identity and allowed video modes. No emulator links
into this workspace. The same checks work on a recorded frame and a borrowed
buffer from a live renderer.

## Private output

`kit-io` creates fresh directories and publishes complete files
under new names. `MountedDir` records each input and the links used to
reach it. `fresh_dir_path` checks the physical parent and proposed leaf
against every mount without writing. Callers use the returned path in a
parent they control and still require exclusive creation. Each client
defines which mounted bytes to hash and when to recheck them.

Unix modes are 0700 for directories and 0600 for files. On
Windows the parent must already have private inheritable access controls.
Each artifact is staged and synced in that directory
before a hard link makes it visible. The recorder publishes its seal only
after validating the complete set of artifacts.

## Desktop audio

[`kit-audio`](../shell/crates/kit-audio/src/lib.rs) supplies audio sources
in the desktop workspace. A client chooses the sample rate, owns the
synthesizer, and fills complete left/right pairs. `StereoStream` calls it
only when the next sample needs a new 512-frame block. There is no
simulation clock or device in this layer.

Short external sounds use independent cursors over one decoded PCM buffer.
Long tracks stream from an open file and seek on each loop. Play a looping
source once in the host so the host never caches the history of an infinite
stream. The desktop workspace uses the permissive WAV and Ogg Vorbis
decoders in Rodio, with FLAC available through the `flac` feature. A failed
open or decode comes back to the caller, which decides what to play.

Each short effect has a 64 MiB limit on both its encoded file and its
decoded samples. Streams have no duration limit. External sources accept
one through eight channels at 2,400 to 192,000 Hz and reject ratios that
overflow Rodio's interpolation at common desktop rates. WAV payloads must
fit in the file. The first music frame must be complete. A format change
or a sample outside finite interpolation range ends the stream before the
invalid sample reaches the mixer.

## Offscreen rendering

[`kit-bevy-host`](../shell/crates/kit-bevy-host/src/lib.rs) lives in its own
Cargo workspace. A client creates a `HeadlessConfig`, configures its app
and attaches its cameras to a `DisplayOutputTarget`. The client owns the
scene, shaders, UI, input mapping, save paths and choice of comparison
clock. The host can render a world directly or display a software framebuffer
through an image. Clients that enable Bevy audio elsewhere in their graph
can disable the audio plugin in `configure_headless_app_with`.

`OffscreenDriver::finish_app` checks the selected adapter. Keep its
`AdapterReceipt` with the capture so that a software Vulkan run can be
distinguished from a platform GPU run. A step takes the full held-key set.
The host sends the changed keys through Bevy's input messages and runs one
fixed tick, including the first time input arrives.

A read can reuse a settled image. Call `mark_dirty` after changing the scene
outside a step, or use `rerender_and_read_rgb24` to force a fresh render.
Preparation checks the client's readiness condition, waits for stable
pipelines and checks that the supplied simulation clock stays put. Readback
validates the target and removes GPU row padding. A failed buffer mapping
can leave a transfer outstanding. A poisoned driver rejects subsequent
operations and the caller must create a new host.

## Viewport sizing

`kit-viewport` applies a horizontal pixel aspect ratio before fitting a
logical image to a window. The caller chooses integer scaling or a
minimum continuous scale. `AxisClamp` centres a small map and keeps the
view within a larger one. Each engine supplies its dimensions, chooses
when to widen or shrink the view, and rounds its own margins.

## Desktop shell utilities

[`kit-bevy-shell`](../shell/crates/kit-bevy-shell/src/lib.rs) lives in the
desktop workspace and provides shared Bevy UI utilities without game-specific
strings or assets. Its `pixel_font` module synthesizes a crisp 5×7 monospace
bitmap TrueType font in pure Rust (`UNITS_PER_EM = 512`, `PX_UNIT = 64`,
`ADVANCE_WIDTH = 384`, printable ASCII `0x20..=0x7E` plus extended UI glyphs),
parameterized by `PixelFontMeta` for the font family, unique ID, PostScript
name, and `OS/2` vendor tag. `PixelFont::load` registers the generated font in
Bevy's `Assets<Font>` and constructs `TextFont` values with
`FontSmoothing::None`.

## Hot reload path filtering

`kit-watch` filters paths from filesystem events. A rename triggers a
reload if either path matters. A change event without paths lets the
client rescan. Each client chooses which event kinds can change content
and handles registration, debounce, reloads and any extra ignored names.

Use the same root paths for watcher registration and filtering.
`is_ignored_under` and `has_relevant_paths_under` strip the longest
matching root before checking for editor backups and ignored directories.
That lets a pack under `target/` reload when its files change. Paths
outside the roots and paths that climb out through `..` get the full
path check. The filter performs no filesystem lookups, so a deleted
file can still trigger a reload.

[`kit-watch-notify`](../shell/crates/kit-watch-notify/src/lib.rs) lives in
the desktop workspace with no Bevy dependency. It pairs `kit-watch` with
`notify` to classify mutating event kinds (`is_mutating_event_kind`), check
event relevance relative to registered roots (`is_relevant_event`), and manage
a recursive `DirWatcher` that canonicalizes roots, skips missing directories,
reuses unchanged watchers, and drains queued events non-blockingly into a
`DrainOutcome`.

## Tiled 1.10 primitives

`kit-tiled` holds only the Tiled 1.10 `.tmj` pieces whose wire format is
identical across engines. It shares format and GID bitmask constants, serde default
helpers, `TiledProperty` with unique string/boolean lookup helpers, and
`TiledLayerData` with `decode_tilelayer_data`. Map, tileset, layer, and
object structs stay in each engine because float-free and float-capable
schemas diverge on field types and serialization rules.

`decode_tilelayer_data` checks encoding, compression, layer dimensions,
dimension overflow, payload presence, and length in fixed order. Array
layers return a borrowed slice without copying, and CSV layers verify the
comma-separated token count against `map_width * map_height` before
allocating, preventing oversized map headers from forcing large
pre-allocations. The decoder returns an error if the requested buffer cannot fit.

## One patch engine

There is one engine and one wire format. A patch is plain JSON shaped like
the data it edits, with a few `$` directives (`$add`, `$delete`,
`$replace`, `$remove`, `cells`).

- **Parse is context-free; apply is base-dependent.** `parse_doc_patch`
  checks a patch against the type model alone, so every shape error is found
  at mount with no base data read. `apply_doc` then checks what needs the
  base (an added key that exists, a cell outside the grid).
- **Laws.** `apply(base, diff(base, x)) == x`; diff output is minimal and
  re-parses; codecs round-trip; float canonicalization is idempotent
  (`crates/kit-pack/tests/laws.rs`).
- **Tables.** One abstraction with three wire encodings: dense keyed arrays
  (keys are positions, append only at the end), id-keyed arrays (keys in
  record fields, base order kept), and map objects (keys as property
  names, composite keys spelled `a:1` as names and `["a", 1]` as values).
  Rows may depend on the slot (`Rows::BySlot`). Key atoms are integers,
  identifiers (`[a-z0-9_][a-z0-9_.]*`) or text (`KeyTy::text`: printable
  ASCII not starting with `$`, for names, paths and single glyphs). A text
  atom may hold `:`, so it only keys a table on its own, never in a
  composite key (`BadKey`).
- **Fields.** Required or optional, writable, read-only (code-backed or
  derived), or gated by a capability a mod declares and the host provides.
  A declared default fills complete values written by patches; base data
  always spells every required field.
- **Root extras.** A document declared with `Extras::KeepFromRoot` keeps
  undeclared members of its root base data (builder metadata) verbatim, as
  opaque values under its number policy, so an unmodified root round-trips
  byte for byte. No patch may write one: sparse edits, `$add`, `$replace`
  and union switches still refuse them (`UnknownField`), and so does every
  patch schema; only `value_schema` admits them. They ride along with their
  struct on sparse edits and `$replace`, drop on a union variant switch or a
  replaced `Ty::List`, and a diff that changes one, or whose replaced list or
  switched variant still holds extras, fails.
- **Provenance** is opt-in. The ledger records who wrote each path; two
  writes by packs that do not order each other are an unordered conflict,
  refused by the default policy, while `requires`/`load_after`/
  `load_before` (transitively) make a later write an intentional override.
  Its cost does not grow with base size (`tests/alloc_overhead.rs`).
- **Schema equivalence (E8).** `patch_schema`/`value_schema` emit Draft
  2020-12 schemas that accept exactly what the runtime accepts, except the
  ten `ErrorClass::ShapeGap` kinds JSON Schema cannot express: an integral
  float under integer-strict policy (`IntegralFloat`); a repeated member,
  which JSON parsers collapse (`DuplicateMember`); the same key twice in
  one table (`DuplicateKey`) or in two files of a merged directory
  (`DuplicateKeyAcrossFiles`); dense keys that are not `0..n`
  (`DenseKeyMismatch`); one set element both added and removed
  (`AddRemoveOverlap`); one grid cell written twice (`DuplicateCell`); and
  one key edited and deleted, edited and added, or added and deleted in the
  same patch (`EditAndDelete`, `EditAndAdd`, `AddAndDelete`).
  `tests/schema_equiv.rs` fuzzes both sides, asserts that every
  disagreement is one of these, and provokes each one directly. A
  string's character set is no gap: the schema carries it as one anchored
  class with every character a class treats specially escaped.

## Packs

- **Manifest.** Every pack has `mod.json` with `schema_version` (required,
  checked), `id`, `name`, `version` (semver), `kind`
  (`base`/`sandbox`/`total_conversion`/`overlay`), relations
  (`requires` with version ranges, `load_after`, `load_before`,
  `conflicts`; a root kind may only declare `conflicts`, since nothing
  loads before it), `capabilities`, and one namespaced block
  `"game": {"<namespace>": {...}}` decoded into the game's `GameExt`.
  Unknown fields are refused anywhere, with a closest-match hint. A legacy
  `pack.json` is named as such, never guessed at. A manifest serializes
  back to `mod.json` (empty optional members left out), and
  `manifest_schema` generates its JSON Schema from the grammars the
  decoder uses, with the game's block from `GameExt::schema`.
- **Sources.** `PackSource` (directory, memory, or a game's container via
  `ContainerFormat`) handles file access. Inside packs, symlinks are
  refused and hidden entries are skipped. Discovery reports each visible
  entry in `mods/` as a pack, an invalid candidate, or an ignored entry
  with its reason. `discover` scans folders and individual packs in one
  pass. A pack reached from two places counts once. An unreadable place
  produces an invalid row and the scan continues. An absent folder scans
  as empty, and `ScanPath::optional_pack` skips an absent pack. Both
  report a broken link in the path as unreadable. A saved entry names a
  pack by id, so moving a pack between places keeps its entry. Each game
  keeps its own scan paths (the native test consumer uses its settings).
- **Content spec.** Each document is placed in one file, a merged
  directory (one table split across files; the same key in two files, of
  the base or of one pack's patch, is an error, so no pack moves a row to
  another file), or a family (`EachFile`: one document per file, such as one per
  map). Documents load eagerly or lazily. Paths are relative to the pack: a
  root's file a document does not own is an asset at its own path, and an
  overlay's `assets/<path>` replaces (or adds) the asset at `<path>`;
  overlays put patches under `patches/<path>` and game files under declared
  extra directories, and anything else is refused.
- **Assets.** `Content::asset(path)` names the pack that supplies an asset
  (the latest layer wins) and its file inside that pack, `<path>` in a root
  and `assets/<path>` in an overlay, and reads it; a game never spells the
  two layouts itself. `Content::resolve_candidates` and
  `Content::resolve_candidate_layers` resolve multi-format candidate paths
  layer-first (highest load-order layer wins before candidate preference),
  and `Content::assets_under` lists active assets under a directory prefix.
  With provenance on, an overlay replacing another
  overlay's asset is classified like a second write of one field: the same
  bytes are a redundant write, a pack ordered after the other
  (`requires`, `load_after`, `load_before`) overrides on purpose, and two
  unordered packs with different bytes conflict, which the default policy
  refuses at `load`. Replacing a root's asset is what overlays are for and
  is never a conflict. `Content::asset_conflicts` lists every
  classification.
- **Semantic resources and fingerprints.** `Content::classify_semantic_resources`
  and `Content::classify_logical_asset` apply the same transitive ordering
  graph, provenance mode, and conflict policy to non-JSON resources whose
  identity is decoupled from physical filenames (event IDs, scripts, logical
  audio cues, formulas, shaders), detecting intra-pack duplicates and
  preserving true layer order even under deferred compilation.
  `Content::stack_fingerprint` computes a deterministic SHA-256 digest over
  all mounted packs and contributed files for saves, caches, and replay
  receipts.
- **Pack catalog.** `PackCatalog<Ext>` wraps `discover`, `open_dirs`,
  incomplete-scan tracking, root reservation, `resolve`, and ready-plan pack
  lookup in one generic pipeline, paired with `kit_settings::MigrationScan`.
- **Open families.** A family is closed by default: a patch for a member
  the root does not ship is `UnknownPatchTarget`. `open_family` lets
  overlays add members. A file under `patches/<dir>/` with no root member is
  a new member when its pack builds on no earlier supplier of it (its role
  is `FileRole::Added`, its save cause `SaveCause::Added`), and a patch to
  the earlier one otherwise. A new member is decoded whole, as a value the
  pack writes: every required field, only fields the pack may write
  (read-only ones take their declared defaults), and no shorthand. It then
  composes, conflicts and is checked like any document: with provenance
  on, two unordered packs adding the same member conflict unless they add
  identical values, and a pack that requires the adder patches its member.
  `ensure_shareable` has no root member to compare an added one with, so
  it does not audit it.
- **Loader.** `load` lists and classifies every file once, parses every
  patch once and shape-checks it, composes eager documents, and leaves lazy
  documents unread until `Content::doc`. Post-merge constraints (typed
  references, byte budgets) run once every eager document composed, so one
  failure cannot cascade into false dangling references, and an unrelated
  error cannot hide a real one. Eager documents are final after mount, so
  references out of a lazy document or family member are checked against
  them when it composes (first `doc`, and `check`); a family loaded eagerly
  is checked at `load`. References into a lazy document are refused by the
  spec (`LazyNamedTable`). `check` is the same mount plus every lazy
  document, reporting each document's errors once. `Content::reload`
  recomposes one document transactionally after a file changes, and picks
  up a patch file that appeared after mount: a pending lazy document's new
  patch is shape- and conflict-checked and listed, without composing it.
- **Dense file families.** Use `ContentSpecBuilder::compact` for large,
  eager `EachFile` families. The loader composes the shared tables first,
  then checks each family member against them before releasing its tree.
  `Content::decode_as` streams a typed record from the validated JSON
  snapshot. Precision-sensitive numbers use the same conversion as
  `Content::value`. A shorthand expansion reaching the JSON depth limit
  keeps its tree. When normalization
  changes a value, the original base stays available for future patches.
  Patched and overlay-added members keep their composed trees. Other members
  build a tree on the first `Content::get`. Only a reload changes the
  snapshot. Use `Content::document_sources` to locate the original text
  in the caller's `SourceMap`, even after files change on disk. Use
  `load_checked` to validate all documents in one pass. Lazy documents
  retain checked input snapshots and publish their trees and provenance
  on first access. `Content::compose_all` requests every pending document.
- **What a spec states beyond types.** A string may name its character
  set (`Charset`): the decoder refuses another character at its token
  (`OutsideCharset`). A table may bound its rows (`min_rows`, `max_rows`,
  equal for an exact count): every composed table, nested ones in each
  row included, is counted when its document composes, at `load` for
  eager documents and at `doc`, `check` and reload for the rest. A count
  belongs to the composed table, not to one file, so schemas leave it
  out. A byte budget (`Budget`) sums strings across its parts: each part
  names a table and a path of fields from a row, walking through nested
  tables, lists and sets, and adds a per-string overhead. In a slot-typed
  table the path must reach strings in every slot class. Classes can use
  different character sets and string lengths. Its tables are
  named, and named tables live in eager documents (`LazyNamedTable`), so
  every budget is checked once every eager document composed.
- **A game's own rules.** `LoadOptions::rules` holds the checks a spec
  cannot state (`Rule`). A rule reads one composed document (`RuleCx`),
  with the eager documents to check it against, and returns findings at
  paths inside it. Rules run on the eager documents once all of them
  composed, and on every other document each time it composes after
  that: at `load`, `doc`, `check` and reload, which also runs them again
  on composed documents when an eager document changes.
- **Blame.** With provenance on, the loader points a finding at the pack
  whose write last decided anything at, above or below its path. An edit
  inside a row can therefore decide a rule about that row. A dangling
  reference first points to the pack that deleted its target.
  - **Row counts.** Count changes since the last replacement of the table
    or its parent. Undoing an addition or deletion of the same key cancels
    it. Equal moves in opposite directions on different keys cancel too.
    If too many rows remain, the last surviving addition can be blamed.
    For too few rows, the last surviving deletion can be blamed. Otherwise
    the count follows the whole replacement, or the root.
  - **Byte budgets.** Sum each layer's byte changes across all documents,
    including per-string overhead. Point to the layer that took the total
    over the limit most recently, at a string that grew in a document
    whose cost increased. If the total never fit, the root owns the
    overrun. Each contributor still records the writer of its final value.
  - **Locations.** When a pack is blamed, look in its patch first, then
    other patches and the root's files. For an unblamed violation with
    provenance on, search only the root's files. With provenance off there
    is no blame and the search includes the patches.
- **References.** A `Ty::Ref` names a table (its key grammar must match)
  or, in a content spec, a family placed with `each_file`: the key is then
  one string, the member's file stem (`maps/<key>.json`). A family member
  exists when a root file or an overlay's added member supplies it; the
  check reads the mounted file listing, never composes a member. A family
  named like a table is refused (`AmbiguousRefTarget`), and the engine's
  own `validate_spec`, which knows no placements, refuses family targets.
  Family references are checked wherever table references are: at `load`
  from eager documents, when a lazy document composes, in `check`, and on
  reload.
- **What fails at `load`, and what later.** `load` refuses everything it
  can find without reading a lazy document's base: shape errors in every
  patch and new member, and writes from packs that do not order each other
  to the same lazy path (the unordered-conflict policy). Errors that need
  the base (`SparseOnAbsent`, an edit of a key the base lacks, a conflict
  only a shorthand's expansion creates, a dangling reference) surface on
  the first `doc` of that document, or in `check`. A mod manager should run
  `check` (or keep a composition it cached) whenever the mod set changes,
  so a player never meets them in game.
- **Locations.** Every error carries the pack, the file, a JSON Pointer and
  the span of the value token, found structurally (never by searching the
  text). Post-merge findings are spelled in the file an author fixes: by
  position in a dense array, by key fields in an id-keyed array, by name or
  under `$add` in a patch.
- **Shorthand codecs.** A codec owns a few authoring keys at a site and the
  fields they write. A site is the rows of a named table, the root of a
  one-file document, or the rows of any table reached from a document root
  through struct fields and the rows of enclosing tables, including nullable
  fields, tables and rows (`Site::NestedRows`); two codecs on the same
  records may not share a key.
  The loader expands a shorthand against the record as earlier layers
  composed it, diffs the result into ordinary sparse writes, and merges them
  into the patch, so provenance, conflicts and schemas see plain writes.
  A row added under the bound table's `$add` may use a shorthand when the
  codec offers `expand_new`, which builds the complete row from the
  shorthand and the row's plain members; the row may differ from those
  members only in the codec's fields. A plain member writing a codec field
  in the same edit, an expansion touching undeclared fields, and a
  shorthand in any other complete value (`$replace`, an enclosing table's
  `$add`, a mod-added family member) are refused. A lazy document's
  shorthand waits for its composition; mount refuses only what needs no
  base. `ContentSpec::patch_schema` adds each codec's keys at its sites,
  refuses a key beside a field its codec writes, and offers a codec's
  `add_row_schema` for added rows. `round_trip` checks the encode/expand
  law. `ContentSpec::diff_doc` encodes record edits through bound codecs
  when exporting diffs, and `ContentSpec::added_doc` turns an added
  open-family document into the writable wire an overlay may write.
- **Saves.** `save_plan` keeps the vanilla save folder for art-only packs
  (assets the game's presentation policy declares harmless, and patches to
  or new members of documents the content spec marks `presentation_only`)
  and isolates saves in a per-profile folder for anything else, listing
  every cause. A game extension decides whether it affects saves knowing
  the pack's kind, so one field can mean the vanilla start on the base and
  a new start on an overlay. Profile names are stable across pack updates.
- **Sharing.** `ensure_shareable` refuses `base` packs and unmodified root
  copies always, and content derived from the root (whole lists or tables
  rewritten, grids resized, root assets replaced) unless the author opts in
  with `Derived::Allow`. `audit_shareability` strips bound shorthand keys
  before auditing patch files, so shorthand-encoded edits pass strict
  sharing while plain whole-list writes and `$replace` shorthands remain
  refused.

## Resolver

`resolve` turns the game's roots, discovered candidates and the player's
saved entries into a UI-ready plan: the load order, rows to display,
adjustments (new packs are added enabled, except a total conversion, which
would replace the root and is added disabled),
violations of the player's order with a one-click suggestion, missing
dependencies, declared conflicts, and errors no reorder can fix. Disabled
entries keep their slots and their rules are ignored.

- **Roots share the id space.** The input lists every root the game ships
  and names the default; a mod or another root reusing a root's id is a
  duplicate, so neither loads, without the caller offering roots as
  candidates.
- **A broken pack is isolated.** A candidate whose `mod.json` fails never
  loads and never blocks the others; it is listed in `plan.invalid` and as
  an `Invalid` row. When the manifest's `id` member alone is a valid id,
  the player's entry for it keeps its flag and place, and a pack requiring
  it is missing it as `invalid`. Every broken copy displays the enabled flag
  of that entry. A row without an entry shows disabled. A broken copy of
  a valid pack does not shadow it. Saves follow what loads
  ([`save_plan`](#packs)), so a broken total conversion's saves are never
  opened under the base.
- **Missing packs and incomplete scans.** A complete scan drops stale saved
  ids. If an I/O error prevents discovery from identifying a candidate,
  including a manifest that disappears between listing and reading,
  `InvalidPack::is_unreadable()` marks the gap. The resolver reports each
  unmatched saved id as `UnverifiedEntryKept`. Those entries keep their
  positions and flags, including in reorder suggestions. They supply
  no content, satisfy no dependencies and have no source row of their own.
  The next complete scan either restores the pack or drops the stale entry.
  Malformed manifests and links refused inside a pack still count as
  completed checks.
- **A missing root is one error.** A default root that is not among the
  roots is `UnknownRoot` alone; `NoRoot` means none was named and no
  total conversion is enabled.

Strategy B (minimal displacement) is exact up to 16 packs and heuristic
above; strategy A (lexicographic Kahn) is the comparison baseline. The
matrix below is rendered from
`crates/kit-pack/tests/matrix/mod.rs` and checked by
`tests/resolver_matrix.rs`; regenerate it with
`cargo run -p kit-pack --example resolver_matrix`.

<!-- resolver-matrix:begin -->
| # | Scenario | Setup | A: lexicographic Kahn | B: minimal displacement | stable-Kahn auto-sort |
|---|---|---|---|---|---|
| 1 | `empty` | base only, nothing in mods/ | ready: base | ready: base | n/a |
| 2 | `valid-order-kept` | no rules; saved c a b | ready: base c a b | ready: base c a b | n/a |
| 3 | `new-mods-enabled` | saved b; a and c newly dropped in | ready: base b a c; +a; +c | ready: base b a c; +a; +c | n/a |
| 4 | `requires-reversed` | ui requires lib; saved ui lib | refuse; suggest lib ui (inv 1, moved 1); breaks [lib<ui requires, ui<lib player_order] | refuse; suggest lib ui (inv 1, moved 1); breaks [lib<ui requires, ui<lib player_order] | lib ui (inv 1) |
| 5 | `bystanders` | x load_after y; saved zeta x alpha y | refuse; suggest alpha y x zeta (inv 5, moved 2); breaks [y<x load_after, x<y player_order] | refuse; suggest zeta alpha y x (inv 2, moved 1); breaks [y<x load_after, x<y player_order] | zeta alpha y x (inv 2) |
| 6 | `greedy-trap` | x1, x2 load_after y; saved x1 x2 a y | refuse; suggest a y x1 x2 (inv 4, moved 2); breaks [y<x1 load_after, x1<y player_order]; breaks [y<x2 load_after, x2<y player_order] | refuse; suggest y x1 x2 a (inv 3, moved 1); breaks [y<x1 load_after, x1<y player_order]; breaks [y<x2 load_after, x2<y player_order] | a y x1 x2 (inv 4) |
| 7 | `load-before-broken` | a load_before b; saved b a | refuse; suggest a b (inv 1, moved 1); breaks [a<b load_before, b<a player_order] | refuse; suggest a b (inv 1, moved 1); breaks [a<b load_before, b<a player_order] | a b (inv 1) |
| 8 | `new-dep-placed` | saved ui; lib (required by ui) newly dropped in | refuse; suggest lib ui (inv 1, moved 1); +lib; breaks [lib<ui requires, ui<lib player_order] | ready: base lib ui; +lib; placed lib@0 | lib ui (inv 1) |
| 9 | `new-early-patch` | saved m n; new early load_before m | refuse; suggest early m n (inv 2, moved 1); +early; breaks [early<m load_before, m<early player_order] | ready: base early m n; +early; placed early@0 | n early m (inv 2) |
| 10 | `new-mod-splits-player-pair` | saved p q; new n load_after q, load_before p | refuse; suggest q n p (inv 2, moved 1); +n; breaks [n<p load_before, p<n player_order] | refuse; suggest q n p (inv 2, moved 1); +n; breaks [n<p load_before, p<n player_order] | q n p (inv 2) |
| 11 | `disabled-keeps-slot` | c load_before a; saved a ~d b c | refuse; suggest b c a ~d (inv 2, moved 1); breaks [c<a load_before, a<c player_order] | refuse; suggest b ~d c a (inv 2, moved 1); breaks [c<a load_before, a<c player_order] | ~d b c a (inv 2) |
| 12 | `missing-absent` | ui requires lib, not installed | blocked; missing lib for ui (absent) | blocked; missing lib for ui (absent) | n/a |
| 13 | `missing-disabled` | ui requires lib, lib disabled | blocked; missing lib for ui (inactive) | blocked; missing lib for ui (inactive) | n/a |
| 14 | `incompatible-version` | ui requires lib ^2; lib is 1.4.0 | blocked; missing lib for ui (found 1.4.0) | blocked; missing lib for ui (found 1.4.0) | n/a |
| 15 | `conflict` | a conflicts b (any version) | blocked; conflict a x b | blocked; conflict a x b | n/a |
| 16 | `rule-cycle` | a requires b, b load_after c, c load_after a | blocked; cycle [a<c load_after, c<b load_after, b<a requires] | blocked; cycle [a<c load_after, c<b load_after, b<a requires] | n/a |
| 17 | `total-conversion` | tc (total conversion) enabled with overlay o | ready: tc o; root base->tc | ready: tc o; root base->tc | n/a |
| 18 | `new-total-conversion` | saved o; tc (total conversion) newly dropped in | ready: base o; +~tc | ready: base o; +~tc | n/a |
| 19 | `new-total-conversion-no-root` | no default root; tc newly dropped in | blocked; +~tc; no root | blocked; +~tc; no root | n/a |
| 20 | `two-total-conversions` | tc1 and tc2 both enabled | blocked; total conversions tc1 tc2 | blocked; total conversions tc1 tc2 | n/a |
| 21 | `replaced-root-dependency` | tc enabled; o requires base | blocked; root base->tc; missing base for o (inactive) | blocked; root base->tc; missing base for o (inactive) | n/a |
| 22 | `stale-and-repeated` | saved gone a a b; gone was removed | ready: base a b; stale gone; dup-entry a | ready: base a b; stale gone; dup-entry a | n/a |
| 23 | `duplicate-id` | two folders declare id a | blocked; duplicate a in mods/a-v1, mods/a-v2 | blocked; duplicate a in mods/a-v1, mods/a-v2 | n/a |
| 24 | `invalid-manifest` | a valid, mods/broken has no mod.json | ready: base a; invalid mods/broken | ready: base a; invalid mods/broken | n/a |
| 25 | `invalid-entry-kept` | saved a b c; mods/b's mod.json fails but claims id b | ready: base a c; invalid mods/b (b) | ready: base a c; invalid mods/b (b) | n/a |
| 26 | `invalid-dependency` | ui requires lib; mods/lib's mod.json fails but claims id lib | blocked; missing lib for ui (invalid); invalid mods/lib (lib) | blocked; missing lib for ui (invalid); invalid mods/lib (lib) | n/a |
| 27 | `invalid-copy-of-valid` | a valid; a broken copy also claims id a | ready: base a; invalid mods/a-old (a) | ready: base a; invalid mods/a-old (a) | n/a |
| 28 | `mod-reuses-root-id` | an overlay in mods/ declares the id of the game's sandbox root | blocked; duplicate sandbox in data/sandbox, mods/sandbox | blocked; duplicate sandbox in data/sandbox, mods/sandbox | n/a |
| 29 | `load-before-root` | o load_before base | blocked; o load_before root base | blocked; o load_before root base | n/a |
| 30 | `base-in-mods` | a second base-kind pack dropped into mods/ | blocked; +other-base; root kind in mods: other-base | blocked; +other-base; root kind in mods: other-base | n/a |
| 31 | `disabled-rules-ignored` | a load_after b and d; d load_after a; d disabled; saved a b ~d | refuse; suggest b a ~d (inv 1, moved 1); breaks [b<a load_after, a<b player_order] | refuse; suggest b a ~d (inv 1, moved 1); breaks [b<a load_after, a<b player_order] | cycle error (disabled packs' rules count) |
| 32 | `large-heuristic` | 18 packs saved m18..m01; m18>m03, m10>m05, m13>m01 (load_after) | refuse; suggest m01 m02 m03 m04 m05 m06 m07 m08 m09 m10 m11 m12 m13 m14 m15 m16 m17 m18 (inv 153, moved 17); breaks [m05<m10 load_after, m10<m05 player_order]; breaks [m03<m18 load_after, m18<m03 player_order]; breaks [m01<m13 load_after, m13<m01 player_order] | refuse; suggest m17 m16 m15 m14 m12 m11 m09 m08 m07 m06 m05 m10 m04 m03 m18 m02 m01 m13 (inv 31, moved 3); breaks [m05<m10 load_after, m10<m05 player_order]; breaks [m03<m18 load_after, m18<m03 player_order]; breaks [m01<m13 load_after, m13<m01 player_order] | m17 m16 m15 m14 m12 m11 m09 m08 m07 m06 m05 m10 m04 m03 m18 m02 m01 m13 (inv 31) |
<!-- resolver-matrix:end -->

## Settings

- **One file.** `{"format_version", "mods": {"root", "entries"}, "game"}`.
  The game block and its migration chain are the game's; the mod list is
  shared so the resolver reads it directly.
- **Typed migrations.** `Chain::start(1, ..).then::<V2>(..)` builds a
  game's history one typed step at a time; a gap or a mismatched step does
  not compile. Lenient decoding is allowed only for legacy writers that
  were lenient, and the dropped keys are reported.
- **Migrations keep what they cannot resolve.** The native test
  consumer's v1 migration keeps a listed name that no discovered pack
  has: an id stays the root override or an enabled entry, for the
  resolver to report (`UnknownRoot`, a stale entry) or to match once the
  pack is back. A path after the first entry becomes an extra place to
  scan. If the first entry is a directory that discovery cannot identify,
  the migration reports `UnresolvedPack` at that entry. The store uses
  session defaults and leaves the file locked in place. Opening it after
  the root returns retries the migration. Blank names, repeats and
  misplaced roots are invalid.
- **Incomplete discovery.** Pass `cx.incomplete(reason)` to `Store::open`
  or `load` when a pack scan failed. A migration then applies only in
  memory. Even an unrelated option edit cannot save a partial pack list.
  If a migration step fails, the original stays in place for the next
  scan and the session uses defaults. Current files stay writable.
  A game that builds its initial mod list from installed packs sets
  `GameSettings::INITIAL_MODS`. The kit calls it whenever loading falls
  back to defaults. Existing locks keep their original reason. For a
  missing file or one moved aside as damaged, an incomplete scan locks
  saving only if the game uses this function. A successful scan with no
  packs is complete.
- **Schema.** `settings_schema` generates the file's JSON Schema: the
  shared mod list from the kit, the game block from
  `GameSettings::schema`.
- **Fail closed.** `load` never writes. The decision table (missing,
  damaged, legacy, current, newer-readable, newer-unreadable, unreadable)
  is documented on `kit_settings::load`. Damaged files are moved aside
  before defaults are used (behind a symlink, the file it points to moves
  and the link stays); files from a newer version are never overwritten,
  whether or not they parse. One leading byte-order mark is ignored.
- **Typestate.** A `SettingsStore<G, Locked>` has no `save`; the compile
  failure is a doctest. `SaveOutcome` is typed (`Clean`, `Saved`,
  `SavedWithWarning`, `Locked`, `Failed`), and saves are atomic: a unique
  temp file, `fsync`, rename, parent sync, kept permissions, symlinks
  followed, the first migration's original kept as
  `settings.json.v<N>.bak`. Once the rename happened the save stands: a
  failed parent sync is a `SaveWarning`, the changes count as saved.

## Decisions taken while merging the spikes

- The table-specific engine of the API spike was dropped for the patch
  algebra spike's engine; the API spike's seams (manifests, sources,
  discovery, resolver, saves, sharing, settings) were rebuilt on it.
- Codecs expand into ordinary writes instead of being a second patch
  language, so every guarantee of the engine covers them.
- Lazy documents keep their patches parsed and shape-checked at mount: a
  broken patch to a map is reported when the game starts, not when the
  player walks into the map. Their unordered conflicts are found at mount
  too, by replaying only the writes composition certainly makes into a
  branch of the ledger (`kit_pack::footprint`): values are recorded by
  their writable part, and a delete counts only where earlier layers decide
  the key exists. The same rule refuses, before any base is read, adding a
  record an earlier pack added and nothing removed since (`AddExisting`).
  The check is sound but not complete: whatever it refuses, composition
  would refuse too (a property test holds it to that), and the rest is
  left to composition. Shorthand writes depend on the base, so they
  are left out at mount and caught when the document composes.
- Allocation is measured with a counting allocator from a dependency
  (`allocation-counter`), because the workspace forbids `unsafe`.
- Unknown members, unknown directives and errors inside `$add` rows are
  located at the member itself, and a `$delete` key at its element.
- **Error enums grow.** `PatchErrorKind`, `Violation`, `ConflictKind` and
  `ComposeError` are `#[non_exhaustive]`. Each has one variant list, which
  compiles inside the crate (so a new variant must join it) and is, from
  outside, a `compile_fail` doctest: a match without a wildcard arm does
  not compile.
- **Decoding and serde shapes.** `kit_diag::decode` is strict and
  `decode_lenient` reports what it skips, wherever serde hands a value to
  the decoder: structs, externally tagged enums (struct variants
  included) and adjacently tagged enums whose tag comes first. In both
  modes a struct with named fields needs a JSON object. A tuple struct
  still reads a JSON array, as do vectors and fixed-size arrays.
  Serde buffers internally tagged and untagged enums, \`#[serde(flatten)]\` and
  adjacently tagged content before its tag into its own content type, and
  replays them without the decoder: an unknown field there is dropped in
  either mode, unreported, and a type error loses its location. Kit-facing
  types (manifests, settings) use none of them, and `kit-diag`'s edge
  tests pin both behaviours.

## Left for adopting games (Wave 2b)

- **Families are closed unless opened.** Open a family with `open_family`
  where mods may add members (see [Packs](#packs)); keep it closed where a
  member's name is a contract with code.
- **Reload covers patches.** A root file that appears after mount is not
  picked up by `Content::reload`; remount instead.
- **Codecs see earlier layers only.** A shorthand expands against the
  record as packs before it composed it, which is what an author sees, but
  a later pack's change to the same record is not visible to the codec.
- **Referenced tables stay eager.** A table other documents reference
  cannot live in a lazy document (`LazyNamedTable`).
- **Cold-path re-tokenizing.** Locating an engine error re-tokenizes the
  file's retained text (not counted as a load parse); fine for errors,
  not for hot paths.
- **`check` composes every lazy document.** It is the offline validator
  and costs a full parse of the largest families; the game's `load` does
  not.
- **Grid cells and set elements locate to their grid or set**, not to the
  cell entry.
- **Adoption order.** Port a game's tables to a `PackSpec` and
  `ContentSpec` first (the schema equivalence test catches type mistakes),
  then its manifest extension and presentation policy, then its settings
  chain, keeping its old loader until `check` agrees on the shipped packs.
