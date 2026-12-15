//! Private output directories and no-overwrite file publication.

use kit_oracle::output::{STAGING_PREFIX, create_private_dir, is_staging_name, publish_new};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Barrier;
use std::thread;

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

fn leaves(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[cfg(unix)]
fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).unwrap().file_type().is_symlink()
}

fn assert_no_staging(dir: &Path) {
    assert!(leaves(dir).iter().all(|leaf| !is_staging_name(leaf)));
}

#[test]
fn create_private_dir_creates_once_and_leaves_existing_paths_alone() {
    let root = tempfile::tempdir().unwrap();
    let fresh = root.path().join("fresh");
    create_private_dir(&fresh).unwrap();
    assert!(fresh.is_dir());
    #[cfg(unix)]
    assert_eq!(mode(&fresh), 0o700);
    assert!(create_private_dir(&fresh).is_err());
    #[cfg(unix)]
    assert_eq!(mode(&fresh), 0o700);
    let file = root.path().join("file");
    fs::write(&file, b"keep").unwrap();
    assert!(create_private_dir(&file).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"keep");
    let existing = root.path().join("existing");
    fs::create_dir(&existing).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(create_private_dir(&existing).is_err());
    #[cfg(unix)]
    assert_eq!(mode(&existing), 0o755);
}

#[test]
fn publish_new_writes_exact_private_bytes_and_refuses_existing_leaves() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("output.bin");
    let payload: Vec<u8> = (0..=255).cycle().take(4097).collect();
    publish_new(&target, &payload).unwrap();
    assert_eq!(fs::read(&target).unwrap(), payload);
    #[cfg(unix)]
    assert_eq!(mode(&target), 0o600);
    assert!(publish_new(&target, b"other").is_err());
    assert_eq!(fs::read(&target).unwrap(), payload);
    let folder = root.path().join("folder");
    fs::create_dir(&folder).unwrap();
    assert!(publish_new(&folder, b"other").is_err());
    assert!(folder.is_dir());
    assert_eq!(
        leaves(root.path()),
        vec![OsString::from("folder"), OsString::from("output.bin")]
    );
    assert_no_staging(root.path());
}

#[test]
fn staging_prefix_is_reserved_case_insensitively_without_leaks() {
    let upper = STAGING_PREFIX.to_ascii_uppercase();
    assert_ne!(upper, STAGING_PREFIX);
    let regular = format!("{STAGING_PREFIX}artifact");
    let variant = format!("{upper}artifact");
    assert!(is_staging_name(OsStr::new(STAGING_PREFIX)));
    assert!(is_staging_name(OsStr::new(&regular)));
    assert!(is_staging_name(OsStr::new(&variant)));
    assert!(!is_staging_name(OsStr::new("artifact")));
    assert!(!is_staging_name(OsStr::new(&format!("x{regular}"))));
    assert!(!is_staging_name(OsStr::new("")));
    let root = tempfile::tempdir().unwrap();
    for leaf in [STAGING_PREFIX.to_owned(), regular, variant] {
        let target = root.path().join(leaf);
        assert!(publish_new(&target, b"payload").is_err());
        assert!(leaves(root.path()).is_empty());
    }
}

#[cfg(unix)]
#[test]
fn symlink_leaves_are_refused_and_targets_stay_untouched() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o750)).unwrap();
    let link = root.path().join("link");
    symlink(&real, &link).unwrap();
    assert!(create_private_dir(&link).is_err());
    assert_eq!(mode(&real), 0o750);
    let missing = root.path().join("missing");
    let dangling = root.path().join("dangling");
    symlink(&missing, &dangling).unwrap();
    assert!(create_private_dir(&dangling).is_err());
    assert!(!missing.exists());
    assert!(is_symlink(&dangling));
    let existing = root.path().join("existing");
    fs::write(&existing, b"keep").unwrap();
    let file_link = root.path().join("file-link");
    symlink(&existing, &file_link).unwrap();
    assert!(publish_new(&file_link, b"new").is_err());
    assert_eq!(fs::read(&existing).unwrap(), b"keep");
    assert!(is_symlink(&file_link));
    let missing_file = root.path().join("missing-file");
    let dangling_file = root.path().join("dangling-file");
    symlink(&missing_file, &dangling_file).unwrap();
    assert!(publish_new(&dangling_file, b"new").is_err());
    assert!(!missing_file.exists());
    assert!(is_symlink(&dangling_file));
    assert_no_staging(root.path());
}

#[test]
fn simultaneous_publishers_have_one_complete_winner_without_staging_leaks() {
    const WRITERS: usize = 8;
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("shared.bin");
    let payloads: Vec<Vec<u8>> = (0..WRITERS)
        .map(|i| {
            let tag = u8::try_from(i).unwrap();
            (0..=255u8)
                .cycle()
                .take(4096 + i)
                .map(|byte| byte ^ tag)
                .collect()
        })
        .collect();
    let barrier = Barrier::new(WRITERS);
    let outcomes: Vec<Result<usize, io::Error>> = thread::scope(|scope| {
        let handles: Vec<_> = payloads
            .iter()
            .enumerate()
            .map(|(i, payload)| {
                let (barrier, target) = (&barrier, &target);
                scope.spawn(move || {
                    barrier.wait();
                    publish_new(target, payload).map(|()| i)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let winners: Vec<_> = outcomes.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(outcomes.iter().filter(|r| r.is_err()).count(), WRITERS - 1);
    assert_eq!(fs::read(&target).unwrap(), payloads[*winners[0]]);
    assert_eq!(leaves(root.path()), vec![OsString::from("shared.bin")]);
    assert_no_staging(root.path());
}

#[cfg(unix)]
#[test]
fn the_writer_restores_owner_access_masked_at_creation() {
    // Limit the mask to a child process. Other tests create files concurrently.
    const CHILD: &str = "KIT_ORACLE_TEST_MASKED_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let dir = Path::new(&path);
        create_private_dir(dir).unwrap();
        assert_eq!(mode(dir), 0o700);
        let frame = dir.join("frame");
        publish_new(&frame, b"private").unwrap();
        assert_eq!(mode(&frame), 0o600);
        return;
    }
    let root = tempfile::tempdir().unwrap();
    for mask in ["0200", "0400", "0777"] {
        let dir = root.path().join(mask);
        let status = std::process::Command::new("sh")
            .args(["-c", r#"umask "$1" && shift && exec "$@""#, "sh", mask])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_writer_restores_owner_access_masked_at_creation",
            ])
            .env(CHILD, &dir)
            .status()
            .unwrap();
        assert!(status.success(), "umask {mask}");
        assert_eq!(fs::read(dir.join("frame")).unwrap(), b"private");
    }
}

#[cfg(unix)]
#[test]
fn private_directories_clear_inherited_special_bits() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o2700)).unwrap();
    let dir = root.path().join("capture");
    create_private_dir(&dir).unwrap();
    assert_eq!(mode(&dir), 0o700);
}
