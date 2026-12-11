//! A small synthetic game for loader tests: an item table (with bundles of
//! other items), a merged
//! dialogue directory with a line shorthand, and a lazy family of maps with
//! a palette-shift shorthand, an optional chest item, flags and a table of
//! spawn points. Every name and value is invented.
#![allow(dead_code)]

use kit_diag::SourceMap;
use kit_pack::codec::{CodecCx, CodecError, ShorthandCodec};
use kit_pack::content::{ContentSpec, ContentSpecBuilder, Site};
use kit_pack::discovery::{OpenPack, open_pack};
use kit_pack::key::KeyTy;
use kit_pack::manifest::{GameExt, PackKind};
use kit_pack::num::FloatPolicy;
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The test game's manifest extension.
#[derive(Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct TestExt {
    #[serde(default)]
    pub new_start: bool,
}

impl GameExt for TestExt {
    const NAMESPACE: &'static str = "testgame";
    /// A new start on the base root is the vanilla game's own.
    fn affects_saves(&self, kind: PackKind) -> bool {
        self.new_start && kind != PackKind::Base
    }
    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {"new_start": {"type": "boolean"}},
            "additionalProperties": false,
        })
    }
}

/// `say: "a|b"` writes `text: ["a", "b"]`.
pub struct Lines;

impl ShorthandCodec for Lines {
    fn name(&self) -> &'static str {
        "lines"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["say"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["text"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let say = shorthand["say"].as_str().ok_or("`say` must be a string")?;
        let mut out = base.clone();
        out["text"] = json!(say.split('|').collect::<Vec<_>>());
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        let mut rest = edited.clone();
        rest["text"] = base["text"].clone();
        if rest != *base {
            return None;
        }
        let lines: Vec<&str> = edited["text"]
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<_>>()?;
        Some(Map::from_iter([("say".to_owned(), json!(lines.join("|")))]))
    }
}

/// `shift: n` adds `n` to `palette`; it also misbehaves on request, to
/// prove expansions outside `writes()` are refused.
pub struct Shift;

impl ShorthandCodec for Shift {
    fn name(&self) -> &'static str {
        "shift"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["shift"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["palette"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let shift = shorthand["shift"]
            .as_i64()
            .ok_or("`shift` must be an integer")?;
        let mut out = base.clone();
        let palette = base["palette"].as_i64().unwrap_or(0) + shift;
        out["palette"] = json!(palette);
        if shift == 13 {
            out["name"] = json!("cursed");
        }
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
}

fn int(min: i64, max: i64) -> Ty {
    Ty::Int { min, max }
}

fn item_ref() -> Ty {
    Ty::Ref {
        table: "items".into(),
        key: KeyTy::int(3),
    }
}

pub fn pack_spec() -> PackSpec {
    let items = TableSpec {
        name: Some("items".into()),
        key: KeyTy::int(3),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![
            (
                "name",
                FieldDef::req(Ty::Str {
                    max_chars: 16,
                    charset: None,
                }),
            ),
            ("price", FieldDef::req(int(0, 9999))),
            ("sprite", FieldDef::opt(int(0, 99)).read_only()),
            ("upgrade", FieldDef::opt(item_ref())),
            ("bundle", FieldDef::opt(Ty::Set(Box::new(item_ref())))),
        ]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let dialogue = TableSpec {
        name: Some("dialogue".into()),
        key: KeyTy::str(24),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![
            (
                "speaker",
                FieldDef::req(Ty::Str {
                    max_chars: 16,
                    charset: None,
                }),
            ),
            ("gift", FieldDef::opt(item_ref())),
            (
                "text",
                FieldDef::req(Ty::List {
                    item: Box::new(Ty::Str {
                        max_chars: 40,
                        charset: None,
                    }),
                    max_items: 8,
                }),
            ),
        ]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let spawns = TableSpec {
        name: None,
        key: KeyTy::str(8),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "x",
            FieldDef::req(int(0, 99)),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let map = StructTy::of(vec![
        (
            "name",
            FieldDef::req(Ty::Str {
                max_chars: 16,
                charset: None,
            }),
        ),
        ("spawns", FieldDef::opt(Ty::Table(Box::new(spawns)))),
        ("palette", FieldDef::req(int(0, 255))),
        ("chest", FieldDef::opt(item_ref())),
        (
            "flags",
            FieldDef::opt(Ty::Set(Box::new(Ty::Str {
                max_chars: 8,
                charset: None,
            }))),
        ),
        (
            "tiles",
            FieldDef::req(Ty::Grid {
                cell: Box::new(int(0, 15)),
                max_dim: 16,
            }),
        ),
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
                "items".into(),
                doc(Ty::Table(Box::new(items)), Layout::File),
            ),
            (
                "dialogue".into(),
                doc(Ty::Table(Box::new(dialogue)), Layout::Dir),
            ),
            ("maps".into(), doc(Ty::Struct(map), Layout::File)),
        ]),
        budgets: Vec::new(),
    }
}

/// The test game's layout, before options a test adds.
pub fn builder() -> ContentSpecBuilder {
    ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .lazy("maps")
        .codec(Site::Rows("dialogue".into()), Lines)
        .codec(Site::Root("maps".into()), Shift)
        .extra_dir("scripts")
}

/// The test game's layout: the map family is closed.
pub fn content_spec() -> ContentSpec {
    builder().build().expect("valid content spec")
}

/// The same layout with the map family open to new members.
pub fn open_content_spec() -> ContentSpec {
    builder()
        .open_family("maps")
        .build()
        .expect("valid content spec")
}

pub fn manifest(id: &str, kind: &str, extra: Value) -> Vec<u8> {
    let mut m = json!({
        "schema_version": 1, "id": id, "name": id, "version": "1.0.0", "kind": kind
    });
    if let (Value::Object(m), Value::Object(e)) = (&mut m, extra) {
        m.extend(e);
    }
    serde_json::to_vec_pretty(&m).expect("manifest")
}

pub fn root_source() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with(
            "data/items.json",
            r#"[
  {"id": 1, "name": "Herb", "price": 10, "sprite": 3},
  {"id": 2, "name": "Rope", "price": 4, "bundle": [3]},
  {"id": 3, "name": "Kit", "price": 20, "upgrade": 1}
]"#,
        )
        .with(
            "data/dialogue/town.json",
            r#"{"hello": {"speaker": "guard", "text": ["Halt."]}}"#,
        )
        .with(
            "data/dialogue/inn.json",
            "{\n  \"rest\": {\"speaker\": \"keeper\", \"text\": [\"Sleep?\"], \"gift\": 1}\n}",
        )
        .with(
            "maps/field.json",
            r#"{"name": "field", "palette": 2, "tiles": [[0, 1], [1, 0]]}"#,
        )
        .with(
            "maps/cave.json",
            r#"{"name": "cave", "palette": 7, "tiles": [[3]]}"#,
        )
        .with("art/hero.png", b"not really a png".to_vec())
}

pub fn overlay(id: &str, extra: Value, files: &[(&str, &str)]) -> MemorySource {
    let mut src = MemorySource::new(id).with("mod.json", manifest(id, "overlay", extra));
    for (path, body) in files {
        src.insert(path, body.as_bytes().to_vec());
    }
    src
}

pub fn open(src: MemorySource, sources: &mut SourceMap) -> OpenPack<TestExt> {
    open_pack(Arc::new(src), sources).expect("pack opens")
}
