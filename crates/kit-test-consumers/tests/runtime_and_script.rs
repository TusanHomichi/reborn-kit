//! End-to-end public-API proof combining `kit-pack` (`PackOrderGraph::from_content`),
//! `kit-runtime` (`HookRegistry`, `ProviderRegistry`, `CommandBuffer`), `kit-expr`,
//! and `kit-script` (`ScriptScheduler` driving cooperative coroutines that emit
//! capability-gated commands).

use kit_diag::SourceMap;
use kit_expr::{CompileLimits, HostRegistry, Signature, ValTy, compile};
use kit_pack::content::ContentSpec;
use kit_pack::discovery::open_pack;
use kit_pack::loader::{LoadOptions, load};
use kit_pack::manifest::{GameExt, PackId};
use kit_pack::num::FloatPolicy;
use kit_pack::source::MemorySource;
use kit_pack::ty::{DocSpec, Extras, Layout, PackSpec, StructTy, Ty};
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandPolicy, HookId, HookMeta, HookPhase, HookRegistry,
    PackOrderGraph, ProviderRegistry, ProviderSlotId, ProviderSource,
};
use kit_script::{
    HostStep, Instr, SchedulerBudget, SchedulerLimits, ScriptBudget, ScriptHost, ScriptProgram,
    ScriptScheduler, ScriptVal, YieldKind,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ext {}

impl GameExt for Ext {
    const NAMESPACE: &'static str = "demo";
}

fn minimal_spec() -> ContentSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "meta".to_owned(),
        DocSpec {
            root: Ty::Struct(StructTy::of(vec![])),
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    ContentSpec::builder(PackSpec {
        docs,
        budgets: Vec::new(),
    })
    .file("meta", "meta.json")
    .build()
    .unwrap()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GameCmd {
    SetFlag { key: String, val: bool },
    EmitBanner(String),
}

impl CommandPolicy for GameCmd {
    fn required_capability(&self) -> Option<&str> {
        match self {
            Self::SetFlag { .. } => Some("mod_state.write"),
            Self::EmitBanner(_) => None,
        }
    }

    fn state_key(&self) -> Option<&str> {
        match self {
            Self::SetFlag { key, .. } => Some(key.as_str()),
            Self::EmitBanner(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
enum GameOp {
    Banner,
}

struct CmdScriptHost {
    layer: usize,
    pack: PackId,
    caps: CapabilitySet,
    commands: CommandBuffer<GameCmd>,
}

impl ScriptHost<GameOp> for CmdScriptHost {
    fn exec(&mut self, op: &GameOp, args: &[ScriptVal]) -> Result<HostStep, String> {
        match op {
            GameOp::Banner => {
                let text = args
                    .first()
                    .and_then(ScriptVal::as_str)
                    .ok_or("Banner expects string")?;
                self.commands
                    .push(
                        self.layer,
                        &self.pack,
                        &self.caps,
                        GameCmd::EmitBanner(text.to_owned()),
                    )
                    .map_err(|e| e.to_string())?;
                Ok(HostStep::Return(ScriptVal::Unit))
            }
        }
    }

    fn write_flag(&mut self, key: &str, value: bool) -> Result<(), String> {
        self.commands
            .push(
                self.layer,
                &self.pack,
                &self.caps,
                GameCmd::SetFlag {
                    key: key.to_owned(),
                    val: value,
                },
            )
            .map_err(|e| e.to_string())
    }
}

#[test]
fn pack_order_drives_hooks_providers_and_capability_gated_script_coroutines() {
    let mut sources = SourceMap::new();
    let base_src = MemorySource::new("base")
        .with(
            "mod.json",
            json!({"schema_version":1,"id":"base","name":"Base","version":"1.0.0","kind":"base"})
                .to_string(),
        )
        .with("meta.json", "{}");
    let mod_a_src = MemorySource::new("mod-a").with(
        "mod.json",
        json!({"schema_version":1,"id":"mod-a","name":"A","version":"1.0.0","kind":"overlay","capabilities":["mod_state.write"]})
            .to_string(),
    );
    let mod_b_src = MemorySource::new("mod-b").with(
        "mod.json",
        json!({"schema_version":1,"id":"mod-b","name":"B","version":"1.0.0","kind":"overlay","load_after":["mod-a"]})
            .to_string(),
    );
    let base = open_pack::<Ext>(Arc::new(base_src), &mut sources).unwrap();
    let mod_a = open_pack::<Ext>(Arc::new(mod_a_src), &mut sources).unwrap();
    let mod_b = open_pack::<Ext>(Arc::new(mod_b_src), &mut sources).unwrap();

    let host_caps: BTreeSet<String> = ["mod_state.write"].into_iter().map(str::to_owned).collect();
    let opts = LoadOptions {
        host_caps: host_caps.clone(),
        ..LoadOptions::default()
    };
    let content = load(
        &minimal_spec(),
        &[&base, &mod_a, &mod_b],
        &opts,
        &mut sources,
    )
    .unwrap();
    let order = PackOrderGraph::from_content(&content);
    assert!(order.may_override(2, 1));

    // Register hooks & subsystem providers over the mounted order graph.
    let hook = HookId::new("battle.turn").unwrap();
    let mut hb = HookRegistry::<&'static str>::builder();
    hb.register(
        hook.clone(),
        HookMeta {
            layer: 1,
            pack: PackId::new("mod-a").unwrap(),
            handler_id: "a_rep".to_owned(),
            phase: HookPhase::Replace,
            priority: 0,
        },
        "a",
    );
    hb.register(
        hook.clone(),
        HookMeta {
            layer: 2,
            pack: PackId::new("mod-b").unwrap(),
            handler_id: "b_rep".to_owned(),
            phase: HookPhase::Replace,
            priority: 0,
        },
        "b",
    );
    let hooks = hb.build(&order).unwrap();
    assert_eq!(hooks.replace_for(&hook).unwrap().handler, "b");

    let slot = ProviderSlotId::new("ai.policy").unwrap();
    let mut pb = ProviderRegistry::<&'static str>::builder();
    pb.register(
        slot.clone(),
        ProviderSource {
            layer: 2,
            pack: PackId::new("mod-b").unwrap(),
            provider_id: "custom_ai".to_owned(),
        },
        "custom",
    );
    let providers = pb.build(&order).unwrap();
    assert_eq!(providers.get(&slot).unwrap().provider, "custom");

    // Run a cooperative script owned by mod-a emitting capability-gated commands.
    let expr = compile(
        "x > 5",
        &Signature::new(ValTy::Bool).param("x", ValTy::Int),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let prog = Arc::new(ScriptProgram::new(
        0,
        vec![expr],
        vec![
            Instr::Push(ScriptVal::Int(10)),
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 1,
            },
            Instr::WriteFlag("mod-a:ready".to_owned()),
            Instr::Yield(YieldKind::WaitSignal("confirm".to_owned())),
            Instr::HostCall {
                op: GameOp::Banner,
                arity: 1,
                step_cost: 1,
            },
            Instr::Return,
        ],
    ));

    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let cid = sched.spawn(PackId::new("mod-a").unwrap(), prog).unwrap();

    let granted = CapabilitySet::granted(&host_caps, &mod_a.manifest.capabilities);
    let mut host = CmdScriptHost {
        layer: 1,
        pack: PackId::new("mod-a").unwrap(),
        caps: granted,
        commands: CommandBuffer::new(16),
    };
    let r1 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert!(r1.faulted.is_empty());
    assert!(r1.completed.is_empty());
    assert_eq!(host.commands.len(), 1);

    sched
        .deliver_signal("confirm", &ScriptVal::str("Go!"), ScriptBudget::default())
        .unwrap();
    let r2 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert!(r2.faulted.is_empty());
    assert_eq!(r2.completed.len(), 1);
    assert_eq!(r2.completed[0].0, cid);

    let cmds = host.commands.drain();
    assert_eq!(
        cmds.into_iter().map(|e| e.command).collect::<Vec<_>>(),
        vec![
            GameCmd::SetFlag {
                key: "mod-a:ready".to_owned(),
                val: true
            },
            GameCmd::EmitBanner("Go!".to_owned()),
        ]
    );
}
