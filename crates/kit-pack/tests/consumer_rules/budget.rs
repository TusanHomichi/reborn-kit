//! Budget diagnostics across composed documents, including hot reload.

use super::*;

/// A string's last writer and the layer which exhausted the budget
/// answer different questions. Check both the direct and the full load.
fn over_budget(
    max: u64,
    total: u64,
    overlays: Vec<MemorySource>,
    culprit: Option<&str>,
    file: &str,
) {
    let run = run(&budget_spec(max), &LoadOptions::default(), overlays);
    let load = run
        .result
        .expect_err("the composed strings exceed the budget");
    for report in [&load, &run.checked] {
        let observations = seen(report, &run.sources);
        let [(message, pack, at)] = observations.as_slice() else {
            panic!("{observations:?}")
        };
        assert_eq!(
            message,
            &format!("budget `text` needs {total} bytes, over its {max}")
        );
        assert_eq!(pack.as_deref(), culprit, "{observations:?}");
        assert!(
            at.as_ref().is_some_and(|at| at.starts_with(file)),
            "{observations:?}"
        );
    }
}

const TOWN_PATCH: &str = "patches/data/dialogue/town.json";
const ITEMS_PATCH: &str = "patches/data/items.json";

#[test]
fn a_budget_already_exceeded_by_the_root_never_blames_a_shorter_or_equal_replacement() {
    for name in ["A", "Axe", "Root"] {
        let document = json!({"2": {"name": name}}).to_string();
        let change = overlay("trim", json!({}), &[(ITEMS_PATCH, &document)]);
        over_budget(
            ROOT_TEXT - 4,
            ROOT_TEXT - 4 + name.len() as u64,
            vec![change],
            None,
            "root/data/",
        );
    }
}

