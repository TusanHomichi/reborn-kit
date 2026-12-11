//! A game authored as JSON from the start: string ids, factions referenced
//! by characters and characters by dialogue (checked after every pack
//! applies), dialogue split across files merged into one table, maps
//! loaded one file at a time (mods may add new ones), and one [`mount`]
//! that both the game and the offline checker call.

pub mod settings;

use kit_diag::SourceMap;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::{DiscoveryEntry, IgnoredReason, OpenPack, ScanPath, discover};
use kit_pack::key::KeyTy;
use kit_pack::loader::{Content, LoadOptions, load};
use kit_pack::manifest::GameExt;
use kit_pack::num::FloatPolicy;
use kit_pack::report::Report;
use kit_pack::resolver::{
    Candidate, ModInfo, PlanStatus, ResolveInput, ResolvedPlan, Strategy, resolve,
};
use kit_pack::source::ContainerFormat;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use kit_settings::ModSettings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The game's `mod.json` block (`"native": { ... }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeExt {
    /// Setting era the pack targets (informational).
    #[serde(default)]
    pub era: Option<String>,
}

impl GameExt for NativeExt {
    const NAMESPACE: &'static str = "native";
}

/// One character row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Npc {
    /// Display name.
    pub name: String,
    /// Faction id.
    pub faction: String,
}

const ID: u8 = 32;

fn str_ty(max_chars: u32) -> Ty {
    Ty::Str {
        max_chars,
        charset: None,
    }
}

fn reference(table: &str) -> Ty {
    Ty::Ref {
        table: table.to_owned(),
        key: KeyTy::str(ID),
    }
}

fn by_id(name: &str, row: StructTy) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: Some(name.to_owned()),
        key: KeyTy::str(ID),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Struct(row)),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }))
}

/// The type model.
#[must_use]
pub fn pack_spec() -> PackSpec {
    let faction = StructTy::of(vec![
        ("name", FieldDef::req(str_ty(24))),
        (
            "hostile",
            FieldDef::opt(Ty::Bool).with_default(false.into()),
        ),
    ]);
    let npc = StructTy::of(vec![
        ("name", FieldDef::req(str_ty(24))),
        ("faction", FieldDef::req(reference("factions"))),
    ]);
    let line = StructTy::of(vec![
        ("speaker", FieldDef::req(reference("npcs"))),
        ("text", FieldDef::req(str_ty(400))),
    ]);
    let map = StructTy::of(vec![
        ("name", FieldDef::req(str_ty(32))),
        (
            "tiles",
            FieldDef::req(Ty::Grid {
                cell: Box::new(Ty::Int { min: 0, max: 4095 }),
                max_dim: 256,
            }),
        ),
        ("objects", FieldDef::opt(Ty::Any)),
    ]);
    let doc = |root, layout| DocSpec {
        root,
        floats: FloatPolicy::Disallow,
        layout,
        extras: Extras::Refuse,
    };
    PackSpec {
        docs: BTreeMap::from([
            (
                "factions".into(),
                doc(by_id("factions", faction), Layout::File),
            ),
            ("npcs".into(), doc(by_id("npcs", npc), Layout::Dir)),
            ("dialogue".into(), doc(by_id("dialogue", line), Layout::Dir)),
            ("maps".into(), doc(Ty::Struct(map), Layout::File)),
        ]),
        budgets: Vec::new(),
    }
}

/// Where each document lives.
///
/// # Panics
///
/// Never: the spec is fixed and covered by tests.
#[must_use]
pub fn content_spec() -> ContentSpec {
    ContentSpec::builder(pack_spec())
        .file("factions", "data/factions.json")
        .merged_dir("npcs", "data/npcs", "json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .lazy("maps")
        .open_family("maps")
        .build()
        .expect("the native spec is valid")
}

/// What [`mount`] found and loaded.
#[derive(Debug)]
pub struct Mounted {
    /// The resolver's plan (rows, problems, suggestion).
    pub plan: ResolvedPlan,
    /// The loaded content, when the plan was ready and every pack loaded.
    pub content: Option<Content>,
    /// Every load error, when the plan was ready and a pack failed.
    pub report: Option<Report>,
    /// Scanned entries that are not packs at all.
    pub ignored: Vec<(String, IgnoredReason)>,
}

/// Discovers every place in `places` (`mods/` and the settings' extra
/// packs, [`settings::NativeSettings::scan_paths`]), resolves the player's
/// `mods` against every root the game ships (`roots`, the default first:
/// the player's root override picks another), and loads the plan. The
/// game's mount and the offline checker are this one function, so they
/// cannot disagree. Every failure, a place that cannot be read included,
/// is a row of the plan or an error of the report.
pub fn mount(
    spec: &ContentSpec,
    roots: &[&OpenPack<NativeExt>],
    places: &[ScanPath],
    containers: &[&dyn ContainerFormat],
    mods: &ModSettings,
    sources: &mut SourceMap,
) -> Mounted {
    let mut packs = Vec::new();
    let mut candidates = Vec::new();
    let mut ignored = Vec::new();
    for entry in discover::<NativeExt>(places, containers, sources) {
        match entry {
            DiscoveryEntry::Pack(pack) => {
                candidates.push(Candidate::Valid(ModInfo::of(&pack)));
                packs.push(pack);
            }
            DiscoveryEntry::Invalid { label, id, error } => candidates.push(Candidate::Invalid {
                source: label,
                id,
                error,
            }),
            DiscoveryEntry::Ignored { label, reason } => ignored.push((label, reason)),
        }
    }
    let root_infos: Vec<ModInfo> = roots.iter().map(|r| ModInfo::of(r)).collect();
    let plan = resolve(
        &ResolveInput {
            roots: &root_infos,
            default_root: mods.root.as_ref().or(root_infos.first().map(|r| &r.id)),
            candidates: &candidates,
            entries: &mods.entries,
        },
        Strategy::MinimalDisplacement,
    );
    let (mut content, mut report) = (None, None);
    if plan.status == PlanStatus::Ready {
        let ordered: Vec<&OpenPack<NativeExt>> = plan
            .load_order
            .iter()
            .map(|id| {
                roots
                    .iter()
                    .copied()
                    .chain(&packs)
                    .find(|p| p.manifest.id == *id)
                    .expect("the plan names discovered packs only")
            })
            .collect();
        match load(spec, &ordered, &LoadOptions::default(), sources) {
            Ok(c) => content = Some(c),
            Err(r) => report = Some(r),
        }
    }
    Mounted {
        plan,
        content,
        report,
        ignored,
    }
}
