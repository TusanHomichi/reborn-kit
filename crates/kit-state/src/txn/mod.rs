//! Crash-safe paired two-file transaction helper for `(primary_save, mod_state.json)`.
//!
//! Keeps any game's primary save file (for example `slot_1.sram` or `slot_1.json`)
//! and its paired [`ModStateFile`] sidecar mutually consistent across runtime
//! I/O failures, concurrent writers, and mid-commit crashes:
//!
//! 1. Acquire a per-slot exclusive lock (process-local mutex + OS advisory file
//!    lock).
//! 2. Replay any pending write-ahead journal ([`recover_paired`]).
//! 3. Validate all live paths are plain regular files (rejecting symlinks,
//!    directories, FIFOs, and special files).
//! 4. Stage primary save bytes and optional `ModStateFile` bytes via
//!    [`kit_io::stage_named_bytes`] (exclusive `0o600` + `sync_all`).
//! 5. Publish a v2 write-ahead journal containing staged names, byte lengths,
//!    and SHA-256 digests, and sync the directory (`sync_dir`).
//! 6. Apply primary rename and sidecar rename/remove. If the sidecar step fails
//!    at runtime, publish a durable rollback journal before discarding forward
//!    stages and restoring the prior primary; if rollback itself fails, retain
//!    the active journal on disk for deterministic recovery.
//! 7. Sync the directory to make both live mutations durable, then remove the
//!    journal and sync the directory again. Cleanup/sync issues after both live
//!    files are installed return [`CommitOutcome::CommittedWithWarning`] rather
//!    than pretending the commit aborted.
//!
//! ## Platform durability notes
//!
//! On Unix, [`kit_io::sync_dir`] flushes directory metadata (`fsync` on the
//! parent directory fd). On platforms where directory descriptors cannot be
//! synced, [`kit_io::sync_dir`] is a no-op and crash recovery still relies on
//! file `sync_all` plus digest-checked journal replay.

mod journal;
mod lock;

use crate::state::{ModStateFile, StateError, StateLimits, parse_mod_state_str_with_limits};
use journal::{
    JournalPublishError, PrimaryOp, SidecarOp, StagedExpectation, TxnJournal, ValidatedPrimary,
    ValidatedSidecar, read_and_validate_journal, verify_staged_or_installed, write_journal_durable,
    write_journal_durable_with_sync,
};
use kit_io::{check_regular_or_missing, is_staging_name, stage_named_bytes, sync_dir};
use lock::{
    read_optional_regular_bounded, remove_if_exists_regular, with_exclusive_lock,
    with_exclusive_lock_if_exists, with_shared_lock_readonly,
};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Outcome of [`commit_paired`] or [`erase_paired`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitOutcome {
    /// Both live files were updated and the transaction journal was cleaned up.
    Committed,
    /// Both live files were updated, but a post-apply sync or journal cleanup
    /// warning occurred; the committed data stands.
    CommittedWithWarning(String),
}

/// Validated filenames inside one directory for a paired `(primary, mod_state)` slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedSlotPaths {
    dir: PathBuf,
    primary_name: String,
    sidecar_name: String,
    journal_name: String,
    lock_name: String,
    primary_stage_prefix: String,
    sidecar_stage_prefix: String,
}

fn validate_single_component(field: &str, name: &str) -> Result<(), StateError> {
    if name.is_empty() {
        return Err(StateError::InvalidSlotPaths(format!(
            "{field} must not be empty"
        )));
    }
    if matches!(name, "." | "..") {
        return Err(StateError::InvalidSlotPaths(format!(
            "{field} must not be `.` or `..`"
        )));
    }
    // Restrict to portable printable ASCII so case-insensitive filesystems
    // cannot alias Unicode equivalents (e.g. `É.sav` vs `é.sav`).
    if !name
        .bytes()
        .all(|b| (0x21..=0x7E).contains(&b) && !matches!(b, b'/' | b'\\' | b':'))
    {
        return Err(StateError::InvalidSlotPaths(format!(
            "{field} `{name}` must contain only portable printable ASCII excluding `/`, `\\`, and `:`"
        )));
    }
    if is_staging_name(OsStr::new(name)) {
        return Err(StateError::InvalidSlotPaths(format!(
            "{field} `{name}` uses reserved kit-io staging prefix"
        )));
    }
    Ok(())
}

