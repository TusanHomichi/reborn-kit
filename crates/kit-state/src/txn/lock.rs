//! Per-slot locking (weak-referenced process-local mutexes + OS advisory locks)
//! and safe, bounded, no-follow file I/O helpers.

use super::PairedSlotPaths;
use crate::state::StateError;
use kit_io::{check_regular_or_missing, open_regular_nofollow};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

/// Process-local weak lock registry keyed by canonical slot lock path so
/// probed slots do not retain memory indefinitely.
static PROCESS_LOCKS: LazyLock<Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn process_slot_mutex(lock_path: &Path) -> Arc<Mutex<()>> {
    let key = lock_path
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .map_or_else(
            || lock_path.to_path_buf(),
            |p| p.join(lock_path.file_name().unwrap_or_default()),
        );
    let mut table = PROCESS_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if table.len() > 64 {
        table.retain(|_, weak| weak.strong_count() > 0);
    }
    if let Some(existing) = table.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let fresh = Arc::new(Mutex::new(()));
    table.insert(key, Arc::downgrade(&fresh));
    fresh
}

fn open_lock_file_exclusive(paths: &PairedSlotPaths) -> Result<File, StateError> {
    let lock_path = paths.lock_path();
    let _ = check_regular_or_missing(&lock_path)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&lock_path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(StateError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "slot lock path is not a regular file",
        )));
    }
    file.lock()?;
    Ok(file)
}

/// Checks that `dir` is a real directory (not a symlink or file). When
/// `create` is true, creates missing directories first. Returns `Ok(false)`
/// only when `create` is false and `dir` does not exist.
pub(super) fn ensure_real_directory(dir: &Path, create: bool) -> Result<bool, StateError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err(StateError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save directory path is a symlink",
        ))),
        Ok(meta) if !meta.is_dir() => Err(StateError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save directory path is not a directory",
        ))),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if create {
                fs::create_dir_all(dir)?;
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Err(err) => Err(StateError::Io(err)),
    }
}

pub(super) fn with_exclusive_lock<T>(
    paths: &PairedSlotPaths,
    f: impl FnOnce() -> Result<T, StateError>,
) -> Result<T, StateError> {
    ensure_real_directory(paths.dir(), true)?;
    let mutex = process_slot_mutex(&paths.lock_path());
    let _proc = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let _file = open_lock_file_exclusive(paths)?;
    f()
}

/// Acquires the exclusive per-slot lock when `paths.dir()` exists; when the
/// directory is absent, returns `Ok(missing_value)` immediately without
/// invoking `f` unlocked (avoiding a race against a concurrent first commit).
pub(super) fn with_exclusive_lock_if_exists<T>(
    paths: &PairedSlotPaths,
    missing_value: T,
    f: impl FnOnce() -> Result<T, StateError>,
) -> Result<T, StateError> {
    if !ensure_real_directory(paths.dir(), false)? {
        return Ok(missing_value);
    }
    let mutex = process_slot_mutex(&paths.lock_path());
    let _proc = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let _file = open_lock_file_exclusive(paths)?;
    f()
}

/// Runs a read-only probe under a shared OS lock when the lock file exists.
///
/// When `paths.dir()` does not exist, returns `Ok(missing_value)` immediately
/// without invoking `f` unlocked. If the directory exists but the lock file
/// does not exist yet (for example a legacy save predating the lock file),
/// performs an unlocked read without creating any file on disk and then
/// rechecks whether a writer created the lock file concurrently; if it
/// appeared, retries under the shared OS lock so cross-process writers can
/// never expose mixed generations.
pub(super) fn with_shared_lock_readonly<T>(
    paths: &PairedSlotPaths,
    missing_value: T,
    mut f: impl FnMut() -> Result<T, StateError>,
) -> Result<T, StateError> {
    if !ensure_real_directory(paths.dir(), false)? {
        return Ok(missing_value);
    }
    let mutex = process_slot_mutex(&paths.lock_path());
    let _proc = mutex.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match open_regular_nofollow(&paths.lock_path()) {
            Ok(file) => {
                file.lock_shared()?;
                return f();
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let result = f();
                // If another process created the lock file while we read,
                // retry under the shared lock to guarantee a consistent view.
                if check_regular_or_missing(&paths.lock_path())? {
                    continue;
                }
                return result;
            }
            Err(err) => return Err(StateError::Io(err)),
        }
    }
}

pub(super) fn read_regular_bounded(
    path: &Path,
    max_bytes: Option<usize>,
    limit_name: &'static str,
) -> Result<Vec<u8>, StateError> {
    let file = open_regular_nofollow(path)?;
    match max_bytes {
        Some(limit) => {
            let mut buf = Vec::new();
            let take_len = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
            file.take(take_len).read_to_end(&mut buf)?;
            if buf.len() > limit {
                return Err(StateError::LimitExceeded {
                    limit: limit_name,
                    found: buf.len(),
                    max: limit,
                });
            }
            Ok(buf)
        }
        None => {
            let mut buf = Vec::new();
            let mut reader = file;
            reader.read_to_end(&mut buf)?;
            Ok(buf)
        }
    }
}

pub(super) fn read_optional_regular_bounded(
    path: &Path,
    max_bytes: Option<usize>,
    limit_name: &'static str,
) -> Result<Option<Vec<u8>>, StateError> {
    match read_regular_bounded(path, max_bytes, limit_name) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(StateError::Io(err)) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(super) fn remove_if_exists_regular(path: &Path) -> Result<(), StateError> {
    if !check_regular_or_missing(path)? {
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(StateError::Io(err)),
    }
}
