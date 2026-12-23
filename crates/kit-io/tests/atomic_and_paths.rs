//! Integration tests for `kit_io::{StagedFile, stage_file, replace_atomic,
//! publish_new_with, sync_dir}` and `kit_io::paths`.

use kit_io::paths::{EnvDirs, HostOs, portable_root, user_data_dir};
use kit_io::{StagedFile, publish_new_with, replace_atomic, stage_file, sync_dir};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[test]
fn publish_new_with_stages_streams_and_never_replaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("artifact.bin");
    publish_new_with(&target, |f| {
        f.write_all(b"part1-")?;
        f.write_all(b"part2")
    })
    .expect("publish");
    assert_eq!(fs::read(&target).expect("read"), b"part1-part2");

    let err = publish_new_with(&target, |f| f.write_all(b"overwrite")).expect_err("no replace");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&target).expect("read"), b"part1-part2");
}

#[test]
fn staged_file_cleans_up_on_drop_and_stage_file_disarms() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("save.bin");

    let staged_path = {
        let mut staged = StagedFile::create(&target).expect("stage");
        staged.file_mut().write_all(b"aborted").expect("write");
        staged.path().to_path_buf()
    };
    assert!(!staged_path.exists(), "Drop must remove uncommitted temp");

    let committed = stage_file(&target, b"payload").expect("stage_file");
    assert!(committed.exists());
    assert_eq!(fs::read(&committed).expect("read"), b"payload");
    fs::rename(&committed, &target).expect("rename");
    sync_dir(dir.path()).expect("sync_dir");
    assert_eq!(fs::read(&target).expect("read"), b"payload");
}

#[test]
fn replace_atomic_overwrites_and_refuses_dir_or_readonly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("slot.json");
    replace_atomic(&target, b"v1").expect("initial");
    assert_eq!(fs::read(&target).expect("read"), b"v1");

    replace_atomic(&target, b"v2").expect("replace");
    assert_eq!(fs::read(&target).expect("read"), b"v2");
    assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 1);

    let sub = dir.path().join("subdir");
    fs::create_dir(&sub).expect("mkdir");
    let err = replace_atomic(&sub, b"nope").expect_err("dir rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::IsADirectory);

    // Read-only file refused without clobbering.
    let mut perms = fs::metadata(&target).expect("meta").permissions();
    perms.set_readonly(true);
    fs::set_permissions(&target, perms).expect("chmod ro");
    let ro_err = replace_atomic(&target, b"v3").expect_err("ro rejected");
    assert_eq!(ro_err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&target).expect("read"), b"v2");

    // Restore writable so tempdir cleans up cleanly on all OSes.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).expect("chmod rw");
    }

    // Reserved `.kit-evidence-` staging targets are rejected by StagedFile and replace_atomic.
    let reserved = dir
        .path()
        .join(format!("{}123-0.tmp", kit_io::STAGING_PREFIX));
    assert_eq!(
        replace_atomic(&reserved, b"hijack").unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
    assert_eq!(
        StagedFile::create(&reserved).err().unwrap().kind(),
        std::io::ErrorKind::InvalidInput
    );
    let mut normal_stage = StagedFile::create(&target).expect("stage");
    normal_stage.file_mut().write_all(b"x").expect("write");
    assert_eq!(
        normal_stage.commit_replace(&reserved).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );

    // Unix: new staged files start private (0600) and symlinks are refused by replace_atomic.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fresh = dir.path().join("private.bin");
        let staged_path = stage_file(&fresh, b"secret").expect("stage");
        let mode = fs::metadata(&staged_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        fs::remove_file(&staged_path).expect("cleanup");

        let dangling = dir.path().join("dangling-link");
        std::os::unix::fs::symlink(dir.path().join("nonexistent"), &dangling).expect("symlink");
        assert_eq!(
            replace_atomic(&dangling, b"nope").unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert!(
            fs::symlink_metadata(&dangling)
                .expect("meta")
                .file_type()
                .is_symlink()
        );
    }
}

#[test]
fn paths_resolve_user_data_dirs_and_portable_root() {
    let env = EnvDirs {
        xdg_data_home: Some(OsString::from("/xdg")),
        home: Some(OsString::from("/home/u")),
        appdata: Some(OsString::from("C:\\AppData")),
        userprofile: Some(OsString::from("C:\\Users\\u")),
    };
    assert_eq!(
        user_data_dir("Demo", HostOs::Linux, &env, None),
        Some(PathBuf::from("/xdg/Demo"))
    );
    assert_eq!(
        user_data_dir(
            "Demo",
            HostOs::Linux,
            &EnvDirs {
                home: Some(OsString::from("/home/u")),
                ..EnvDirs::default()
            },
            None
        ),
        Some(PathBuf::from("/home/u/.local/share/Demo"))
    );
    assert_eq!(
        user_data_dir("Demo", HostOs::MacOs, &env, None),
        Some(PathBuf::from("/home/u/Library/Application Support/Demo"))
    );
    assert_eq!(
        user_data_dir("Demo", HostOs::Windows, &env, None),
        Some(PathBuf::from("C:\\AppData").join("Demo"))
    );
    assert_eq!(
        user_data_dir(
            "Demo",
            HostOs::Linux,
            &EnvDirs::default(),
            Some(Path::new("/fallback"))
        ),
        Some(PathBuf::from("/fallback/Demo"))
    );
    assert_eq!(user_data_dir("", HostOs::Linux, &env, None), None);
    assert_eq!(user_data_dir("../bad", HostOs::Linux, &env, None), None);
    assert_eq!(user_data_dir("C:other", HostOs::Windows, &env, None), None);
    assert_eq!(
        user_data_dir("app:stream", HostOs::Windows, &env, None),
        None
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("demo-bin");
    assert_eq!(portable_root(None, Some(&exe), "portable.txt"), None);
    assert_eq!(
        portable_root(Some(OsStr::new("/explicit")), Some(&exe), "portable.txt"),
        Some(PathBuf::from("/explicit"))
    );
    fs::write(dir.path().join("portable.txt"), b"").expect("sentinel");
    assert_eq!(
        portable_root(None, Some(&exe), "portable.txt"),
        Some(dir.path().to_path_buf())
    );
    assert_eq!(portable_root(None, Some(&exe), "../bad"), None);
    assert_eq!(portable_root(None, Some(&exe), "C:portable.txt"), None);
    assert_eq!(portable_root(None, Some(&exe), "portable.txt:ads"), None);
}
