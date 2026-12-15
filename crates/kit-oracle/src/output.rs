//! Publish a complete capture once, in a directory controlled by the caller.
//!
//! The caller owns the choice and validation of the directory, including
//! separation from input trees and protection against ancestor replacement.
//! These operations never create intermediate directories or replace a leaf.
//! A recording with several artifacts should publish its seal last.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Reserved sibling names used while a capture is being written.
pub const STAGING_PREFIX: &str = ".kit-evidence-";

/// Case-insensitive even on case-sensitive hosts so a plan stays portable.
#[must_use]
pub fn is_staging_name(leaf: &OsStr) -> bool {
    leaf.as_encoded_bytes()
        .get(..STAGING_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(STAGING_PREFIX.as_bytes()))
}

/// Create one new directory. On Unix its initial mode is at most 0700.
/// Existing entries, including symlinks, fail without changing permissions.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Write all bytes to a private sibling, sync the file and publish it with
/// one no-replace hard link. A reader opening the final path can never see a
/// partial write. On Unix the new file's initial mode is at most 0600.
///
/// The filesystem must support hard links. A failed write or link leaves
/// any prior target intact. If removing the temporary link fails *after*
/// publication, the error explicitly reports that the target exists.
/// There is no guarantee of directory durability across a power loss.
pub fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_with(path, |file| file.write_all(bytes))
}

fn publish_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let leaf = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "expected a file name"))?;
    if is_staging_name(leaf) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reserved staging name",
        ));
    }
    let parent = path.parent().expect("path has a file name");
    let (staged, mut file) = Stage::create(parent)?;
    let result = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    result?;
    fs::hard_link(&staged.0, path)?;
    staged.unlink().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "published {} but could not remove the temporary link: {error}",
                path.display()
            ),
        )
    })
}

/// Only constructed after exclusive creation. Never remove a colliding
/// sibling, even if a different process died while publishing it.
struct Stage(PathBuf);

impl Stage {
    fn create(parent: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = parent.join(format!("{STAGING_PREFIX}{pid}-{seq}.tmp"));
            match options.open(&name) {
                Ok(file) => return Ok((Self(name), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no unused capture staging name",
        ))
    }

    fn unlink(mut self) -> io::Result<()> {
        fs::remove_file(std::mem::take(&mut self.0))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_bytes_never_reach_the_output_name() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("frame");
        let err = publish_with(&target, |file| {
            file.write_all(b"prefix")?;
            assert!(!target.try_exists()?);
            Err(io::Error::other("injected write failure"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "injected write failure");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        publish_with(&target, |file| {
            file.write_all(b"complete")?;
            assert!(!target.try_exists()?);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"complete");
    }

    #[test]
    fn a_file_created_during_staging_wins_without_any_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("frame");
        let error = publish_with(&target, |file| {
            file.write_all(b"ours")?;
            fs::write(&target, b"peer")
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), b"peer");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
