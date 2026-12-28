//! Integration tests for `kit-runtime`: 5-phase hooks, pack-order conflict
//! classification, replaceable subsystem providers, capability-gated command
//! buffers, and reentrancy budgets.

use kit_pack::manifest::PackId;
use kit_runtime::budget::DispatchTracker;
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandError, CommandPolicy, HookError, HookId, HookMeta,
    HookPhase, HookRegistry, PackOrderGraph, ProviderError, ProviderRegistry, ProviderSlotId,
    ProviderSource, RuntimeBudget, RuntimeBudgetError,
};
use std::collections::BTreeSet;

fn id(s: &str) -> PackId {
    PackId::new(s).expect("valid pack id")
}

#[test]
fn hooks_order_deterministically_and_classify_replace_conflicts() {
    let order = PackOrderGraph::from_layers(
        vec![id("base"), id("mod-a"), id("mod-b"), id("mod-c")],
        &[(3, 2)], // mod-c ordered after mod-b; mod-a and mod-b are unordered
    );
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
    // Root replace overridden by mod-b, then intentionally overridden by ordered mod-c.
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
    // even if an ordered mod-c sits on top of mod-b!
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
        errs.iter()
            .any(|e| matches!(e, HookError::UnorderedReplaceConflict(c) if c.earlier_pack == id("mod-a") && c.later_pack == id("mod-b"))),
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
    );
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

    // Unordered ai-c conflicting with ai-b fails.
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
fn command_buffer_enforces_capabilities_state_namespaces_and_capacity() {
    let host_caps: BTreeSet<String> = ["mod_state.write", "world.spawn"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let pack_caps: BTreeSet<String> = ["mod_state.write", "mod_state.write_any"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    // Granted = intersection: only `mod_state.write` (host did NOT offer `write_any`!).
    let granted = CapabilitySet::granted(&host_caps, &pack_caps);
    assert!(granted.contains("mod_state.write"));
    assert!(!granted.contains("mod_state.write_any"));
    assert!(!granted.contains("world.spawn"));

    let pack = id("hero-mod");
    let mut buf = CommandBuffer::new(2);

    // Always-allowed log command succeeds.
    buf.push(1, &pack, &granted, DemoCmd::Log("hi".to_owned()))
        .unwrap();

    // Missing capability rejected.
    assert!(matches!(
        buf.push(1, &pack, &granted, DemoCmd::SpawnUnit { unit_id: 7 }),
        Err(CommandError::MissingCapability { ref capability, .. }) if capability == "world.spawn"
    ));

    // Foreign state namespace rejected without host-granted cross-pack cap.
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

    // Malformed state key rejected.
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

    // Own state namespace succeeds.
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

    // Capacity limit enforced on 3rd push.
    assert!(matches!(
        buf.push(1, &pack, &granted, DemoCmd::Log("overflow".to_owned())),
        Err(CommandError::BufferFull { limit: 2 })
    ));

    let drained = buf.drain();
    assert_eq!(drained.len(), 2);
    assert!(buf.is_empty());

    // Reentrancy tracker enforces max_reentry_depth cleanly.
    let mut tracker = DispatchTracker::new();
    let budget = RuntimeBudget {
        max_reentry_depth: 2,
        ..RuntimeBudget::default()
    };
    let err = tracker
        .enter(budget, |t| t.enter(budget, |t2| t2.enter(budget, |_| ())))
        .unwrap()
        .unwrap()
        .expect_err("depth 3 exceeds max_reentry_depth 2");
    assert_eq!(err, RuntimeBudgetError::ReentryLimitExceeded { limit: 2 });
    assert_eq!(tracker.depth(), 0);
}
