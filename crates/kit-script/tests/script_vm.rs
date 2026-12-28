//! Integration tests for `kit-script`: cooperative coroutine VM, embedded
//! `kit-expr` exact step accounting (including failures), frame/signal/host
//! waits, call-frame stack isolation, shared-budget deferral, authoritative
//! `ExecContext`, static validation, and deterministic multi-coroutine scheduling.

use kit_expr::{CompileLimits, EvalError, HostEnv, HostRegistry, Signature, Val, ValTy, compile};
use kit_pack::manifest::PackId;
use kit_script::{
    CoroutineId, ExecContext, HostStep, Instr, SchedulerBudget, SchedulerLimits, ScriptBudget,
    ScriptError, ScriptHost, ScriptLimits, ScriptProgram, ScriptScheduler, ScriptVal,
    ScriptValidateError, ScriptVm, VmState, VmYield, WaitReason, YieldKind,
};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
enum DemoOp {
    Log,
    AskChoice { token: u64 },
}

#[derive(Default)]
struct DemoHost {
    log: Vec<String>,
    flags: BTreeMap<String, bool>,
    vars: BTreeMap<String, i64>,
    seen_owners: Vec<(CoroutineId, String, usize)>,
}

impl ScriptHost<DemoOp> for DemoHost {
    fn exec(
        &mut self,
        ctx: &ExecContext<'_>,
        op: &DemoOp,
        args: &[ScriptVal],
    ) -> Result<HostStep, String> {
        self.seen_owners
            .push((ctx.coroutine, ctx.owner.as_str().to_owned(), ctx.layer));
        match op {
            DemoOp::Log => {
                let msg = args
                    .first()
                    .and_then(ScriptVal::as_str)
                    .ok_or("Log expects string")?;
                self.log.push(msg.to_owned());
                Ok(HostStep::Return(ScriptVal::Unit))
            }
            DemoOp::AskChoice { token } => Ok(HostStep::Yield { token: *token }),
        }
    }

    fn read_flag(&mut self, _ctx: &ExecContext<'_>, key: &str) -> Result<bool, String> {
        Ok(*self.flags.get(key).unwrap_or(&false))
    }

    fn write_flag(&mut self, _ctx: &ExecContext<'_>, key: &str, value: bool) -> Result<(), String> {
        self.flags.insert(key.to_owned(), value);
        Ok(())
    }

    fn read_var(&mut self, _ctx: &ExecContext<'_>, key: &str) -> Result<i64, String> {
        Ok(*self.vars.get(key).unwrap_or(&0))
    }

    fn write_var(&mut self, _ctx: &ExecContext<'_>, key: &str, value: i64) -> Result<(), String> {
        self.vars.insert(key.to_owned(), value);
        Ok(())
    }
}

fn demo_ctx(owner: &PackId) -> ExecContext<'_> {
    ExecContext {
        coroutine: CoroutineId(0),
        owner,
        layer: 1,
    }
}

