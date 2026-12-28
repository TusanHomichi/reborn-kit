//! Integration and property tests for `kit-expr` proving bit-exact integer
//! arithmetic, multi-draw host RNG, lookup/interpolation curves, rule tables,
//! formula catalogs, budgets, schemas, diagnostics, and determinism.

use kit_expr::{
    CompileErrorKind, CompileLimits, CompiledRuleTable, EvalBudget, EvalError, FormulaCatalog,
    HostEnv, HostRegistry, NoHost, RuleEntry, RuleTableLimits, Signature, Val, ValTy, compile,
    eval, eval_with_host,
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

/// Verifies 16-bit wrapping arithmetic (including an intermediate product that
/// overflows `u16::MAX`), 16 deterministic host RNG draws, logical `shr_u16`,
/// signed `i16` conversion, and clamping on an invented damage-like formula.
#[test]
fn wrapping_16bit_formula_with_multi_draw_rng_is_bit_exact() {
    let mut hosts = HostRegistry::new();
    hosts.register("roll_die", vec![ValTy::Int], ValTy::Int, 2);

    let sig = Signature::new(ValTy::Int)
        .param("might", ValTy::Int)
        .param("ward", ValTy::Int)
        .param("affinity", ValTy::Int)
        .param("surge", ValTy::Int);

    // Invented 16-bit wrapping formula exercising:
    // - 16 bounded host RNG draws masked to 0..=15
    // - u16 wrapping multiply that overflows 65535 when inputs are large
    // - logical 16-bit right shift, signed i16 interpretation, and clamping
    let src = r#"
        let spread = sum(16, roll_die(15));
        let wrapped = u16(u16(might * might) + u16(spread * 3));
        let scaled = shr_u16(u16(wrapped + surge), 3);
        let signed = i16(u16(u16(scaled * affinity) - ward));
        clamp(signed, 5, 500)
    "#;

    let prog = compile(src, &sig, &hosts, &CompileLimits::default()).unwrap();

    // Case 1: might = 300 overflows u16 (300*300 = 90000 -> u16 24464).
    // 16 draws of 10 -> spread = 160 -> wrapped = u16(24464 + 480) = 24944.
    // surge = 16 -> scaled = 24960 >> 3 = 3120.
    // affinity = 1, ward = 2800 -> signed = 320 -> clamp(320, 5, 500) = 320.
    let draws_mid = [10u16; 16];
    let mut rng_mid = SliceRng {
        draws: &draws_mid,
        pos: 0,
    };
    let res_mid = eval_with_host(
        &prog,
        &[Val::Int(300), Val::Int(2800), Val::Int(1), Val::Int(16)],
        &mut rng_mid,
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(res_mid, Val::Int(320));
    assert_eq!(rng_mid.pos, 16, "always consumes all 16 RNG draws");

    // Case 2: negative signed i16 result clamps to lower bound 5.
    let draws_zero = [0u16; 16];
    let mut rng_low = SliceRng {
        draws: &draws_zero,
        pos: 0,
    };
    let res_low = eval_with_host(
        &prog,
        &[Val::Int(10), Val::Int(500), Val::Int(1), Val::Int(0)],
        &mut rng_low,
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(res_low, Val::Int(5));

    // Case 3: high result clamps to upper bound 500.
    let draws_max = [15u16; 16];
    let mut rng_hi = SliceRng {
        draws: &draws_max,
        pos: 0,
    };
    let res_hi = eval_with_host(
        &prog,
        &[Val::Int(200), Val::Int(0), Val::Int(2), Val::Int(0)],
        &mut rng_hi,
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(res_hi, Val::Int(500));
}

/// Verifies an invented fixed-point armor mitigation formula and an invented
/// piecewise rating-to-velocity curve via `FormulaCatalog`.
#[test]
fn formula_catalog_runs_scaled_combat_and_curve_formulas_with_clean_diagnostics() {
    let mut catalog = FormulaCatalog::new();
    catalog.register(
        "combat.mitigated_hit",
        Signature::new(ValTy::Int)
            .param("strike", ValTy::Int)
            .param("armor", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        "motion.stride_rate",
        Signature::new(ValTy::Int).param("agility", ValTy::Int),
        HostRegistry::new(),
    );

    let mut overrides = BTreeMap::new();
    overrides.insert(
        "combat.mitigated_hit".to_owned(),
        "max(2, ((strike * 5) * (128 - min(armor, 120))) >> 7)".to_owned(),
    );
    overrides.insert(
        "motion.stride_rate".to_owned(),
        "lerp_table(agility, 10, 40, 40, 100, 80, 220)".to_owned(),
    );

    let compiled = catalog
        .compile_overrides(&overrides, &CompileLimits::default())
        .unwrap();
    assert_eq!(compiled.len(), 2);

    // strike = 32, armor = 64 -> ((160 * 64) >> 7) = 80.
    let hit = eval(
        compiled.get("combat.mitigated_hit").unwrap(),
        &[Val::Int(32), Val::Int(64)],
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(hit, Val::Int(80));

    // agility = 60 -> 100 + (120 * 20) / 40 = 160.
    let stride = eval(
        compiled.get("motion.stride_rate").unwrap(),
        &[Val::Int(60)],
        EvalBudget::default(),
    )
    .unwrap();
    assert_eq!(stride, Val::Int(160));

    // Unknown slot gives closest-match suggestion.
    let mut bad = BTreeMap::new();
    bad.insert("combat.mitgated_hit".to_owned(), "1".to_owned());
    let errs = catalog
        .compile_overrides(&bad, &CompileLimits::default())
        .unwrap_err();
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("combat.mitigated_hit"));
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
                max_stack: 32,
                ..EvalBudget::default()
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
    fn arbitrary_source_strings_never_panic_parser_or_compiler_and_keep_valid_utf8_spans(src in ".{0,128}") {
        let sig = Signature::new(ValTy::Int).param("x", ValTy::Int);
        if let Err(err) = compile(&src, &sig, &HostRegistry::new(), &CompileLimits::default()) {
            assert!(
                src.is_char_boundary(err.span.start) && src.is_char_boundary(err.span.end),
                "non-UTF-8 span {:?} in {:?}",
                err.span,
                src
            );
            assert!(err.span.start <= err.span.end);
        }
    }
}

#[test]
fn nested_positive_and_zero_count_sums_compile_in_linear_time() {
    // Previously `E6 = sum(64, sum(0, E5))` triggered 64^6 compilations.
    let mut expr = "1".to_owned();
    for _ in 0..6 {
        expr = format!("sum(64, sum(0, {expr}))");
    }
    let sig = Signature::new(ValTy::Int);
    let prog = compile(&expr, &sig, &HostRegistry::new(), &CompileLimits::default())
        .expect("linear counted-loop lowering compiles nested sums instantly");
    assert!(
        prog.instruction_count() < 200,
        "expected compact loop bytecode, got {} instructions",
        prog.instruction_count()
    );
    let val = eval(&prog, &[], EvalBudget::default()).expect("eval");
    assert_eq!(val, Val::Int(0));
}

#[test]
fn lerp_table_handles_full_i64_range_without_overflow_ascending_and_descending() {
    let sig = Signature::new(ValTy::Int).param("x", ValTy::Int);

    // Ascending full-range identity curve (including i64::MIN literal).
    let asc = compile(
        "lerp_table(x, -9223372036854775808, -9223372036854775808, 9223372036854775807, 9223372036854775807)",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("compile full-range ascending lerp_table");
    assert_eq!(
        eval(&asc, &[Val::Int(3)], EvalBudget::default()).unwrap(),
        Val::Int(3)
    );
    assert_eq!(
        eval(&asc, &[Val::Int(0)], EvalBudget::default()).unwrap(),
        Val::Int(0)
    );
    assert_eq!(
        eval(&asc, &[Val::Int(i64::MIN)], EvalBudget::default()).unwrap(),
        Val::Int(i64::MIN)
    );
    assert_eq!(
        eval(&asc, &[Val::Int(i64::MAX)], EvalBudget::default()).unwrap(),
        Val::Int(i64::MAX)
    );

    // Descending full-range curve truncates toward v0 without overflow.
    let desc = compile(
        "lerp_table(x, -9223372036854775807, 9223372036854775807, 9223372036854775807, -9223372036854775807)",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("compile full-range descending lerp_table");
    assert_eq!(
        eval(&desc, &[Val::Int(3)], EvalBudget::default()).unwrap(),
        Val::Int(-3)
    );
    assert_eq!(
        eval(&desc, &[Val::Int(-10)], EvalBudget::default()).unwrap(),
        Val::Int(10)
    );
}

#[test]
fn i64_min_literals_work_in_decimal_and_hex_while_positive_overflow_fails() {
    let sig = Signature::new(ValTy::Int);
    let dec = compile(
        "-9223372036854775808",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("decimal i64::MIN");
    assert_eq!(
        eval(&dec, &[], EvalBudget::default()).unwrap(),
        Val::Int(i64::MIN)
    );

    let hex = compile(
        "-0x8000000000000000",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("hex i64::MIN");
    assert_eq!(
        eval(&hex, &[], EvalBudget::default()).unwrap(),
        Val::Int(i64::MIN)
    );

    let pos_err = compile(
        "9223372036854775808",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect_err("positive 2^63 must fail");
    assert!(matches!(pos_err.kind, CompileErrorKind::Lex(_)));
}

#[test]
fn rule_table_enforces_aggregate_limits_and_collects_both_field_errors() {
    let sig = Signature::new(ValTy::Int).param("x", ValTy::Int);

    let many: Vec<RuleEntry> = (0..5)
        .map(|i| RuleEntry {
            id: Some(format!("r{i}")),
            priority: i,
            when: None,
            value: "1".to_owned(),
        })
        .collect();
    let errs = CompiledRuleTable::compile_with_limits(
        &many,
        &sig,
        &HostRegistry::new(),
        &RuleTableLimits {
            max_rules: 3,
            ..RuleTableLimits::default()
        },
    )
    .expect_err("exceeds max_rules");
    assert_eq!(errs[0].field, "table");
    assert!(matches!(
        errs[0].error.kind,
        CompileErrorKind::LimitExceeded { .. }
    ));

    let errs = CompiledRuleTable::compile_with_limits(
        &many,
        &sig,
        &HostRegistry::new(),
        &RuleTableLimits {
            max_total_instructions: 2,
            ..RuleTableLimits::default()
        },
    )
    .expect_err("exceeds max_total_instructions");
    assert_eq!(errs[0].field, "table");

    let broken = vec![RuleEntry {
        id: Some("both_bad".to_owned()),
        priority: 1,
        when: Some("unknown_a == 1".to_owned()),
        value: "unknown_b + 1".to_owned(),
    }];
    let errs = CompiledRuleTable::compile(
        &broken,
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect_err("both fields fail");
    assert_eq!(errs.len(), 2);
    assert_eq!(errs[0].field, "when");
    assert_eq!(errs[1].field, "value");
}

#[test]
fn binary_operator_chain_respects_max_ast_depth() {
    let sig = Signature::new(ValTy::Int);
    let limits = CompileLimits {
        max_ast_depth: 2,
        ..CompileLimits::default()
    };
    compile("1 + 2", &sig, &HostRegistry::new(), &limits).expect("height 2 fits");
    let err = compile("1 + 2 + 3", &sig, &HostRegistry::new(), &limits)
        .expect_err("height 3 exceeds max_ast_depth 2");
    assert!(matches!(err.kind, CompileErrorKind::LimitExceeded { .. }));
}

#[test]
fn step_budget_overflow_and_zero_arg_host_stack_precheck_and_string_limits() {
    struct CountingHost {
        calls: usize,
        ret: Val,
    }
    impl HostEnv for CountingHost {
        fn call(&mut self, _index: usize, _args: &[Val]) -> Result<Val, String> {
            self.calls += 1;
            Ok(self.ret.clone())
        }
    }

    let mut hosts = HostRegistry::new();
    hosts.register("expensive", vec![], ValTy::Int, u32::MAX);
    let sig = Signature::new(ValTy::Int);
    let prog = compile("expensive() + 1", &sig, &hosts, &CompileLimits::default()).unwrap();
    let mut host = CountingHost {
        calls: 0,
        ret: Val::Int(1),
    };
    let err = eval_with_host(
        &prog,
        &[],
        &mut host,
        EvalBudget {
            max_steps: u32::MAX,
            ..EvalBudget::default()
        },
    )
    .expect_err("u32::MAX cost + extra instruction must exhaust budget");
    assert!(matches!(
        err,
        EvalError::BudgetExhausted { limit: u32::MAX }
    ));

    let mut hosts2 = HostRegistry::new();
    hosts2.register("draw", vec![], ValTy::Int, 1);
    let prog2 = compile("1 + draw()", &sig, &hosts2, &CompileLimits::default()).unwrap();
    let mut host2 = CountingHost {
        calls: 0,
        ret: Val::Int(7),
    };
    let err = eval_with_host(
        &prog2,
        &[],
        &mut host2,
        EvalBudget {
            max_stack: 1,
            ..EvalBudget::default()
        },
    )
    .expect_err("stack limit 1 must reject 1 + draw()");
    assert!(matches!(err, EvalError::StackOverflow));
    assert_eq!(
        host2.calls, 0,
        "host must not be invoked when stack would overflow"
    );

    let str_sig = Signature::new(ValTy::Bool).param("s", ValTy::Str);
    let eq_prog = compile(
        "s == s",
        &str_sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let big = "a".repeat(200);
    let err = eval(
        &eq_prog,
        &[Val::Str(big.clone())],
        EvalBudget {
            max_string_bytes: 100,
            ..EvalBudget::default()
        },
    )
    .expect_err("oversized input string");
    assert!(matches!(
        err,
        EvalError::StringTooLong {
            len: 200,
            limit: 100
        }
    ));

    let err = eval(
        &eq_prog,
        &[Val::Str(big)],
        EvalBudget {
            max_steps: 5,
            max_string_bytes: 1024,
            ..EvalBudget::default()
        },
    )
    .expect_err("string comparison byte cost should exhaust tight budget");
    assert!(matches!(err, EvalError::BudgetExhausted { limit: 5 }));
}

#[test]
fn unsupported_unicode_escape_reports_valid_utf8_span() {
    let src = "\"\\é\"";
    let sig = Signature::new(ValTy::Str);
    let err = compile(src, &sig, &HostRegistry::new(), &CompileLimits::default())
        .expect_err("unsupported unicode escape");
    assert!(src.is_char_boundary(err.span.start));
    assert!(src.is_char_boundary(err.span.end));
    assert_eq!(&src[err.span.start..err.span.end], "\\é");
}

#[test]
#[should_panic(expected = "not a valid non-keyword identifier")]
fn keyword_parameter_name_is_rejected() {
    let _ = Signature::new(ValTy::Int).param("if", ValTy::Int);
}

#[test]
#[should_panic(expected = "not a valid non-keyword identifier")]
fn dotted_host_name_is_rejected() {
    let mut hosts = HostRegistry::new();
    hosts.register("actor.level", vec![], ValTy::Int, 1);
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
                ..EvalBudget::default()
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
fn schemas_agree_with_serde_deserialization_including_null_rejection() {
    let entry_validator =
        jsonschema::validator_for(&kit_expr::rule_entry_schema()).expect("valid rule_entry_schema");

    let cases = [
        (
            serde_json::json!({ "id": "r1", "priority": 10, "when": "x > 0", "value": "x" }),
            true,
        ),
        (serde_json::json!({ "value": "x" }), true),
        (
            serde_json::json!({ "priority": i32::MIN, "value": "x" }),
            true,
        ),
        (
            serde_json::json!({ "priority": i32::MAX, "value": "x" }),
            true,
        ),
        (serde_json::json!({ "when": "x > 0" }), false),
        (serde_json::json!({ "when": null, "value": "x" }), false),
        (serde_json::json!({ "id": null, "value": "x" }), false),
        (serde_json::json!({ "value": "x", "extra": 1 }), false),
        (
            serde_json::json!({ "priority": i64::from(i32::MAX) + 1, "value": "x" }),
            false,
        ),
        (serde_json::json!(["r1", 10, "true", "42"]), false),
    ];
    for (payload, expected_ok) in cases {
        assert_eq!(
            entry_validator.is_valid(&payload),
            expected_ok,
            "schema mismatch for {payload}"
        );
        let serde_ok = serde_json::from_value::<RuleEntry>(payload.clone()).is_ok();
        assert_eq!(serde_ok, expected_ok, "serde mismatch for {payload}");
    }

    let table_validator =
        jsonschema::validator_for(&kit_expr::rule_table_schema()).expect("valid rule_table_schema");
    assert!(table_validator.is_valid(&serde_json::json!([
        { "value": "1" },
        { "id": "a", "priority": -5, "when": "true", "value": "2" }
    ])));
    let positional_table = serde_json::json!([["r1", 10, "true", "42"]]);
    assert!(!table_validator.is_valid(&positional_table));
    assert!(serde_json::from_value::<Vec<RuleEntry>>(positional_table).is_err());
    assert!(!table_validator.is_valid(&serde_json::json!([
        { "when": null, "value": "1" }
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

#[test]
fn long_identifiers_are_bounded_and_near_identical_suggestions_stay_fast() {
    let sig = Signature::new(ValTy::Int);

    // Identifiers longer than 128 bytes are rejected immediately by the lexer.
    let huge_a = format!("{}a", "x".repeat(8000));
    let huge_b = format!("{}b", "x".repeat(8000));
    let src_huge = format!("let {huge_a} = 1; {huge_b}");
    let err = compile(
        &src_huge,
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect_err("oversized identifier must fail");
    assert!(matches!(
        err.kind,
        CompileErrorKind::LimitExceeded {
            limit: "identifier byte length",
            ..
        }
    ));

    // Max-length (128-byte) near-identical identifiers still produce a fast suggestion.
    let max_a = format!("{}a", "x".repeat(127));
    let max_b = format!("{}b", "x".repeat(127));
    let src_max = format!("let {max_a} = 1; {max_b}");
    let err = compile(
        &src_max,
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect_err("unknown variable");
    assert!(matches!(
        err.kind,
        CompileErrorKind::UnknownVar {
            suggestion: Some(ref s),
            ..
        } if s == &max_a
    ));
}

#[test]
fn rule_ids_count_against_aggregate_string_storage_limits() {
    let sig = Signature::new(ValTy::Int);

    // Non-empty rule id rejected when max_total_string_bytes = 0.
    let entries = vec![RuleEntry {
        id: Some("rule_id".to_owned()),
        priority: 0,
        when: None,
        value: "1".to_owned(),
    }];
    let errs = CompiledRuleTable::compile_with_limits(
        &entries,
        &sig,
        &HostRegistry::new(),
        &RuleTableLimits {
            max_total_string_bytes: 0,
            ..RuleTableLimits::default()
        },
    )
    .expect_err("rule id must count toward max_total_string_bytes");
    assert_eq!(errs[0].field, "table");
    assert!(errs[0].id.is_none());

    // Oversized single rule id rejected before cloning AND still reports `when`/`value` errors.
    let huge_entries = vec![RuleEntry {
        id: Some("r".repeat(10_000)),
        priority: 0,
        when: Some("bad_when == 1".to_owned()),
        value: "bad_val + 1".to_owned(),
    }];
    let errs = CompiledRuleTable::compile_with_limits(
        &huge_entries,
        &sig,
        &HostRegistry::new(),
        &RuleTableLimits::default(),
    )
    .expect_err("oversized rule id must fail");
    assert_eq!(errs.len(), 3);
    assert_eq!(errs[0].field, "id");
    assert_eq!(errs[1].field, "when");
    assert_eq!(errs[2].field, "value");
    assert!(errs.iter().all(|e| e.id.is_none()));
}

#[test]
fn sum_loop_count_enforces_exact_u32_max_boundary_without_truncation() {
    let sig = Signature::new(ValTy::Int);
    let max_limits = CompileLimits {
        max_loop_iters: u32::MAX,
        ..CompileLimits::default()
    };

    // Exactly u32::MAX compiles when max_loop_iters == u32::MAX.
    compile(
        "sum(4294967295, 1)",
        &sig,
        &HostRegistry::new(),
        &max_limits,
    )
    .expect("u32::MAX should compile when limit is u32::MAX");

    // u32::MAX + 1 must be rejected instead of truncating to u32::MAX.
    let err = compile(
        "sum(4294967296, 1)",
        &sig,
        &HostRegistry::new(),
        &max_limits,
    )
    .expect_err("u32::MAX + 1 must fail");
    assert!(matches!(
        err.kind,
        CompileErrorKind::LimitExceeded {
            limit: "sum iteration count",
            ..
        }
    ));
}

#[test]
fn expr_runner_binds_program_and_rejects_steps_after_terminal_state() {
    use kit_expr::{ExprRunner, ExprStep, NoHost};
    use std::sync::Arc;

    let sig = Signature::new(ValTy::Int);
    let prog = Arc::new(
        compile(
            "1 + 2 + 3",
            &sig,
            &HostRegistry::new(),
            &CompileLimits::default(),
        )
        .unwrap(),
    );
    let budget = EvalBudget::default();
    let mut runner = ExprRunner::new(Arc::clone(&prog), &[], budget).unwrap();

    // Defer mid-expression, then finish, then step again after Done.
    let mut host = NoHost;
    assert_eq!(runner.step(&mut host, budget, 10, 2), ExprStep::Deferred(2));
    assert_eq!(
        runner.step(&mut host, budget, 10, 10),
        ExprStep::Done(Val::Int(6), 3)
    );
    assert_eq!(
        runner.step(&mut host, budget, 10, 10),
        ExprStep::Err(EvalError::AlreadyFinished, 0)
    );

    // Stepping after an error also reports AlreadyFinished without panicking.
    let div0 = Arc::new(
        compile(
            "1 / 0",
            &sig,
            &HostRegistry::new(),
            &CompileLimits::default(),
        )
        .unwrap(),
    );
    let mut err_runner = ExprRunner::new(div0, &[], budget).unwrap();
    assert_eq!(
        err_runner.step(&mut host, budget, 10, 10),
        ExprStep::Err(EvalError::DivisionByZero, 3)
    );
    assert_eq!(
        err_runner.step(&mut host, budget, 10, 10),
        ExprStep::Err(EvalError::AlreadyFinished, 0)
    );
}
