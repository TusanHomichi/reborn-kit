//! Integration tests for `kit-script`: cooperative coroutine VM, embedded
//! `kit-expr` exact step accounting (including failures), frame/signal/host
//! waits, call-frame stack isolation, shared-budget deferral, authoritative
//! `ExecContext`, static validation, and deterministic multi-coroutine scheduling.

use kit_expr::{CompileLimits, HostRegistry, Signature, ValTy, compile};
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
fn failing_expressions_still_charge_shared_steps_and_shared_budget_defers_siblings() {
    // Expensive expression that runs a loop then divides by zero near the end!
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

    // Sibling coroutine that needs 4 steps and waits 1 tick before running.
    let prog_sibling = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![
            Instr::Nop,
            Instr::Nop,
            Instr::Push(ScriptVal::Int(77)),
            Instr::Return,
        ],
    ));

    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let id_fail = sched
        .spawn(1, PackId::new("bad").unwrap(), prog_fail)
        .unwrap();
    let id_sib = sched
        .spawn(2, PackId::new("good").unwrap(), prog_sibling)
        .unwrap();

    let mut host = DemoHost::default();
    // Shared tick budget of 120: `prog_fail` burns >100 steps inside `sum(20, 1) / 0`
    // before dividing by zero, leaving too few steps for `prog_sibling` to finish.
    let rep1 = sched.tick_all(
        &mut host,
        SchedulerBudget {
            max_total_steps_per_tick: 120,
            coroutine: ScriptBudget {
                max_steps_per_tick: 500,
                ..ScriptBudget::default()
            },
        },
    );
    assert_eq!(rep1.faulted.len(), 1);
    assert_eq!(rep1.faulted[0].0, id_fail);
    assert!(matches!(rep1.faulted[0].2, ScriptError::ExprError { .. }));
    assert!(
        rep1.steps_used > 100,
        "failed expression steps must be charged, got {}",
        rep1.steps_used
    );
    // Sibling MUST be deferred (NOT faulted or removed!).
    assert_eq!(rep1.deferred, vec![id_sib]);
    assert_eq!(sched.active_count(), 1);

    // Next tick: deferred sibling completes cleanly!
    let rep2 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert!(rep2.faulted.is_empty());
    assert_eq!(rep2.completed.len(), 1);
    assert_eq!(rep2.completed[0].0, id_sib);
    assert_eq!(rep2.completed[0].2, ScriptVal::Int(77));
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
fn static_validator_enforces_embedded_expr_string_and_instruction_limits() {
    let big_lit = format!("\"{}\"", "z".repeat(200));
    let expr = compile(
        &big_lit,
        &Signature::new(ValTy::Str),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let prog = ScriptProgram::<DemoOp>::new(0, vec![expr.clone(), expr], vec![Instr::Halt]);
    let errs = prog
        .validate(&ScriptLimits {
            max_string_bytes: 256,
            max_total_string_bytes: 300, // 2 * 200 = 400 > 300!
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
