//! End-to-end public-API proof combining `kit-pack` (`PackOrderGraph::from_content`),
//! `kit-runtime` (`HookRegistry`, `ProviderRegistry`, `CommandBuffer`), `kit-expr`,
//! and `kit-script` (`ScriptScheduler` passing authoritative `ExecContext` so
//! mixed-owner coroutines cannot spoof capabilities or state namespaces).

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
    OrderGraphError, PackOrderGraph, ProviderRegistry, ProviderSlotId, ProviderSource,
};
use kit_script::{
    ExecContext, HostStep, Instr, SchedulerBudget, SchedulerLimits, ScriptBudget, ScriptError,
    ScriptHost, ScriptProgram, ScriptScheduler, ScriptVal, YieldKind,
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

/// Multi-pack authoritative script host looking up per-pack granted capabilities
/// from the scheduler-supplied [`ExecContext`].
struct MultiPackScriptHost {
    grants: BTreeMap<PackId, CapabilitySet>,
    commands: CommandBuffer<GameCmd>,
}

impl MultiPackScriptHost {
    fn caps_for(&self, pack: &PackId) -> CapabilitySet {
        self.grants.get(pack).cloned().unwrap_or_default()
    }
}

impl ScriptHost<GameOp> for MultiPackScriptHost {
    fn exec(
        &mut self,
        ctx: &ExecContext<'_>,
        op: &GameOp,
        args: &[ScriptVal],
    ) -> Result<HostStep, String> {
        let caps = self.caps_for(ctx.owner);
        match op {
            GameOp::Banner => {
                let text = args
                    .first()
                    .and_then(ScriptVal::as_str)
                    .ok_or("Banner expects string")?;
                self.commands
                    .push(
                        ctx.layer,
                        ctx.owner,
                        &caps,
                        GameCmd::EmitBanner(text.to_owned()),
                    )
                    .map_err(|e| e.to_string())?;
                Ok(HostStep::Return(ScriptVal::Unit))
            }
        }
    }

    fn write_flag(&mut self, ctx: &ExecContext<'_>, key: &str, value: bool) -> Result<(), String> {
        let caps = self.caps_for(ctx.owner);
        self.commands
            .push(
                ctx.layer,
                ctx.owner,
                &caps,
                GameCmd::SetFlag {
                    key: key.to_owned(),
                    val: value,
                },
            )
            .map_err(|e| e.to_string())
    }
}

#[test]
fn pack_order_drives_hooks_providers_and_mixed_owner_capability_isolation() {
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
    let order = PackOrderGraph::from_content(&content).unwrap();
    assert!(order.may_override(2, 1));

    // Mounted content with duplicate pack IDs (root + overlay sharing ID) must
    // be rejected by PackOrderGraph::from_content just like from_layers.
    let mut dup_sources = SourceMap::new();
    let dup_overlay_src = MemorySource::new("dup-base").with(
        "mod.json",
        json!({"schema_version":1,"id":"base","name":"Dup","version":"1.0.0","kind":"overlay"})
            .to_string(),
    );
    let dup_overlay = open_pack::<Ext>(Arc::new(dup_overlay_src), &mut dup_sources).unwrap();
    let dup_content = load(
        &minimal_spec(),
        &[&base, &dup_overlay],
        &opts,
        &mut dup_sources,
    )
    .unwrap();
    assert_eq!(
        PackOrderGraph::from_content(&dup_content),
        Err(OrderGraphError::DuplicatePackId {
            pack: PackId::new("base").unwrap()
        })
    );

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

    // Two coroutines share ONE scheduler:
    // - `mod-a` holds `mod_state.write` and writes `mod-a:ready` -> SUCCEEDS.
    // - `mod-b` lacks `mod_state.write` and tries to write `mod-a:ready` -> FAULTS cleanly!
    let expr = compile(
        "x > 5",
        &Signature::new(ValTy::Bool).param("x", ValTy::Int),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .unwrap();
    let prog_a = Arc::new(ScriptProgram::new(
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
    let prog_b_spoof = Arc::new(ScriptProgram::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Bool(true)),
            Instr::WriteFlag("mod-a:ready".to_owned()),
            Instr::Halt,
        ],
    ));

    let mut sched = ScriptScheduler::new(SchedulerLimits::default());
    let cid_a = sched
        .spawn(1, PackId::new("mod-a").unwrap(), prog_a)
        .unwrap();
    let cid_b = sched
        .spawn(2, PackId::new("mod-b").unwrap(), prog_b_spoof)
        .unwrap();

    let mut grants = BTreeMap::new();
    grants.insert(
        mod_a.manifest.id.clone(),
        CapabilitySet::granted(&host_caps, &mod_a.manifest.capabilities),
    );
    grants.insert(
        mod_b.manifest.id.clone(),
        CapabilitySet::granted(&host_caps, &mod_b.manifest.capabilities),
    );
    let mut host = MultiPackScriptHost {
        grants,
        commands: CommandBuffer::new(16),
    };

    let r1 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert!(r1.completed.is_empty());
    assert_eq!(r1.faulted.len(), 1);
    assert_eq!(r1.faulted[0].0, cid_b);
    assert!(matches!(
        r1.faulted[0].2,
        ScriptError::HostError { ref message, .. } if message.contains("mod_state.write")
    ));
    assert_eq!(host.commands.len(), 1);

    let sig_rep = sched.deliver_signal("confirm", &ScriptVal::str("Go!"), ScriptBudget::default());
    assert_eq!(sig_rep.woken, vec![cid_a]);
    assert!(sig_rep.faulted.is_empty());

    let r2 = sched.tick_all(&mut host, SchedulerBudget::default());
    assert!(r2.faulted.is_empty());
    assert_eq!(r2.completed.len(), 1);
    assert_eq!(r2.completed[0].0, cid_a);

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
