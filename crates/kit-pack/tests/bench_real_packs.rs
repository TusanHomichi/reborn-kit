//! E5: the loader on real packs. Local only, never in CI: the packs are not
//! in this repository and their bytes never enter it.
//!
//! ```sh
//! KIT_BENCH_PACKS=/path/to/pack-a:/path/to/pack-b \
//!   cargo test --release -p kit-pack --test bench_real_packs -- --ignored --nocapture
//! ```
//!
//! `KIT_BENCH_PACKS` lists pack directories (platform path-list separator);
//! the test skips when it is unset. Each pack is read through a wrapper that
//! supplies a synthetic `mod.json` and hides a legacy descriptor, so a pack
//! written before the kit loads unchanged. The spec is inferred: a directory
//! holding more than [`FAMILY_MIN`] JSON files becomes a lazy family of
//! opaque documents, every other JSON file outside the reserved directories
//! an eager document of inferred type, and everything else an asset.
//! Synthetic mods are generated against the composed state and chained with
//! `load_after`, so every patch applies. The report holds counts, byte sizes
//! and timings only: no names, paths or content from the packs.

use allocation_counter::measure;
use kit_diag::SourceMap;
use kit_pack::compose::{DocPatch, DocWire, Provenance, decode_doc, diff_doc};
use kit_pack::content::{ASSETS_DIR, ContentSpec, PATCHES_DIR};
use kit_pack::discovery::{OpenPack, open_pack};
use kit_pack::loader::{Content, LoadOptions, Reloaded, check, load};
use kit_pack::manifest::{GameExt, MANIFEST_FILE, PackId};
use kit_pack::node::Node;
use kit_pack::num::{FloatPolicy, FloatWidth};
use kit_pack::patch;
use kit_pack::schema::{patch_schema, value_schema};
use kit_pack::source::{DirectorySource, MemorySource, PackSource, RelPath, SourceError};
use kit_pack::testkit::generate::{Gen, Rng};
use kit_pack::testkit::infer::{infer, policy_for};
use kit_pack::ty::{DocSpec, Extras, Layout, PackSpec, Ty};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Fewest JSON files in one directory that make it a lazy family.
const FAMILY_MIN: usize = 33;
const MOD_COUNTS: [usize; 4] = [0, 1, 5, 20];
const RUNS: usize = 3;
const RELOADS: usize = 10;
const LEGACY_DESCRIPTOR: &str = "pack.json";

/// A synthetic mod: its id and its `(path, bytes)` files.
type SynthMod = (String, Vec<(String, Vec<u8>)>);

#[derive(Debug, Default, serde::Deserialize)]
struct Bench;

impl GameExt for Bench {
    const NAMESPACE: &'static str = "bench";
}

fn manifest(id: &str, kind: &str, after: Option<&str>) -> Vec<u8> {
    let mut m =
        json!({"schema_version": 1, "id": id, "name": id, "version": "1.0.0", "kind": kind});
    if let Some(after) = after {
        m["load_after"] = json!([after]);
    }
    serde_json::to_vec(&m).expect("manifest")
}

/// A pack directory seen with a synthetic `mod.json` and no legacy
/// descriptor.
struct Wrapped {
    inner: DirectorySource,
    manifest: Vec<u8>,
}

impl PackSource for Wrapped {
    fn label(&self) -> &str {
        "root"
    }

    fn list(&self) -> Result<Vec<RelPath>, SourceError> {
        let mut files: Vec<RelPath> = self
            .inner
            .list()?
            .into_iter()
            .filter(|p| p.as_str() != MANIFEST_FILE && p.as_str() != LEGACY_DESCRIPTOR)
            .collect();
        files.push(RelPath::parse(MANIFEST_FILE).expect("path"));
        files.sort();
        Ok(files)
    }

    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
        if path.as_str() == MANIFEST_FILE {
            Ok(self.manifest.clone())
        } else {
            self.inner.read(path)
        }
    }
}

/// The inferred layout of one pack.
struct Inferred {
    spec: ContentSpec,
    eager: Vec<(String, DocSpec, Value)>,
    families: usize,
    members: Vec<RelPath>,
    json_files: usize,
    files: usize,
    eager_bytes: u64,
    member_bytes: u64,
    asset_bytes: u64,
}

fn reserved(path: &RelPath) -> bool {
    matches!(path.segments().next(), Some(ASSETS_DIR | PATCHES_DIR))
}