impl PairedSlotPaths {
    /// Standard naming for a slot stem such as `"slot_1"` and primary extension
    /// such as `"sram"` or `"json"`.
    ///
    /// # Errors
    ///
    /// [`StateError::InvalidSlotPaths`] if any component is unsafe or collides
    /// (for example `primary_ext == "mod_state.json"`).
    pub fn for_slot(
        dir: impl Into<PathBuf>,
        slot_stem: &str,
        primary_ext: &str,
    ) -> Result<Self, StateError> {
        validate_single_component("slot_stem", slot_stem)?;
        validate_single_component("primary_ext", primary_ext)?;
        Self::custom(
            dir,
            format!("{slot_stem}.{primary_ext}"),
            format!("{slot_stem}.mod_state.json"),
            format!(".{slot_stem}.txn"),
            format!(".{slot_stem}.lock"),
            format!(".{slot_stem}.{primary_ext}.tmp"),
            format!(".{slot_stem}.mod_state.tmp"),
        )
    }

    /// Custom validated slot filenames inside `dir`.
    ///
    /// # Errors
    ///
    /// [`StateError::InvalidSlotPaths`] if any name is not a safe single path
    /// component, if any live names alias, or if staging prefixes collide.
    pub fn custom(
        dir: impl Into<PathBuf>,
        primary_name: impl Into<String>,
        sidecar_name: impl Into<String>,
        journal_name: impl Into<String>,
        lock_name: impl Into<String>,
        primary_stage_prefix: impl Into<String>,
        sidecar_stage_prefix: impl Into<String>,
    ) -> Result<Self, StateError> {
        let primary_name = primary_name.into();
        let sidecar_name = sidecar_name.into();
        let journal_name = journal_name.into();
        let lock_name = lock_name.into();
        let primary_stage_prefix = primary_stage_prefix.into();
        let sidecar_stage_prefix = sidecar_stage_prefix.into();

        validate_single_component("primary_name", &primary_name)?;
        validate_single_component("sidecar_name", &sidecar_name)?;
        validate_single_component("journal_name", &journal_name)?;
        validate_single_component("lock_name", &lock_name)?;
        validate_single_component("primary_stage_prefix", &primary_stage_prefix)?;
        validate_single_component("sidecar_stage_prefix", &sidecar_stage_prefix)?;

        let live = [
            ("primary_name", primary_name.as_str()),
            ("sidecar_name", sidecar_name.as_str()),
            ("journal_name", journal_name.as_str()),
            ("lock_name", lock_name.as_str()),
        ];
        for i in 0..live.len() {
            for j in (i + 1)..live.len() {
                if live[i].1.eq_ignore_ascii_case(live[j].1) {
                    return Err(StateError::InvalidSlotPaths(format!(
                        "{} and {} must be distinct (case-insensitive collision: `{}` vs `{}`)",
                        live[i].0, live[j].0, live[i].1, live[j].1
                    )));
                }
            }
        }
        if primary_stage_prefix.eq_ignore_ascii_case(&sidecar_stage_prefix) {
            return Err(StateError::InvalidSlotPaths(format!(
                "primary_stage_prefix and sidecar_stage_prefix must be distinct (case-insensitive collision: `{primary_stage_prefix}` vs `{sidecar_stage_prefix}`)"
            )));
        }
        let matches_stage_namespace = |live_name: &str, prefix: &str| {
            let live_lower = live_name.to_ascii_lowercase();
            let prefix_lower = prefix.to_ascii_lowercase();
            live_lower == prefix_lower
                || live_lower
                    .strip_prefix(&prefix_lower)
                    .is_some_and(|rest| rest.starts_with('.'))
        };
        for (label, live_name) in live {
            if matches_stage_namespace(live_name, &primary_stage_prefix)
                || matches_stage_namespace(live_name, &sidecar_stage_prefix)
            {
                return Err(StateError::InvalidSlotPaths(format!(
                    "{label} `{live_name}` collides with a staging filename namespace"
                )));
            }
        }

        Ok(Self {
            dir: dir.into(),
            primary_name,
            sidecar_name,
            journal_name,
            lock_name,
            primary_stage_prefix,
            sidecar_stage_prefix,
        })
    }

