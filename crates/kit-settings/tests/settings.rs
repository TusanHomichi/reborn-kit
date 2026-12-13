//! Persistence invariants with a toy game: v1 (lenient, `version` key,
//! optional), v2 (strict), unified v3.

use kit_diag::DecodeMode;
use kit_pack::manifest::PackId;
use kit_pack::resolver::ModEntry;
use kit_settings::{
    Chain, Damage, GameSettings, LockReason, MigrationContext, ModSettings, Notice, Persistence,
    SaveError, SaveOutcome, Settings, Store, emit_load_notice, load, settings_schema,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Toy {
    #[serde(default)]
    volume: u8,
}

#[derive(Deserialize)]
struct ToyV1 {
    #[serde(default)]
    #[allow(dead_code, reason = "read only to accept the key")]
    version: u32,
    #[serde(default)]
    loud: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToyV2 {
    #[allow(dead_code, reason = "read only to accept the key")]
    format_version: u32,
    volume: u8,
    #[serde(default)]
    enabled_mods: Vec<PackId>,
    #[serde(default)]
    root: Option<PackId>,
}

impl GameSettings for Toy {
    const LEGACY_VERSION_KEY: Option<&'static str> = Some("version");
    const MISSING_VERSION: Option<u32> = Some(1);

    fn migrations() -> Chain<Settings<Self>> {
        Chain::<ToyV1>::start(1, DecodeMode::Lenient)
            .then::<ToyV2>(DecodeMode::Strict, |v1, _| {
                Ok(ToyV2 {
                    format_version: 2,
                    volume: if v1.loud { 100 } else { 50 },
                    enabled_mods: Vec::new(),
                    root: None,
                })
            })
            .then::<Settings<Self>>(DecodeMode::Strict, |v2, _| {
                let entries = v2
                    .enabled_mods
                    .into_iter()
                    .map(|id| ModEntry { id, enabled: true })
                    .collect();
                Ok(Settings::new(
                    ModSettings {
                        root: v2.root,
                        entries,
                    },
                    Toy { volume: v2.volume },
                ))
            })
    }

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {"volume": {"type": "integer", "minimum": 0, "maximum": 255}},
            "additionalProperties": false,
        })
    }
}

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn cx() -> MigrationContext {
    MigrationContext::default()
}

fn id(raw: &str) -> PackId {
    PackId::new(raw).expect("id")
}

/// Whether permission bits are enforced for this process (they are not for
/// a privileged user, so permission tests have nothing to prove there).
#[cfg(unix)]
fn permissions_enforced(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let probe = dir.join(".probe");
    fs::write(&probe, b"x").expect("write");
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o444)).expect("chmod");
    let enforced = fs::OpenOptions::new().write(true).open(&probe).is_err();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o644)).expect("chmod");
    fs::remove_file(&probe).expect("rm");
    enforced
}

fn open(path: &Path) -> Store<Toy> {
    Store::<Toy>::open(path, &cx())
}

#[test]
fn missing_file_gives_defaults_without_creating_it() {
    let d = dir();
    let path = d.path().join("settings.json");
    let loaded = load::<Toy>(&path, &cx());
    assert!(!loaded.from_file);
    assert!(loaded.notices.is_empty());
    assert!(matches!(loaded.persistence, Persistence::Writable(_)));
    assert!(!path.exists());
}

#[test]
fn incomplete_discovery_does_not_lock_a_missing_or_current_file() {
    let d = dir();
    let path = d.path().join("settings.json");
    for volume in [37, 52] {
        let mut store = Store::<Toy>::open(&path, cx().incomplete("scan failed"));
        assert!(store.load_notice().is_none());
        store.edit(|s| s.game.volume = volume);
        assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
        assert_eq!(open(&path).settings().game.volume, volume);
    }
}

#[test]
fn fixed_defaults_stay_writable_after_damage_even_with_incomplete_discovery() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, b"broken").unwrap();
    let mut store = Store::<Toy>::open(&path, cx().incomplete("scan failed"));
    let Store::Writable(inner) = &store else {
        panic!("fixed defaults should be writable");
    };
    assert!(matches!(inner.notices(), [Notice::Damaged { .. }]));
    store.edit(|s| s.game.volume = 52);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(open(&path).settings().game.volume, 52);
    assert_eq!(
        fs::read(path.with_extension("json.damaged")).unwrap(),
        b"broken"
    );
}

