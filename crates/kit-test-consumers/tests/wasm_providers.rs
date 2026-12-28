//! End-to-end consumer proof combining `kit-pack`, `kit-runtime`
//! (`PackOrderGraph`, `ProviderRegistry`, `CommandBuffer`), and `kit-wasm`
//! (`WasmEngine`, `HostLinker`, `WasmInstance`) for replaceable WASM subsystem
//! providers.

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandPolicy, PackOrderGraph, ProviderError, ProviderRegistry,
    ProviderSlotId, ProviderSource,
};
use kit_wasm::{
    HostCaller, HostLinker, WasmEngine, WasmError, WasmHostTrap, WasmInstance, WasmLimits,
    WasmPolicy,
};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
enum SimCommand {
    SetState { key: String, val: i32 },
}

impl CommandPolicy for SimCommand {
    fn required_capability(&self) -> Option<&str> {
        Some("mod_state.write")
    }
    fn state_key(&self) -> Option<&str> {
        match self {
            Self::SetState { key, .. } => Some(key),
        }
    }
}

struct SimHost {
    commands: CommandBuffer<SimCommand>,
}

fn id(raw: &str) -> PackId {
    PackId::new(raw).unwrap()
}

fn caps(names: &[&str]) -> CapabilitySet {
    let set: BTreeSet<String> = names.iter().map(|s| (*s).to_owned()).collect();
    CapabilitySet::granted(&set, &set)
}

#[test]
fn replaceable_wasm_ai_provider_resolves_conflicts_and_emits_capability_gated_commands() {
    // 1. Two unordered overlays claiming the `enemy_ai` provider slot conflict;
    //    explicit `load_after` ordering selects the winning WASM provider cleanly.
    let unordered =
        PackOrderGraph::from_layers(vec![id("base"), id("mod-a"), id("mod-b")], &[]).unwrap();
    let ordered =
        PackOrderGraph::from_layers(vec![id("base"), id("mod-a"), id("mod-b")], &[(2, 1)]).unwrap();

    let policy = WasmPolicy::default().allow_import_module("sim");
    let engine = WasmEngine::new(policy).unwrap();

    let mod_a_wasm = wat::parse_str(
        r#"
        (module
            (func (export "choose_action") (param $hp i32) (result i32)
                (i32.add (local.get $hp) (i32.const 1))
            )
        )
        "#,
    )
    .unwrap();
    let mod_b_wasm = wat::parse_str(
        r#"
        (module
            (import "sim" "set_state" (func $set_state (param i32 i32 i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "mod-b:aggro")
            (data (i32.const 32) "mod-a:stolen")
            (func (export "choose_action") (param $hp i32) (result i32)
                (call $set_state (i32.const 0) (i32.const 11) (local.get $hp))
                (i32.mul (local.get $hp) (i32.const 2))
            )
            (func (export "attempt_spoof") (result i32)
                (call $set_state (i32.const 32) (i32.const 12) (i32.const 99))
                (i32.const 0)
            )
        )
        "#,
    )
    .unwrap();

    let compiled_a = engine.compile(id("mod-a"), 1, &mod_a_wasm).unwrap();
    let compiled_b = engine.compile(id("mod-b"), 2, &mod_b_wasm).unwrap();

    let slot = ProviderSlotId::new("enemy_ai").unwrap();
    let src_a = ProviderSource {
        layer: 1,
        pack: id("mod-a"),
        provider_id: "ai-a".to_owned(),
    };
    let src_b = ProviderSource {
        layer: 2,
        pack: id("mod-b"),
        provider_id: "ai-b".to_owned(),
    };

    let mut reg_unordered = ProviderRegistry::builder();
    reg_unordered.register(slot.clone(), src_a.clone(), compiled_a.clone());
    reg_unordered.register(slot.clone(), src_b.clone(), compiled_b.clone());
    let errs = reg_unordered.build(&unordered).unwrap_err();
    assert!(matches!(
        errs.as_slice(),
        [ProviderError::UnorderedConflict(_)]
    ));

    let mut reg_ordered = ProviderRegistry::builder();
    reg_ordered.register(slot.clone(), src_a, compiled_a);
    reg_ordered.register(slot.clone(), src_b, compiled_b);
    let registry = reg_ordered.build(&ordered).unwrap();
    let winner = registry.get(&slot).unwrap();
    assert_eq!(winner.source.pack.as_str(), "mod-b");

    // 2. Host linker routes guest `sim.set_state` through `CommandBuffer::push`
    //    using the authoritative `caller.owner()` and `caller.granted()`.
    let mut linker = HostLinker::<SimHost>::new(&engine);
    linker
        .func_wrap_capable(
            "sim",
            "set_state",
            "mod_state.write",
            5,
            |mut caller: HostCaller<'_, SimHost>, ptr: u32, len: u32, val: i32| {
                let key = caller.read_utf8("memory", ptr, len)?;
                let layer = caller.layer();
                let owner = caller.owner().clone();
                let granted = caller.granted().clone();
                caller
                    .user_mut()
                    .commands
                    .push(layer, &owner, &granted, SimCommand::SetState { key, val })
                    .map_err(|err| WasmHostTrap::Message(err.to_string()))
            },
        )
        .unwrap();

    // 3. Winning provider writes its own namespace cleanly.
    let mut inst = WasmInstance::instantiate(
        &engine,
        &winner.provider,
        &linker,
        caps(&["mod_state.write"]),
        WasmLimits::default(),
        SimHost {
            commands: CommandBuffer::new(16),
        },
    )
    .unwrap();

    let out = inst.call::<i32, i32>("choose_action", 15).unwrap();
    assert_eq!(out.value, 30);
    assert_eq!(out.host_calls, 1);
    assert_eq!(inst.user().commands.len(), 1);
    assert_eq!(
        inst.user().commands.entries()[0].command,
        SimCommand::SetState {
            key: "mod-b:aggro".to_owned(),
            val: 15,
        }
    );

    // 4. Attempting to write another pack's namespace (`mod-a:stolen`) traps
    //    via CommandBuffer's ForeignNamespace guard and poisons the instance.
    let err = inst.call::<(), i32>("attempt_spoof", ()).unwrap_err();
    assert!(
        matches!(err, WasmError::HostTrap { ref message, fuel_used } if message.contains("mod-a") && fuel_used > 0)
    );
    assert!(inst.is_poisoned());
    assert_eq!(inst.user().commands.len(), 1);
}
