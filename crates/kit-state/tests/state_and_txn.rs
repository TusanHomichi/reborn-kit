//! Tests for `kit-state`: key validation, wire compatibility, quotas,
//! per-module migrations, JSON Schema, and crash-safe paired save transactions.

use kit_pack::PackId;
use kit_state::{
    MOD_STATE_SCHEMA_VERSION, ModStateFile, ModuleMigrator, ModuleState, PairedSlotPaths,
    StateError, StateKey, StateKeyError, StateLimits, commit_paired, erase_paired,
    parse_mod_state_str, parse_mod_state_str_with_limits, read_paired_readonly, recover_paired,
    validate_state_key,
};
use serde_json::json;
use std::fs;

#[test]
fn state_key_grammar_matches_pack_id_and_local_name_rules() {
    assert_eq!(
        validate_state_key("my-mod:quest_1.done"),
        Ok(("my-mod", "quest_1.done"))
    );
    assert_eq!(validate_state_key("a0:B_2-3"), Ok(("a0", "B_2-3")));
    assert_eq!(
        validate_state_key("no_separator"),
        Err(StateKeyError::MissingSeparator)
    );
    assert_eq!(
        validate_state_key("mod:a:b"),
        Err(StateKeyError::MultipleSeparators)
    );
    assert!(matches!(
        validate_state_key("con:flag"),
        Err(StateKeyError::InvalidPackId(_))
    ));
    assert!(matches!(
        validate_state_key("Upper:flag"),
        Err(StateKeyError::InvalidPackId(_))
    ));
    assert_eq!(
        validate_state_key("mod:-bad"),
        Err(StateKeyError::NameCharacter)
    );
    assert_eq!(validate_state_key("mod:"), Err(StateKeyError::NameLength));
}

#[test]
fn mod_state_wire_format_stays_compatible_with_flags_and_vars_sidecars() {
    let raw = r#"{
  "schema_version": 1,
  "flags": {
    "story-mod:met_guide": true,
    "story-mod:cleared_false": false
  },
  "vars": {
    "story-mod:score": 42,
    "story-mod:zeroed": 0
  }
}"#;
    let parsed = parse_mod_state_str(raw).unwrap();
    assert_eq!(parsed.schema_version, MOD_STATE_SCHEMA_VERSION);
    assert!(parsed.flag(&StateKey::parse("story-mod:met_guide").unwrap()));
    assert!(!parsed.flag(&StateKey::parse("story-mod:cleared_false").unwrap()));
    assert_eq!(parsed.var(&StateKey::parse("story-mod:score").unwrap()), 42);
    assert_eq!(parsed.var(&StateKey::parse("story-mod:zeroed").unwrap()), 0);
    assert!(parsed.modules.is_empty());

    // Serializing omits empty `modules` so existing flag/var consumers see the
    // exact same minimal JSON keys.
    let bytes = parsed.to_json_bytes(&StateLimits::default()).unwrap();
    let encoded = String::from_utf8(bytes).unwrap();
    assert!(!encoded.contains("\"modules\""));

    // Duplicate JSON members are rejected strictly by kit-diag.
    let dup = r#"{"schema_version":1,"flags":{"a:x":true,"a:x":true}}"#;
    assert!(matches!(
        parse_mod_state_str(dup),
        Err(StateError::Decode(_))
    ));

    // Unknown top-level fields are rejected.
    let extra = r#"{"schema_version":1,"unknown":1}"#;
    assert!(matches!(
        parse_mod_state_str(extra),
        Err(StateError::Decode(_))
    ));
}

#[test]
fn module_state_quotas_and_ordered_migrations_fail_closed() {
    let pack = PackId::new("weather-mod").unwrap();
    let limits = StateLimits {
        max_json_depth: 3,
        ..StateLimits::default()
    };

    let mut state = ModStateFile::empty();
    // Depth 4 exceeds max_json_depth = 3.
    let too_deep = json!({"a": {"b": {"c": {"d": 1}}}});
    assert!(matches!(
        state.set_module(pack.clone(), 1, too_deep, &limits),
        Err(StateError::LimitExceeded {
            limit: "module JSON depth",
            ..
        })
    ));

    state
        .set_module(pack.clone(), 1, json!({"season": "winter"}), &limits)
        .unwrap();
    let serialized = String::from_utf8(state.to_json_bytes(&limits).unwrap()).unwrap();
    let roundtrip = parse_mod_state_str_with_limits(&serialized, &limits).unwrap();
    assert_eq!(roundtrip, state);

    let migrator = ModuleMigrator::new(pack.clone(), 3)
        .step(1, |mut v| {
            v["intensity"] = json!(2);
            Ok(v)
        })
        .step(2, |mut v| {
            v["v3_ready"] = json!(true);
            Ok(v)
        });

    let migrated = migrator
        .migrate(roundtrip.module(&pack).unwrap(), &limits)
        .unwrap();
    assert_eq!(migrated.schema_version, 3);
    assert_eq!(
        migrated.state,
        json!({"season": "winter", "intensity": 2, "v3_ready": true})
    );

    // Newer saved version fails closed.
    let newer = ModuleState {
        schema_version: 4,
        state: json!({}),
    };
    assert!(matches!(
        migrator.migrate(&newer, &limits),
        Err(StateError::NewerModuleVersion {
            found: 4,
            supported: 3,
            ..
        })
    ));

    // Missing intermediate migration step fails closed.
    let broken_chain = ModuleMigrator::new(pack.clone(), 3).step(1, Ok);
    assert!(matches!(
        broken_chain.migrate(roundtrip.module(&pack).unwrap(), &limits),
        Err(StateError::MissingModuleMigration { from: 2, to: 3, .. })
    ));
}

