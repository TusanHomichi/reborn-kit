//! A synthetic game with codecs at nested sites: a quest book whose trees
//! (an id-keyed array) hold entries (a map-object table) and steps (an
//! id-keyed array), a lazy open family of rooms with a table of notes, and
//! a merged directory of scenes whose rows hold a table of cues. Every
//! name and value is invented.
#![allow(dead_code)]

use kit_pack::codec::{CodecCx, CodecError, ShorthandCodec};
use kit_pack::content::{ContentSpec, ContentSpecBuilder, Site, SiteStep};
use kit_pack::key::KeyTy;
use kit_pack::num::FloatPolicy;
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt;

use crate::support::manifest;

/// Why [`Say`] refused its shorthand.
#[derive(Debug, PartialEq, Eq)]
pub enum SayError {
    /// `say` is not a non-empty string.
    NotLines,
}

impl fmt::Display for SayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("`say` must be a non-empty string of `|`-separated lines")
    }
}

impl std::error::Error for SayError {}

fn lines(shorthand: &Map<String, Value>, key: &str) -> Result<Vec<String>, CodecError> {
    match shorthand.get(key).and_then(Value::as_str) {
        Some(s) if !s.is_empty() => Ok(s.split('|').map(str::to_owned).collect()),
        _ => Err(Box::new(SayError::NotLines)),
    }
}

/// `say: "a|b"` writes `text: ["a", "b"]`, on edits and on added rows. A
/// few magic values misbehave on purpose when adding, to prove the kit's
/// checks: `!speaker` rewrites a plain member, `!drop` drops one,
/// `!invent` adds an undeclared one, `!long` writes too many lines and
/// `!scalar` expands to a string.
pub struct Say;

impl ShorthandCodec for Say {
    fn name(&self) -> &'static str {
        "say"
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
        let mut out = base.clone();
        out["text"] = json!(lines(shorthand, "say")?);
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        let mut rest = edited.clone();
        rest["text"] = base["text"].clone();
        if rest != *base {
            return None;
        }
        let text: Vec<&str> = edited["text"]
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<_>>()?;
        Some(Map::from_iter([("say".to_owned(), json!(text.join("|")))]))
    }
    fn expand_new(
        &self,
        _: &CodecCx<'_>,
        shorthand: &Map<String, Value>,
        plain: &Map<String, Value>,
    ) -> Option<Result<Value, CodecError>> {
        let text = match lines(shorthand, "say") {
            Ok(text) => text,
            Err(e) => return Some(Err(e)),
        };
        let mut row = plain.clone();
        match text[0].as_str() {
            "!speaker" => {
                row.insert("speaker".into(), json!("someone else"));
            }
            "!drop" => {
                row.remove("face");
            }
            "!invent" => {
                row.insert("face".into(), json!(1));
            }
            "!scalar" => return Some(Ok(json!("lines"))),
            "!long" => {
                row.insert("text".into(), json!(["1", "2", "3", "4", "5"]));
                return Some(Ok(Value::Object(row)));
            }
            _ => {}
        }
        row.insert("text".into(), json!(text));
        Some(Ok(Value::Object(row)))
    }
    fn patch_key_schemas(&self) -> Vec<(&'static str, Value)> {
        vec![("say", json!({"type": "string", "minLength": 1}))]
    }
}

/// The schema [`Say`] offers for an added entry or note: the row's plain
/// members beside `say`, never `text`.
pub fn say_entry_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "say": {"type": "string", "minLength": 1},
            "speaker": {"type": "string", "maxLength": 16},
            "face": {"type": "integer", "minimum": 0, "maximum": 9},
        },
        "required": ["say", "speaker"],
        "additionalProperties": false,
    })
}

/// [`Say`] for entries, offering [`say_entry_schema`] for added rows.
pub struct SayEntry;

