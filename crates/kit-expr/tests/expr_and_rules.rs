//! Integration and property tests for `kit-expr` proving bit-exact hardware
//! formulas across all three game shapes, rule tables, formula catalogs,
//! budgets, diagnostics, and determinism.

use kit_expr::{
    CompileErrorKind, CompileLimits, CompiledRuleTable, EvalBudget, EvalError, FormulaCatalog,
    HostEnv, HostRegistry, NoHost, RuleEntry, Signature, Val, ValTy, compile, eval, eval_with_host,
};
use proptest::prelude::*;
use std::collections::BTreeMap;

struct SliceRng<'a> {
    draws: &'a [u16],
    pos: usize,
}

impl HostEnv for SliceRng<'_> {
    fn call(&mut self, index: usize, args: &[Val]) -> Result<Val, String> {
        assert_eq!(index, 0);
        let mask = args[0].as_int().ok_or("mask must be int")? as u16;
        let roll = self.draws[self.pos] & mask;
        self.pos += 1;
        Ok(Val::Int(i64::from(roll)))
    }
}

/// Verifies PSIV's exact 16-bit wrapping damage formula (16 RNG draws masked
/// to 0..7, wrapping 16-bit multiplies, logical `lsr.w` shifts, signed `i16`
/// result, and `1..=999` clamp) produces bit-identical output to the retail
/// reference cases!
#[test]
fn psiv_bit_exact_16bit_damage_formula_matches_worked_examples() {
    let mut hosts = HostRegistry::new();
    hosts.register("rng_draw", vec![ValTy::Int], ValTy::Int, 2);

    let sig = Signature::new(ValTy::Int)
        .param("attack", ValTy::Int)
        .param("defence", ValTy::Int)
        .param("element_factor", ValTy::Int)
        .param("bonus", ValTy::Int);

    let src = r#"
        let s = sum(16, rng_draw(7));
        let t0 = shr_u16(u16(u16(s + 8) * attack), 6);
        let t1 = u16(u16(t0 + attack) + u16(bonus + bonus));
        let t2 = shr_u16(u16(t1 * element_factor), 2);
        let raw = i16(u16(t2 - defence));
        clamp(raw, 1, 999)
    "#;

    let prog = compile(src, &sig, &hosts, &CompileLimits::default()).unwrap();

    // Mean roll (S = 56): attack 18, defence 0, element 2, bonus 0 -> 18.
    let mut draws_mean = [0u16; 16];
    for slot in draws_mean.iter_mut().take(8) {
        *slot = 7;
    }
    let mut rng = SliceRng {
        draws: &draws_mean,
        pos: 0,
    };
    let dmg = eval_with_host(
        &prog,
        &[Val::Int(18), Val::Int(0), Val::Int(2), Val::Int(0)],
        &mut rng,
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(dmg, Val::Int(18));
    assert_eq!(rng.pos, 16, "always consumes all 16 RNG draws");

    // Minimum roll (S = 0): attack 14, defence 10, element 2, bonus 0 -> raw -3 -> clamped to 1.
    let draws_min = [0u16; 16];
    let mut rng_min = SliceRng {
        draws: &draws_min,
        pos: 0,
    };
    let dmg_min = eval_with_host(
        &prog,
        &[Val::Int(14), Val::Int(10), Val::Int(2), Val::Int(0)],
        &mut rng_min,
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(dmg_min, Val::Int(1));

    // Maximum roll (S = 112): attack 18, defence 0, element 2, bonus 0 -> 25.
    let draws_max = [7u16; 16];
    let mut rng_max = SliceRng {
        draws: &draws_max,
        pos: 0,
    };
    let dmg_max = eval_with_host(
        &prog,
        &[Val::Int(18), Val::Int(0), Val::Int(2), Val::Int(0)],
        &mut rng_max,
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(dmg_max, Val::Int(25));
}

/// Verifies Pendulum's SNES 256-scale physical attack formula AND Audible's
/// fixed-point rating-to-speed / lookup curve via `FormulaCatalog`.
#[test]
fn formula_catalog_runs_pendulum_and_audible_formulas_with_clean_diagnostics() {
    let mut catalog = FormulaCatalog::new();
    catalog.register(
        "battle.physical_damage",
        Signature::new(ValTy::Int)
            .param("power", ValTy::Int)
            .param("defense", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        "field.rating_to_speed_milli",
        Signature::new(ValTy::Int).param("rating", ValTy::Int),
        HostRegistry::new(),
    );

    let mut overrides = BTreeMap::new();
    overrides.insert(
        "battle.physical_damage".to_owned(),
        "max(1, ((power * 3) * (256 - min(defense, 255))) >> 8)".to_owned(),
    );
    overrides.insert(
        "field.rating_to_speed_milli".to_owned(),
        "lerp_table(rating, 6, 100, 50, 137, 100, 180)".to_owned(),
    );

    let compiled = catalog
        .compile_overrides(&overrides, &CompileLimits::default())
        .unwrap();
    assert_eq!(compiled.len(), 2);

    // Pendulum physical attack: power 40, defense 128 -> ((120 * 128) >> 8) = 60.
    let p_dmg = eval(
        compiled.get("battle.physical_damage").unwrap(),
        &[Val::Int(40), Val::Int(128)],
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(p_dmg, Val::Int(60));

    // Audible piecewise speed interpolation.
    let spd_mid = eval(
        compiled.get("field.rating_to_speed_milli").unwrap(),
        &[Val::Int(75)],
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(spd_mid, Val::Int(158)); // 137 + (43 * 25) / 50 = 137 + 21 = 158

    // Unknown slot gives closest-match suggestion.
    let mut bad = BTreeMap::new();
    bad.insert("battle.physical_damge".to_owned(), "1".to_owned());
    let errs = catalog
        .compile_overrides(&bad, &CompileLimits::default())
        .unwrap_err();
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("battle.physical_damage"));
}

#[test]
fn rule_table_evaluates_by_descending_priority_and_short_circuits() {
    let sig = Signature::new(ValTy::Str)
        .param("down", ValTy::Int)
        .param("yards_to_go", ValTy::Int)
        .param("field_pos", ValTy::Int);

    let entries = vec![
        RuleEntry {
            id: Some("default_run".to_owned()),
            priority: 0,
            when: None,
            value: r#""run_inside""#.to_owned(),
        },
        RuleEntry {
            id: Some("long_third_down".to_owned()),
            priority: 10,
            when: Some("down == 3 && yards_to_go >= 7".to_owned()),
            value: r#""pass_deep""#.to_owned(),
        },
        RuleEntry {
            id: Some("fourth_down_punt".to_owned()),
            priority: 20,
            when: Some("down == 4 && field_pos < 65".to_owned()),
            value: r#""punt""#.to_owned(),
        },
    ];

    let table = CompiledRuleTable::compile(
        &entries,
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();

    let (id, choice) = table
        .eval_first(
            &[Val::Int(3), Val::Int(10), Val::Int(40)],
            &mut NoHost,
            EvalBudget::default(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(id, Some("long_third_down"));
    assert_eq!(choice, Val::Str("pass_deep".to_owned()));

    let (id2, choice2) = table
        .eval_first(
            &[Val::Int(4), Val::Int(10), Val::Int(35)],
            &mut NoHost,
            EvalBudget::default(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(id2, Some("fourth_down_punt"));
    assert_eq!(choice2, Val::Str("punt".to_owned()));
}

#[test]
fn compile_and_runtime_errors_fail_closed_with_suggestions_and_budgets() {
    let sig = Signature::new(ValTy::Int).param("power", ValTy::Int);
    let hosts = HostRegistry::new();
    let limits = CompileLimits::default();

    // Floating-point literal rejected.
    assert!(matches!(
        compile("power * 1.5", &sig, &hosts, &limits)
            .unwrap_err()
            .kind,
        CompileErrorKind::Lex(_)
    ));

    // Typo in variable suggests closest parameter.
    let err = compile("powr + 1", &sig, &hosts, &limits).unwrap_err();
    assert!(matches!(
        err.kind,
        CompileErrorKind::UnknownVar {
            suggestion: Some(ref s),
            ..
        } if s == "power"
    ));

    // Short-circuit `&&` avoids division by zero when guarded!
    let guard_sig = Signature::new(ValTy::Bool).param("d", ValTy::Int);
    let guarded = compile("d != 0 && (100 / d) > 5", &guard_sig, &hosts, &limits).unwrap();
    assert_eq!(
        eval(&guarded, &[Val::Int(0)], EvalBudget::default()).unwrap(),
        Val::Bool(false)
    );

    // Budget exhaustion fails deterministically.
    let big_sum = compile("sum(32, power + 1)", &sig, &hosts, &limits).unwrap();
    assert!(matches!(
        eval(
            &big_sum,
            &[Val::Int(1)],
            EvalBudget {
                max_steps: 10,
                max_stack: 32
            }
        ),
        Err(EvalError::BudgetExhausted { limit: 10 })
    ));

    // Division by zero & invalid clamp bounds fail cleanly.
    let div0 = compile("power / 0", &sig, &hosts, &limits).unwrap();
    assert_eq!(
        eval(&div0, &[Val::Int(10)], EvalBudget::default()),
        Err(EvalError::DivisionByZero)
    );
    let bad_clamp = compile("clamp(power, 10, 5)", &sig, &hosts, &limits).unwrap();
    assert_eq!(
        eval(&bad_clamp, &[Val::Int(7)], EvalBudget::default()),
        Err(EvalError::InvalidClampBounds { lo: 10, hi: 5 })
    );
}

proptest! {
    #[test]
    fn compiled_expression_evaluation_is_pure_deterministic_and_never_panics(
        a in -1000i64..=1000,
        b in -1000i64..=1000,
    ) {
        let sig = Signature::new(ValTy::Int)
            .param("a", ValTy::Int)
            .param("b", ValTy::Int);
        let prog = compile(
            "let x = add_sat(a, b); div_or(mul_div(x, 3, 2), b, clamp(a, -50, 50))",
            &sig,
            &HostRegistry::new(),
            &CompileLimits::default(),
        ).unwrap();
        let r1 = eval(&prog, &[Val::Int(a), Val::Int(b)], EvalBudget::default());
        let r2 = eval(&prog, &[Val::Int(a), Val::Int(b)], EvalBudget::default());
        prop_assert_eq!(r1, r2);
    }

    #[test]
    fn arbitrary_source_strings_never_panic_parser_or_compiler(src in ".{0,128}") {
        let sig = Signature::new(ValTy::Int).param("x", ValTy::Int);
        let _ = compile(&src, &sig, &HostRegistry::new(), &CompileLimits::default());
    }
}

#[test]
fn rule_table_shares_single_step_budget_across_all_rules() {
    let sig = Signature::new(ValTy::Int).param("x", ValTy::Int);
    let entries: Vec<RuleEntry> = (0..10)
        .map(|i| RuleEntry {
            id: Some(format!("r{i}")),
            priority: 10 - i,
            when: Some(format!("x == {i}")),
            value: format!("{i}"),
        })
        .collect();
    let table = CompiledRuleTable::compile(
        &entries,
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("compile");

    // Matching the 10th rule checks all 10 predicates (~30+ steps) and exceeds a
    // tight 10-step total budget even though each individual rule takes only 3 steps.
    let err = table
        .eval_first(
            &[Val::Int(9)],
            &mut NoHost,
            EvalBudget {
                max_steps: 10,
                max_stack: 32,
            },
        )
        .expect_err("shared step budget must trigger");
    assert!(matches!(err, EvalError::BudgetExhausted { limit: 10 }));
}

#[test]
fn else_if_chain_respects_ast_depth_limit() {
    let sig = Signature::new(ValTy::Int).param("x", ValTy::Int);
    let src =
        "if x == 1 { 1 } else if x == 2 { 2 } else if x == 3 { 3 } else if x == 4 { 4 } else { 5 }";
    let limits = CompileLimits {
        max_ast_depth: 4,
        ..CompileLimits::default()
    };
    let err =
        compile(src, &sig, &HostRegistry::new(), &limits).expect_err("must reject deep else-if");
    assert!(matches!(err.kind, CompileErrorKind::LimitExceeded { .. }));
}

#[test]
fn schemas_validate_valid_and_reject_invalid_payloads() {
    let entry_validator =
        jsonschema::validator_for(&kit_expr::rule_entry_schema()).expect("valid rule_entry_schema");
    assert!(entry_validator.is_valid(&serde_json::json!({
        "id": "r1",
        "priority": 10,
        "when": "x > 0",
        "value": "x"
    })));
    assert!(!entry_validator.is_valid(&serde_json::json!({
        "when": "x > 0"
    })));
    assert!(!entry_validator.is_valid(&serde_json::json!({
        "value": "x",
        "extra": 1
    })));

    let table_validator =
        jsonschema::validator_for(&kit_expr::rule_table_schema()).expect("valid rule_table_schema");
    assert!(table_validator.is_valid(&serde_json::json!([
        { "value": "1" },
        { "id": "a", "priority": -5, "when": "true", "value": "2" }
    ])));
    assert!(!table_validator.is_valid(&serde_json::json!({ "value": "1" })));

    let mut catalog = FormulaCatalog::new();
    catalog.register(
        "battle.damage",
        Signature::new(ValTy::Int).param("atk", ValTy::Int),
        HostRegistry::new(),
    );
    let overrides_validator =
        jsonschema::validator_for(&kit_expr::formula_overrides_schema(&catalog))
            .expect("valid formula_overrides_schema");
    assert!(overrides_validator.is_valid(&serde_json::json!({
        "battle.damage": "atk * 2"
    })));
    assert!(!overrides_validator.is_valid(&serde_json::json!({
        "unknown.slot": "atk"
    })));
}