#[test]
fn paired_save_txn_roundtrips_recovers_crash_and_rolls_back_on_error() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram");
    let limits = StateLimits::default();

    let mut state = ModStateFile::empty();
    state.set_flag(&StateKey::parse("story:opened").unwrap(), true);
    state.add_var_saturating(&StateKey::parse("story:coins").unwrap(), 150);

    commit_paired(&paths, b"SRAM-V1", Some(&state), &limits).unwrap();
    assert!(!paths.journal_path().exists());

    let view = read_paired_readonly(&paths, &limits).unwrap().unwrap();
    assert_eq!(view.primary_bytes, b"SRAM-V1");
    assert_eq!(view.sidecar.as_ref(), Some(&state));

    // Simulate a mid-commit crash after the journal was published but before
    // renames finished: read_paired_readonly sees the logical committed view
    // without mutating disk, and recover_paired finishes the commit.
    let staged_primary = tmp.path().join(".slot_1.sram.tmp.999.1");
    let staged_sidecar = tmp.path().join(".slot_1.mod_state.tmp.999.2");
    let mut state_v2 = state.clone();
    state_v2.set_var(&StateKey::parse("story:coins").unwrap(), 999);
    fs::write(&staged_primary, b"SRAM-V2").unwrap();
    fs::write(&staged_sidecar, state_v2.to_json_bytes(&limits).unwrap()).unwrap();
    fs::write(
        paths.journal_path(),
        "v1\nprimary=put:.slot_1.sram.tmp.999.1\nsidecar=put:.slot_1.mod_state.tmp.999.2\n",
    )
    .unwrap();

    let readonly_view = read_paired_readonly(&paths, &limits).unwrap().unwrap();
    assert_eq!(readonly_view.primary_bytes, b"SRAM-V2");
    assert_eq!(readonly_view.sidecar.as_ref(), Some(&state_v2));
    // Read-only probe left journal & staged files intact.
    assert!(paths.journal_path().exists());
    assert!(staged_primary.exists());

    assert!(recover_paired(&paths).unwrap());
    assert!(!paths.journal_path().exists());
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V2");
    let recovered = read_paired_readonly(&paths, &limits).unwrap().unwrap();
    assert_eq!(recovered.sidecar.as_ref(), Some(&state_v2));

    // Commit with empty sidecar removes the sidecar file cleanly.
    commit_paired(&paths, b"SRAM-V3", Some(&ModStateFile::empty()), &limits).unwrap();
    assert!(!paths.sidecar_path().exists());
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V3");

    // Simulate runtime sidecar error (block sidecar path with a directory):
    // commit_paired must roll back primary_path to SRAM-V3 and return Err.
    fs::create_dir(paths.sidecar_path()).unwrap();
    let err = commit_paired(&paths, b"SRAM-V4-BAD", Some(&state_v2), &limits);
    assert!(err.is_err());
    assert_eq!(fs::read(paths.primary_path()).unwrap(), b"SRAM-V3");
    assert!(!paths.journal_path().exists());
    fs::remove_dir(paths.sidecar_path()).unwrap();

    // Erase removes both files cleanly.
    commit_paired(&paths, b"SRAM-V4", Some(&state_v2), &limits).unwrap();
    erase_paired(&paths).unwrap();
    assert!(!paths.primary_path().exists());
    assert!(!paths.sidecar_path().exists());
    assert!(read_paired_readonly(&paths, &limits).unwrap().is_none());

    // Tampered journal attempting path traversal is refused before any FS write.
    fs::write(
        paths.journal_path(),
        "v1\nprimary=put:../escape.tmp.1.1\nsidecar=keep\n",
    )
    .unwrap();
    assert!(matches!(
        recover_paired(&paths),
        Err(StateError::CorruptJournal(_))
    ));
}

#[test]
fn mod_state_schema_validates_valid_and_rejects_invalid_payloads() {
    let schema = kit_state::mod_state_schema();
    let validator = jsonschema::draft202012::new(&schema).unwrap();

    assert!(validator.is_valid(&json!({
        "schema_version": 1,
        "flags": { "my-mod:intro_seen": true },
        "vars": { "my-mod:kills": -5 },
        "modules": {
            "my-mod": { "schema_version": 2, "state": { "stage": "act2" } }
        }
    })));

    assert!(!validator.is_valid(&json!({
        "schema_version": 2
    })));
    assert!(!validator.is_valid(&json!({
        "schema_version": 1,
        "flags": { "no_namespace": true }
    })));
    assert!(!validator.is_valid(&json!({
        "schema_version": 1,
        "extra": true
    })));
}