impl ShorthandCodec for SayEntry {
    fn name(&self) -> &'static str {
        Say.name()
    }
    fn keys(&self) -> &'static [&'static str] {
        Say.keys()
    }
    fn writes(&self) -> &'static [&'static str] {
        Say.writes()
    }
    fn expand(
        &self,
        cx: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        Say.expand(cx, base, shorthand)
    }
    fn encode(&self, cx: &CodecCx<'_>, base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        Say.encode(cx, base, edited)
    }
    fn expand_new(
        &self,
        cx: &CodecCx<'_>,
        shorthand: &Map<String, Value>,
        plain: &Map<String, Value>,
    ) -> Option<Result<Value, CodecError>> {
        Say.expand_new(cx, shorthand, plain)
    }
    fn patch_key_schemas(&self) -> Vec<(&'static str, Value)> {
        Say.patch_key_schemas()
    }
    fn add_row_schema(&self) -> Option<Value> {
        Some(say_entry_schema())
    }
}

/// `shout: "a|b"` writes `text: ["A", "B"]` on edits only. It also writes
/// `text`, so it refuses `say` beside it, which its patch constraint says.
pub struct Shout;

impl ShorthandCodec for Shout {
    fn name(&self) -> &'static str {
        "shout"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["shout"]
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
        let mut out = base.clone();
        let loud: Vec<String> = lines(shorthand, "shout")?
            .iter()
            .map(|l| l.to_uppercase())
            .collect();
        out["text"] = json!(loud);
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
    fn patch_key_schemas(&self) -> Vec<(&'static str, Value)> {
        vec![("shout", json!({"type": "string", "minLength": 1}))]
    }
    fn patch_constraints(&self) -> Option<Value> {
        Some(json!({"not": {"required": ["say", "shout"]}}))
    }
}

/// `mood: "calm" | "glad" | "grim"` writes `face`, on edits and added rows.
pub struct Mood;

fn face(shorthand: &Map<String, Value>) -> Result<i64, CodecError> {
    match shorthand.get("mood").and_then(Value::as_str) {
        Some("calm") => Ok(0),
        Some("glad") => Ok(1),
        Some("grim") => Ok(2),
        _ => Err("unknown mood".into()),
    }
}

impl ShorthandCodec for Mood {
    fn name(&self) -> &'static str {
        "mood"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["mood"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["face"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let mut out = base.clone();
        out["face"] = json!(face(shorthand)?);
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
    fn expand_new(
        &self,
        _: &CodecCx<'_>,
        shorthand: &Map<String, Value>,
        plain: &Map<String, Value>,
    ) -> Option<Result<Value, CodecError>> {
        Some(face(shorthand).map(|f| {
            let mut row = plain.clone();
            row.insert("face".into(), json!(f));
            Value::Object(row)
        }))
    }
    fn patch_key_schemas(&self) -> Vec<(&'static str, Value)> {
        vec![("mood", json!({"enum": ["calm", "glad", "grim"]}))]
    }
}

/// A codec that only declares keys and writes, for spec checks.
pub struct Fixed(pub &'static [&'static str], pub &'static [&'static str]);

impl ShorthandCodec for Fixed {
    fn name(&self) -> &'static str {
        "fixed"
    }
    fn keys(&self) -> &'static [&'static str] {
        self.0
    }
    fn writes(&self) -> &'static [&'static str] {
        self.1
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        _: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        Ok(base.clone())
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
}

pub fn str_ty(max_chars: u32) -> Ty {
    Ty::Str {
        max_chars,
        charset: None,
    }
}

fn text() -> FieldDef {
    FieldDef::req(Ty::List {
        item: Box::new(str_ty(40)),
        max_items: 4,
    })
}

fn table(key: KeyTy, encoding: Encoding, row: Vec<(&str, FieldDef)>) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: None,
        key,
        encoding,
        rows: Rows::Uniform(Ty::Struct(StructTy::of(row))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }))
}

fn by_id() -> Encoding {
    Encoding::KeyedArray {
        key_fields: vec!["id".into()],
        order: Order::Stable,
    }
}