    /// Directory containing this slot.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Full path to the primary save file.
    #[must_use]
    pub fn primary_path(&self) -> PathBuf {
        self.dir.join(&self.primary_name)
    }

    /// Full path to the mod state sidecar file.
    #[must_use]
    pub fn sidecar_path(&self) -> PathBuf {
        self.dir.join(&self.sidecar_name)
    }

    /// Full path to the write-ahead transaction journal.
    #[must_use]
    pub fn journal_path(&self) -> PathBuf {
        self.dir.join(&self.journal_name)
    }

    /// Full path to the advisory slot lock file.
    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(&self.lock_name)
    }

    pub(super) fn primary_stage_prefix(&self) -> &str {
        &self.primary_stage_prefix
    }

    pub(super) fn sidecar_stage_prefix(&self) -> &str {
        &self.sidecar_stage_prefix
    }
}

/// Logical contents of a paired save slot returned by [`read_paired_readonly`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedView {
    /// Primary save file bytes.
    pub primary_bytes: Vec<u8>,
    /// Validated mod state sidecar, or `None` if absent/empty.
    pub sidecar: Option<ModStateFile>,
}

fn file_name_string(path: &Path) -> Result<String, StateError> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| StateError::CorruptJournal("non-UTF-8 staged filename".to_owned()))
}

fn recover_locked(paths: &PairedSlotPaths, limits: &StateLimits) -> Result<bool, StateError> {
    let Some(txn) = read_and_validate_journal(paths)? else {
        return Ok(false);
    };

    let _ = check_regular_or_missing(&paths.primary_path())?;
    let _ = check_regular_or_missing(&paths.sidecar_path())?;

    let is_v1_rollback = matches!(txn.sidecar, ValidatedSidecar::Keep);

    let primary_needs_rename = match &txn.primary {
        ValidatedPrimary::Put { exp, staged_path } => {
            let (from_stage, _) = verify_staged_or_installed(
                staged_path,
                &paths.primary_path(),
                exp,
                limits.max_primary_bytes,
                "primary save byte size",
                is_v1_rollback,
            )?;
            from_stage
        }
        ValidatedPrimary::Remove => false,
    };

    let sidecar_needs_rename = match &txn.sidecar {
        ValidatedSidecar::Put { exp, staged_path } => {
            let (from_stage, bytes) = verify_staged_or_installed(
                staged_path,
                &paths.sidecar_path(),
                exp,
                Some(limits.max_file_bytes),
                "encoded byte size",
                false,
            )?;
            let text = String::from_utf8(bytes).map_err(|_| {
                StateError::CorruptJournal("staged sidecar is not valid UTF-8".to_owned())
            })?;
            let _ = parse_mod_state_str_with_limits(&text, limits)?;
            from_stage
        }
        ValidatedSidecar::Remove | ValidatedSidecar::Keep => false,
    };

    match &txn.primary {
        ValidatedPrimary::Put { staged_path, .. } if primary_needs_rename => {
            fs::rename(staged_path, paths.primary_path())?;
        }
        ValidatedPrimary::Put { .. } => {}
        ValidatedPrimary::Remove => {
            remove_if_exists_regular(&paths.primary_path())?;
        }
    }

    match &txn.sidecar {
        ValidatedSidecar::Put { staged_path, .. } if sidecar_needs_rename => {
            fs::rename(staged_path, paths.sidecar_path())?;
        }
        ValidatedSidecar::Put { .. } | ValidatedSidecar::Keep => {}
        ValidatedSidecar::Remove => {
            remove_if_exists_regular(&paths.sidecar_path())?;
        }
    }

    sync_dir(&paths.dir)?;
    remove_if_exists_regular(&paths.journal_path())?;
    sync_dir(&paths.dir)?;
    Ok(true)
}