#[test]
fn pack_dependent_defaults_wait_for_discovery_but_an_existing_list_does_not() {
    #[derive(Debug, PartialEq, Clone, Default, Serialize, Deserialize)]
    struct Game {
        muted: bool,
    }

    impl GameSettings for Game {
        const INITIAL_MODS: Option<fn(&MigrationContext) -> ModSettings> = Some(|cx| ModSettings {
            root: None,
            entries: cx
                .packs
                .iter()
                .map(|p| ModEntry {
                    id: p.id.clone(),
                    enabled: false,
                })
                .collect(),
        });

        fn migrations() -> Chain<Settings<Self>> {
            Chain::start(1, DecodeMode::Strict)
        }
    }

    let d = dir();
    let path = d.path().join("settings.json");
    let mut scan = cx();
    for name in ["one", "two"] {
        let mut store = Store::<Game>::open(&path, scan.incomplete("pack offline"));
        assert_eq!(store.settings().mods.entries.len(), scan.packs.len());
        store.edit(|s| s.game.muted = true);
        assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
        assert!(store.settings().game.muted);
        assert!(store.status_note().unwrap().contains("pack offline"));
        assert!(listing(d.path()).is_empty());
        scan.packs.push(kit_settings::KnownPack {
            id: id(name),
            kind: kit_pack::PackKind::Overlay,
            path: name.into(),
            enabled_by_default: true,
        });
    }
    let mut first = Store::<Game>::open(&path, &scan);
    let entries = &first.settings().mods.entries;
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| !e.enabled));
    assert!(matches!(first.save_if_dirty(), SaveOutcome::Clean));
    first.edit(|s| s.mods.entries[1].enabled = true);
    assert!(matches!(first.save_if_dirty(), SaveOutcome::Saved));
    let mut current = Store::<Game>::open(&path, cx().incomplete("pack offline"));
    assert_eq!(current.settings(), first.settings());
    current.edit(|s| s.game.muted = true);
    assert!(matches!(current.save_if_dirty(), SaveOutcome::Saved));

    // A file set aside as damaged also starts from defaults. Preserve both notices.
    fs::write(&path, b"broken").unwrap();
    let loaded = load::<Game>(&path, scan.incomplete("pack offline"));
    assert!(!loaded.from_file);
    assert_eq!(loaded.settings.mods.entries.len(), 2);
    assert!(matches!(loaded.persistence, Persistence::Locked(_)));
    assert!(matches!(
        loaded.notices.as_slice(),
        [Notice::Locked(reason), Notice::Damaged { .. }]
            if matches!(**reason, LockReason::IncompleteDefaults { .. })
    ));
    assert_eq!(
        fs::read(path.with_extension("json.damaged")).unwrap(),
        b"broken"
    );

    // Defaults still come from the scan when saving was already locked.
    // The original reason must be the only lock the player sees.
    let old = br#"{"format_version":0}"#;
    fs::write(&path, old).unwrap();
    let loaded = load::<Game>(&path, scan.incomplete("pack offline"));
    assert_eq!(loaded.settings.mods.entries.len(), 2);
    assert!(matches!(
        &loaded.persistence,
        Persistence::Locked(reason) if matches!(**reason, LockReason::TooOld { found: 0, .. })
    ));
    assert!(matches!(
        loaded.notices.as_slice(),
        [Notice::Locked(reason)] if matches!(**reason, LockReason::TooOld { found: 0, .. })
    ));
    assert_eq!(fs::read(path).unwrap(), old);
}

