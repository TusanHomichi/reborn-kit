//! Atomic, fail-closed writes.
//!
//! - Symlinks are followed and the link is kept.
//! - A directory or a read-only target fails without being replaced, and
//!   an existing file's permissions carry over to the new one.
//! - Each save writes a unique sibling temporary file (`create_new`, so a
//!   stale `.tmp` of any kind is never reused or clobbered), syncs it,
//!   renames it over the target and syncs the parent directory. Once the
//!   rename has happened the save succeeded: a failed directory sync is a
//!   [`SaveWarning`], not a [`SaveError`].
//! - Backups never overwrite an earlier backup or a dangling symlink at a
//!   candidate name.

use crate::{GameSettings, Settings};
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Why a save failed (the previous file is intact).
#[derive(Debug)]
#[non_exhaustive]
pub enum SaveError {
    /// Serializing failed.
    Encode(serde_json::Error),
    /// Writing failed at `path`.
    Write {
        /// File involved.
        path: PathBuf,
        /// The error.
        error: io::Error,
    },
    /// Keeping the pre-migration original failed; nothing was written.
    Backup {
        /// Backup path tried.
        path: PathBuf,
        /// The error.
        error: io::Error,
    },
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encode(e) => write!(f, "could not encode settings: {e}"),
            Self::Write { path, error } => {
                write!(f, "could not write {}: {error}", path.display())
            }
            Self::Backup { path, error } => {
                write!(
                    f,
                    "could not keep the original as {}: {error}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for SaveError {}

/// A save that replaced the file but could not confirm it is durable.
#[derive(Debug)]
#[non_exhaustive]
pub enum SaveWarning {
    /// The new file is in place, but syncing its directory failed, so a
    /// power loss before the system flushes it could bring back the
    /// previous file.
    DirectoryNotSynced {
        /// The directory.
        dir: PathBuf,
        /// The sync error.
        error: io::Error,
    },
}

impl std::fmt::Display for SaveWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DirectoryNotSynced { dir, error } => write!(
                f,
                "settings were saved, but {} could not be synced: {error}",
                dir.display()
            ),
        }
    }
}

/// How a directory is synced after the rename; tests inject failures.
pub(crate) type SyncOp = fn(&Path) -> io::Result<()>;

/// Write access to the settings file. Only a load that found the file
/// writable creates one.
#[derive(Debug)]
pub struct SettingsFile {
    path: PathBuf,
    /// Version of a migrated legacy file to keep before the first save.
    keep_original: Option<u32>,
    pub(crate) sync: SyncOp,
}

impl SettingsFile {
    pub(crate) fn new(path: &Path, keep_original: Option<u32>) -> Self {
        Self {
            path: path.to_path_buf(),
            keep_original,
            sync: sync_dir,
        }
    }

    /// The file this handle writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes `settings` atomically. The first save after a migration first
    /// keeps the legacy file as `settings.json.v<N>.bak`. Returns a warning
    /// when the file was replaced but its directory could not be synced.
    ///
    /// # Errors
    ///
    /// See [`SaveError`]; the previous file is left intact.
    pub fn save<G: GameSettings>(
        &mut self,
        settings: &Settings<G>,
    ) -> Result<Option<SaveWarning>, SaveError> {
        let value = settings.at_current();
        let mut json = serde_json::to_string_pretty(&value).map_err(SaveError::Encode)?;
        json.push('\n');
        let write = |error| SaveError::Write {
            path: self.path.clone(),
            error,
        };
        let target = resolve_target(&self.path).map_err(write)?;
        if let Some(version) = self.keep_original {
            let suffix = format!(".v{version}.bak");
            keep_copy(&target, &suffix)
                .map_err(|(path, error)| SaveError::Backup { path, error })?;
            self.keep_original = None;
        }
        write_atomic(&target, json.as_bytes(), self.sync).map_err(write)
    }
}

/// Follows symlinks (relative ones against their own directory) to the
/// file a save must replace or a damaged load must move aside, so the link
/// itself survives.
pub(crate) fn resolve_target(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..32 {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&current)?;
                current = match current.parent().filter(|p| !p.as_os_str().is_empty()) {
                    Some(parent) if link.is_relative() => parent.join(link),
                    _ => link,
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "too many symlink levels",
    ))
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A fresh sibling `<name>.<pid>-<seq>.tmp`, created exclusively.
fn create_unique_temp(target: &Path) -> io::Result<(PathBuf, File)> {
    let name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings path has no file name",
        )
    })?;
    for _ in 0..64 {
        let mut temp_name = name.to_os_string();
        let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        temp_name.push(format!(".{}-{seq}.tmp", std::process::id()));
        let candidate = target.with_file_name(temp_name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free temporary name",
    ))
}

