//! Integration tests for `kit-runtime`: 5-phase hooks, pack-order conflict
//! classification, replaceable subsystem providers, capability-gated command
//! buffers, and unwind-safe reentrancy/hook budgets.

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandError, CommandPolicy, DispatchTracker, HookError, HookId,
    HookMeta, HookPhase, HookRegistry, OrderGraphError, PackOrderGraph, ProviderError,
    ProviderRegistry, ProviderSlotId, ProviderSource, RuntimeBudget, RuntimeBudgetError,
};
use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

fn id(s: &str) -> PackId {
    PackId::new(s).expect("valid pack id")
}

#[test]
fn order_graph_rejects_duplicate_pack_ids_and_closes_chains_efficiently() {
    let dup = PackOrderGraph::from_layers(vec![id("base"), id("a"), id("a")], &[(2, 1)])
        .expect_err("duplicate pack id must fail");
    assert_eq!(dup, OrderGraphError::DuplicatePackId { pack: id("a") });

    // 64-overlay chain transitive closure completes instantaneously in O(V*(V+E)).
    let mut packs = vec![id("base")];
    let mut edges = Vec::new();
    for i in 1..=64usize {
        packs.push(id(&format!("mod-{i}")));
        if i > 1 {
            edges.push((i, i - 1));
        }
    }
    let graph = PackOrderGraph::from_layers(packs, &edges).unwrap();
    assert!(graph.may_override(64, 1));
    assert!(graph.may_override(64, 0));
    assert!(!graph.may_override(1, 64));
}

#[test]
fn hooks_order_deterministically_and_classify_replace_conflicts() {
    let order = PackOrderGraph::from_layers(
        vec![id("base"), id("mod-a"), id("mod-b"), id("mod-c")],
        &[(3, 2)], // mod-c ordered after mod-b; mod-a and mod-b are unordered
    )
    .unwrap();
    let dmg = HookId::new("battle.damage").unwrap();

    // Ordered `Before` / `After` / `Observe` compose cleanly by (priority desc, layer asc, seq asc).
    let mut b = HookRegistry::<&'static str>::builder();
    b.register(
        dmg.clone(),
        HookMeta {
            layer: 1,
            pack: id("mod-a"),
            handler_id: "low_prio".to_owned(),
            phase: HookPhase::Before,
            priority: 10,
        },
        "a_before",
    );
    b.register(
        dmg.clone(),
        HookMeta {
            layer: 2,
            pack: id("mod-b"),
            handler_id: "high_prio".to_owned(),
            phase: HookPhase::Before,
            priority: 50,
        },
        "b_before",
    );
    b.register(
        dmg.clone(),
        HookMeta {
            layer: 0,
            pack: id("base"),
            handler_id: "root_default".to_owned(),
            phase: HookPhase::Replace,
            priority: 0,
        },
        "root_replace",
    );
    b.register(
        dmg.clone(),
        HookMeta {
            layer: 2,
            pack: id("mod-b"),
            handler_id: "b_replace".to_owned(),
            phase: HookPhase::Replace,
            priority: 0,
        },
        "b_replace",
    );
    b.register(
        dmg.clone(),
        HookMeta {
            layer: 3,
            pack: id("mod-c"),
            handler_id: "c_replace".to_owned(),
            phase: HookPhase::Replace,
            priority: 0,
        },
        "c_replace",
    );

    let reg = b.build(&order).expect("ordered replace succeeds");
    let before: Vec<&str> = reg
        .handlers(&dmg, HookPhase::Before)
        .iter()
        .map(|h| h.handler)
        .collect();
    assert_eq!(before, vec!["b_before", "a_before"]);
    let rep = reg.replace_for(&dmg).expect("winning replace");
    assert_eq!(rep.handler, "c_replace");
    assert_eq!(rep.meta.pack, id("mod-c"));

    // Unordered overlays (mod-a and mod-b) both claiming Replace MUST fail,
    // even if an ordered mod-c sits on top of mod-b.
    let mut conflict_b = HookRegistry::<&'static str>::builder();
    for (layer, pack, handler) in [
        (1, "mod-a", "a_rep"),
        (2, "mod-b", "b_rep"),
        (3, "mod-c", "c_rep"),
    ] {
        conflict_b.register(
            dmg.clone(),
            HookMeta {
                layer,
                pack: id(pack),
                handler_id: handler.to_owned(),
                phase: HookPhase::Replace,
                priority: 0,
            },
            handler,
        );
    }
    let errs = conflict_b
        .build(&order)
        .expect_err("unordered replace conflict");
    assert!(
        errs.iter().any(|e| matches!(
            e,
            HookError::UnorderedReplaceConflict(c)
                if c.earlier_pack == id("mod-a") && c.later_pack == id("mod-b")
        )),
        "unexpected errors: {errs:?}"
    );

    // Intra-pack duplicate Replace is rejected.
    let mut dup_b = HookRegistry::<&'static str>::builder();
    for handler in ["first", "second"] {
        dup_b.register(
            dmg.clone(),
            HookMeta {
                layer: 1,
                pack: id("mod-a"),
                handler_id: handler.to_owned(),
                phase: HookPhase::Replace,
                priority: 0,
            },
            handler,
        );
    }
    let dup_errs = dup_b.build(&order).expect_err("duplicate replace in pack");
    assert!(matches!(
        dup_errs[0],
        HookError::DuplicateReplaceInPack { .. }
    ));
}