#[test]
fn newer_files_lock_saving_readable_or_not_and_are_never_touched() {
    let d = dir();
    let path = d.path().join("settings.json");
    let readable = br#"{"format_version": 9, "mods": {"root": "tc", "entries": []}, "game": {"volume": 7, "reverb": 3}, "theme": "dark"}"#;
    fs::write(&path, readable).expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert_eq!(loaded.settings.game.volume, 7);
    assert_eq!(
        loaded.settings.mods.root,
        Some(id("tc")),
        "root passes through"
    );
    assert!(loaded.from_file);
    let Persistence::Locked(reason) = &loaded.persistence else {
        panic!("locked")
    };
    assert!(matches!(
        **reason,
        LockReason::Newer {
            found: 9,
            supported: 3
        }
    ));
    assert!(matches!(
        &loaded.notices[1],
        Notice::NewerReadInPart { ignored } if ignored.len() == 2
    ));
    let unreadable = br#"{"format_version": 9, "mods": [1, 2]}"#;
    fs::write(&path, unreadable).expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert!(!loaded.from_file);
    let Persistence::Locked(reason) = &loaded.persistence else {
        panic!("locked")
    };
    assert!(matches!(
        **reason,
        LockReason::NewerUnparseable {
            found: 9,
            supported: 3,
            ..
        }
    ));
    let mut store = open(&path);
    assert!(matches!(store, Store::Locked(_)));
    store.edit(|s| s.game.volume = 1);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
    assert!(store.status_note().is_some());
    assert_eq!(fs::read(&path).expect("read"), unreadable);
    assert_eq!(listing(d.path()), ["settings.json"]);
}

#[test]
fn damaged_files_move_aside_without_replacing_earlier_backups() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, b"{broken").expect("write");
    let first = load::<Toy>(&path, &cx());
    assert!(matches!(
        &first.notices[0],
        Notice::Damaged { damage: Damage::Syntax(_), kept_as } if kept_as.ends_with("settings.json.damaged")
    ));
    fs::write(&path, br#"{"format_version": 3, "format_version": 3}"#).expect("write");
    let second = load::<Toy>(&path, &cx());
    assert!(matches!(
        &second.notices[0],
        Notice::Damaged {
            damage: Damage::Syntax(_),
            ..
        }
    ));
    assert_eq!(
        fs::read(d.path().join("settings.json.damaged")).expect("read"),
        b"{broken"
    );
    assert!(d.path().join("settings.json.damaged-2").exists());
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn a_dangling_symlink_at_a_backup_name_is_skipped_not_followed() {
    let d = dir();
    let path = d.path().join("settings.json");
    let dangling = d.path().join("settings.json.damaged");
    std::os::unix::fs::symlink(d.path().join("nowhere"), &dangling).expect("symlink");
    fs::write(&path, b"{damaged").expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert!(matches!(&loaded.notices[0], Notice::Damaged { .. }));
    assert_eq!(
        fs::read(d.path().join("settings.json.damaged-2")).expect("read"),
        b"{damaged"
    );
    assert!(!d.path().join("nowhere").exists());
}

#[test]
fn a_byte_order_mark_loads_cleanly_and_invalid_utf8_is_damage() {
    let d = dir();
    let path = d.path().join("settings.json");
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(br#"{"format_version": 3, "game": {"volume": 4}}"#);
    fs::write(&path, &bytes).expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert_eq!(loaded.settings.game.volume, 4);
    assert!(loaded.notices.is_empty());
    fs::write(&path, b"{\"format_version\": 3, \"game\": \xFF}").expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert!(matches!(
        &loaded.notices[0],
        Notice::Damaged {
            damage: Damage::NotUtf8,
            ..
        }
    ));
    assert!(matches!(loaded.persistence, Persistence::Writable(_)));
    assert!(d.path().join("settings.json.damaged").exists());
}

#[test]
fn layout_errors_name_the_field() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(
        &path,
        br#"{"format_version": 3, "game": {"volume": 4, "colour": 1}}"#,
    )
    .expect("write");
    let loaded = load::<Toy>(&path, &cx());
    let Notice::Damaged {
        damage: Damage::Layout(e),
        ..
    } = &loaded.notices[0]
    else {
        panic!("layout damage: {:?}", loaded.notices)
    };
    assert_eq!(e.pointer.to_string(), "/game/colour");
    assert_eq!(e.suggestion(), None);
}

#[test]
fn files_without_a_usable_version_are_damaged() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, br#"{"format_version": "three"}"#).expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert!(matches!(
        &loaded.notices[0],
        Notice::Damaged { damage: Damage::Version { pointer }, .. } if pointer.to_string() == "/format_version"
    ));
    fs::write(&path, b"[1]").expect("write");
    assert!(matches!(
        &load::<Toy>(&path, &cx()).notices[0],
        Notice::Damaged {
            damage: Damage::Version { .. },
            ..
        }
    ));
}