/// Replaces `target` with `bytes`. An error means `target` is untouched; a
/// warning means it was replaced but `sync` failed on its directory.
fn write_atomic(target: &Path, bytes: &[u8], sync: SyncOp) -> io::Result<Option<SaveWarning>> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let perms = match fs::metadata(target) {
        Ok(meta) if meta.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "settings path is a directory",
            ));
        }
        Ok(meta) if meta.permissions().readonly() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "settings file is read-only",
            ));
        }
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let (temp, mut file) = create_unique_temp(target)?;
    let written = (|| {
        if let Some(perms) = perms {
            file.set_permissions(perms)?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, target)
    })();
    if let Err(e) = written {
        // The original is untouched; drop only our partial copy.
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    Ok(sync(parent)
        .err()
        .map(|error| SaveWarning::DirectoryNotSynced {
            dir: parent.to_path_buf(),
            error,
        }))
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    // Directory handles cannot be synced here; the rename is still atomic.
    Ok(())
}

/// Candidate backup names: `<name><suffix>`, `<name><suffix>-2`, ...
fn backup_names(path: &Path, suffix: &str) -> impl Iterator<Item = PathBuf> {
    let mut first = path.file_name().unwrap_or_default().to_os_string();
    first.push(suffix);
    let path = path.to_path_buf();
    (1_u32..).map(move |i| {
        let mut name = first.clone();
        if i > 1 {
            name.push(format!("-{i}"));
        }
        path.with_file_name(name)
    })
}

/// How a backup is linked into place; tests inject failures.
pub(crate) type LinkOp<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

/// Moves a damaged `path` aside without overwriting an earlier backup (or
/// a dangling symlink at a candidate name).
pub(crate) fn move_to_backup(path: &Path) -> io::Result<PathBuf> {
    move_to_backup_with(path, &|from, to| fs::hard_link(from, to))
}

/// [`move_to_backup`] with an injectable link step. A hard link claims the
/// candidate name atomically; when linking fails for any reason but an
/// existing name (file systems without hard links report `Unsupported`,
/// `PermissionDenied` or others), the candidate is checked with
/// `symlink_metadata` and the file renamed onto a free one.
pub(crate) fn move_to_backup_with(path: &Path, link: LinkOp<'_>) -> io::Result<PathBuf> {
    for candidate in backup_names(path, ".damaged") {
        match link(path, &candidate) {
            Ok(()) => {
                return match fs::remove_file(path) {
                    Ok(()) => Ok(candidate),
                    Err(e) => {
                        let _ = fs::remove_file(&candidate);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {}
        }
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return fs::rename(path, &candidate).map(|()| candidate);
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("unbounded backup names")
}

/// Copies `path` (when it still exists) to a fresh backup name, never
/// overwriting one, and syncs it.
fn keep_copy(path: &Path, suffix: &str) -> Result<(), (PathBuf, io::Error)> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err((path.to_path_buf(), e)),
    };
    for candidate in backup_names(path, suffix) {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                return file
                    .write_all(&bytes)
                    .and_then(|()| file.sync_all())
                    .map_err(|e| (candidate, e));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err((candidate, e)),
        }
    }
    unreachable!("unbounded backup names")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failing_link_falls_back_to_rename_onto_a_free_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        fs::write(&path, b"{broken").expect("write");
        fs::write(dir.path().join("settings.json.damaged"), b"earlier").expect("write");
        let denied: LinkOp<'_> = &|_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let kept = move_to_backup_with(&path, denied).expect("falls back");
        assert_eq!(kept, dir.path().join("settings.json.damaged-2"));
        assert_eq!(fs::read(&kept).expect("read"), b"{broken");
        assert_eq!(
            fs::read(dir.path().join("settings.json.damaged")).expect("read"),
            b"earlier"
        );
        assert!(!path.exists());
    }

    #[test]
    fn a_taken_link_name_moves_on_to_the_next_candidate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        fs::write(&path, b"{broken").expect("write");
        let calls = std::cell::Cell::new(0);
        let first_taken = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            } else {
                fs::hard_link(from, to)
            }
        };
        let kept = move_to_backup_with(&path, &first_taken).expect("moves");
        assert_eq!(kept, dir.path().join("settings.json.damaged-2"));
        assert!(!dir.path().join("settings.json.damaged").exists());
    }

    #[test]
    fn a_failed_directory_sync_after_the_rename_is_a_warning_not_a_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("settings.json");
        fs::write(&target, b"old").expect("write");
        let failing: SyncOp = |_| Err(io::Error::from(io::ErrorKind::Unsupported));
        let warning = write_atomic(&target, b"new", failing).expect("replaced");
        assert!(matches!(
            warning,
            Some(SaveWarning::DirectoryNotSynced { ref dir, .. }) if dir == target.parent().expect("parent")
        ));
        assert_eq!(fs::read(&target).expect("read"), b"new");
        let left: Vec<_> = fs::read_dir(dir.path())
            .expect("list")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(left, ["settings.json"]);
        assert!(
            write_atomic(&target, b"newer", |_| Ok(()))
                .expect("replaced")
                .is_none()
        );
    }
}