fn infer_layout(src: &Wrapped) -> Inferred {
    let files = src.list().expect("lists");
    let json: Vec<&RelPath> = files
        .iter()
        .filter(|p| p.extension() == Some("json") && p.as_str() != MANIFEST_FILE && !reserved(p))
        .collect();
    let mut per_dir: BTreeMap<&str, usize> = BTreeMap::new();
    for p in &json {
        *per_dir.entry(p.parent()).or_default() += 1;
    }
    let mut family_dirs: Vec<&str> = Vec::new();
    for (dir, n) in &per_dir {
        let nested = family_dirs
            .iter()
            .any(|f| dir.starts_with(&format!("{f}/")));
        if *n >= FAMILY_MIN && !dir.is_empty() && !nested {
            family_dirs.push(dir);
        }
    }
    let in_family = |p: &RelPath| {
        family_dirs
            .iter()
            .any(|f| p.as_str().starts_with(&format!("{f}/")))
    };
    let size = |p: &RelPath| src.read(p).map_or(0, |b| b.len() as u64);
    let mut pack = PackSpec::default();
    let mut eager = Vec::new();
    let mut builder_files = Vec::new();
    let (mut eager_bytes, mut member_bytes) = (0, 0);
    let mut members = Vec::new();
    for p in &json {
        if in_family(p) {
            member_bytes += size(p);
            members.push((*p).clone());
            continue;
        }
        let bytes = src.read(p).expect("reads");
        eager_bytes += bytes.len() as u64;
        let value: Value = serde_json::from_slice(&bytes).expect("real packs are JSON");
        let floats = policy_for(&[&value]);
        let typed = DocSpec {
            root: infer(&[&value], floats),
            floats,
            layout: Layout::File,
            extras: Extras::Refuse,
        };
        let doc = if decode_doc(&typed, &DocWire::File(value.clone())).is_ok() {
            typed
        } else {
            DocSpec {
                root: Ty::Any,
                ..typed
            }
        };
        pack.docs.insert(p.as_str().to_owned(), doc.clone());
        eager.push((p.as_str().to_owned(), doc, value));
        builder_files.push(p.as_str().to_owned());
    }
    let opaque = DocSpec {
        root: Ty::Any,
        floats: FloatPolicy::Allow {
            width: FloatWidth::F64,
        },
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    for dir in &family_dirs {
        pack.docs.insert((*dir).to_owned(), opaque.clone());
    }
    let mut builder = ContentSpec::builder(pack);
    for f in &builder_files {
        builder = builder.file(f, f);
    }
    for dir in &family_dirs {
        builder = builder.each_file(dir, dir, "json").lazy(dir);
    }
    let asset_bytes = files
        .iter()
        .filter(|p| p.as_str() != MANIFEST_FILE && !json.contains(p))
        .map(size)
        .sum();
    Inferred {
        spec: builder.build().expect("inferred spec is valid"),
        eager,
        families: family_dirs.len(),
        members,
        json_files: json.len(),
        files: files.len() - 1,
        eager_bytes,
        member_bytes,
        asset_bytes,
    }
}

/// `count` overlays, each patching one typed document against the state
/// the previous ones composed, chained with `load_after`.
fn synthetic_mods(layout: &Inferred, count: usize) -> Vec<SynthMod> {
    let mut typed: Vec<&(String, DocSpec, Value)> = layout
        .eager
        .iter()
        .filter(|(_, d, _)| d.root != Ty::Any)
        .collect();
    if typed.is_empty() {
        typed = layout.eager.iter().collect();
    }
    let mut state: BTreeMap<&str, Node> = typed
        .iter()
        .map(|(n, d, v)| {
            (
                n.as_str(),
                decode_doc(d, &DocWire::File(v.clone())).expect("decodes"),
            )
        })
        .collect();
    let caps = BTreeSet::new();
    let mut mods = Vec::new();
    for i in 0..count {
        let id = format!("bench-{i:02}");
        let mut files = Vec::new();
        for attempt in 0..typed.len() * 4 {
            let (name, doc, _) = typed[(i * 7 + attempt) % typed.len()];
            let mut generator = Gen {
                rng: Rng::new((i * 1000 + attempt) as u64 + 1),
                floats: doc.floats,
                caps: &caps,
            };
            let base = &state[name.as_str()];
            let edited = generator.mutate(&doc.root, base);
            if let Ok(Some(DocPatch::File(p))) = diff_doc(doc, base, &edited, &caps) {
                let wire = serde_json::to_vec(&patch::to_json(&doc.root, &p)).expect("json");
                files.push((format!("{PATCHES_DIR}/{name}"), wire));
                state.insert(name.as_str(), edited);
                break;
            }
        }
        assert!(!files.is_empty(), "a mutation found for mod {i}");
        mods.push((id, files));
    }
    mods
}

fn mod_source(id: &str, after: Option<&str>, files: &[(String, Vec<u8>)]) -> MemorySource {
    let mut src = MemorySource::new(id).with(MANIFEST_FILE, manifest(id, "overlay", after));
    for (path, bytes) in files {
        src.insert(path, bytes.clone());
    }
    src
}

fn open_all(root: &Path, mods: &[SynthMod], sources: &mut SourceMap) -> Vec<OpenPack<Bench>> {
    let wrapped = Wrapped {
        inner: DirectorySource::new(root),
        manifest: manifest("root", "base", None),
    };
    let mut packs = vec![open_pack(Arc::new(wrapped), sources).expect("root opens")];
    let mut previous: Option<&str> = None;
    for (id, files) in mods {
        packs.push(
            open_pack(Arc::new(mod_source(id, previous, files)), sources).expect("mod opens"),
        );
        previous = Some(id);
    }
    packs
}

fn mount(
    root: &Path,
    layout: &Inferred,
    mods: &[SynthMod],
    options: &LoadOptions,
) -> (Content, SourceMap) {
    let mut sources = SourceMap::new();
    let packs = open_all(root, mods, &mut sources);
    let refs: Vec<_> = packs.iter().collect();
    let content = load(&layout.spec, &refs, options, &mut sources).unwrap_or_else(|r| {
        panic!(
            "loads: {} error(s), first {:?}",
            r.errors.len(),
            r.errors[0].kind
        )
    });
    (content, sources)
}

fn median(mut runs: Vec<Duration>) -> Duration {
    runs.sort();
    runs[runs.len() / 2]
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1000.0)
}