#[test]
fn legacy_files_migrate_in_memory_and_keep_the_original_on_first_save() {
    let d = dir();
    let path = d.path().join("settings.json");
    let v2 =
        br#"{"format_version": 2, "volume": 30, "enabled_mods": ["a", "b"], "root": "starter"}"#;
    fs::write(&path, v2).expect("write");
    let mut store = open(&path);
    assert_eq!(
        store.settings().mods.root,
        Some(id("starter")),
        "root passes through"
    );
    assert_eq!(store.settings().mods.entries.len(), 2);
    assert!(
        store
            .load_notice()
            .is_some_and(|n| n.contains("version 2 to 3"))
    );
    assert_eq!(fs::read(&path).expect("read"), v2, "loading never writes");
    store.edit(|s| s.game.volume = 31);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(
        fs::read(d.path().join("settings.json.v2.bak")).expect("read"),
        v2
    );
    let again = load::<Toy>(&path, &cx());
    assert!(again.notices.is_empty());
    assert_eq!(again.settings.format_version(), 3);
    assert_eq!(again.settings.mods.root, Some(id("starter")));
    assert_eq!(again.settings.game.volume, 31);
    let v1 = br#"{"loud": true, "colour": "red"}"#;
    fs::write(&path, v1).expect("write");
    let loaded = load::<Toy>(&path, &cx());
    assert_eq!(loaded.settings.game.volume, 100);
    assert!(matches!(
        &loaded.notices[0],
        Notice::Migrated { from: 1, to: 3, dropped } if dropped.len() == 1
    ));
}

#[test]
fn the_mod_root_round_trips_through_a_current_file() {
    let d = dir();
    let path = d.path().join("settings.json");
    let mut store = open(&path);
    store.edit(|s| {
        s.mods.root = Some(id("total-conv"));
        s.mods.entries = vec![ModEntry {
            id: id("extra"),
            enabled: false,
        }];
    });
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    let text = fs::read_to_string(&path).expect("read");
    assert!(text.contains("\"root\": \"total-conv\""), "{text}");
    let loaded = load::<Toy>(&path, &cx());
    assert_eq!(loaded.settings.mods.root, Some(id("total-conv")));
    assert!(!loaded.settings.mods.entries[0].enabled);
}

#[test]
fn saves_are_atomic_ignore_stale_temporaries_and_leave_none_behind() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::create_dir(d.path().join("settings.json.tmp")).expect("stale fixed tmp");
    fs::write(d.path().join("settings.json.1-0.tmp"), b"stale").expect("stale tmp");
    let mut store = open(&path);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Clean));
    store.edit(|s| s.game.volume = 9);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Clean));
    assert_eq!(
        listing(d.path()),
        [
            "settings.json",
            "settings.json.1-0.tmp",
            "settings.json.tmp"
        ]
    );
    assert_eq!(
        fs::read(d.path().join("settings.json.1-0.tmp")).expect("read"),
        b"stale"
    );
}

#[cfg(unix)]
#[test]
fn saving_through_a_symlink_keeps_the_link_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    let real_dir = d.path().join("real");
    fs::create_dir(&real_dir).expect("mkdir");
    let real = real_dir.join("settings.json");
    fs::write(&real, br#"{"format_version": 3}"#).expect("write");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).expect("chmod");
    let link = d.path().join("settings.json");
    std::os::unix::fs::symlink("real/settings.json", &link).expect("symlink");
    let mut store = open(&link);
    store.edit(|s| s.game.volume = 12);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert!(
        fs::symlink_metadata(&link)
            .expect("meta")
            .file_type()
            .is_symlink()
    );
    assert!(fs::read_to_string(&real).expect("read").contains("12"));
    let mode = fs::metadata(&real).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[cfg(unix)]
#[test]
fn a_read_only_target_fails_without_being_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    if !permissions_enforced(d.path()) {
        return;
    }
    let path = d.path().join("settings.json");
    let before = br#"{"format_version": 3, "game": {"volume": 2}}"#;
    fs::write(&path, before).expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).expect("chmod");
    let mut store = open(&path);
    store.edit(|s| s.game.volume = 3);
    let outcome = store.save_if_dirty();
    assert!(
        matches!(&outcome, SaveOutcome::Failed(e) if matches!(**e, SaveError::Write { .. })),
        "{outcome:?}"
    );
    assert!(store.last_save_error().is_some());
    assert!(store.status_note().is_some());
    assert_eq!(fs::read(&path).expect("read"), before);
    assert_eq!(listing(d.path()), ["settings.json"]);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert!(
        store.last_save_error().is_none(),
        "a success clears the error"
    );
}

