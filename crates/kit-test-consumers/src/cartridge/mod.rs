//! A console port: data extracted into dense, position-keyed tables, text
//! stored as control-coded parts, maps loaded one file at a time, and a
//! build manifest the extractor writes and no mod may edit.

pub mod codecs;
pub mod settings;

use codecs::{DialogueCodec, PaletteCodec};
use kit_pack::content::{ContentSpec, Site};
use kit_pack::key::KeyTy;
use kit_pack::manifest::{GameExt, PackKind};
use kit_pack::num::FloatPolicy;
use kit_pack::saves::{AssetPattern, PresentationPolicy};
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The game's `mod.json` block (`"cartridge": { ... }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CartridgeExt {
    /// Map a new game starts on; a pack that moves the start changes what
    /// a save means.
    #[serde(default)]
    pub start_map: Option<String>,
}

impl GameExt for CartridgeExt {
    const NAMESPACE: &'static str = "cartridge";

    /// The base pack's start map is the vanilla game's own start.
    fn affects_saves(&self, kind: PackKind) -> bool {
        self.start_map.is_some() && kind != PackKind::Base
    }
}

/// One item row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    /// Display name.
    pub name: String,
    /// Shop price.
    pub price: u32,
    /// Item class.
    pub kind: String,
}

/// Item classes.
pub const ITEM_KINDS: [&str; 3] = ["tool", "weapon", "armor"];

/// Control parts a dialogue line may hold.
pub const CONTROLS: [&str; 3] = ["face", "pause", "break"];

fn int(min: i64, max: i64) -> Ty {
    Ty::Int { min, max }
}

fn str_ty(max_chars: u32) -> Ty {
    Ty::Str {
        max_chars,
        charset: None,
    }
}

fn list(item: Ty, max_items: u32) -> Ty {
    Ty::List {
        item: Box::new(item),
        max_items,
    }
}

fn dense(name: &str, row: StructTy, add: bool) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: Some(name.to_owned()),
        key: KeyTy::int(4),
        encoding: Encoding::KeyedArray {
            key_fields: Vec::new(),
            order: Order::Dense,
        },
        rows: Rows::Uniform(Ty::Struct(row)),
        add,
        delete: false,
        min_rows: 0,
        max_rows: None,
    }))
}

fn closed(values: &[&str]) -> Ty {
    Ty::Enum(values.iter().map(|v| (*v).to_owned()).collect())
}

/// The type model.
#[must_use]
pub fn pack_spec() -> PackSpec {
    let item = StructTy::of(vec![
        ("name", FieldDef::req(str_ty(12))),
        ("price", FieldDef::req(int(0, 65_535))),
        ("kind", FieldDef::req(closed(&ITEM_KINDS))),
    ]);
    let part = StructTy::of(vec![
        ("text", FieldDef::opt(str_ty(96))),
        ("op", FieldDef::opt(closed(&CONTROLS))),
        ("arg", FieldDef::opt(int(0, 255))),
    ]);
    let page = StructTy::of(vec![
        ("lines", FieldDef::req(list(str_ty(96), 4))),
        ("end", FieldDef::req(closed(&["wait", "end"]))),
    ]);
    let line = StructTy::of(vec![
        ("speaker", FieldDef::opt(str_ty(12))),
        ("parts", FieldDef::req(list(Ty::Struct(part), 64))),
        ("screens", FieldDef::req(list(Ty::Struct(page), 16))),
        ("text", FieldDef::req(str_ty(1024))),
    ]);
    let map = StructTy::of(vec![
        ("name", FieldDef::req(str_ty(24))),
        ("music", FieldDef::req(int(0, 255))),
        (
            "tiles",
            FieldDef::req(Ty::Grid {
                cell: Box::new(int(0, 255)),
                max_dim: 64,
            }),
        ),
        ("art_redirects", FieldDef::opt(Ty::Any)),
    ]);
    let build = StructTy::of(vec![
        ("source_digest", FieldDef::req(str_ty(40)).read_only()),
        ("tool", FieldDef::req(str_ty(32)).read_only()),
        ("title", FieldDef::req(str_ty(32))),
    ]);
    let doc = |root| DocSpec {
        root,
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    PackSpec {
        docs: BTreeMap::from([
            ("items".into(), doc(dense("items", item, true))),
            ("dialogue".into(), doc(dense("dialogue", line, false))),
            ("maps".into(), doc(Ty::Struct(map))),
            ("build".into(), doc(Ty::Struct(build))),
        ]),
        budgets: Vec::new(),
    }
}

/// Where each document lives and which shorthands apply.
///
/// # Panics
///
/// Never: the spec is fixed and covered by tests.
#[must_use]
pub fn content_spec() -> ContentSpec {
    ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .file("dialogue", "data/dialogue.json")
        .each_file("maps", "maps", "json")
        .lazy("maps")
        .file("build", "manifest.json")
        .codec(Site::Rows("dialogue".into()), DialogueCodec)
        .codec(Site::Root("maps".into()), PaletteCodec)
        .extra_dir("scripts")
        .build()
        .expect("the cartridge spec is valid")
}

/// Art that cannot change game state: map and sprite images.
pub const PRESENTATION: PresentationPolicy = PresentationPolicy {
    patterns: &[
        AssetPattern {
            dir: "maps",
            extensions: &["png"],
        },
        AssetPattern {
            dir: "sprites",
            extensions: &["png"],
        },
    ],
};
