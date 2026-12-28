//! Tests for `kit-state`: key validation, schema equivalence, quotas,
//! per-module migrations, crash-safe paired save transactions, symlink/special
//! file rejection, digest-verified recovery, and concurrent writer safety.

use kit_pack::PackId;
use kit_state::{
    CommitOutcome, MAX_SAFE_MODULE_JSON_DEPTH, MOD_STATE_SCHEMA_VERSION, ModStateFile,
    ModuleMigrator, ModuleState, PairedSlotPaths, StateError, StateKey, StateKeyError, StateLimits,
    commit_paired, erase_paired, mod_state_schema, parse_mod_state_str,
    parse_mod_state_str_with_limits, read_paired_readonly, recover_paired, validate_state_key,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::thread;

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for &b in &digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

#[test]
fn state_key_grammar_and_schema_reject_reserved_names_equivalently() {
    let schema = mod_state_schema();
    let validator = jsonschema::draft202012::new(&schema).unwrap();

    for valid in ["my-mod:quest_1.done", "a0:B_2-3", "console:flag"] {
        assert!(validate_state_key(valid).is_ok(), "runtime accepts {valid}");
        assert!(
            validator.is_valid(&json!({ "schema_version": 1, "flags": { valid: true } })),
            "schema accepts {valid}"
        );
    }

    for invalid in [
        "no_separator",
        "mod:a:b",
        "con:flag",
        "aux.foo:x",
        "lpt1:bar",
        "Upper:flag",
        "mod:-bad",
        "mod:",
    ] {
        assert!(
            validate_state_key(invalid).is_err(),
            "runtime rejects {invalid}"
        );
        assert!(
            !validator.is_valid(&json!({ "schema_version": 1, "flags": { invalid: true } })),
            "schema rejects {invalid}"
        );
    }

    // Module keys also reject reserved Windows device names in schema & runtime.
    for bad_mod in ["con", "lpt1", "aux.txt", "BadId"] {
        assert!(PackId::new(bad_mod).is_err());
        assert!(!validator.is_valid(&json!({
            "schema_version": 1,
            "modules": { bad_mod: { "schema_version": 1, "state": {} } }
        })));
    }
}

#[test]
fn validation_runs_before_canonicalize_and_enforces_size_and_depth_ceilings() {
    // Invalid key with `false` value must fail rather than being dropped!
    let mut bad_flags = BTreeMap::new();
    bad_flags.insert("con:bad".to_owned(), false);
    assert!(matches!(
        ModStateFile::from_flags_and_vars(bad_flags, BTreeMap::new()),
        Err(StateError::InvalidKey {
            reason: StateKeyError::InvalidPackId(_),
            ..
        })
    ));

    // `validate` enforces `max_file_bytes`.
    let mut state = ModStateFile::empty();
    state.set_flag(&StateKey::parse("mod:long_flag_name").unwrap(), true);
    let tiny = StateLimits {
        max_file_bytes: 16,
        ..StateLimits::default()
    };
    assert!(matches!(
        state.validate(&tiny),
        Err(StateError::LimitExceeded {
            limit: "encoded byte size",
            ..
        })
    ));

    // Depth ceiling protects against creating saves unreadable by kit-diag's
    // 128-container parser limit even when a caller sets max_json_depth = 500.
    let huge_depth = StateLimits {
        max_json_depth: 500,
        ..StateLimits::default()
    };
    let mut deep = json!(1);
    for _ in 0..=MAX_SAFE_MODULE_JSON_DEPTH {
        deep = json!([deep]);
    }
    let pack = PackId::new("deep-mod").unwrap();
    assert!(matches!(
        state.set_module(pack, 1, deep, &huge_depth),
        Err(StateError::LimitExceeded {
            limit: "module JSON depth",
            ..
        })
    ));

    // Wire format stays compact, canonicalizes valid false/0 entries, and
    // rejects duplicates & unknown top-level fields.
    let raw = r#"{"schema_version":1,"flags":{"story-mod:met":true,"story-mod:off":false},"vars":{"story-mod:n":42,"story-mod:z":0}}"#;
    let parsed = parse_mod_state_str(raw).unwrap();
    assert_eq!(parsed.schema_version, MOD_STATE_SCHEMA_VERSION);
    assert!(!parsed.flags.contains_key("story-mod:off"));
    assert!(!parsed.vars.contains_key("story-mod:z"));
    let encoded =
        String::from_utf8(parsed.to_json_bytes(&StateLimits::default()).unwrap()).unwrap();
    assert!(!encoded.contains("\"modules\""));
    assert!(matches!(
        parse_mod_state_str(r#"{"schema_version":1,"flags":{"a:x":true,"a:x":true}}"#),
        Err(StateError::Decode(_))
    ));
    assert!(matches!(
        parse_mod_state_str(r#"{"schema_version":1,"unknown_field":1}"#),
        Err(StateError::Decode(_))
    ));
}

#[test]
fn migrator_rejects_bad_configs_and_validates_noop_depth() {
    let pack = PackId::new("weather-mod").unwrap();
    let limits = StateLimits {
        max_json_depth: 2,
        ..StateLimits::default()
    };

    assert!(matches!(
        ModuleMigrator::new(pack.clone(), 0),
        Err(StateError::InvalidMigrator(_))
    ));
    let m = ModuleMigrator::new(pack.clone(), 2).unwrap();
    assert!(matches!(m.step(0, Ok), Err(StateError::InvalidMigrator(_))));
    let m = ModuleMigrator::new(pack.clone(), 2).unwrap();
    assert!(matches!(m.step(2, Ok), Err(StateError::InvalidMigrator(_))));
    let m = ModuleMigrator::new(pack.clone(), 3)
        .unwrap()
        .step(1, Ok)
        .unwrap();
    assert!(matches!(m.step(1, Ok), Err(StateError::InvalidMigrator(_))));

    // Even when schema_version == target_version (no-op), excessive depth fails!
    let m = ModuleMigrator::new(pack.clone(), 1).unwrap();
    let deep_entry = ModuleState {
        schema_version: 1,
        state: json!({"a": {"b": {"c": 1}}}),
    };
    assert!(matches!(
        m.migrate(&deep_entry, &limits),
        Err(StateError::LimitExceeded {
            limit: "module JSON depth",
            ..
        })
    ));

    // Normal ordered migration + newer-version fail-closed.
    let m = ModuleMigrator::new(pack.clone(), 3)
        .unwrap()
        .step(1, |mut v| {
            v["b"] = json!(2);
            Ok(v)
        })
        .unwrap()
        .step(2, |mut v| {
            v["c"] = json!(3);
            Ok(v)
        })
        .unwrap();
    let entry = ModuleState {
        schema_version: 1,
        state: json!({"a": 1}),
    };
    let migrated = m.migrate(&entry, &limits).unwrap();
    assert_eq!(migrated.schema_version, 3);
    assert_eq!(migrated.state, json!({"a": 1, "b": 2, "c": 3}));
    assert!(matches!(
        m.migrate(
            &ModuleState {
                schema_version: 4,
                state: json!({})
            },
            &limits
        ),
        Err(StateError::NewerModuleVersion {
            found: 4,
            supported: 3,
            ..
        })
    ));

    // Missing intermediate migration step fails closed.
    let gap = ModuleMigrator::new(pack, 3).unwrap().step(1, Ok).unwrap();
    assert!(matches!(
        gap.migrate(&entry, &limits),
        Err(StateError::MissingModuleMigration { from: 2, to: 3, .. })
    ));
}

#[test]
fn slot_paths_reject_aliasing_case_collisions_staging_namespaces_and_traversal() {
    let tmp = tempfile::tempdir().unwrap();
    // Primary colliding with sidecar (exact and case-insensitive).
    assert!(matches!(
        PairedSlotPaths::for_slot(tmp.path(), "slot_1", "mod_state.json"),
        Err(StateError::InvalidSlotPaths(_))
    ));
    assert!(matches!(
        PairedSlotPaths::for_slot(tmp.path(), "slot_1", "MOD_STATE.JSON"),
        Err(StateError::InvalidSlotPaths(_))
    ));
    // Live lock name matching staging filename grammar (`stage.1.1` vs `stage`).
    assert!(matches!(
        PairedSlotPaths::custom(
            tmp.path(),
            "a.sav",
            "a.mod.json",
            ".a.txn",
            "stage.1.1",
            "stage",
            ".mod.tmp",
        ),
        Err(StateError::InvalidSlotPaths(_))
    ));
    // Non-ASCII filenames rejected so Unicode case-folding cannot alias files.
    assert!(matches!(
        PairedSlotPaths::custom(
            tmp.path(),
            "É.sav",
            "é.sav",
            ".a.txn",
            ".a.lock",
            ".p.tmp",
            ".s.tmp",
        ),
        Err(StateError::InvalidSlotPaths(_))
    ));
    // Traversal in stem or extension.
    assert!(matches!(
        PairedSlotPaths::for_slot(tmp.path(), "../escape", "sram"),
        Err(StateError::InvalidSlotPaths(_))
    ));
    // Aliasing staging prefixes.
    assert!(matches!(
        PairedSlotPaths::custom(
            tmp.path(),
            "a.sav",
            "a.mod.json",
            ".a.txn",
            ".a.lock",
            ".same.tmp",
            ".SAME.TMP",
        ),
        Err(StateError::InvalidSlotPaths(_))
    ));
}

#[test]
fn paired_txn_digest_checks_missing_stages_rejects_impossible_journals_and_rolls_back() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
    let limits = StateLimits::default();

    let mut state = ModStateFile::empty();
    state.set_flag(&StateKey::parse("story:opened").unwrap(), true);
    state.add_var_saturating(&StateKey::parse("story:coins").unwrap(), 150);

    assert_eq!(
        commit_paired(&paths, b"SRAM-V1", Some(&state), &limits).unwrap(),
        CommitOutcome::Committed
    );
    assert!(!paths.journal_path().exists());

    // Invalid empty sidecar (wrong schema_version) MUST be refused and leave
    // existing sidecar intact rather than deleting it!
    let bad_empty = ModStateFile {
        schema_version: 99,
        flags: BTreeMap::new(),
        vars: BTreeMap::new(),
        modules: BTreeMap::new(),
    };
    assert!(matches!(
        commit_paired(&paths, b"SRAM-BAD", Some(&bad_empty), &limits),
        Err(StateError::UnsupportedVersion {
            found: 99,
            expected: 1
        })
    ));
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V1");
    assert!(paths.sidecar_path().exists());

    // Simulate a corrupt mid-commit crash where primary stage is MISSING while
    // live primary still holds OLD V1 bytes, and new V2 sidecar stage exists:
    // recovery MUST refuse instead of installing V2 sidecar onto V1 primary!
    let mut state_v2 = state.clone();
    state_v2.set_var(&StateKey::parse("story:coins").unwrap(), 999);
    let sidecar_v2_bytes = state_v2.to_json_bytes(&limits).unwrap();
    let staged_sidecar = tmp.path().join(".slot_1.mod_state.tmp.999.2");
    fs::write(&staged_sidecar, &sidecar_v2_bytes).unwrap();
    let v2_primary_bytes = b"SRAM-V2";
    fs::write(
        paths.journal_path(),
        format!(
            "v2\nprimary=put:.slot_1.sram.tmp.999.1:{}:{}\nsidecar=put:.slot_1.mod_state.tmp.999.2:{}:{}\n",
            v2_primary_bytes.len(),
            sha256_hex(v2_primary_bytes),
            sidecar_v2_bytes.len(),
            sha256_hex(&sidecar_v2_bytes),
        ),
    )
    .unwrap();
    assert!(matches!(
        recover_paired(&paths, &limits),
        Err(StateError::CorruptJournal(_))
    ));
    // Live files were NOT mixed!
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V1");
    let _ = fs::remove_file(paths.journal_path());

    // Now supply the matching staged primary file too -> readonly sees V2 and
    // recover_paired cleanly completes V2!
    let staged_primary = tmp.path().join(".slot_1.sram.tmp.999.1");
    fs::write(&staged_primary, v2_primary_bytes).unwrap();
    fs::write(
        paths.journal_path(),
        format!(
            "v2\nprimary=put:.slot_1.sram.tmp.999.1:{}:{}\nsidecar=put:.slot_1.mod_state.tmp.999.2:{}:{}\n",
            v2_primary_bytes.len(),
            sha256_hex(v2_primary_bytes),
            sidecar_v2_bytes.len(),
            sha256_hex(&sidecar_v2_bytes),
        ),
    )
    .unwrap();
    let ro = read_paired_readonly(&paths, &limits).unwrap().unwrap();
    assert_eq!(ro.primary_bytes, b"SRAM-V2");
    assert_eq!(ro.sidecar.as_ref(), Some(&state_v2));
    assert!(paths.journal_path().exists());
    assert!(recover_paired(&paths, &limits).unwrap());
    assert!(!paths.journal_path().exists());
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V2");

    // Impossible journal combination `primary=remove` + `sidecar=put` is
    // refused by BOTH read_paired_readonly AND recover_paired!
    fs::write(
        paths.journal_path(),
        format!(
            "v2\nprimary=remove\nsidecar=put:.slot_1.mod_state.tmp.999.2:{}:{}\n",
            sidecar_v2_bytes.len(),
            sha256_hex(&sidecar_v2_bytes),
        ),
    )
    .unwrap();
    assert!(matches!(
        read_paired_readonly(&paths, &limits),
        Err(StateError::CorruptJournal(_))
    ));
    assert!(matches!(
        recover_paired(&paths, &limits),
        Err(StateError::CorruptJournal(_))
    ));
    fs::remove_file(paths.journal_path()).unwrap();

    // Commit with empty valid sidecar removes sidecar cleanly.
    commit_paired(&paths, b"SRAM-V3", Some(&ModStateFile::empty()), &limits).unwrap();
    assert!(!paths.sidecar_path().exists());

    // Blocking sidecar_path with a directory fails BEFORE mutating primary
    // (caught by pre-check) AND erase_paired also refuses without deleting primary!
    fs::create_dir(paths.sidecar_path()).unwrap();
    assert!(commit_paired(&paths, b"SRAM-V4", Some(&state_v2), &limits).is_err());
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V3");
    assert!(erase_paired(&paths, &limits).is_err());
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V3");
    fs::remove_dir(paths.sidecar_path()).unwrap();

    // Bounded reads reject oversized sidecars before parsing.
    let small_limits = StateLimits {
        max_file_bytes: 32,
        ..StateLimits::default()
    };
    commit_paired(&paths, b"SRAM-V4", Some(&state_v2), &limits).unwrap();
    assert!(matches!(
        read_paired_readonly(&paths, &small_limits),
        Err(StateError::LimitExceeded {
            limit: "encoded byte size",
            ..
        })
    ));

    // Clean erase removes both live files.
    erase_paired(&paths, &limits).unwrap();
    assert!(read_paired_readonly(&paths, &limits).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn paired_txn_rejects_symlinks_on_journal_and_live_paths() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
    let limits = StateLimits::default();

    let decoy = tmp.path().join("decoy.txt");
    fs::write(&decoy, "v2\nprimary=remove\nsidecar=remove\n").unwrap();
    symlink(&decoy, paths.journal_path()).unwrap();
    assert!(recover_paired(&paths, &limits).is_err());
    assert!(read_paired_readonly(&paths, &limits).is_err());
    fs::remove_file(paths.journal_path()).unwrap();

    symlink(&decoy, paths.primary_path()).unwrap();
    assert!(commit_paired(&paths, b"SAFE", None, &limits).is_err());
    assert!(read_paired_readonly(&paths, &limits).is_err());
}

#[test]
fn concurrent_commits_never_mix_primary_and_sidecar_generations() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Arc::new(PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap());
    let limits = StateLimits::default();

    let mut handles = Vec::new();
    for worker in 0..4usize {
        let paths = Arc::clone(&paths);
        handles.push(thread::spawn(move || {
            let key = StateKey::parse("bench:gen").unwrap();
            for iter in 0..25i64 {
                let generation = (worker as i64) * 1000 + iter + 1;
                let primary = format!("GEN:{generation}").into_bytes();
                let mut state = ModStateFile::empty();
                state.set_var(&key, generation);
                commit_paired(&paths, &primary, Some(&state), &limits).unwrap();
                if let Some(view) = read_paired_readonly(&paths, &limits).unwrap() {
                    let p_str = String::from_utf8(view.primary_bytes).unwrap();
                    let p_gen: i64 = p_str.strip_prefix("GEN:").unwrap().parse().unwrap();
                    let s_gen = view.sidecar.unwrap().var(&key);
                    assert_eq!(p_gen, s_gen, "mixed primary/sidecar generations!");
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn parse_with_limits_rejects_oversized_input() {
    let limits = StateLimits {
        max_file_bytes: 10,
        ..StateLimits::default()
    };
    assert!(matches!(
        parse_mod_state_str_with_limits(r#"{"schema_version":1}"#, &limits),
        Err(StateError::LimitExceeded { .. })
    ));
}

#[test]
fn cross_process_reader_starting_without_lockfile_never_observes_mixed_generations() {
    const ENV_DIR: &str = "KIT_STATE_CROSS_PROC_DIR";
    if let Ok(dir) = std::env::var(ENV_DIR) {
        let paths = PairedSlotPaths::for_slot(&dir, "slot_1", "sram").unwrap();
        let limits = StateLimits::default();
        let key = StateKey::parse("xproc:gen").unwrap();
        for generation in 1i64..=60 {
            let primary = format!("GEN:{generation}").into_bytes();
            let mut state = ModStateFile::empty();
            state.set_var(&key, generation);
            commit_paired(&paths, &primary, Some(&state), &limits).unwrap();
        }
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
    let limits = StateLimits::default();
    let key = StateKey::parse("xproc:gen").unwrap();

    // Seed a legacy save with NO lock file on disk.
    let mut initial = ModStateFile::empty();
    initial.set_var(&key, 0);
    fs::write(paths.primary_path(), b"GEN:0").unwrap();
    fs::write(
        paths.sidecar_path(),
        initial.to_json_bytes(&limits).unwrap(),
    )
    .unwrap();
    assert!(!paths.lock_path().exists());

    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .arg("--exact")
        .arg("cross_process_reader_starting_without_lockfile_never_observes_mixed_generations")
        .env(ENV_DIR, tmp.path())
        .spawn()
        .unwrap();

    // Hammer read_paired_readonly while the child process creates the lockfile
    // and commits generations 1..=60.
    while child.try_wait().unwrap().is_none() {
        if let Some(view) = read_paired_readonly(&paths, &limits).unwrap() {
            let p_str = String::from_utf8(view.primary_bytes).unwrap();
            let p_gen: i64 = p_str.strip_prefix("GEN:").unwrap().parse().unwrap();
            let s_gen = view.sidecar.map_or(0, |s| s.var(&key));
            assert_eq!(p_gen, s_gen, "cross-process reader saw mixed generations!");
        }
    }
    assert!(child.wait().unwrap().success());
    let final_view = read_paired_readonly(&paths, &limits).unwrap().unwrap();
    assert_eq!(final_view.primary_bytes, b"GEN:60");
    assert_eq!(final_view.sidecar.unwrap().var(&key), 60);
}

#[test]
fn missing_directory_operations_return_immediately_and_survive_concurrent_first_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_dir = tmp.path().join("not_yet_created");
    let paths = Arc::new(PairedSlotPaths::for_slot(&missing_dir, "slot_1", "sram").unwrap());
    let limits = StateLimits::default();

    // Missing directory returns immediately without creating anything on disk.
    assert!(read_paired_readonly(&paths, &limits).unwrap().is_none());
    assert!(!recover_paired(&paths, &limits).unwrap());
    assert_eq!(
        erase_paired(&paths, &limits).unwrap(),
        CommitOutcome::Committed
    );
    assert!(!missing_dir.exists());

    // Concurrent first commit creating the directory while readers/recoverers probe.
    let writer_paths = Arc::clone(&paths);
    let writer = thread::spawn(move || {
        let key = StateKey::parse("init:gen").unwrap();
        for g in 1i64..=30 {
            let mut st = ModStateFile::empty();
            st.set_var(&key, g);
            commit_paired(
                &writer_paths,
                format!("GEN:{g}").as_bytes(),
                Some(&st),
                &limits,
            )
            .unwrap();
        }
    });
    let key = StateKey::parse("init:gen").unwrap();
    for _ in 0..50 {
        if let Some(view) = read_paired_readonly(&paths, &limits).unwrap() {
            let p_str = String::from_utf8(view.primary_bytes).unwrap();
            let p_gen: i64 = p_str.strip_prefix("GEN:").unwrap().parse().unwrap();
            assert_eq!(p_gen, view.sidecar.unwrap().var(&key));
        }
    }
    writer.join().unwrap();
}