#[cfg(unix)]
#[test]
fn a_read_only_parent_directory_fails_the_write() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    if !permissions_enforced(d.path()) {
        return;
    }
    let locked = d.path().join("locked");
    fs::create_dir(&locked).expect("mkdir");
    let path = locked.join("settings.json");
    let before = br#"{"format_version": 3}"#;
    fs::write(&path, before).expect("write");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("chmod");
    let mut store = open(&path);
    store.edit(|s| s.game.volume = 5);
    let outcome = store.save_if_dirty();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(
        matches!(
            &outcome,
            SaveOutcome::Failed(e) if matches!(
                &**e,
                SaveError::Write { error, .. } if error.kind() == std::io::ErrorKind::PermissionDenied
            )
        ),
        "the real cause, not a search for a free name: {outcome:?}"
    );
    assert!(
        store.settings().game.volume == 5,
        "the change stays in memory"
    );
    assert_eq!(fs::read(&path).expect("read"), before);
    assert_eq!(listing(&locked), ["settings.json"]);
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_locks_saving_and_is_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    if !permissions_enforced(d.path()) {
        return;
    }
    let path = d.path().join("settings.json");
    fs::write(&path, br#"{"format_version": 3}"#).expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");
    let loaded = load::<Toy>(&path, &cx());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
    let Persistence::Locked(reason) = &loaded.persistence else {
        panic!("locked")
    };
    assert!(matches!(**reason, LockReason::Unreadable(_)));
    assert_eq!(listing(d.path()), ["settings.json"]);
}

#[test]
fn a_directory_at_the_settings_path_is_damage_that_cannot_move() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::create_dir(&path).expect("mkdir");
    let loaded = load::<Toy>(&path, &cx());
    assert!(matches!(loaded.persistence, Persistence::Locked(_)));
    assert!(path.is_dir());
}

#[test]
fn load_notices_reach_the_sink_once() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, b"{broken").expect("write");
    let store = open(&path);
    let mut seen: Vec<String> = Vec::new();
    assert!(emit_load_notice(&store, &mut |line| seen.push(line.to_owned())));
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("settings.json.damaged"), "{seen:?}");
    let quiet = open(&d.path().join("other.json"));
    assert!(!emit_load_notice(&quiet, &mut |_| panic!("no notice")));
    let _: PathBuf = path;
}

#[test]
fn chain_versions_are_contiguous_by_construction() {
    let chain = Toy::migrations();
    assert_eq!((chain.first(), chain.current()), (1, 3));
}

#[test]
fn store_accessors_report_where_the_settings_came_from() {
    let d = dir();
    let fresh = open(&d.path().join("missing.json"));
    let Store::Writable(s) = &fresh else {
        panic!("writable")
    };
    assert!(!s.from_file());
    assert!(s.notices().is_empty());
    assert_eq!(s.status_note(), None, "no failed save, no note");
    assert_eq!(fresh.status_note(), None);
    let path = d.path().join("settings.json");
    fs::write(&path, br#"{"format_version": 2, "volume": 4}"#).expect("write");
    let migrated = open(&path);
    let Store::Writable(s) = &migrated else {
        panic!("writable")
    };
    assert!(s.from_file());
    assert!(matches!(
        s.notices(),
        [Notice::Migrated { from: 2, to: 3, .. }]
    ));
}

#[test]
fn status_notes_say_why_and_what_happens_to_changes() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, br#"{"format_version": 9}"#).expect("write");
    let locked = open(&path);
    let Store::Locked(s) = &locked else {
        panic!("locked")
    };
    let reason = "settings were written by a newer version (9, this build writes 3)";
    assert_eq!(s.reason().to_string(), reason);
    let note = format!("{reason}; changes this session will not be saved");
    assert_eq!(s.status_note().as_deref(), Some(note.as_str()));
    assert_eq!(locked.status_note().as_deref(), Some(note.as_str()));
    // A save that fails: the folder the settings live in became a file.
    let sub = d.path().join("sub");
    let mut store = open(&sub.join("settings.json"));
    fs::write(&sub, b"not a folder").expect("write");
    store.edit(|s| s.game.volume = 9);
    let SaveOutcome::Failed(error) = store.save_if_dirty() else {
        panic!("failed")
    };
    let shown = error.to_string();
    assert!(
        shown.starts_with(&format!(
            "could not write {}: ",
            sub.join("settings.json").display()
        )),
        "{shown}"
    );
    let note = format!("{shown}; changes are kept in memory and will be retried");
    assert_eq!(store.status_note().as_deref(), Some(note.as_str()));
}