/// Replays any pending write-ahead journal left by an interrupted commit or
/// erase. Returns `Ok(true)` if a journal was recovered, `Ok(false)` if none
/// existed.
///
/// # Errors
///
/// Corrupt/tampered journal, limit violation, or filesystem I/O failure.
pub fn recover_paired(paths: &PairedSlotPaths, limits: &StateLimits) -> Result<bool, StateError> {
    with_exclusive_lock_if_exists(paths, false, || recover_locked(paths, limits))
}

/// Atomically commits `primary_bytes` and an optional [`ModStateFile`] sidecar.
/// When `sidecar` is `None` or empty (after validation), any existing sidecar
/// is removed atomically.
///
/// # Errors
///
/// Validation failure, limit violation, corrupt pending journal, or filesystem
/// I/O failure (rolling back the primary save cleanly via a durable rollback
/// journal if the sidecar step fails).
pub fn commit_paired(
    paths: &PairedSlotPaths,
    primary_bytes: &[u8],
    sidecar: Option<&ModStateFile>,
    limits: &StateLimits,
) -> Result<CommitOutcome, StateError> {
    if let Some(max_primary) = limits.max_primary_bytes
        && primary_bytes.len() > max_primary
    {
        return Err(StateError::LimitExceeded {
            limit: "primary save byte size",
            found: primary_bytes.len(),
            max: max_primary,
        });
    }

    let sidecar_bytes = match sidecar {
        Some(state) => {
            state.validate(limits)?;
            if state.is_empty() {
                None
            } else {
                Some(state.to_json_bytes(limits)?)
            }
        }
        None => None,
    };

    with_exclusive_lock(paths, || {
        commit_locked_with_sync(
            paths,
            primary_bytes,
            sidecar_bytes.as_deref(),
            limits,
            sync_dir,
        )
    })
}

