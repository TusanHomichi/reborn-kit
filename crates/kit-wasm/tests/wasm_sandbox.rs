//! Comprehensive integration tests for `kit-wasm`: determinism, fuel metering
//! (including host-call fuel and error accounting), WASI/import rejection,
//! memory/table `StoreLimits`, recursion/stack limits, capability gating,
//! bounded linear-memory I/O, float policy, start-fn policy, and trap poisoning.

use kit_pack::manifest::PackId;
use kit_runtime::CapabilitySet;
use kit_wasm::{
    HostCaller, HostLinker, WasmEngine, WasmError, WasmHostTrap, WasmInstance, WasmLimits,
    WasmPolicy,
};
use std::collections::BTreeSet;

fn wat_bytes(src: &str) -> Vec<u8> {
    wat::parse_str(src).expect("valid WAT test fixture")
}

fn id(raw: &str) -> PackId {
    PackId::new(raw).expect("valid pack id")
}

fn caps(names: &[&str]) -> CapabilitySet {
    let set: BTreeSet<String> = names.iter().map(|s| (*s).to_owned()).collect();
    CapabilitySet::granted(&set, &set)
}

#[test]
fn pure_compute_module_is_bit_for_bit_deterministic_with_exact_fuel() {
    let wasm = wat_bytes(
        r#"
        (module
            (func (export "score") (param $a i64) (param $b i64) (result i64)
                (local $i i64)
                (local $acc i64)
                (local.set $acc (local.get $a))
                (loop $l
                    (if (i64.lt_s (local.get $i) (local.get $b))
                        (then
                            (local.set $acc (i64.add (local.get $acc) (i64.mul (local.get $i) (i64.const 3))))
                            (local.set $i (i64.add (local.get $i) (i64.const 1)))
                            (br $l)
                        )
                    )
                )
                (local.get $acc)
            )
        )
        "#,
    );

    let engine = WasmEngine::new(WasmPolicy::default()).unwrap();
    let module = engine.compile(id("rules-mod"), 1, &wasm).unwrap();
    assert!(module.has_export("score"));
    assert!(module.imports().is_empty());

    let linker = HostLinker::<()>::new(&engine);
    let mut inst1 = WasmInstance::instantiate(
        &engine,
        &module,
        &linker,
        CapabilitySet::new(),
        WasmLimits::default(),
        (),
    )
    .unwrap();
    let mut inst2 = WasmInstance::instantiate(
        &engine,
        &module,
        &linker,
        CapabilitySet::new(),
        WasmLimits::default(),
        (),
    )
    .unwrap();

    let out1 = inst1.call::<(i64, i64), i64>("score", (10, 20)).unwrap();
    let out2 = inst2.call::<(i64, i64), i64>("score", (10, 20)).unwrap();
    assert_eq!(out1, out2);
    assert_eq!(out1.value, 10 + (0..20).map(|i| i * 3).sum::<i64>());
    assert!(out1.fuel_used > 0);
    assert_eq!(out1.host_calls, 0);
}

