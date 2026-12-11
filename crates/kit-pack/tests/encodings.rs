//! One table abstraction, three wire encodings: the same patch text gives the
//! same logical result whether the table is a keyed array, a map object, or
//! a merged directory.

mod common;

use common::*;
use kit_pack::compose::{DocWire, ModInput, Provenance, compose, decode_doc, encode_doc};
use kit_pack::diff::diff;
use kit_pack::error::PatchErrorKind;
use kit_pack::key::{Key, KeyTy};
use kit_pack::node::Node;
use kit_pack::patch::to_json;
use kit_pack::ty::{DocSpec, Encoding, Extras, Layout, Order, PackSpec, Rows, TableSpec, Ty};
use proptest::prelude::*;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn row() -> Ty {
    monster_row(lenient())
}

fn table_ty(encoding: Encoding) -> TableSpec {
    TableSpec {
        name: None,
        key: KeyTy::str(16),
        encoding,
        rows: Rows::Uniform(row()),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }
}

fn one_doc(encoding: Encoding, layout: Layout) -> PackSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "t".to_owned(),
        DocSpec {
            root: Ty::Table(Box::new(table_ty(encoding))),
            floats: lenient(),
            layout,
            extras: Extras::Refuse,
        },
    );
    PackSpec {
        docs,
        budgets: vec![],
    }
}

/// Writes the same logical rows in each encoding.
fn wires(rows: &BTreeMap<Key, Node>) -> [(PackSpec, DocWire); 3] {
    let ty = row();
    let enc = |n: &Node| kit_pack::wire::encode(&ty, n);
    let array: Vec<Value> = rows
        .iter()
        .map(|(k, n)| {
            let mut v = enc(n);
            v["id"] = k.to_json();
            v
        })
        .collect();
    let object: Map<String, Value> = rows.iter().map(|(k, n)| (k.name(), enc(n))).collect();
    let mut files: BTreeMap<String, Value> = DIR_FILES
        .iter()
        .map(|f| ((*f).to_owned(), json!({})))
        .collect();
    for (i, (k, n)) in rows.iter().enumerate() {
        files.get_mut(DIR_FILES[i % DIR_FILES.len()]).unwrap()[k.name()] = enc(n);
    }
    [
        (
            one_doc(keyed("id", Order::Stable), Layout::File),
            DocWire::File(Value::Array(array)),
        ),
        (
            one_doc(Encoding::MapObject, Layout::File),
            DocWire::File(Value::Object(object)),
        ),
        (
            one_doc(Encoding::MapObject, Layout::Dir),
            DocWire::Dir(files),
        ),
    ]
}

fn rows_of(n: &Node) -> &BTreeMap<Key, Node> {
    match n {
        Node::Table(t) => &t.rows,
        _ => panic!("not a table"),
    }
}

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn same_patch_same_result_in_every_encoding(seed: u64) {
        let c = caps(false);
        let mut g = seeded(seed, lenient(), &c);
        let t_map = table_ty(Encoding::MapObject);
        let base = g.table(&t_map, false, &[]);
        let edited = g.mutate_table(&t_map, &base);
        let ty = Ty::Table(Box::new(t_map.clone()));
        let p = diff(&ty, &Node::Table(base.clone()), &Node::Table(edited.clone()), &c).expect("diff");
        let patch = p.map_or_else(|| json!({}), |p| to_json(&ty, &p));
        for (spec, wire) in wires(&base.rows) {
            let doc = &spec.docs["t"];
            let base_node = decode_doc(doc, &wire).expect("decode");
            prop_assert_eq!(rows_of(&base_node), &base.rows);
            let patches = match doc.layout {
                Layout::File => DocWire::File(patch.clone()),
                Layout::Dir => DocWire::Dir(BTreeMap::from([("mod.json".to_owned(), patch.clone())])),
            };
            let m = ModInput { id: "m".into(), depends: vec![], requires: vec![], patches: BTreeMap::from([("t".to_owned(), patches)]) };
            let base_pack = kit_pack::compose::Pack { docs: BTreeMap::from([("t".to_owned(), base_node)]) };
            let out = compose(&spec, &base_pack, &[m], &c, Provenance::On).expect("compose");
            prop_assert_eq!(rows_of(&out.pack.docs["t"]), &edited.rows, "{:?}", doc.layout);
            let rewire = encode_doc(doc, &out.pack.docs["t"]);
            let again = decode_doc(doc, &rewire).expect("redecode");
            prop_assert_eq!(rows_of(&again), &edited.rows);
        }
    }
}

fn dialogue_files() -> BTreeMap<String, Value> {
    BTreeMap::from([
        (
            "intro.json".to_owned(),
            json!({"intro.hello": {"speaker": "Guide", "lines": ["Hi."]}, "intro.bye": {"speaker": "Guide", "lines": ["Bye."]}}),
        ),
        (
            "town.json".to_owned(),
            json!({"town.gate": {"speaker": "Guard", "lines": ["Halt."], "portrait": 4}}),
        ),
    ])
}