#[test]
fn coroutine_runs_embedded_expr_waits_frames_0_1_2_and_resumes_host_choice() {
    let sig = Signature::new(ValTy::Int)
        .param("x", ValTy::Int)
        .param("choice", ValTy::Int);
    let expr = compile(
        "x * 10 + choice",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();

    let prog = Arc::new(ScriptProgram::new(
        2,
        vec![expr],
        vec![
            Instr::Push(ScriptVal::str("hello")),
            Instr::HostCall {
                op: DemoOp::Log,
                arity: 1,
                step_cost: 2,
            },
            Instr::Pop,
            Instr::Yield(YieldKind::WaitFrames(0)),
            Instr::Yield(YieldKind::WaitFrames(1)),
            Instr::Yield(YieldKind::WaitFrames(2)),
            Instr::Push(ScriptVal::Int(4)),
            Instr::HostCall {
                op: DemoOp::AskChoice { token: 99 },
                arity: 0,
                step_cost: 1,
            },
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 2,
            },
            Instr::Dup,
            Instr::WriteVar("demo:score".to_owned()),
            Instr::Return,
        ],
    ));

    let owner = PackId::new("demo").unwrap();
    let ctx = demo_ctx(&owner);
    let mut host = DemoHost::default();
    let mut vm = ScriptVm::new(prog, &ScriptLimits::default()).unwrap();
    let budget = ScriptBudget::default();

    // WaitFrames(0) -> Frames(0), resumes next tick.
    assert_eq!(
        vm.step_tick(&ctx, &mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Frames(0))
    );
    assert_eq!(host.log, vec!["hello"]);

    // WaitFrames(1) -> Frames(0), resumes next tick.
    assert_eq!(
        vm.step_tick(&ctx, &mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Frames(0))
    );

    // WaitFrames(2) -> Frames(1), skips 1 tick -> Frames(0), resumes next tick.
    assert_eq!(
        vm.step_tick(&ctx, &mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Frames(1))
    );
    assert_eq!(
        vm.step_tick(&ctx, &mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Frames(0))
    );

    // AskChoice yields WaitReason::Host(99).
    assert_eq!(
        vm.step_tick(&ctx, &mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Host(99))
    );

    vm.resume_host(99, ScriptVal::Int(7), budget).unwrap();
    assert_eq!(
        vm.step_tick(&ctx, &mut host, budget).unwrap(),
        VmYield::Completed(ScriptVal::Int(47))
    );
    assert_eq!(host.vars.get("demo:score"), Some(&47));
    assert_eq!(vm.state(), &VmState::Completed);
}

