//! Capture preflight for clients accepting more than one explicit mount.

use kit_io::{MountedDir, create_private_dir, fresh_dir_path};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use tempfile::tempdir;

#[test]
fn fresh_path_is_read_only_until_creation_and_refuses_a_competing_entry() {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let packs = base.join("inputs");
    let paths = [packs.join("base"), packs.join("overlay")];
    let mounts = paths.each_ref().map(|p| {
        fs::create_dir_all(p.join("sub")).unwrap();
        fs::write(p.join("asset"), b"keep").unwrap();
        MountedDir::open(p).unwrap()
    });
    let parent = base.join("results");
    fs::create_dir(&parent).unwrap();
    let fresh = parent.join("recording");
    for path in [
        &packs,
        &paths[0],
        &paths[1].join("sub/capture"),
        &paths[0].join("sub/../capture"),
    ] {
        let error = fresh_dir_path(path, &mounts).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{path:?}");
        assert!(error.to_string().contains("overlap"));
    }
    // Verbatim Windows paths normalize ".." during join, before preflight.
    #[cfg(unix)]
    assert!(fresh_dir_path(&base.join("missing/../results/out"), &mounts).is_err());
    assert!(fresh_dir_path(&base.join("missing/out"), &mounts).is_err());
    assert!(fresh_dir_path(&paths[0].join("asset/out"), &mounts).is_err());
    assert_eq!(fresh_dir_path(&fresh, &mounts).unwrap(), fresh);
    assert!(!fresh.exists());
    fs::write(&fresh, b"winner").unwrap();
    assert!(create_private_dir(&fresh).is_err());
    assert_eq!(
        fresh_dir_path(&fresh, &mounts).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(fresh).unwrap(), b"winner");
    for path in paths {
        assert_eq!(fs::read(path.join("asset")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&path).unwrap().count(), 2);
        assert!(fs::read_dir(path.join("sub")).unwrap().next().is_none());
    }
}

#[test]
fn explicit_existing_non_root_inputs_and_a_new_named_child_are_required() {
    let dir = tempdir().unwrap();
    let p = dir.path().canonicalize().unwrap();
    let file = p.join("file");
    fs::write(&file, b"input").unwrap();
    let root = p.ancestors().last().unwrap();
    for input in [
        Path::new(""),
        root,
        &p.join("missing"),
        &file,
        &p.join("bad\0name"),
    ] {
        assert!(MountedDir::open(input).is_err(), "{input:?}");
    }
    for output in [
        Path::new(""),
        root,
        &p,
        &p.join(".."),
        &p.join("bad-name/.."),
        &p.join("bad\0name"),
    ] {
        assert!(fresh_dir_path(output, &[]).is_err(), "{output:?}");
    }
    for suffix in ["/.", "/./", "//.///", "/././"] {
        let mut output = p.join("x").into_os_string();
        output.push(suffix);
        assert!(
            fresh_dir_path(Path::new(&output), &[]).is_err(),
            "{output:?}"
        );
    }
    assert!(!p.join("x").exists());
    let fresh = fresh_dir_path(&p.join("two words"), &[]).unwrap();
    create_private_dir(&fresh).unwrap();
    assert_eq!(
        fresh_dir_path(&fresh, &[]).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
}

#[cfg(unix)]
#[test]
fn trailing_separators_and_dot_components_cannot_hide_a_mount_alias() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("real/sub")).unwrap();
    fs::create_dir(base.join("mid")).unwrap();
    let alias = base.join("mid/second");
    symlink("../real", &alias).unwrap();
    for (n, target) in [
        "mid/second/",
        "mid/second/.",
        "mid/second/./",
        "mid/second/./sub",
    ]
    .into_iter()
    .enumerate()
    {
        let first = base.join(n.to_string());
        symlink(target, &first).unwrap();
        let mounted = MountedDir::open(&first).unwrap();
        assert_eq!(
            mounted.overlap(&base.join("mid")),
            Some(alias.as_path()),
            "{target}"
        );
        assert_eq!(mounted.canonical(), first.canonicalize().unwrap());
        assert_eq!(mounted.overlap_roots().len(), 3);
    }
}

#[cfg(unix)]
#[test]
fn relative_links_in_the_mount_chain_protect_each_location_and_the_target() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let p = dir.path().canonicalize().unwrap();
    let real = p.join("inputs/real");
    fs::create_dir_all(&real).unwrap();
    fs::create_dir(p.join("launch")).unwrap();
    let middle = p.join("launch/middle");
    let first = p.join("first");
    symlink("../inputs", &middle).unwrap();
    symlink("launch/middle/real", &first).unwrap();
    let mounted = MountedDir::open(&first).unwrap();
    assert_eq!(mounted.canonical(), real);
    assert_eq!(mounted.overlap_roots().len(), 3);
    for root in [&real, &middle, &first] {
        assert_eq!(mounted.overlap(root), Some(root.as_path()));
        assert!(mounted.overlap(&root.join("child")).is_some());
        assert!(mounted.overlap(root.parent().unwrap()).is_some());
    }
    let inputs = &[mounted];
    for candidate in [first.join("new"), middle.join("real/new"), real.join("new")] {
        assert!(fresh_dir_path(&candidate, inputs).is_err());
    }
    assert!(!real.join("new").exists());
    let safe = p.join("output");
    fs::create_dir(&safe).unwrap();
    let alias = p.join("outside-link");
    symlink(&safe, &alias).unwrap();
    let output = fresh_dir_path(&alias.join("new"), inputs).unwrap();
    assert_eq!(output, safe.join("new"));
    assert!(!output.exists());
    assert!(fresh_dir_path(&alias, inputs).is_err());
    for (name, target) in [("broken", "missing"), ("cycle", "cycle")] {
        let link = p.join(name);
        symlink(target, &link).unwrap();
        assert!(MountedDir::open(&link).is_err());
        assert!(fresh_dir_path(&link, inputs).is_err());
        assert!(fresh_dir_path(&link.join("out"), inputs).is_err());
        assert_eq!(fs::read_link(&link).unwrap(), Path::new(target));
    }
}
