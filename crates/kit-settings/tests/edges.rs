//! Edges of loading and migrating: a damaged file behind a symlink, a
//! chain asked for a version outside it, and a blank pack name.

use kit_diag::{DecodeMode, FileId};
use kit_pack::manifest::{PackId, PackKind};
use kit_settings::{
    Chain, GameSettings, KnownPack, LockReason, MigrationContext, Notice, RunError, SaveOutcome,
    Settings, Store,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Game {
    #[serde(default)]
    volume: u8,
}

#[derive(Deserialize)]
struct GameV2 {
    #[serde(default)]
    volume: u8,
}

impl GameSettings for Game {
    fn migrations() -> Chain<Settings<Self>> {
        Chain::<GameV2>::start(2, DecodeMode::Lenient).then::<Settings<Self>>(
            DecodeMode::Strict,
            |v2, _| {
                Ok(Settings::new(
                    kit_settings::ModSettings::default(),
                    Game { volume: v2.volume },
                ))
            },
        )
    }
}

#[cfg(unix)]
#[test]
fn a_damaged_file_behind_a_symlink_moves_aside_and_the_link_survives_the_next_save() {
    let d = tempfile::tempdir().expect("tempdir");
    let real_dir = d.path().join("real");
    fs::create_dir(&real_dir).expect("mkdir");
    let real = real_dir.join("settings.json");
    fs::write(&real, b"{broken").expect("write");
    let link = d.path().join("settings.json");
    std::os::unix::fs::symlink("real/settings.json", &link).expect("symlink");

    let mut store = Store::<Game>::open(&link, &MigrationContext::default());
    let Store::Writable(writable) = &store else {
        panic!("a damaged file that moved aside leaves saving open");
    };
    let kept: Vec<&PathBuf> = writable
        .notices()
        .iter()
        .filter_map(|n| match n {
            Notice::Damaged { kept_as, .. } => Some(kept_as),
            _ => None,
        })
        .collect();
    assert_eq!(kept, [&real_dir.join("settings.json.damaged")]);
    assert_eq!(
        fs::read(real_dir.join("settings.json.damaged")).expect("read"),
        b"{broken"
    );
    assert!(fs::symlink_metadata(&link).expect("meta").is_symlink());

    store.edit(|s| s.game.volume = 7);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert!(fs::symlink_metadata(&link).expect("meta").is_symlink());
    assert!(
        fs::read_to_string(&real)
            .expect("read")
            .contains("\"volume\": 7")
    );
}

#[test]
fn a_chain_asked_for_a_version_outside_it_says_which_way() {
    let chain = Game::migrations();
    let node = kit_diag::parse(FileId::SYNTHETIC, "{}").expect("json");
    let cx = MigrationContext::default();
    assert!(matches!(
        chain.run(1, &node, &cx),
        Err(RunError::TooOld {
            found: 1,
            oldest: 2
        })
    ));
    assert!(matches!(
        chain.run(4, &node, &cx),
        Err(RunError::TooNew {
            found: 4,
            newest: 3
        })
    ));
    assert!(chain.run(2, &node, &cx).is_ok());
    let current = kit_diag::parse(FileId::SYNTHETIC, r#"{"format_version": 3}"#).expect("json");
    assert!(chain.run(3, &current, &cx).is_ok());
}

#[test]
fn a_file_older_than_the_chain_still_locks_saving() {
    let d = tempfile::tempdir().expect("tempdir");
    let path = d.path().join("settings.json");
    fs::write(&path, br#"{"format_version": 1}"#).expect("write");
    let Store::Locked(store) = Store::<Game>::open(&path, &MigrationContext::default()) else {
        panic!("too old to read");
    };
    assert!(matches!(
        store.reason(),
        LockReason::TooOld {
            found: 1,
            oldest: 2
        }
    ));
    assert_eq!(fs::read(&path).expect("read"), br#"{"format_version": 1}"#);
}

#[test]
fn a_blank_pack_name_finds_no_pack() {
    let cx = MigrationContext {
        packs: vec![KnownPack {
            id: PackId::new("extra-maps").expect("id"),
            kind: PackKind::Overlay,
            path: PathBuf::from("mods/extra-maps"),
            enabled_by_default: true,
        }],
    };
    assert!(cx.find("").is_none());
    assert!(cx.find("   ").is_none());
    assert_eq!(
        cx.find("extra-maps").map(|p| p.id.as_str()),
        Some("extra-maps")
    );
    assert_eq!(
        cx.find("mods/extra-maps").map(|p| p.id.as_str()),
        Some("extra-maps")
    );
}