#[test]
fn provider_registry_keeps_native_defaults_and_rejects_unordered_conflicts() {
    let order = PackOrderGraph::from_layers(
        vec![id("base"), id("ai-a"), id("ai-b"), id("ai-c")],
        &[(2, 1)], // ai-b ordered after ai-a; ai-c unordered with both
    )
    .unwrap();
    let ai_slot = ProviderSlotId::new("ai.enemy_policy").unwrap();
    let unused_slot = ProviderSlotId::new("battle.turn_order").unwrap();

    let mut b = ProviderRegistry::<&'static str>::builder();
    b.register(
        ai_slot.clone(),
        ProviderSource {
            layer: 1,
            pack: id("ai-a"),
            provider_id: "smart_a".to_owned(),
        },
        "impl_a",
    );
    b.register(
        ai_slot.clone(),
        ProviderSource {
            layer: 2,
            pack: id("ai-b"),
            provider_id: "smart_b".to_owned(),
        },
        "impl_b",
    );
    let reg = b.build(&order).expect("ordered override succeeds");
    assert_eq!(reg.get(&ai_slot).unwrap().provider, "impl_b");
    assert!(
        reg.get(&unused_slot).is_none(),
        "unoverridden uses native default"
    );

    let mut bad = ProviderRegistry::<&'static str>::builder();
    bad.register(
        ai_slot.clone(),
        ProviderSource {
            layer: 2,
            pack: id("ai-b"),
            provider_id: "smart_b".to_owned(),
        },
        "impl_b",
    );
    bad.register(
        ai_slot,
        ProviderSource {
            layer: 3,
            pack: id("ai-c"),
            provider_id: "smart_c".to_owned(),
        },
        "impl_c",
    );
    let errs = bad.build(&order).expect_err("unordered provider conflict");
    assert!(matches!(errs[0], ProviderError::UnorderedConflict(_)));
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DemoCmd {
    Log(String),
    SetFlag { key: String, val: bool },
    SpawnUnit { unit_id: u32 },
}

impl CommandPolicy for DemoCmd {
    fn required_capability(&self) -> Option<&str> {
        match self {
            Self::Log(_) => None,
            Self::SetFlag { .. } => Some("mod_state.write"),
            Self::SpawnUnit { .. } => Some("world.spawn"),
        }
    }

    fn state_key(&self) -> Option<&str> {
        match self {
            Self::SetFlag { key, .. } => Some(key.as_str()),
            _ => None,
        }
    }

    fn cross_pack_state_capability(&self) -> Option<&str> {
        Some("mod_state.write_any")
    }
}

#[test]
fn command_buffer_and_unwind_safe_dispatch_tracker_enforce_all_limits() {
    let host_caps: BTreeSet<String> = ["mod_state.write", "world.spawn"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let pack_caps: BTreeSet<String> = ["mod_state.write", "mod_state.write_any"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let granted = CapabilitySet::granted(&host_caps, &pack_caps);
    assert!(granted.contains("mod_state.write"));
    assert!(!granted.contains("mod_state.write_any"));
    assert!(!granted.contains("world.spawn"));

    let pack = id("hero-mod");
    let mut buf = CommandBuffer::new(2);
    buf.push(1, &pack, &granted, DemoCmd::Log("hi".to_owned()))
        .unwrap();

    assert!(matches!(
        buf.push(1, &pack, &granted, DemoCmd::SpawnUnit { unit_id: 7 }),
        Err(CommandError::MissingCapability { ref capability, .. }) if capability == "world.spawn"
    ));
    assert!(matches!(
        buf.push(
            1,
            &pack,
            &granted,
            DemoCmd::SetFlag {
                key: "other-mod:flag".to_owned(),
                val: true
            }
        ),
        Err(CommandError::ForeignNamespace { ref owner, .. }) if owner == "other-mod"
    ));
    assert!(matches!(
        buf.push(
            1,
            &pack,
            &granted,
            DemoCmd::SetFlag {
                key: "missing_colon".to_owned(),
                val: true
            }
        ),
        Err(CommandError::InvalidStateKey { .. })
    ));

    buf.push(
        1,
        &pack,
        &granted,
        DemoCmd::SetFlag {
            key: "hero-mod:boss_defeated".to_owned(),
            val: true,
        },
    )
    .unwrap();
    assert!(matches!(
        buf.push(1, &pack, &granted, DemoCmd::Log("overflow".to_owned())),
        Err(CommandError::BufferFull { limit: 2 })
    ));

    let drained = buf.drain();
    assert_eq!(drained.len(), 2);
    assert!(buf.is_empty());

    // DispatchTracker: reentry limit, hook-count enforcement, and unwind safety!
    let mut tracker = DispatchTracker::new();
    let budget = RuntimeBudget {
        max_hooks_per_event: 2,
        max_reentry_depth: 2,
        ..RuntimeBudget::default()
    };

    // Caught nested panic MUST restore depth back to 0.
    let panic_res = catch_unwind(AssertUnwindSafe(|| {
        let _ = tracker.enter(budget, |s1| {
            let _ = s1.enter_nested(|_s2| -> () {
                panic!("simulated handler panic");
            });
        });
    }));
    assert!(panic_res.is_err());
    assert_eq!(
        tracker.depth(),
        0,
        "depth must unwind cleanly to 0 after caught panic"
    );

    // Subsequent normal nested dispatch, hook charging, and per-event command
    // limits work cleanly even when the CommandBuffer has greater capacity.
    let res = tracker
        .enter(
            RuntimeBudget {
                max_hooks_per_event: 2,
                max_reentry_depth: 2,
                max_commands_per_event: 2,
            },
            |s1| {
                s1.record_hook().unwrap();
                s1.record_hook().unwrap();
                assert_eq!(
                    s1.record_hook(),
                    Err(RuntimeBudgetError::TooManyHooks { limit: 2 })
                );

                let mut big_buf = CommandBuffer::new(100);
                // Rejected command must not consume per-event command budget.
                assert!(matches!(
                    s1.push_command(
                        &mut big_buf,
                        1,
                        &pack,
                        &granted,
                        DemoCmd::SetFlag {
                            key: "other-mod:nope".to_owned(),
                            val: true,
                        },
                    ),
                    Err(CommandError::ForeignNamespace { .. })
                ));
                assert_eq!(s1.commands_used(), 0);

                // Two valid commands succeed; the third hits max_commands_per_event
                // even though big_buf has capacity 100.
                s1.push_command(
                    &mut big_buf,
                    1,
                    &pack,
                    &granted,
                    DemoCmd::SetFlag {
                        key: "hero-mod:one".to_owned(),
                        val: true,
                    },
                )
                .unwrap();
                s1.push_command(
                    &mut big_buf,
                    1,
                    &pack,
                    &granted,
                    DemoCmd::SetFlag {
                        key: "hero-mod:two".to_owned(),
                        val: false,
                    },
                )
                .unwrap();
                assert_eq!(s1.commands_used(), 2);
                assert_eq!(
                    s1.push_command(
                        &mut big_buf,
                        1,
                        &pack,
                        &granted,
                        DemoCmd::SetFlag {
                            key: "hero-mod:three".to_owned(),
                            val: true,
                        },
                    ),
                    Err(CommandError::EventLimitExceeded { limit: 2 })
                );
                assert_eq!(
                    s1.record_command(),
                    Err(RuntimeBudgetError::TooManyCommands { limit: 2 })
                );
                assert_eq!(big_buf.len(), 2);

                s1.enter_nested(|s2| s2.enter_nested(|_| ()))
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        res,
        Err(RuntimeBudgetError::ReentryLimitExceeded { limit: 2 })
    );
    assert_eq!(tracker.depth(), 0);
}