#[test]
fn a_budget_counts_the_net_effect_of_each_layer_across_documents() {
    // Rename (+3), shorten one line (-4). Even the largest edited
    // string would be the wrong reason to blame this overlay.
    let trim = overlay(
        "trim",
        json!({}),
        &[
            (ITEMS_PATCH, r#"{"2":{"name":"Lantern"}}"#),
            (TOWN_PATCH, r#"{"hello":{"text":["!"]}}"#),
        ],
    );
    over_budget(ROOT_TEXT - 2, ROOT_TEXT - 1, vec![trim], None, "root/data/");
}

#[test]
fn a_budget_points_at_the_growth_even_after_a_later_reduction_of_the_same_value() {
    let grow = overlay(
        "grow",
        json!({}),
        &[(TOWN_PATCH, r#"{"hello":{"text":["Longer text."]}}"#)],
    );
    let trim = overlay(
        "trim",
        json!({"load_after":["grow"]}),
        &[(TOWN_PATCH, r#"{"hello":{"text":["Shorter."]}}"#)],
    );
    over_budget(
        ROOT_TEXT,
        ROOT_TEXT + 3,
        vec![grow, trim],
        Some("grow"),
        "grow/patches/data/dialogue/town.json:",
    );
}

#[test]
fn a_budget_attributes_a_new_overrun_after_a_recovery_to_the_crossing_edit() {
    // Root exceeds 28. A first change makes it fit. The second saves
    // one byte on the large line, but adds a two-byte overhead for the
    // new empty one, crossing the limit again.
    let fit = overlay(
        "fit",
        json!({}),
        &[(ITEMS_PATCH, r#"{"2":{"name":"Axe"}}"#)],
    );
    let again = overlay(
        "again",
        json!({}),
        &[(TOWN_PATCH, r#"{"hello":{"text":["Halt",""]}}"#)],
    );
    over_budget(
        ROOT_TEXT - 1,
        ROOT_TEXT,
        vec![fit, again],
        Some("again"),
        "again/patches/data/dialogue/town.json:1:26",
    );
}

#[test]
fn the_latest_writer_stays_visible_when_provenance_can_locate_the_overrun_earlier() {
    let patch = |id, name, extra| {
        overlay(
            id,
            extra,
            &[(ITEMS_PATCH, &json!({"2": {"name": name}}).to_string())],
        )
    };
    for provenance in [Provenance::On, Provenance::Off] {
        let options = LoadOptions {
            provenance,
            ..LoadOptions::default()
        };
        let run = run(
            &budget_spec(ROOT_TEXT),
            &options,
            vec![
                patch("first", "Longer", json!({})),
                patch("last", "Short", json!({"load_after":["first"]})),
            ],
        );
        let report = run.result.expect_err("over by one");
        let err = &report.errors[0];
        let KitPackErrorKind::Constraint(Violation::BudgetExceeded { contributors, .. }) =
            &*err.kind
        else {
            panic!("{err:?}")
        };
        let charged = contributors
            .iter()
            .find(|c| c.bytes == 6)
            .expect("five characters plus overhead");
        if provenance == Provenance::On {
            assert_eq!(charged.writer.as_deref(), Some("last"));
            assert_eq!(err.pack.as_ref().map(|p| p.as_str()), Some("first"));
        } else {
            assert!(contributors.iter().all(|c| c.writer.is_none()));
            assert!(err.pack.is_none());
        }
    }
}

#[test]
fn rejected_reload_restores_the_layers_used_to_diagnose_the_next_overrun() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let dialogue = tempfile::tempdir().unwrap();
    let items = tempfile::tempdir().unwrap();
    let mut mounted = |dir: &Path, id: &str, path: &str, patch: &str| {
        write_tree(dir, &overlay(id, json!({}), &[(path, patch)]));
        open_pack::<TestExt>(Arc::new(DirectorySource::new(dir)), &mut sources).unwrap()
    };
    let town = mounted(
        dialogue.path(),
        "town",
        TOWN_PATCH,
        r#"{"hello":{"text":["Hello"]}}"#,
    );
    let names = mounted(
        items.path(),
        "names",
        ITEMS_PATCH,
        r#"{"2":{"name":"Torch"}}"#,
    );
    let mut content = load(
        &budget_spec(ROOT_TEXT + 1),
        &[&root, &town, &names],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();
    // The failed edit to the later layer adds four bytes. Its delta
    // must not be used when the earlier one then adds three.
    for (pack, dir, path, edit) in [
        (
            &names,
            items.path(),
            ITEMS_PATCH,
            r#"{"2":{"name":"Lanterns"}}"#,
        ),
        (
            &town,
            dialogue.path(),
            TOWN_PATCH,
            r#"{"hello":{"text":["Welcome!"]}}"#,
        ),
    ] {
        fs::write(dir.join(path), edit).unwrap();
        let report = content
            .reload(
                &pack.manifest.id,
                &RelPath::parse(path).unwrap(),
                &mut sources,
            )
            .expect_err("overrun");
        assert_eq!(report.errors.len(), 1);
        assert_eq!(
            report.errors[0].pack.as_ref(),
            Some(&pack.manifest.id),
            "{report:?}"
        );
    }
}

#[test]
fn two_budgets_with_the_same_display_name_have_independent_blame() {
    let spec = spec_with(|pack| {
        for (table, field, limit) in [("items", "name", 11), ("dialogue", "text", 11)] {
            pack.budgets.push(Budget {
                name: "text".into(),
                parts: vec![BudgetPart::field(table, field, 0)],
                max_bytes: limit,
            });
        }
    });
    let names = overlay(
        "names",
        json!({}),
        &[(ITEMS_PATCH, r#"{"2":{"name":"Torch"}}"#)],
    );
    let speech = overlay(
        "speech",
        json!({}),
        &[(TOWN_PATCH, r#"{"hello":{"text":["Hello!"]}}"#)],
    );
    let run = run(&spec, &LoadOptions::default(), vec![names, speech]);
    let report = run.result.expect_err("both limits exceeded");
    assert_eq!(
        report
            .errors
            .iter()
            .map(|error| error.pack.as_ref().map(|p| p.as_str()))
            .collect::<Vec<_>>(),
        [Some("names"), Some("speech")]
    );
}

/// A dense table can give each slot a different row type. Both rows
/// store a label, although their other fields and string limits differ.
fn slots(remaining: Ty) -> TableSpec {
    use kit_pack::ty::{Order, SlotClass};
    let class = |slot, row| SlotClass {
        first: slot,
        last: slot,
        row,
    };
    let first = Ty::Struct(StructTy::of(vec![("label", FieldDef::req(str_ty(12)))]));
    TableSpec {
        name: Some("slots".into()),
        key: KeyTy::int(1),
        encoding: Encoding::KeyedArray {
            key_fields: vec![],
            order: Order::Dense,
        },
        rows: Rows::BySlot(vec![class(0, first), class(1, remaining)]),
        min_rows: 2,
        max_rows: Some(2),
        add: false,
        delete: false,
    }
}

fn slots_budget(nested: bool, last: Ty) -> PackSpec {
    let mut table = slots(last);
    if nested {
        let mut inner = table.clone();
        inner.name = None;
        table.rows = Rows::Uniform(Ty::Table(Box::new(inner)));
        table.min_rows = 1;
    }
    let mut pack = pack_spec();
    pack.docs.retain(|name, _| name == "items");
    *root_table(&mut pack, "items") = table;
    pack.budgets.push(Budget {
        name: "labels".into(),
        parts: vec![BudgetPart::field("slots", "label", 1)],
        max_bytes: 5,
    });
    pack
}

#[test]
fn a_common_field_counts_across_slot_classes_at_either_depth() {
    let last = Ty::Struct(StructTy::of(vec![
        ("label", FieldDef::req(Ty::Nullable(Box::new(str_ty(8))))),
        ("other", FieldDef::req(str_ty(24))),
    ]));
    for nested in [false, true] {
        let pack = slots_budget(nested, last.clone());
        let spec = ContentSpec::builder(pack)
            .file("items", "items.json")
            .build()
            .unwrap();
        let data = json!([{"label":"A"},{"label":"é","other":"unrelated"}]);
        let patch = json!({"1":{"label":"éé"}});
        let (data, patch) = if nested {
            (json!([data]), json!({"0":patch}))
        } else {
            (data, patch)
        };
        let mut sources = SourceMap::new();
        let root = open(
            MemorySource::new("root")
                .with("mod.json", manifest("base", "base", json!({})))
                .with("items.json", data.to_string()),
            &mut sources,
        );
        let change = open(
            overlay(
                "longer",
                json!({}),
                &[("patches/items.json", &patch.to_string())],
            ),
            &mut sources,
        );
        let opts = LoadOptions::default();
        load(&spec, &[&root], &opts, &mut sources)
            .expect("one byte + two bytes + two per-string charges");
        let layers = [&root, &change];
        let refusal = load(&spec, &layers, &opts, &mut sources).unwrap_err();
        for report in [refusal, check(&spec, &layers, &opts, &mut sources)] {
            let findings = seen(&report, &sources);
            let [(message, writer, at)] = findings.as_slice() else {
                panic!("{findings:?}")
            };
            assert_eq!(message, "budget `labels` needs 7 bytes, over its 5");
            assert_eq!(writer.as_deref(), Some("longer"));
            assert!(
                at.as_deref()
                    .unwrap()
                    .starts_with("longer/patches/items.json:"),
                "{findings:?}"
            );
        }
    }
}

#[test]
fn budget_paths_must_measure_strings_in_every_slot_class() {
    for nested in [false, true] {
        for row in [
            Ty::Struct(StructTy::of(vec![("elsewhere", FieldDef::req(str_ty(8)))])),
            Ty::Struct(StructTy::of(vec![("label", FieldDef::req(Ty::Bool))])),
            str_ty(12),
        ] {
            let error =
                validate_spec(&slots_budget(nested, row)).expect_err("missing or non-string leaf");
            assert_eq!(error.problem, SpecProblem::BadBudget);
            assert_eq!(error.at, ["labels", "slots", "label"]);
        }
    }
}