#[test]
fn failing_expression_charges_exact_steps_and_resumable_expr_defers_without_replaying_host_calls() {
    // 1. Late DivisionByZero under a sufficient shared budget reports the exact
    //    arithmetic error AND charges every expression step into `TickReport.steps_used`.
    let sig = Signature::new(ValTy::Int).param("d", ValTy::Int);
    let fail_expr = compile(
        "sum(20, 1) / d",
        &sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let prog_fail = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![fail_expr],
        vec![
            Instr::Push(ScriptVal::Int(0)),
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 1,
            },
            Instr::Return,
        ],
    ));

    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let id_fail = sched
        .spawn(1, PackId::new("bad").unwrap(), prog_fail)
        .unwrap();
    let mut host = DemoHost::default();
    let rep = sched.tick_all(
        &mut host,
        SchedulerBudget {
            max_total_steps_per_tick: 500,
            coroutine: ScriptBudget {
                max_steps_per_tick: 500,
                ..ScriptBudget::default()
            },
        },
    );
    assert_eq!(rep.faulted.len(), 1);
    assert_eq!(rep.faulted[0].0, id_fail);
    assert!(matches!(
        rep.faulted[0].2,
        ScriptError::ExprError {
            pc: 1,
            error: EvalError::DivisionByZero
        }
    ));
    assert_eq!(rep.steps_used, 130, "exact 2 script + 128 expr steps");

    // 2. Shared-budget deferral mid-expression (including 1 shared step left
    //    entering EvalExpr and mid-loop stateful host calls) resumes cleanly
    //    across ticks with ZERO duplicated host calls and ZERO faults!
    struct CountingExprHost {
        draws: u32,
    }
    impl HostEnv for CountingExprHost {
        fn call(&mut self, index: usize, _args: &[Val]) -> Result<Val, String> {
            assert_eq!(index, 0);
            self.draws += 1;
            Ok(Val::Int(i64::from(self.draws)))
        }
    }
    struct WrappedHost {
        expr_host: CountingExprHost,
    }
    impl ScriptHost<DemoOp> for WrappedHost {
        fn exec(
            &mut self,
            _ctx: &ExecContext<'_>,
            _op: &DemoOp,
            _args: &[ScriptVal],
        ) -> Result<HostStep, String> {
            Ok(HostStep::Return(ScriptVal::Unit))
        }
        fn expr_host_opt(&mut self, _ctx: &ExecContext<'_>) -> Option<&mut dyn HostEnv> {
            Some(&mut self.expr_host)
        }
    }

    let mut expr_hosts = HostRegistry::new();
    expr_hosts.register("draw", vec![], ValTy::Int, 2);
    let sum_draws = compile(
        "sum(6, draw())",
        &Signature::new(ValTy::Int),
        &expr_hosts,
        &CompileLimits::default(),
    )
    .unwrap();
    let prog_draws = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![sum_draws],
        vec![
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 0,
            },
            Instr::Return,
        ],
    ));
    let prog_sibling = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![Instr::Push(ScriptVal::Int(77)), Instr::Return],
    ));

    let mut sched2 = ScriptScheduler::new(SchedulerLimits::default());
    let id_draws = sched2
        .spawn(1, PackId::new("rng-mod").unwrap(), prog_draws)
        .unwrap();
    let id_sib = sched2
        .spawn(2, PackId::new("sib-mod").unwrap(), prog_sibling)
        .unwrap();

    let mut wrapped = WrappedHost {
        expr_host: CountingExprHost { draws: 0 },
    };
    // Tiny shared budget of 5 steps/tick forces deferral mid-expression and
    // defers the sibling without faulting either coroutine.
    let tiny_shared = SchedulerBudget {
        max_total_steps_per_tick: 5,
        coroutine: ScriptBudget {
            max_steps_per_tick: 500,
            ..ScriptBudget::default()
        },
    };
    let mut completed = BTreeMap::new();
    let mut saw_deferral = false;
    for _ in 0..30 {
        if sched2.active_count() == 0 {
            break;
        }
        let r = sched2.tick_all(&mut wrapped, tiny_shared);
        assert!(
            r.faulted.is_empty(),
            "shared deferral must never fault: {r:?}"
        );
        if !r.deferred.is_empty() {
            saw_deferral = true;
        }
        for (cid, _, val) in r.completed {
            completed.insert(cid, val);
        }
    }
    assert!(
        saw_deferral,
        "expected mid-expression shared-budget deferrals"
    );
    assert_eq!(sched2.active_count(), 0);
    // 1 + 2 + 3 + 4 + 5 + 6 = 21 with EXACTLY 6 host calls (no replays!).
    assert_eq!(wrapped.expr_host.draws, 6);
    assert_eq!(completed.get(&id_draws), Some(&ScriptVal::Int(21)));
    assert_eq!(completed.get(&id_sib), Some(&ScriptVal::Int(77)));
}

#[test]
fn top_level_return_enforces_current_max_string_bytes_across_suspension() {
    let prog = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::str("01234567890123456789")), // 20 bytes
            Instr::Yield(YieldKind::WaitFrames(1)),
            Instr::Return,
        ],
    ));
    let owner = PackId::new("str-mod").unwrap();
    let ctx = demo_ctx(&owner);
    let mut host = DemoHost::default();
    let mut vm = ScriptVm::new(prog, &ScriptLimits::default()).unwrap();

    // Tick 1 under permissive 64-byte string limit pushes and yields.
    assert_eq!(
        vm.step_tick(
            &ctx,
            &mut host,
            ScriptBudget {
                max_string_bytes: 64,
                ..ScriptBudget::default()
            }
        )
        .unwrap(),
        VmYield::Suspended(WaitReason::Frames(0))
    );

    // Tick 2 under stricter 8-byte string limit MUST reject top-level Return!
    let err = vm
        .step_tick(
            &ctx,
            &mut host,
            ScriptBudget {
                max_string_bytes: 8,
                ..ScriptBudget::default()
            },
        )
        .expect_err("top-level return must enforce current max_string_bytes");
    assert_eq!(err, ScriptError::StringTooLong { len: 20, limit: 8 });
}