fn commit_locked_with_sync(
    paths: &PairedSlotPaths,
    primary_bytes: &[u8],
    sidecar_bytes: Option<&[u8]>,
    limits: &StateLimits,
    journal_sync: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<CommitOutcome, StateError> {
    let _ = recover_locked(paths, limits)?;

    let primary_path = paths.primary_path();
    let sidecar_path = paths.sidecar_path();

    let _ = check_regular_or_missing(&sidecar_path)?;
    let prior_primary = read_optional_regular_bounded(
        &primary_path,
        limits.max_primary_bytes,
        "primary save byte size",
    )?;

    let primary_tmp = stage_named_bytes(&paths.dir, &paths.primary_stage_prefix, primary_bytes)?;
    let sidecar_tmp = match sidecar_bytes {
        Some(bytes) => match stage_named_bytes(&paths.dir, &paths.sidecar_stage_prefix, bytes) {
            Ok(tmp) => Some(tmp),
            Err(err) => {
                let _ = fs::remove_file(&primary_tmp);
                return Err(StateError::Io(err));
            }
        },
        None => None,
    };

    let forward_journal = TxnJournal {
        primary: PrimaryOp::Put(StagedExpectation::from_bytes(
            file_name_string(&primary_tmp)?,
            primary_bytes,
        )),
        sidecar: match (&sidecar_tmp, sidecar_bytes) {
            (Some(tmp), Some(bytes)) => {
                SidecarOp::Put(StagedExpectation::from_bytes(file_name_string(tmp)?, bytes))
            }
            _ => SidecarOp::Remove,
        },
    };
    match write_journal_durable_with_sync(paths, &forward_journal, journal_sync) {
        Ok(()) => {}
        Err(JournalPublishError::BeforePublish(err)) => {
            let _ = fs::remove_file(&primary_tmp);
            if let Some(tmp) = &sidecar_tmp {
                let _ = fs::remove_file(tmp);
            }
            return Err(err);
        }
        Err(JournalPublishError::SyncAfterPublish(err)) => {
            // Journal is already published on disk: retain referenced
            // stages intact so the next recovery completes deterministically.
            return Err(StateError::Io(err));
        }
    }

    if let Err(err) = fs::rename(&primary_tmp, &primary_path) {
        abort_published_journal_before_live_mutation(
            paths,
            &primary_tmp,
            sidecar_tmp.as_deref(),
            sync_dir,
        );
        return Err(StateError::Io(err));
    }

    let sidecar_result = match &sidecar_tmp {
        Some(tmp) => fs::rename(tmp, &sidecar_path).map_err(StateError::Io),
        None => remove_if_exists_regular(&sidecar_path),
    };
    if let Err(err) = sidecar_result {
        rollback_after_sidecar_failure(
            paths,
            prior_primary.as_deref(),
            sidecar_tmp.as_deref(),
            sync_dir,
        );
        return Err(err);
    }

    finalize_committed_journal(paths)
}

/// Safely aborts a published forward journal after primary rename failed
/// without mutating either live file: removes and syncs the journal FIRST, and
/// deletes staged files ONLY once journal removal is durable on disk.
fn abort_published_journal_before_live_mutation(
    paths: &PairedSlotPaths,
    primary_tmp: &Path,
    sidecar_tmp: Option<&Path>,
    dir_sync: impl FnOnce(&Path) -> std::io::Result<()>,
) {
    if remove_if_exists_regular(&paths.journal_path()).is_ok() && dir_sync(&paths.dir).is_ok() {
        let _ = fs::remove_file(primary_tmp);
        if let Some(tmp) = sidecar_tmp {
            let _ = fs::remove_file(tmp);
        }
    }
}

fn rollback_after_sidecar_failure(
    paths: &PairedSlotPaths,
    prior_primary: Option<&[u8]>,
    sidecar_tmp: Option<&Path>,
    journal_sync: impl FnOnce(&Path) -> std::io::Result<()>,
) {
    let primary_path = paths.primary_path();
    let rollback = match prior_primary {
        Some(old_bytes) => {
            let Ok(rb_tmp) = stage_named_bytes(&paths.dir, &paths.primary_stage_prefix, old_bytes)
            else {
                return;
            };
            let Ok(rb_name) = file_name_string(&rb_tmp) else {
                let _ = fs::remove_file(&rb_tmp);
                return;
            };
            let journal = TxnJournal {
                primary: PrimaryOp::Put(StagedExpectation::from_bytes(rb_name, old_bytes)),
                sidecar: SidecarOp::Keep,
            };
            match write_journal_durable_with_sync(paths, &journal, journal_sync) {
                Ok(()) => {}
                Err(JournalPublishError::BeforePublish(_)) => {
                    let _ = fs::remove_file(&rb_tmp);
                    return;
                }
                Err(JournalPublishError::SyncAfterPublish(_)) => {
                    // Rollback journal was already published; keep rb_tmp intact
                    // so recovery can complete the rollback cleanly.
                    return;
                }
            }
            if let Some(tmp) = sidecar_tmp {
                let _ = fs::remove_file(tmp);
            }
            fs::rename(&rb_tmp, &primary_path).is_ok()
        }
        None => {
            let journal = TxnJournal {
                primary: PrimaryOp::Remove,
                sidecar: SidecarOp::Remove,
            };
            if write_journal_durable_with_sync(paths, &journal, journal_sync).is_err() {
                return;
            }
            if let Some(tmp) = sidecar_tmp {
                let _ = fs::remove_file(tmp);
            }
            remove_if_exists_regular(&primary_path).is_ok()
        }
    };

    if rollback && sync_dir(&paths.dir).is_ok() {
        let _ = remove_if_exists_regular(&paths.journal_path());
        let _ = sync_dir(&paths.dir);
    }
}

fn finalize_committed_journal(paths: &PairedSlotPaths) -> Result<CommitOutcome, StateError> {
    if let Err(err) = sync_dir(&paths.dir) {
        return Ok(CommitOutcome::CommittedWithWarning(format!(
            "save committed, but post-apply directory sync failed (journal retained): {err}"
        )));
    }
    if let Err(err) = remove_if_exists_regular(&paths.journal_path()) {
        return Ok(CommitOutcome::CommittedWithWarning(format!(
            "save committed, but removing transaction journal failed: {err}"
        )));
    }
    if let Err(err) = sync_dir(&paths.dir) {
        return Ok(CommitOutcome::CommittedWithWarning(format!(
            "save committed, but post-cleanup directory sync failed: {err}"
        )));
    }
    Ok(CommitOutcome::Committed)
}

/// Atomically erases both the primary save file and its mod state sidecar.
///
/// # Errors
///
/// Non-regular target paths, corrupt pending journal, or filesystem I/O failure.
pub fn erase_paired(
    paths: &PairedSlotPaths,
    limits: &StateLimits,
) -> Result<CommitOutcome, StateError> {
    with_exclusive_lock_if_exists(paths, CommitOutcome::Committed, || {
        let _ = recover_locked(paths, limits)?;
        let _ = check_regular_or_missing(&paths.primary_path())?;
        let _ = check_regular_or_missing(&paths.sidecar_path())?;

        let journal = TxnJournal {
            primary: PrimaryOp::Remove,
            sidecar: SidecarOp::Remove,
        };
        write_journal_durable(paths, &journal).map_err(JournalPublishError::into_state_error)?;
        remove_if_exists_regular(&paths.primary_path())?;
        remove_if_exists_regular(&paths.sidecar_path())?;
        finalize_committed_journal(paths)
    })
}

/// Reads the logical committed state of a paired slot **without mutating disk**,
/// even if an unrecovered `.txn` journal exists. Returns `Ok(None)` when the
/// slot does not exist (or was logically erased by a pending journal).
///
/// # Errors
///
/// Corrupt journal, non-regular file/symlink, invalid sidecar JSON, limit
/// violation, or filesystem I/O failure.
pub fn read_paired_readonly(
    paths: &PairedSlotPaths,
    limits: &StateLimits,
) -> Result<Option<PairedView>, StateError> {
    with_shared_lock_readonly(paths, None, || {
        if let Some(txn) = read_and_validate_journal(paths)? {
            let is_v1_rollback = matches!(txn.sidecar, ValidatedSidecar::Keep);
            let primary_bytes = match &txn.primary {
                ValidatedPrimary::Remove => return Ok(None),
                ValidatedPrimary::Put { exp, staged_path } => {
                    let (_, bytes) = verify_staged_or_installed(
                        staged_path,
                        &paths.primary_path(),
                        exp,
                        limits.max_primary_bytes,
                        "primary save byte size",
                        is_v1_rollback,
                    )?;
                    bytes
                }
            };
            let sidecar_bytes = match &txn.sidecar {
                ValidatedSidecar::Put { exp, staged_path } => {
                    let (_, bytes) = verify_staged_or_installed(
                        staged_path,
                        &paths.sidecar_path(),
                        exp,
                        Some(limits.max_file_bytes),
                        "encoded byte size",
                        false,
                    )?;
                    Some(bytes)
                }
                ValidatedSidecar::Remove => None,
                ValidatedSidecar::Keep => read_optional_regular_bounded(
                    &paths.sidecar_path(),
                    Some(limits.max_file_bytes),
                    "encoded byte size",
                )?,
            };
            let sidecar = sidecar_bytes
                .map(|bytes| {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| StateError::Decode("sidecar is not valid UTF-8".to_owned()))?;
                    parse_mod_state_str_with_limits(&text, limits)
                })
                .transpose()?;
            return Ok(Some(PairedView {
                primary_bytes,
                sidecar,
            }));
        }

        let Some(primary_bytes) = read_optional_regular_bounded(
            &paths.primary_path(),
            limits.max_primary_bytes,
            "primary save byte size",
        )?
        else {
            return Ok(None);
        };
        let sidecar = read_optional_regular_bounded(
            &paths.sidecar_path(),
            Some(limits.max_file_bytes),
            "encoded byte size",
        )?
        .map(|bytes| {
            let text = String::from_utf8(bytes)
                .map_err(|_| StateError::Decode("sidecar is not valid UTF-8".to_owned()))?;
            parse_mod_state_str_with_limits(&text, limits)
        })
        .transpose()?;
        Ok(Some(PairedView {
            primary_bytes,
            sidecar,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_publishes_durable_rollback_journal_and_restores_prior_primary() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
        let limits = StateLimits::default();

        commit_paired(&paths, b"OLD-PRIMARY", None, &limits).unwrap();
        fs::write(paths.primary_path(), b"NEW-PRIMARY").unwrap();
        let sidecar_tmp =
            stage_named_bytes(paths.dir(), paths.sidecar_stage_prefix(), b"{}").unwrap();
        let fwd = TxnJournal {
            primary: PrimaryOp::Put(StagedExpectation::from_bytes(
                format!("{}.1.1", paths.primary_stage_prefix()),
                b"NEW-PRIMARY",
            )),
            sidecar: SidecarOp::Put(StagedExpectation::from_bytes(
                file_name_string(&sidecar_tmp).unwrap(),
                b"{}",
            )),
        };
        write_journal_durable(&paths, &fwd).unwrap_or_else(|_| panic!("journal write"));

        rollback_after_sidecar_failure(&paths, Some(b"OLD-PRIMARY"), Some(&sidecar_tmp), sync_dir);
        assert_eq!(fs::read(paths.primary_path()).unwrap(), b"OLD-PRIMARY");
        assert!(!sidecar_tmp.exists());
        assert!(!paths.journal_path().exists());
    }

    #[test]
    fn commit_and_rollback_sync_failures_retain_referenced_stages_for_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
        let limits = StateLimits::default();

        // Exercise the ACTUAL forward commit caller when post-publish sync_dir fails.
        let mut s = ModStateFile::empty();
        s.set_flag(&crate::StateKey::parse("mod:ok").unwrap(), true);
        let s_bytes = s.to_json_bytes(&limits).unwrap();
        let err = commit_locked_with_sync(&paths, b"V2-PRIM", Some(&s_bytes), &limits, |_| {
            Err(std::io::Error::other("simulated forward sync_dir failure"))
        });
        assert!(err.is_err());
        assert!(paths.journal_path().exists());
        assert!(recover_paired(&paths, &limits).unwrap());
        assert_eq!(fs::read(paths.primary_path()).unwrap(), b"V2-PRIM");

        // Exercise the ACTUAL rollback caller when rollback post-publish sync_dir fails.
        fs::write(paths.primary_path(), b"HALF-NEW").unwrap();
        let sidecar_tmp =
            stage_named_bytes(paths.dir(), paths.sidecar_stage_prefix(), &s_bytes).unwrap();
        rollback_after_sidecar_failure(&paths, Some(b"V2-PRIM"), Some(&sidecar_tmp), |_| {
            Err(std::io::Error::other("simulated rollback sync_dir failure"))
        });
        assert!(paths.journal_path().exists());
        assert!(recover_paired(&paths, &limits).unwrap());
        assert_eq!(fs::read(paths.primary_path()).unwrap(), b"V2-PRIM");
        let _ = fs::remove_file(&sidecar_tmp);
    }

    #[test]
    fn abort_retains_stages_if_journal_removal_sync_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();

        let p_tmp = stage_named_bytes(paths.dir(), paths.primary_stage_prefix(), b"NEW").unwrap();
        let s_tmp = stage_named_bytes(paths.dir(), paths.sidecar_stage_prefix(), b"{}").unwrap();
        let fwd = TxnJournal {
            primary: PrimaryOp::Put(StagedExpectation::from_bytes(
                file_name_string(&p_tmp).unwrap(),
                b"NEW",
            )),
            sidecar: SidecarOp::Put(StagedExpectation::from_bytes(
                file_name_string(&s_tmp).unwrap(),
                b"{}",
            )),
        };
        write_journal_durable(&paths, &fwd).unwrap_or_else(|_| panic!("journal write"));

        // If sync_dir fails after removing journal, stages MUST NOT be deleted!
        abort_published_journal_before_live_mutation(&paths, &p_tmp, Some(&s_tmp), |_| {
            Err(std::io::Error::other("simulated sync_dir failure"))
        });
        assert!(p_tmp.exists());
        assert!(s_tmp.exists());

        // When journal removal + sync_dir both succeed, stages are cleaned up.
        abort_published_journal_before_live_mutation(&paths, &p_tmp, Some(&s_tmp), sync_dir);
        assert!(!paths.journal_path().exists());
        assert!(!p_tmp.exists());
        assert!(!s_tmp.exists());
    }

    #[test]
    fn legacy_v1_rollback_journal_recovers_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
        let limits = StateLimits::default();

        let staged_rb = tmp.path().join(".slot_1.sram.tmp.42.7");
        fs::write(&staged_rb, b"RESTORED-V1").unwrap();
        fs::write(
            paths.journal_path(),
            "v1\nsram=put:.slot_1.sram.tmp.42.7\nsidecar=keep\n",
        )
        .unwrap();

        assert!(recover_paired(&paths, &limits).unwrap());
        assert_eq!(fs::read(paths.primary_path()).unwrap(), b"RESTORED-V1");
        assert!(!paths.journal_path().exists());
    }

    #[test]
    fn failed_rollback_retains_rollback_journal_for_later_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PairedSlotPaths::for_slot(tmp.path(), "slot_1", "sram").unwrap();
        let limits = StateLimits::default();

        fs::create_dir(paths.primary_path()).unwrap();
        let sidecar_tmp =
            stage_named_bytes(paths.dir(), paths.sidecar_stage_prefix(), b"{}").unwrap();
        let fwd = TxnJournal {
            primary: PrimaryOp::Put(StagedExpectation::from_bytes(
                format!("{}.1.1", paths.primary_stage_prefix()),
                b"NEW",
            )),
            sidecar: SidecarOp::Put(StagedExpectation::from_bytes(
                file_name_string(&sidecar_tmp).unwrap(),
                b"{}",
            )),
        };
        write_journal_durable(&paths, &fwd).unwrap_or_else(|_| panic!("journal write"));

        rollback_after_sidecar_failure(&paths, Some(b"OLD-PRIMARY"), Some(&sidecar_tmp), sync_dir);
        assert!(paths.journal_path().exists());
        let j = fs::read_to_string(paths.journal_path()).unwrap();
        assert!(j.contains("sidecar=keep"));

        fs::remove_dir(paths.primary_path()).unwrap();
        assert!(recover_paired(&paths, &limits).unwrap());
        assert_eq!(fs::read(paths.primary_path()).unwrap(), b"OLD-PRIMARY");
        assert!(!paths.journal_path().exists());
    }
}