fn mib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

fn bench(label: &str, root: &Path) {
    let layout = infer_layout(&Wrapped {
        inner: DirectorySource::new(root),
        manifest: manifest("root", "base", None),
    });
    println!("\n### {label}\n");
    println!(
        "{} files; {} JSON outside reserved directories: {} eager documents ({} MiB), \
         {} lazy famil{} of {} documents ({} MiB); {} MiB of assets.\n",
        layout.files,
        layout.json_files,
        layout.eager.len(),
        mib(layout.eager_bytes),
        layout.families,
        if layout.families == 1 { "y" } else { "ies" },
        layout.members.len(),
        mib(layout.member_bytes),
        mib(layout.asset_bytes),
    );
    let all_mods = synthetic_mods(&layout, MOD_COUNTS[MOD_COUNTS.len() - 1]);
    let options = LoadOptions::default();

    println!(
        "| Mods | Cold open + `load` (median of {RUNS}, ms) | Files parsed | Lazy documents parsed |"
    );
    println!("|---:|---:|---:|---:|");
    for n in MOD_COUNTS {
        let mods = &all_mods[..n];
        let mut runs = Vec::new();
        let mut parsed = (0, 0);
        for _ in 0..RUNS {
            let start = Instant::now();
            let (content, sources) = mount(root, &layout, mods, &options);
            runs.push(start.elapsed());
            let counts = sources.parse_counts();
            let lazy: usize = layout
                .members
                .iter()
                .map(|m| {
                    counts
                        .get(&("root".to_owned(), m.as_str().to_owned()))
                        .copied()
                        .unwrap_or(0)
                })
                .sum();
            assert_eq!(lazy, 0, "no lazy document is parsed at mount");
            assert!(counts.values().all(|c| *c == 1), "every file parsed once");
            parsed = (counts.len(), lazy);
            drop(content);
        }
        println!(
            "| {n} | {} | {} | {} |",
            ms(median(runs)),
            parsed.0,
            parsed.1
        );
    }

    let (mut content, mut sources) = mount(root, &layout, &[], &options);
    if let Some(first) = layout.members.first() {
        let start = Instant::now();
        content.doc(first.as_str(), &mut sources).expect("composes");
        println!(
            "\nFirst lazy document on request: {} ms.",
            ms(start.elapsed())
        );
        let mut sources = SourceMap::new();
        let packs = open_all(root, &[], &mut sources);
        let refs: Vec<_> = packs.iter().collect();
        let start = Instant::now();
        let report = check(&layout.spec, &refs, &options, &mut sources);
        assert!(report.errors.is_empty(), "check passes");
        println!(
            "`check` (mount plus every lazy document, offline validator): {} ms.",
            ms(start.elapsed())
        );
    }

    let (on, off): (Vec<Duration>, Vec<Duration>) = (0..RUNS)
        .map(|_| {
            let time = |provenance| {
                let options = LoadOptions {
                    provenance,
                    ..LoadOptions::default()
                };
                let start = Instant::now();
                mount(root, &layout, &all_mods[..5], &options);
                start.elapsed()
            };
            (time(Provenance::On), time(Provenance::Off))
        })
        .unzip();
    let allocs = |provenance| {
        let options = LoadOptions {
            provenance,
            ..LoadOptions::default()
        };
        measure(|| drop(mount(root, &layout, &all_mods[..5], &options)))
    };
    let (a_on, a_off) = (allocs(Provenance::On), allocs(Provenance::Off));
    println!(
        "\nProvenance with 5 mods: {} ms on, {} ms off; {} allocations ({} MiB) on, {} ({} MiB) off.",
        ms(median(on)),
        ms(median(off)),
        a_on.count_total,
        mib(a_on.bytes_total),
        a_off.count_total,
        mib(a_off.bytes_total),
    );

    reload_turnaround(root, &layout, &all_mods[0]);
    schema_equivalence(&layout, &all_mods);
}