#[test]
fn subroutines_isolate_caller_stack_clean_temporaries_and_enforce_call_depth_0_and_1() {
    let owner = PackId::new("sub").unwrap();
    let ctx = demo_ctx(&owner);
    let mut host = DemoHost::default();

    // 1. Zero-arg callee trying to `Return` caller's operand fails with StackUnderflow!
    let bad_callee = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Int(999)), // caller's operand
            Instr::Call {
                target: 3,
                arity: 0,
            },
            Instr::Return,
            // Callee at pc 3 pushes nothing and tries to Return!
            Instr::Return,
        ],
    ));
    let mut vm1 = ScriptVm::new(bad_callee, &ScriptLimits::default()).unwrap();
    let err = vm1
        .step_tick(&ctx, &mut host, ScriptBudget::default())
        .expect_err("callee must not consume caller operand");
    assert!(matches!(err, ScriptError::StackUnderflow { pc: 3 }));

    // 2. Callee pushing extra temporaries truncates cleanly back to caller's stack on Return!
    let messy_callee = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Int(10)), // caller value beneath call
            Instr::Call {
                target: 4,
                arity: 0,
            },
            Instr::Pop,    // discard callee's return value (20)
            Instr::Return, // must return caller's 10, NOT leaked temporary 555!
            // Callee at pc 4 pushes leaked temp 555, then return value 20:
            Instr::Push(ScriptVal::Int(555)),
            Instr::Push(ScriptVal::Int(20)),
            Instr::Return,
        ],
    ));
    let mut vm2 = ScriptVm::new(messy_callee.clone(), &ScriptLimits::default()).unwrap();
    assert_eq!(
        vm2.step_tick(&ctx, &mut host, ScriptBudget::default())
            .unwrap(),
        VmYield::Completed(ScriptVal::Int(10))
    );

    // 3. `max_call_depth = 0` rejects the first Call; `max_call_depth = 1` allows it!
    let mut vm_d0 = ScriptVm::new(messy_callee.clone(), &ScriptLimits::default()).unwrap();
    let err0 = vm_d0
        .step_tick(
            &ctx,
            &mut host,
            ScriptBudget {
                max_call_depth: 0,
                ..ScriptBudget::default()
            },
        )
        .expect_err("max_call_depth 0 must forbid first call");
    assert!(matches!(err0, ScriptError::CallDepthExceeded { limit: 0 }));

    let mut vm_d1 = ScriptVm::new(messy_callee, &ScriptLimits::default()).unwrap();
    assert_eq!(
        vm_d1
            .step_tick(
                &ctx,
                &mut host,
                ScriptBudget {
                    max_call_depth: 1,
                    ..ScriptBudget::default()
                },
            )
            .unwrap(),
        VmYield::Completed(ScriptVal::Int(10))
    );
}

#[test]
fn deliver_signal_wakes_valid_waiters_and_reaps_stack_overflowing_waiter() {
    // Normal waiter: empty stack when yielding.
    let prog_ok = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![
            Instr::Yield(YieldKind::WaitSignal("ping".to_owned())),
            Instr::Return,
        ],
    ));
    // Stack-full waiter: fills stack to 2 before yielding; under max_stack=2,
    // signal delivery overflows and must reap ONLY this waiter!
    let prog_full = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Int(1)),
            Instr::Push(ScriptVal::Int(2)),
            Instr::Yield(YieldKind::WaitSignal("ping".to_owned())),
            Instr::Return,
        ],
    ));

    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let id1 = sched
        .spawn(1, PackId::new("a").unwrap(), prog_ok.clone())
        .unwrap();
    let id2 = sched
        .spawn(2, PackId::new("b").unwrap(), prog_full)
        .unwrap();
    let id3 = sched.spawn(3, PackId::new("c").unwrap(), prog_ok).unwrap();

    let mut host = DemoHost::default();
    let tight = ScriptBudget {
        max_stack: 2,
        ..ScriptBudget::default()
    };
    let rep_init = sched.tick_all(
        &mut host,
        SchedulerBudget {
            coroutine: tight,
            ..SchedulerBudget::default()
        },
    );
    assert!(rep_init.faulted.is_empty());
    assert_eq!(sched.active_count(), 3);

    let sig_rep = sched.deliver_signal("ping", &ScriptVal::Int(9), tight);
    assert_eq!(sig_rep.woken, vec![id1, id3]);
    assert_eq!(sig_rep.faulted.len(), 1);
    assert_eq!(sig_rep.faulted[0].0, id2);
    assert!(matches!(
        sig_rep.faulted[0].2,
        ScriptError::StackOverflow { .. }
    ));
    assert_eq!(
        sched.active_count(),
        2,
        "faulted waiter must be reaped immediately"
    );

    let rep_end = sched.tick_all(
        &mut host,
        SchedulerBudget {
            coroutine: tight,
            ..SchedulerBudget::default()
        },
    );
    assert_eq!(rep_end.completed.len(), 2);
    assert!(rep_end.faulted.is_empty());
}