#[test]
fn rejects_wasi_imports_disallowed_namespaces_oversized_and_non_binary() {
    let wasi_policy = WasmPolicy::default().allow_import_module("wasi_snapshot_preview1");
    assert!(matches!(
        WasmEngine::new(wasi_policy),
        Err(WasmError::InvalidConfig { .. })
    ));

    let engine = WasmEngine::new(WasmPolicy::default().allow_import_module("game")).unwrap();

    // WASI import rejected at compile time.
    let wasi_wasm = wat_bytes(
        r#"
        (module
            (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
        )
        "#,
    );
    assert!(matches!(
        engine.compile(id("evil"), 1, &wasi_wasm),
        Err(WasmError::DisallowedImport { ref module, .. }) if module == "wasi_snapshot_preview1"
    ));

    // Unlisted namespace rejected.
    let env_wasm = wat_bytes(r#"(module (import "env" "abort" (func)))"#);
    assert!(matches!(
        engine.compile(id("evil"), 1, &env_wasm),
        Err(WasmError::DisallowedImport { ref module, .. }) if module == "env"
    ));

    // Non-binary WAT text rejected.
    assert!(matches!(
        engine.compile(id("evil"), 1, b"(module)"),
        Err(WasmError::InvalidModule { .. })
    ));

    // Oversized binary rejected before parsing.
    let tiny_engine = WasmEngine::new(WasmPolicy {
        max_module_bytes: 8,
        ..WasmPolicy::default()
    })
    .unwrap();
    assert!(matches!(
        tiny_engine.compile(id("big"), 1, &[0, b'a', b's', b'm', 1, 0, 0, 0, 99]),
        Err(WasmError::ModuleTooLarge { size: 9, limit: 8 })
    ));

    // Floats rejected by default; accepted when allow_floats = true (with canonical NaN).
    let float_wasm = wat_bytes(
        r#"
        (module
            (func (export "nan_bits") (result i32)
                (i32.reinterpret_f32 (f32.div (f32.const 0.0) (f32.const 0.0)))
            )
        )
        "#,
    );
    assert!(matches!(
        engine.compile(id("fp"), 1, &float_wasm),
        Err(WasmError::InvalidModule { .. })
    ));
    let fp_engine = WasmEngine::new(WasmPolicy {
        allow_floats: true,
        ..WasmPolicy::default()
    })
    .unwrap();
    let fp_mod = fp_engine.compile(id("fp"), 1, &float_wasm).unwrap();
    let fp_linker = HostLinker::<()>::new(&fp_engine);
    let mut fp_inst = WasmInstance::instantiate(
        &fp_engine,
        &fp_mod,
        &fp_linker,
        CapabilitySet::new(),
        WasmLimits::default(),
        (),
    )
    .unwrap();
    let bits = fp_inst.call::<(), i32>("nan_bits", ()).unwrap().value;
    // Wasm 3.0 deterministic profile canonicalizes quiet NaN to 0x7fc0_0000.
    assert_eq!(bits as u32, 0x7fc0_0000);
}

#[test]
fn infinite_loop_recursion_memory_growth_and_start_fn_are_bounded_and_poison_instance() {
    // 1. Infinite loop hits OutOfFuel, reports exact fuel_used, and poisons instance.
    let loop_wasm = wat_bytes(
        r#"
        (module
            (func (export "spin")
                (loop $l (br $l))
            )
            (func (export "ok") (result i32) (i32.const 7))
        )
        "#,
    );
    let engine = WasmEngine::new(WasmPolicy::default()).unwrap();
    let loop_mod = engine.compile(id("spin"), 1, &loop_wasm).unwrap();
    let linker = HostLinker::<()>::new(&engine);
    let mut inst = WasmInstance::instantiate(
        &engine,
        &loop_mod,
        &linker,
        CapabilitySet::new(),
        WasmLimits {
            call_fuel: 500,
            ..WasmLimits::default()
        },
        (),
    )
    .unwrap();
    let err = inst.call::<(), ()>("spin", ()).unwrap_err();
    assert!(matches!(err, WasmError::OutOfFuel { fuel_used } if fuel_used > 0 && fuel_used <= 500));
    assert!(inst.is_poisoned());
    assert_eq!(
        inst.call::<(), i32>("ok", ()),
        Err(WasmError::InstancePoisoned)
    );

    // 2. Unbounded recursion traps deterministically via max_recursion_depth.
    let rec_wasm = wat_bytes(
        r#"
        (module
            (func $f (export "recurse") (param i32) (result i32)
                (i32.add (i32.const 1) (call $f (local.get 0)))
            )
        )
        "#,
    );
    let rec_engine = WasmEngine::new(WasmPolicy {
        max_recursion_depth: 16,
        ..WasmPolicy::default()
    })
    .unwrap();
    let rec_mod = rec_engine.compile(id("rec"), 1, &rec_wasm).unwrap();
    let rec_linker = HostLinker::<()>::new(&rec_engine);
    let mut rec_inst = WasmInstance::instantiate(
        &rec_engine,
        &rec_mod,
        &rec_linker,
        CapabilitySet::new(),
        WasmLimits::default(),
        (),
    )
    .unwrap();
    let rec_err = rec_inst.call::<i32, i32>("recurse", 1).unwrap_err();
    assert!(
        matches!(rec_err, WasmError::Trap { ref code, fuel_used, .. } if code.as_deref() == Some("StackOverflow") && fuel_used > 0)
    );

    // 3. Linear memory growth beyond max_memory_bytes is denied by StoreLimits.
    let mem_wasm = wat_bytes(
        r#"
        (module
            (memory (export "memory") 1)
            (func (export "grow_by") (param $pages i32) (result i32)
                (memory.grow (local.get $pages))
            )
        )
        "#,
    );
    let mem_mod = engine.compile(id("mem"), 1, &mem_wasm).unwrap();
    let mut mem_inst = WasmInstance::instantiate(
        &engine,
        &mem_mod,
        &linker,
        CapabilitySet::new(),
        WasmLimits {
            max_memory_bytes: 2 * 65_536, // 2 pages max
            ..WasmLimits::default()
        },
        (),
    )
    .unwrap();
    assert_eq!(mem_inst.call::<i32, i32>("grow_by", 1).unwrap().value, 1);
    assert_eq!(
        mem_inst.call::<i32, i32>("grow_by", 1).unwrap().value,
        -1,
        "third page must be denied by StoreLimits"
    );

    // 4. `start` function is rejected by default; when opt-in enabled, bounded by instantiation_fuel.
    let start_wasm = wat_bytes(
        r#"
        (module
            (func $init (loop $l (br $l)))
            (start $init)
        )
        "#,
    );
    assert!(matches!(
        engine.compile(id("start-evil"), 1, &start_wasm),
        Err(WasmError::InvalidModule { .. })
    ));
    let start_engine = WasmEngine::new(WasmPolicy {
        allow_start_fn: true,
        ..WasmPolicy::default()
    })
    .unwrap();
    let start_mod = start_engine
        .compile(id("start-evil"), 1, &start_wasm)
        .unwrap();
    let start_linker = HostLinker::<()>::new(&start_engine);
    let start_err = WasmInstance::instantiate(
        &start_engine,
        &start_mod,
        &start_linker,
        CapabilitySet::new(),
        WasmLimits {
            instantiation_fuel: 200,
            ..WasmLimits::default()
        },
        (),
    )
    .err()
    .expect("infinite start function must run out of instantiation fuel");
    assert!(
        matches!(start_err, WasmError::OutOfFuel { fuel_used } if fuel_used > 0 && fuel_used <= 200)
    );
}

#[test]
fn host_calls_enforce_mandatory_fuel_capabilities_and_bounded_memory_io() {
    #[derive(Default)]
    struct GameHost {
        draws: u64,
        written: Vec<(String, String)>,
    }

    let policy = WasmPolicy::default().allow_import_module("game");
    let engine = WasmEngine::new(policy).unwrap();
    let mut linker = HostLinker::<GameHost>::new(&engine);

    // Zero step_cost is forbidden.
    assert!(matches!(
        linker.func_wrap("game", "bad", 0, |_c: HostCaller<'_, GameHost>| Ok(())),
        Err(WasmError::InvalidConfig { .. })
    ));
    // Unlisted module namespace is forbidden.
    assert!(matches!(
        linker.func_wrap("other", "bad", 1, |_c: HostCaller<'_, GameHost>| Ok(())),
        Err(WasmError::InvalidConfig { .. })
    ));

    linker
        .func_wrap(
            "game",
            "draw",
            25,
            |mut caller: HostCaller<'_, GameHost>, modulus: i32| -> Result<i32, WasmHostTrap> {
                if modulus <= 0 {
                    return Err(WasmHostTrap::Message("modulus must be positive".to_owned()));
                }
                caller.user_mut().draws += 1;
                Ok((caller.user().draws as i32) % modulus)
            },
        )
        .unwrap();

    linker
        .func_wrap_capable(
            "game",
            "log_msg",
            "mod.log",
            10,
            |mut caller: HostCaller<'_, GameHost>,
             ptr: u32,
             len: u32|
             -> Result<i32, WasmHostTrap> {
                let text = caller.read_utf8("memory", ptr, len)?;
                let owner = caller.owner().as_str().to_owned();
                caller.user_mut().written.push((owner, text));
                Ok(len as i32)
            },
        )
        .unwrap();

    let wasm = wat_bytes(
        r#"
        (module
            (import "game" "draw" (func $draw (param i32) (result i32)))
            (import "game" "log_msg" (func $log (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "hello-kit")
            (func (export "spam_draw") (param $n i32) (result i32)
                (local $acc i32)
                (loop $l
                    (if (i32.gt_s (local.get $n) (i32.const 0))
                        (then
                            (local.set $acc (i32.add (local.get $acc) (call $draw (i32.const 10))))
                            (local.set $n (i32.sub (local.get $n) (i32.const 1)))
                            (br $l)
                        )
                    )
                )
                (local.get $acc)
            )
            (func (export "emit_log") (param $len i32) (result i32)
                (call $log (i32.const 0) (local.get $len))
            )
        )
        "#,
    );

    let module = engine.compile(id("ai-mod"), 2, &wasm).unwrap();

    // 1. Expensive host call depletes fuel budget accurately.
    let mut inst_fuel = WasmInstance::instantiate(
        &engine,
        &module,
        &linker,
        caps(&["mod.log"]),
        WasmLimits::default(),
        GameHost::default(),
    )
    .unwrap();
    let ok = inst_fuel
        .call_with_fuel::<i32, i32>("spam_draw", 2, 1000)
        .unwrap();
    assert_eq!(ok.host_calls, 2);
    assert!(ok.fuel_used >= 50, "2 calls * 25 host fuel must be charged");

    // Budget of 60 fuel cannot afford 5 calls costing 25 each -> OutOfFuel.
    let oof = inst_fuel
        .call_with_fuel::<i32, i32>("spam_draw", 5, 60)
        .unwrap_err();
    assert!(matches!(oof, WasmError::OutOfFuel { fuel_used: 60 }));
    assert!(inst_fuel.is_poisoned());

    // 2. Missing capability rejects log_msg with authoritative pack id.
    let mut inst_nocap = WasmInstance::instantiate(
        &engine,
        &module,
        &linker,
        CapabilitySet::new(),
        WasmLimits::default(),
        GameHost::default(),
    )
    .unwrap();
    let cap_err = inst_nocap.call::<i32, i32>("emit_log", 9).unwrap_err();
    assert!(matches!(
        cap_err,
        WasmError::MissingCapability { ref pack, ref capability, fuel_used }
            if pack.as_str() == "ai-mod" && capability == "mod.log" && fuel_used > 0
    ));
    assert!(inst_nocap.user().written.is_empty());

    // 3. Granted capability succeeds and enforces max_host_io_bytes.
    let mut inst_cap = WasmInstance::instantiate(
        &engine,
        &module,
        &linker,
        caps(&["mod.log"]),
        WasmLimits {
            max_host_io_bytes: 16,
            ..WasmLimits::default()
        },
        GameHost::default(),
    )
    .unwrap();
    assert_eq!(inst_cap.call::<i32, i32>("emit_log", 9).unwrap().value, 9);
    assert_eq!(
        inst_cap.user().written,
        vec![("ai-mod".to_owned(), "hello-kit".to_owned())]
    );
    let io_err = inst_cap.call::<i32, i32>("emit_log", 32).unwrap_err();
    assert!(matches!(
        io_err,
        WasmError::IoLimitExceeded {
            attempted: 32,
            limit: 16,
            ..
        }
    ));
}