#[test]
fn saving_creates_missing_parent_folders() {
    let d = dir();
    let path = d.path().join("a").join("b").join("settings.json");
    let mut store = open(&path);
    store.edit(|s| s.game.volume = 5);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(load::<Toy>(&path, &cx()).settings.game.volume, 5);
}

#[test]
fn the_kept_original_takes_the_next_free_backup_name() {
    let d = dir();
    let path = d.path().join("settings.json");
    let v2 = br#"{"format_version": 2, "volume": 4}"#;
    fs::write(&path, v2).expect("write");
    fs::write(d.path().join("settings.json.v2.bak"), b"earlier").expect("write");
    let mut store = open(&path);
    store.edit(|s| s.game.volume = 5);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(
        fs::read(d.path().join("settings.json.v2.bak")).expect("read"),
        b"earlier"
    );
    assert_eq!(
        fs::read(d.path().join("settings.json.v2.bak-2")).expect("read"),
        v2
    );
}

#[test]
fn a_legacy_file_removed_before_the_first_save_needs_no_backup() {
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, br#"{"format_version": 2, "volume": 4}"#).expect("write");
    let mut store = open(&path);
    fs::remove_file(&path).expect("rm");
    store.edit(|s| s.game.volume = 5);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(listing(d.path()), ["settings.json"]);
}

#[cfg(unix)]
#[test]
fn a_legacy_original_that_cannot_be_read_is_never_overwritten() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    if !permissions_enforced(d.path()) {
        return;
    }
    let path = d.path().join("settings.json");
    let v2 = br#"{"format_version": 2, "volume": 4}"#;
    fs::write(&path, v2).expect("write");
    let mut store = open(&path);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");
    store.edit(|s| s.game.volume = 5);
    let outcome = store.save_if_dirty();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
    assert!(
        matches!(&outcome, SaveOutcome::Failed(e) if matches!(**e, SaveError::Backup { .. })),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&path).expect("read"), v2);
}

#[test]
fn migration_context_finds_packs_by_id_path_or_path_suffix() {
    use kit_pack::manifest::PackKind;
    use kit_settings::KnownPack;
    let pack = |raw: &str, path: &str| KnownPack {
        id: id(raw),
        kind: PackKind::Overlay,
        path: PathBuf::from(path),
        enabled_by_default: true,
    };
    let cx = MigrationContext {
        packs: vec![
            pack("alpha", "/game/mods/alpha-1"),
            pack("beta", "mods/beta"),
        ],
    };
    let found = |raw: &str| cx.find(raw).map(|p| p.id.as_str().to_owned());
    assert_eq!(found("beta").as_deref(), Some("beta"));
    assert_eq!(found("/game/mods/alpha-1").as_deref(), Some("alpha"));
    assert_eq!(found("mods/alpha-1").as_deref(), Some("alpha"));
    assert_eq!(found("mods/beta").as_deref(), Some("beta"));
    assert_eq!(found("alpha-2"), None);
}

#[test]
fn a_chain_may_start_past_version_one() {
    let chain = Chain::<ToyV2>::start(2, DecodeMode::Strict);
    assert_eq!((chain.first(), chain.current()), (2, 2));
}

#[cfg(unix)]
#[test]
fn a_legacy_file_in_a_read_only_folder_fails_on_its_backup() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    if !permissions_enforced(d.path()) {
        return;
    }
    let locked = d.path().join("locked");
    fs::create_dir(&locked).expect("mkdir");
    let path = locked.join("settings.json");
    let v2 = br#"{"format_version": 2, "volume": 4}"#;
    fs::write(&path, v2).expect("write");
    let mut store = open(&path);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("chmod");
    store.edit(|s| s.game.volume = 5);
    let outcome = store.save_if_dirty();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(
        matches!(
            &outcome,
            SaveOutcome::Failed(e) if matches!(
                &**e,
                SaveError::Backup { error, .. } if error.kind() == std::io::ErrorKind::PermissionDenied
            )
        ),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&path).expect("read"), v2);
    assert_eq!(listing(&locked), ["settings.json"]);
}