#[test]
fn static_validator_enforces_all_embedded_expr_limits_independently() {
    let big_lit = format!("\"{}\"", "z".repeat(200));
    let str_expr = compile(
        &big_lit,
        &Signature::new(ValTy::Str),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();

    // 1. Single embedded string literal > max_string_bytes.
    let prog_single = ScriptProgram::<DemoOp>::new(0, vec![str_expr.clone()], vec![Instr::Halt]);
    let errs = prog_single
        .validate(&ScriptLimits {
            max_string_bytes: 100,
            max_total_string_bytes: 10_000,
            ..ScriptLimits::default()
        })
        .expect_err("single embedded literal must enforce max_string_bytes");
    assert!(errs.iter().any(|e| matches!(
        e,
        ScriptValidateError::LimitExceeded {
            limit: "embedded expression string byte length",
            ..
        }
    )));

    // 2. Aggregate embedded string bytes > max_total_string_bytes.
    let prog_agg =
        ScriptProgram::<DemoOp>::new(0, vec![str_expr.clone(), str_expr], vec![Instr::Halt]);
    let errs = prog_agg
        .validate(&ScriptLimits {
            max_string_bytes: 256,
            max_total_string_bytes: 300,
            ..ScriptLimits::default()
        })
        .expect_err("embedded expression constants must count against max_total_string_bytes");
    assert!(errs.iter().any(|e| matches!(
        e,
        ScriptValidateError::LimitExceeded {
            limit: "total string bytes",
            ..
        }
    )));

    // 3. Aggregate embedded expression instructions > max_total_expr_instructions.
    // `1 + 2 + 3 + 4` compiles to 7 instructions; limit 8 allows 1 copy but
    // rejects 2 copies (14 > 8), distinguishing aggregate from per-expression checks.
    let math_expr = compile(
        "1 + 2 + 3 + 4",
        &Signature::new(ValTy::Int),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    assert_eq!(math_expr.instruction_count(), 7);
    let instr_limits = ScriptLimits {
        max_total_expr_instructions: 8,
        ..ScriptLimits::default()
    };
    let prog_one_math = ScriptProgram::<DemoOp>::new(0, vec![math_expr.clone()], vec![Instr::Halt]);
    prog_one_math
        .validate(&instr_limits)
        .expect("single 7-instruction expression must fit under aggregate limit 8");
    let prog_instrs =
        ScriptProgram::<DemoOp>::new(0, vec![math_expr.clone(), math_expr], vec![Instr::Halt]);
    let errs = prog_instrs
        .validate(&instr_limits)
        .expect_err("aggregate expression instructions must be enforced");
    assert!(errs.iter().any(|e| matches!(
        e,
        ScriptValidateError::LimitExceeded {
            limit: "total embedded expression instruction count",
            ..
        }
    )));

    // 4. Aggregate embedded lookup-table points > max_total_expr_table_points.
    // `lookup(x, 0, 10, 5, 20, 10, 30)` has 3 points; limit 4 allows 1 copy
    // but rejects 2 copies (6 > 4).
    let tbl_expr = compile(
        "lookup(x, 0, 10, 5, 20, 10, 30)",
        &Signature::new(ValTy::Int).param("x", ValTy::Int),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let tbl_limits = ScriptLimits {
        max_total_expr_table_points: 4,
        ..ScriptLimits::default()
    };
    let prog_one_tbl = ScriptProgram::<DemoOp>::new(0, vec![tbl_expr.clone()], vec![Instr::Halt]);
    prog_one_tbl
        .validate(&tbl_limits)
        .expect("single 3-point table must fit under aggregate limit 4");
    let prog_tbl =
        ScriptProgram::<DemoOp>::new(0, vec![tbl_expr.clone(), tbl_expr], vec![Instr::Halt]);
    let errs = prog_tbl
        .validate(&tbl_limits)
        .expect_err("aggregate expression table points must be enforced");
    assert!(errs.iter().any(|e| matches!(
        e,
        ScriptValidateError::LimitExceeded {
            limit: "total embedded expression table points",
            ..
        }
    )));
}

#[test]
fn static_validator_rejects_bad_jumps_locals_zero_cost_and_expr_arity() {
    let prog = ScriptProgram::<DemoOp>::new(
        1,
        vec![],
        vec![
            Instr::Jump(99),
            Instr::LoadLocal(2),
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 1,
            },
            Instr::HostCall {
                op: DemoOp::Log,
                arity: 1,
                step_cost: 0,
            },
        ],
    );
    let errs = prog.validate(&ScriptLimits::default()).unwrap_err();
    assert_eq!(errs.len(), 4);
    assert!(matches!(
        errs[0],
        ScriptValidateError::InvalidJumpTarget { .. }
    ));
    assert!(matches!(
        errs[1],
        ScriptValidateError::LocalOutOfBounds { .. }
    ));
    assert!(matches!(
        errs[2],
        ScriptValidateError::InvalidExprRef { .. }
    ));
    assert!(matches!(
        errs[3],
        ScriptValidateError::ZeroHostStepCost { .. }
    ));
}

#[test]
fn deferred_expr_separates_per_tick_limit_from_lifetime_and_rechecks_stack() {
    // 1. `1 + 2 + 3` takes 5 expression steps. With max_steps_per_tick = 4,
    //    default max_expr_steps = 4096, and shared budget = 2, no single tick
    //    exceeds 4 steps so it must complete cleanly across ticks.
    let expr = compile(
        "1 + 2 + 3",
        &Signature::new(ValTy::Int),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let prog = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![expr],
        vec![
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 0,
            },
            Instr::Return,
        ],
    ));
    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let c = sched
        .spawn(1, PackId::new("mod-a").unwrap(), Arc::clone(&prog))
        .unwrap();
    let mut host = DemoHost::default();
    let budget = SchedulerBudget {
        max_total_steps_per_tick: 2,
        coroutine: ScriptBudget {
            max_steps_per_tick: 4,
            ..ScriptBudget::default()
        },
    };
    let mut completed = None;
    for _ in 0..8 {
        let rep = sched.tick_all(&mut host, budget);
        assert!(rep.faulted.is_empty(), "must not fault: {:?}", rep.faulted);
        if let Some((_, _, val)) = rep.completed.first() {
            completed = Some(val.clone());
            break;
        }
    }
    assert_eq!(completed, Some(ScriptVal::Int(6)));

    // 2. When cumulative `max_expr_steps = 4` is tighter than the 5-step
    //    expression, it must still fault even with shared budget = 2.
    let mut sched_cap = ScriptScheduler::new(SchedulerLimits::default());
    let _ = sched_cap
        .spawn(1, PackId::new("mod-a").unwrap(), Arc::clone(&prog))
        .unwrap();
    let tight_expr = SchedulerBudget {
        max_total_steps_per_tick: 2,
        coroutine: ScriptBudget {
            max_steps_per_tick: 4,
            max_expr_steps: 4,
            ..ScriptBudget::default()
        },
    };
    let mut saw_budget_fault = false;
    for _ in 0..8 {
        let rep = sched_cap.tick_all(&mut host, tight_expr);
        if let Some((_, _, err)) = rep.faulted.first() {
            assert!(matches!(
                err,
                ScriptError::ExprError {
                    error: EvalError::BudgetExhausted { limit: 4 },
                    ..
                }
            ));
            saw_budget_fault = true;
            break;
        }
    }
    assert!(
        saw_budget_fault,
        "cumulative max_expr_steps must be enforced"
    );

    // 3. Tightening `max_stack` between ticks before resuming a deferred
    //    expression containing a host call must fail with StackOverflow BEFORE
    //    invoking the stateful host call.
    struct TickDrawHost {
        draws: usize,
    }
    impl HostEnv for TickDrawHost {
        fn call(&mut self, _index: usize, _args: &[Val]) -> Result<Val, String> {
            self.draws += 1;
            Ok(Val::Int(10))
        }
    }
    struct WrappedTickHost {
        expr: TickDrawHost,
    }
    impl ScriptHost<DemoOp> for WrappedTickHost {
        fn exec(
            &mut self,
            _ctx: &ExecContext<'_>,
            _op: &DemoOp,
            _args: &[ScriptVal],
        ) -> Result<HostStep, String> {
            Ok(HostStep::Return(ScriptVal::Unit))
        }
        fn expr_host_opt(&mut self, _ctx: &ExecContext<'_>) -> Option<&mut dyn HostEnv> {
            Some(&mut self.expr)
        }
    }

    let mut reg = HostRegistry::new();
    reg.register("tick_draw", vec![], ValTy::Int, 1);
    let host_expr = compile(
        "1 + tick_draw()",
        &Signature::new(ValTy::Int),
        &reg,
        &CompileLimits::default(),
    )
    .unwrap();
    let host_prog = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![host_expr],
        vec![
            Instr::Push(ScriptVal::Int(99)), // keeps 1 item on script stack
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 0,
            },
            Instr::Return,
        ],
    ));
    let mut sched_stack = ScriptScheduler::new(SchedulerLimits::default());
    let _ = sched_stack
        .spawn(1, PackId::new("mod-a").unwrap(), host_prog)
        .unwrap();
    let mut stateful_host = WrappedTickHost {
        expr: TickDrawHost { draws: 0 },
    };
    // Tick 1: Push(99) [1 step], EvalExpr [1 step] -> PushInt(1) [1 step] ->
    // shared budget 3 runs out right BEFORE `tick_draw()`!
    let rep1 = sched_stack.tick_all(
        &mut stateful_host,
        SchedulerBudget {
            max_total_steps_per_tick: 3,
            coroutine: ScriptBudget::default(),
        },
    );
    assert!(rep1.faulted.is_empty());
    assert_eq!(rep1.deferred.len(), 1);
    assert_eq!(stateful_host.expr.draws, 0);

    // Tick 2: tighten max_stack to 1 (script stack already holds `99`), so
    // resuming must fail with StackOverflow before calling `tick_draw()`.
    let rep2 = sched_stack.tick_all(
        &mut stateful_host,
        SchedulerBudget {
            max_total_steps_per_tick: 10,
            coroutine: ScriptBudget {
                max_stack: 1,
                ..ScriptBudget::default()
            },
        },
    );
    assert_eq!(rep2.faulted.len(), 1);
    assert!(matches!(
        rep2.faulted[0].2,
        ScriptError::StackOverflow { pc: 1 }
    ));
    assert_eq!(
        stateful_host.expr.draws, 0,
        "host call must not execute when tightened script stack cannot hold result"
    );
    let _ = c;
}