fn reload_turnaround(root: &Path, layout: &Inferred, first: &SynthMod) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (id, files) = first;
    std::fs::write(
        dir.path().join(MANIFEST_FILE),
        manifest(id, "overlay", None),
    )
    .expect("write");
    for (path, bytes) in files {
        let at = dir.path().join(path);
        std::fs::create_dir_all(at.parent().expect("parent")).expect("mkdir");
        std::fs::write(at, bytes).expect("write");
    }
    let mut sources = SourceMap::new();
    let wrapped = Wrapped {
        inner: DirectorySource::new(root),
        manifest: manifest("root", "base", None),
    };
    let base = open_pack::<Bench>(Arc::new(wrapped), &mut sources).expect("root opens");
    let overlay = open_pack::<Bench>(Arc::new(DirectorySource::new(dir.path())), &mut sources)
        .expect("mod opens");
    let mut content = load(
        &layout.spec,
        &[&base, &overlay],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let (path, patched) = &files[0];
    let rel = RelPath::parse(path).expect("path");
    let pack = PackId::new(id).expect("id");
    let mut runs = Vec::new();
    for i in 0..RELOADS {
        let bytes: &[u8] = if i % 2 == 0 { b"{}" } else { patched };
        std::fs::write(dir.path().join(path), bytes).expect("write");
        let start = Instant::now();
        let reloaded = content.reload(&pack, &rel, &mut sources).expect("reloads");
        runs.push(start.elapsed());
        assert!(matches!(reloaded, Reloaded::Recomposed(_)));
    }
    println!(
        "Hot reload of one patched document (median of {RELOADS}): {} ms.",
        ms(median(runs))
    );
}

fn schema_equivalence(layout: &Inferred, mods: &[SynthMod]) {
    let caps = BTreeSet::new();
    let start = Instant::now();
    let (mut documents, mut patches) = (0, 0);
    for (name, doc, value) in &layout.eager {
        let schema = value_schema(doc);
        let validator = jsonschema::draft202012::new(&schema).expect("value schema compiles");
        assert!(
            validator.is_valid(value),
            "the schema accepts what the loader accepted"
        );
        documents += 1;
        let patch_validator =
            jsonschema::draft202012::new(&patch_schema(doc, &caps)).expect("patch schema compiles");
        let target = format!("{PATCHES_DIR}/{name}");
        for (_, files) in mods {
            for (path, bytes) in files.iter().filter(|(p, _)| *p == target) {
                let wire: Value = serde_json::from_slice(bytes).expect("json");
                assert!(
                    patch_validator.is_valid(&wire),
                    "{path}: schema accepts a loaded patch"
                );
                patches += 1;
            }
        }
    }
    println!(
        "Schema equivalence: {documents} documents and {patches} patches accepted by their \
         generated schemas, as by the loader; {} ms.",
        ms(start.elapsed())
    );
}

#[test]
#[ignore = "local benchmark on real packs; set KIT_BENCH_PACKS"]
fn real_packs() {
    let Some(list) = std::env::var_os("KIT_BENCH_PACKS") else {
        println!("KIT_BENCH_PACKS is unset; skipping");
        return;
    };
    let packs: Vec<PathBuf> = std::env::split_paths(&list).collect();
    for (i, root) in packs.iter().enumerate() {
        bench(&format!("Pack {}", i + 1), root);
    }
}