#[test]
fn merged_directory_keeps_each_record_in_its_file() {
    let spec = spec(lenient());
    let mut wire = BTreeMap::new();
    wire.insert("dialogue".to_owned(), DocWire::Dir(dialogue_files()));
    let base = kit_pack::compose::decode_pack(&spec, &wire).expect("decode");
    let m = ModInput {
        id: "m".into(),
        depends: vec![],
        requires: vec![],
        patches: BTreeMap::from([(
            "dialogue".to_owned(),
            DocWire::Dir(BTreeMap::from([
                (
                    "zz_mod.json".to_owned(),
                    json!({"intro.hello": {"lines": ["Hello!"]}, "$add": {"mod.extra": {"speaker": "Bard", "lines": ["La."]}}}),
                ),
                ("zz_more.json".to_owned(), json!({"$delete": ["town.gate"]})),
            ])),
        )]),
    };
    let r = compose(&spec, &base, &[m], &caps(false), Provenance::On).expect("compose");
    let DocWire::Dir(files) = encode_doc(&spec.docs["dialogue"], &r.pack.docs["dialogue"]) else {
        panic!()
    };
    assert_eq!(
        files["intro.json"]["intro.hello"]["lines"],
        json!(["Hello!"]),
        "edit stays in its base file"
    );
    assert_eq!(
        files["zz_mod.json"]["mod.extra"]["speaker"],
        json!("Bard"),
        "addition lands in the patch file"
    );
    assert_eq!(files["town.json"], json!({}), "the emptied file is kept");
    let mut dup = dialogue_files();
    dup.insert(
        "zz.json".to_owned(),
        json!({"intro.bye": {"speaker": "X", "lines": []}}),
    );
    let err = decode_doc(&spec.docs["dialogue"], &DocWire::Dir(dup)).unwrap_err();
    assert_eq!(
        err.kind,
        PatchErrorKind::DuplicateKeyAcrossFiles("zz.json".into())
    );
}

#[test]
fn composite_keys_spell_one_way_in_names_and_values() {
    let spec = spec(lenient());
    let base = pack_of(
        &spec,
        vec![("squads", json!({"north:1": {"player_name": "A"}}))],
    );
    let ok = file_mod(
        "a",
        &[],
        vec![(
            "squads",
            json!({"north:1": {"face": 3}, "$add": {"south:12": {"player_name": "B"}}}),
        )],
    );
    let r = run(&spec, &base, &[ok]).unwrap();
    assert_eq!(
        doc_value(&spec, &r, "squads")["south:12"]["player_name"],
        json!("B")
    );
    for bad in ["north", "north:01", "North:1", "north:1:2", "north: 1"] {
        let m = file_mod("a", &[], vec![("squads", json!({ bad: {"face": 1} }))]);
        assert!(
            matches!(
                kind_of(run(&spec, &base, &[m])),
                PatchErrorKind::InvalidKey(_)
            ),
            "{bad}"
        );
    }
}

/// The generated packs hold one-file documents only, so the merged
/// directory's own diff path is checked here: edits, deletions and
/// additions spread over two files survive the wire and parse back (each
/// key in one file, as the patch parser requires), and a row that changed
/// files is refused rather than written as a delete in one file and an add
/// in another.
#[test]
fn merged_directory_diffs_round_trip_and_refuse_a_moved_row() {
    use kit_pack::apply::{ApplyCx, History};
    use kit_pack::compose::{apply_doc, diff_doc, doc_patch_to_wire, parse_doc_patch};
    use kit_pack::error::SegRef;
    use kit_pack::provenance::Off;
    let row = strukt(vec![("hp", kit_pack::ty::FieldDef::req(int(0, 99)))]);
    let doc = DocSpec {
        root: table(
            None,
            KeyTy::str(16),
            Encoding::MapObject,
            Rows::Uniform(row),
            true,
            true,
        ),
        floats: lenient(),
        layout: Layout::Dir,
        extras: Extras::Refuse,
    };
    let dir = |a: Value, b: Value| {
        let wire = DocWire::Dir(BTreeMap::from([("a.json".into(), a), ("b.json".into(), b)]));
        decode_doc(&doc, &wire).expect("decodes")
    };
    let base = dir(
        json!({"k1": {"hp": 1}, "k2": {"hp": 2}}),
        json!({"k3": {"hp": 3}}),
    );
    let edited = dir(
        json!({"k1": {"hp": 5}}),
        json!({"k3": {"hp": 3}, "k4": {"hp": 4}}),
    );
    let caps = std::collections::BTreeSet::new();
    let patch = diff_doc(&doc, &base, &edited, &caps)
        .expect("diff")
        .expect("a change");
    let wire = doc_patch_to_wire(&doc, &patch);
    let parsed = parse_doc_patch(&doc, &wire, &caps).expect("parses");
    assert_eq!(parsed, patch);
    let mut out = base.clone();
    let mut history = History::default();
    let mut conflicts = Vec::new();
    let mut cx = ApplyCx {
        mod_ix: 0,
        caps: &caps,
        home: None,
        history: &mut history,
        rec: &mut Off,
        conflicts: &mut conflicts,
        path: vec![SegRef::Doc("t")],
    };
    apply_doc(&doc, &mut out, &parsed, &mut cx).expect("applies");
    assert_eq!(out, edited);
    let moved = dir(
        json!({"k2": {"hp": 2}}),
        json!({"k1": {"hp": 1}, "k3": {"hp": 3}}),
    );
    let err = diff_doc(&doc, &base, &moved, &caps).expect_err("moved");
    assert_eq!(err.kind, PatchErrorKind::HomeMoved);
}
