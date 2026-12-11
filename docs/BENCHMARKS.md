# Benchmarks

Every result here is **[local]**: measured on one developer machine against
real game packs that are not in this repository. CI never runs these, and
the packs' bytes, names and content never enter the repository. The report
holds counts, byte sizes and timings only.

## How to run

```sh
KIT_BENCH_PACKS=/path/to/pack-a:/path/to/pack-b \
  cargo test --release -p kit-pack --test bench_real_packs -- --ignored --nocapture
```

`KIT_BENCH_PACKS` takes pack directories separated by the platform's
path-list separator; the test skips when it is unset. What the test infers
and generates is described at the top of
[`bench_real_packs.rs`](../crates/kit-pack/tests/bench_real_packs.rs): a
synthetic `mod.json` stands in for any legacy descriptor, a directory with
more than 32 JSON files becomes a lazy family of opaque documents, every
other JSON file outside `assets/` and `patches/` becomes an eager document
of inferred type, and synthetic mods (one patched document each, chained
with `load_after`) are generated against the state the earlier mods
composed.

## Results [local]

Release build, a 6-core/12-thread desktop CPU with NVMe storage, warm file
cache, one test thread, on a shared machine (timings vary by about 10%
between runs; counts and allocations do not). "Cold" means a fresh `SourceMap` and fresh pack
handles on every run: everything is listed, read and parsed again.

### Pack 1 [local]

6,776 files; 400 JSON files outside reserved directories: 39 eager
documents (11.4 MiB) and 1 lazy family of 361 documents (10.9 MiB);
44.0 MiB of assets.

| Mods | Cold open + `load` (median of 3, ms) | Files parsed | Lazy documents parsed |
|---:|---:|---:|---:|
| 0 | 240.3 | 40 | 0 |
| 1 | 242.1 | 42 | 0 |
| 5 | 244.9 | 50 | 0 |
| 20 | 267.3 | 80 | 0 |

- First lazy document on request: 5.2 ms.
- `check` (mount plus every lazy document; the offline validator): 746.3 ms.
- Provenance with 5 mods: 290.1 ms on, 288.8 ms off; 2,955,116
  allocations (433.3 MiB) on, 2,945,982 (432.0 MiB) off.
- Hot reload of one patched document (median of 10): 35.2 ms.
- Schema equivalence: 39 documents and 20 patches accepted by their
  generated schemas, as by the loader (270.5 ms).

### Pack 2 [local]

2,532 files; 521 JSON files outside reserved directories: 23 eager
documents (1.2 MiB) and 1 lazy family of 498 documents (620.5 MiB);
18.4 MiB of assets.

| Mods | Cold open + `load` (median of 3, ms) | Files parsed | Lazy documents parsed |
|---:|---:|---:|---:|
| 0 | 41.9 | 24 | 0 |
| 1 | 42.0 | 26 | 0 |
| 5 | 49.8 | 34 | 0 |
| 20 | 66.5 | 64 | 0 |

- First lazy document on request: 4.0 ms.
- `check` (mount plus every lazy document; the offline validator):
  13,682.8 ms.
- Provenance with 5 mods: 63.0 ms on, 57.8 ms off; 531,041 allocations
  (85.8 MiB) on, 514,063 (82.9 MiB) off.
- Hot reload of one patched document (median of 10): 4.6 ms.
- Schema equivalence: 23 documents and 20 patches accepted by their
  generated schemas, as by the loader (810.4 ms).

## Reading the results [local]

- **Lazy families are never parsed at mount.** The test asserts it on every
  run: the 620 MiB family of pack 2 costs nothing until a document is
  requested, and `load` took 67 ms with 20 mods in the run above. The
  synthetic mods patch eager documents only, so this run does not exercise
  the mount-time conflict check between lazy patches; that it reads no
  lazy base is asserted by `tests/lazy_conflicts.rs` (zero parses of the
  lazy base at `load`, whether the patches conflict or not).
- **Every file is parsed exactly once.** "Files parsed" is the root's eager
  documents and its `mod.json`, plus one `mod.json` and one patch per mod;
  the test asserts each parse count is 1.
- **Provenance is cheap** at these sizes: 0.3% (pack 1) and 3.3% (pack 2)
  more allocations, and 0.5 to 9% more time.
- **`check` is for authoring tools and CI of mod repositories**, not for
  game start: it composes every lazy document.
- **Hot reload** re-reads one file, recomposes its document, and re-runs
  the post-merge constraints when that document is eager.