/// The schema accepts what a save writes and refuses what the current
/// version cannot decode; an older version is the migration chain's, so the
/// schema names only the current one.
#[test]
fn the_settings_schema_accepts_saved_files_and_refuses_what_decoding_refuses() {
    let schema = jsonschema::draft202012::new(&settings_schema::<Toy>()).expect("compiles");
    let saved = Settings::new(
        ModSettings {
            root: Some(PackId::new("total").expect("id")),
            entries: vec![ModEntry {
                id: PackId::new("a").expect("id"),
                enabled: false,
            }],
        },
        Toy { volume: 7 },
    );
    let wire = serde_json::to_value(&saved).expect("serializes");
    assert!(schema.is_valid(&wire), "{wire}");
    assert!(schema.is_valid(&json!({"format_version": 3})));
    let mut older = wire.clone();
    older["format_version"] = json!(2);
    assert!(!schema.is_valid(&older));
    let edits: [(&str, Value); 5] = [
        ("/extra", json!(1)),
        ("/mods/entries/0/id", json!("Not An Id")),
        ("/mods/entries/0/also", json!(true)),
        ("/mods/root", json!("con")),
        ("/game/volume", json!("loud")),
    ];
    for (pointer, value) in edits {
        let mut bad = wire.clone();
        let (parent, key) = pointer.rsplit_once('/').expect("pointer");
        bad.pointer_mut(if parent.is_empty() { "" } else { parent })
            .expect("parent")
            .as_object_mut()
            .expect("object")
            .insert(key.to_owned(), value);
        assert!(!schema.is_valid(&bad), "schema accepts {bad}");
        assert!(
            serde_json::from_value::<Settings<Toy>>(bad.clone()).is_err(),
            "decoder accepts {bad}"
        );
    }
}

#[test]
fn settings_records_reject_positional_arrays_at_their_original_pointers() {
    let schema = jsonschema::draft202012::new(&settings_schema::<Toy>()).unwrap();
    let good = json!({
        "format_version": 3,
        "mods": {"root": "core", "entries": [{"id": "a", "enabled": true}]},
        "game": {"volume": 8}
    });
    let d = dir();
    let path = d.path().join("settings.json");
    fs::write(&path, good.to_string()).unwrap();
    assert!(schema.is_valid(&good));
    let loaded = load::<Toy>(&path, &cx());
    assert!(loaded.from_file);
    assert_eq!(loaded.settings.game.volume, 8);
    assert_eq!(loaded.settings.mods.entries.len(), 1);
    for (pointer, value) in [
        ("/mods", json!([])),
        ("/mods", json!(["core"])),
        ("/mods", json!([null, [{"id":"a","enabled":true}]])),
        ("/game", json!([])),
        ("/game", json!([8])),
        ("/mods/entries/0", json!(["a", true])),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(!schema.is_valid(&bad));
        let wire = bad.to_string();
        fs::write(&path, &wire).unwrap();
        let current = load::<Toy>(&path, &cx());
        assert!(!current.from_file, "loader accepted {wire}");
        let [
            Notice::Damaged {
                damage: Damage::Layout(e),
                kept_as,
            },
        ] = current.notices.as_slice()
        else {
            panic!(
                "expected a layout problem for {wire}: {:?}",
                current.notices
            );
        };
        assert_eq!(e.pointer.to_string(), pointer);
        assert!(matches!(
            e.kind,
            kit_diag::DecodeErrorKind::InvalidType { .. }
        ));
        assert_eq!(fs::read_to_string(kept_as).unwrap(), wire);
        assert!(!path.exists());

        // A newer layout uses lenient decoding. It must remain locked in
        // place, with no fields taken from a positional record.
        bad["format_version"] = json!(9);
        let wire = bad.to_string();
        fs::write(&path, &wire).unwrap();
        let newer = load::<Toy>(&path, &cx());
        assert!(!newer.from_file, "newer loader accepted {wire}");
        let Persistence::Locked(reason) = newer.persistence else {
            panic!("writable: {wire}")
        };
        let LockReason::NewerUnparseable { error, .. } = reason.as_ref() else {
            panic!("{reason:?}")
        };
        assert_eq!(error.pointer.to_string(), pointer);
        assert_eq!(fs::read_to_string(&path).unwrap(), wire);
    }
}