/// A spoken line: who says it, what, and an optional face.
fn line() -> Vec<(&'static str, FieldDef)> {
    vec![
        ("speaker", FieldDef::req(str_ty(16))),
        ("text", text()),
        ("face", FieldDef::opt(Ty::Int { min: 0, max: 9 })),
    ]
}

pub fn pack_spec() -> PackSpec {
    let entries = table(KeyTy::str(16), Encoding::MapObject, line());
    let steps = table(
        KeyTy::int(2),
        by_id(),
        vec![("cue", FieldDef::req(str_ty(8))), ("text", text())],
    );
    let trees = table(
        KeyTy::int(3),
        by_id(),
        vec![
            ("label", FieldDef::req(str_ty(16))),
            ("entries", FieldDef::req(entries)),
            ("steps", FieldDef::req(steps)),
        ],
    );
    let quests = Ty::Struct(StructTy::of(vec![
        ("title", FieldDef::req(str_ty(16))),
        ("trees", FieldDef::req(trees)),
    ]));
    let rooms = Ty::Struct(StructTy::of(vec![
        ("name", FieldDef::req(str_ty(16))),
        (
            "notes",
            FieldDef::opt(table(KeyTy::str(8), Encoding::MapObject, line())),
        ),
    ]));
    let scenes = table(
        KeyTy::str(16),
        Encoding::MapObject,
        vec![(
            "cues",
            FieldDef::req(table(KeyTy::str(8), Encoding::MapObject, line())),
        )],
    );
    let doc = |root, layout| DocSpec {
        root,
        floats: FloatPolicy::Disallow,
        layout,
        extras: Extras::Refuse,
    };
    PackSpec {
        docs: BTreeMap::from([
            ("quests".into(), doc(quests, Layout::File)),
            ("rooms".into(), doc(rooms, Layout::File)),
            ("scenes".into(), doc(scenes, Layout::Dir)),
        ]),
        budgets: Vec::new(),
    }
}

/// A site path from its steps: names are fields, `*` is a table's rows.
pub fn path(steps: &str) -> Vec<SiteStep> {
    steps
        .split('/')
        .map(|s| match s {
            "*" => SiteStep::Row,
            f => SiteStep::Field(f.to_owned()),
        })
        .collect()
}

pub fn nested(doc: &str, steps: &str) -> Site {
    Site::NestedRows {
        doc: doc.to_owned(),
        path: path(steps),
    }
}

/// The layout without codecs.
pub fn plain_builder() -> ContentSpecBuilder {
    ContentSpec::builder(pack_spec())
        .file("quests", "data/quests.json")
        .each_file("rooms", "rooms", "json")
        .open_family("rooms")
        .lazy("rooms")
        .merged_dir("scenes", "data/scenes", "json")
}

/// The layout with every codec bound.
pub fn content_spec() -> ContentSpec {
    plain_builder()
        .codec(nested("quests", "trees/*/entries"), SayEntry)
        .codec(nested("quests", "trees/*/entries"), Shout)
        .codec(nested("quests", "trees/*/entries"), Mood)
        .codec(nested("quests", "trees/*/steps"), Say)
        .codec(nested("rooms", "notes"), SayEntry)
        .codec(nested("scenes", "*/cues"), Say)
        .build()
        .expect("valid content spec")
}

pub fn root_source() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with(
            "data/quests.json",
            r#"{
  "title": "Main",
  "trees": [
    {"id": 1, "label": "intro",
     "entries": {"greet": {"speaker": "guard", "text": ["Halt."]}},
     "steps": [{"id": 1, "cue": "start", "text": ["Go."]}]},
    {"id": 2, "label": "outro", "entries": {}, "steps": []}
  ]
}"#,
        )
        .with(
            "rooms/hall.json",
            r#"{"name": "hall", "notes": {"sign": {"speaker": "board", "text": ["Closed."]}}}"#,
        )
        .with(
            "data/scenes/one.json",
            r#"{"dawn": {"cues": {"a": {"speaker": "bird", "text": ["Tweet."]}}}}"#,
        )
}
