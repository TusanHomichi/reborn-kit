//! Integration tests for `kit-script`: cooperative coroutine VM, embedded
//! `kit-expr` evaluation, frame/signal/host waits, subroutines, budgets, static
//! validation, and deterministic multi-coroutine scheduling.

use kit_expr::{CompileLimits, HostRegistry, Signature, ValTy, compile};
use kit_pack::manifest::PackId;
use kit_script::{
    HostStep, Instr, SchedulerBudget, SchedulerLimits, ScriptBudget, ScriptError, ScriptHost,
    ScriptLimits, ScriptProgram, ScriptScheduler, ScriptVal, ScriptValidateError, ScriptVm,
    VmState, VmYield, WaitReason, YieldKind,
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
}

impl ScriptHost<DemoOp> for DemoHost {
    fn exec(&mut self, op: &DemoOp, args: &[ScriptVal]) -> Result<HostStep, String> {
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

    fn read_flag(&mut self, key: &str) -> Result<bool, String> {
        Ok(*self.flags.get(key).unwrap_or(&false))
    }

    fn write_flag(&mut self, key: &str, value: bool) -> Result<(), String> {
        self.flags.insert(key.to_owned(), value);
        Ok(())
    }

    fn read_var(&mut self, key: &str) -> Result<i64, String> {
        Ok(*self.vars.get(key).unwrap_or(&0))
    }

    fn write_var(&mut self, key: &str, value: i64) -> Result<(), String> {
        self.vars.insert(key.to_owned(), value);
        Ok(())
    }
}

#[test]
fn coroutine_runs_embedded_expr_waits_frames_and_resumes_host_choice() {
    // Embedded expression: (x * 10) + choice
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
            Instr::Pop, // discard Unit return of Log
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

    let mut host = DemoHost::default();
    let mut vm = ScriptVm::new(prog, &ScriptLimits::default()).unwrap();
    let budget = ScriptBudget::default();

    // Tick 1: logs "hello" and suspends for WaitFrames(2) -> 1 frame remaining.
    assert_eq!(
        vm.step_tick(&mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Frames(1))
    );
    assert_eq!(host.log, vec!["hello"]);

    // Tick 2: decrements remaining frames to 0.
    assert_eq!(
        vm.step_tick(&mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Frames(0))
    );

    // Tick 3: resumes, hits AskChoice { token: 99 } -> yields WaitReason::Host(99).
    assert_eq!(
        vm.step_tick(&mut host, budget).unwrap(),
        VmYield::Suspended(WaitReason::Host(99))
    );

    // Resume with player choice = 7 -> EvalExpr(4, 7) = 47 -> writes var & returns 47!
    vm.resume_host(99, ScriptVal::Int(7), budget).unwrap();
    assert_eq!(
        vm.step_tick(&mut host, budget).unwrap(),
        VmYield::Completed(ScriptVal::Int(47))
    );
    assert_eq!(host.vars.get("demo:score"), Some(&47));
    assert_eq!(vm.state(), &VmState::Completed);
}

#[test]
fn subroutines_recursion_limit_and_scheduler_signal_isolation() {
    let inc_sig = Signature::new(ValTy::Int).param("v", ValTy::Int);
    let inc_expr2 = compile(
        "v + 1",
        &inc_sig,
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    // 0: Push(41)
    // 1: Call { target: 5, arity: 1 }
    // 2: WriteVar("a:ans")
    // 3: Yield(WaitSignal("go"))
    // 4: Return
    // 5: LoadLocal(0)
    // 6: EvalExpr { expr_index: 0, arg_count: 1 }
    // 7: Return
    let prog_good = Arc::new(ScriptProgram::<DemoOp>::new(
        1,
        vec![inc_expr2],
        vec![
            Instr::Push(ScriptVal::Int(41)),
            Instr::Call {
                target: 5,
                arity: 1,
            },
            Instr::WriteVar("a:ans".to_owned()),
            Instr::Yield(YieldKind::WaitSignal("go".to_owned())),
            Instr::Return,
            Instr::LoadLocal(0),
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 1,
            },
            Instr::Return,
        ],
    ));

    // Program B: infinite recursion -> faults cleanly without affecting Program A!
    let prog_bad = Arc::new(ScriptProgram::<DemoOp>::new(
        0,
        vec![],
        vec![Instr::Call {
            target: 0,
            arity: 0,
        }],
    ));

    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let id_a = sched
        .spawn(PackId::new("mod-a").unwrap(), prog_good)
        .unwrap();
    let id_b = sched
        .spawn(PackId::new("mod-b").unwrap(), prog_bad)
        .unwrap();

    let mut host = DemoHost::default();
    let rep1 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert_eq!(host.vars.get("a:ans"), Some(&42));
    assert_eq!(rep1.completed.len(), 0);
    assert_eq!(rep1.faulted.len(), 1);
    assert_eq!(rep1.faulted[0].0, id_b);
    assert!(matches!(
        rep1.faulted[0].2,
        ScriptError::CallDepthExceeded { .. }
    ));
    assert_eq!(sched.active_count(), 1);

    // Deliver signal "go" -> wakes id_a deterministically.
    let woken = sched
        .deliver_signal("go", &ScriptVal::Int(100), ScriptBudget::default())
        .unwrap();
    assert_eq!(woken, vec![id_a]);

    let rep2 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert_eq!(rep2.completed.len(), 1);
    assert_eq!(rep2.completed[0].0, id_a);
    assert_eq!(rep2.completed[0].2, ScriptVal::Int(100));
    assert_eq!(sched.active_count(), 0);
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
