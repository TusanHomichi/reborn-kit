//! End-to-end public-API proof combining `kit-pack` (`rules.json` + `Rule`
//! validation hook) with `kit-expr` (`FormulaCatalog`, `CompiledRuleTable`,
//! `EvalBudget`, and JSON Schemas).

use kit_diag::SourceMap;
use kit_expr::{
    CompileLimits, CompiledRuleTable, EvalBudget, FormulaCatalog, HostRegistry, NoHost, RuleEntry,
    Signature, Val, ValTy, eval, formula_overrides_schema, rule_table_schema,
};
use kit_pack::content::ContentSpec;
use kit_pack::discovery::{OpenPack, open_pack};
use kit_pack::error::Seg;
use kit_pack::key::{Key, KeyTy};
use kit_pack::loader::{Finding, LoadOptions, Rule, RuleCx, load};
use kit_pack::manifest::GameExt;
use kit_pack::node::Node;
use kit_pack::num::FloatPolicy;
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumerExt {}

impl GameExt for ConsumerExt {
    const NAMESPACE: &'static str = "consumer";
}

fn rules_content_spec() -> ContentSpec {
    let row_ty = Ty::Struct(StructTy::of(vec![(
        "expr",
        FieldDef::req(Ty::Str {
            max_chars: 16_384,
            charset: None,
        }),
    )]));
    let formulas_table = TableSpec {
        name: Some("formulas".to_owned()),
        key: KeyTy::str(64),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(row_ty),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let doc_root = Ty::Struct(StructTy::of(vec![(
        "formulas",
        FieldDef::req(Ty::Table(Box::new(formulas_table))),
    )]));
    let mut docs = BTreeMap::new();
    docs.insert(
        "rules".to_owned(),
        DocSpec {
            root: doc_root,
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    ContentSpec::builder(PackSpec {
        docs,
        budgets: Vec::new(),
    })
    .file("rules", "rules.json")
    .build()
    .expect("valid content spec")
}

fn game_formula_catalog() -> FormulaCatalog {
    let mut catalog = FormulaCatalog::new();
    catalog.register(
        "battle.damage",
        Signature::new(ValTy::Int)
            .param("atk", ValTy::Int)
            .param("def", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        "move.speed",
        Signature::new(ValTy::Int).param("rating", ValTy::Int),
        HostRegistry::new(),
    );
    catalog
}

fn extract_formulas(node: &Node) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Node::Struct(fields) = node else {
        return out;
    };
    let Some(Node::Table(table)) = fields.get("formulas") else {
        return out;
    };
    for (k, v) in &table.rows {
        let slot_id = k.to_string();
        if let Node::Struct(row) = v
            && let Some(Node::Prim(serde_json::Value::String(expr))) = row.get("expr")
        {
            out.insert(slot_id, expr.clone());
        }
    }
    out
}

fn open_mem_pack(
    id: &str,
    kind: &str,
    load_after: &[&str],
    files: &[(&str, &str)],
) -> OpenPack<ConsumerExt> {
    let manifest = if load_after.is_empty() {
        json!({
            "schema_version": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "kind": kind
        })
    } else {
        json!({
            "schema_version": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "kind": kind,
            "load_after": load_after
        })
    };
    let mut src = MemorySource::new(id);
    src.insert("mod.json", manifest.to_string().into_bytes());
    for (path, content) in files {
        src.insert(path, content.as_bytes().to_vec());
    }
    let mut sources = SourceMap::new();
    open_pack(Arc::new(src), &mut sources).expect("open memory pack")
}

#[derive(Debug)]
struct FormulaRule {
    catalog: FormulaCatalog,
}

impl Rule for FormulaRule {
    fn check(&self, cx: &RuleCx<'_>) -> Vec<Finding> {
        if cx.spec != "rules" {
            return Vec::new();
        }
        let overrides = extract_formulas(cx.node);
        let Err(errs) = self
            .catalog
            .compile_overrides(&overrides, &CompileLimits::default())
        else {
            return Vec::new();
        };
        errs.into_iter()
            .map(|err| {
                let slot = err.slot().to_owned();
                Finding {
                    at: vec![
                        Seg::Field("formulas".to_owned()),
                        Seg::Key(Key::str(&slot)),
                        Seg::Field("expr".to_owned()),
                    ],
                    message: err.to_string(),
                }
            })
            .collect()
    }
}

#[test]
fn pack_rules_doc_compiles_overrides_and_blames_broken_mod() {
    let content_spec = rules_content_spec();
    let catalog = game_formula_catalog();

    // Base pack provides vanilla formulas; overlay overrides battle.damage.
    let base = open_mem_pack(
        "base",
        "base",
        &[],
        &[(
            "rules.json",
            r#"{"formulas": {"battle.damage": {"expr": "max(1, atk - def)"}}}"#,
        )],
    );
    let mod_good = open_mem_pack(
        "hard-mode",
        "overlay",
        &[],
        &[(
            "patches/rules.json",
            r#"{"formulas": {"battle.damage": {"expr": "max(1, atk * 2 - def)"}}}"#,
        )],
    );

    let mut sources = SourceMap::new();
    let mut opts = LoadOptions::default();
    opts.rules.push(Arc::new(FormulaRule {
        catalog: catalog.clone(),
    }));

    let mut mounted = load(&content_spec, &[&base, &mod_good], &opts, &mut sources)
        .expect("valid formula override mounts cleanly");
    let overrides = extract_formulas(mounted.doc("rules", &mut sources).expect("rules doc"));
    let overrides_validator =
        jsonschema::validator_for(&formula_overrides_schema(&catalog)).expect("valid schema");
    assert!(
        overrides_validator.is_valid(&serde_json::to_value(&overrides).expect("serialize map")),
        "mounted override map must satisfy formula_overrides_schema"
    );
    let compiled = catalog
        .compile_overrides(&overrides, &CompileLimits::default())
        .expect("compile overrides");

    let dmg = eval(
        compiled.get("battle.damage").expect("overridden"),
        &[Val::Int(20), Val::Int(5)],
        EvalBudget::default(),
    )
    .expect("eval");
    assert_eq!(dmg, Val::Int(35));
    // Unoverridden slot stays None so game uses native Rust default.
    assert!(compiled.get("move.speed").is_none());

    // Broken overlay is rejected at mount time with blame pointing at the mod.
    let mod_bad = open_mem_pack(
        "bad-formula",
        "overlay",
        &["hard-mode"],
        &[(
            "patches/rules.json",
            r#"{"formulas": {"battle.damage": {"expr": "atk + def_typo"}}}"#,
        )],
    );
    let mut sources2 = SourceMap::new();
    let err = load(
        &content_spec,
        &[&base, &mod_good, &mod_bad],
        &opts,
        &mut sources2,
    )
    .expect_err("broken formula must fail mount");
    let msg = format!("{err:?}");
    assert!(msg.contains("def_typo"), "unexpected error: {msg}");
    assert!(
        msg.contains("bad-formula"),
        "expected blame on bad-formula: {msg}"
    );
}

#[test]
fn rule_table_and_catalog_schemas_work_together() {
    let catalog = game_formula_catalog();
    let overrides_schema = formula_overrides_schema(&catalog);
    assert_eq!(overrides_schema["additionalProperties"], json!(false));
    assert!(overrides_schema["properties"]["battle.damage"].is_object());

    let table_validator =
        jsonschema::validator_for(&rule_table_schema()).expect("valid table schema");
    let table_json = json!([
        { "id": "fallback", "priority": 0, "value": "\"run\"" },
        { "id": "hail_mary", "priority": 100, "when": "yards_to_go >= 15", "value": "\"deep_pass\"" }
    ]);
    assert!(table_validator.is_valid(&table_json));

    let entries: Vec<RuleEntry> = serde_json::from_value(table_json).expect("parse rule entries");
    let sig = Signature::new(ValTy::Str).param("yards_to_go", ValTy::Int);
    let table = CompiledRuleTable::compile(
        &entries,
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("compile rule table");

    let (id, val) = table
        .eval_first(&[Val::Int(18)], &mut NoHost, EvalBudget::default())
        .expect("eval")
        .expect("matched");
    assert_eq!(id, Some("hail_mary"));
    assert_eq!(val, Val::Str("deep_pass".to_owned()));
}
