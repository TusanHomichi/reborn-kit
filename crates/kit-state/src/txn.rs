//! Crash-safe paired two-file transaction helper for `(primary_save, mod_state.json)`.
//!
//! Keeps any game's primary save file (for example `slot_1.sram` or `slot_1.json`)
//! and its paired [`ModStateFile`] sidecar mutually consistent across runtime
//! I/O failures (rolled back in place) and mid-commit crashes (deterministically
//! replayed on the next load, save, erase, or read-only probe):
//!
//! 1. Stage primary save bytes to an exclusive `create_new` + `sync_all` temp file.
//! 2. Stage `ModStateFile` bytes (when non-empty) to an exclusive `create_new` + `sync_all` temp file.
//! 3. Atomically publish a tiny write-ahead journal (`.slot_N.txn`).
//! 4. Rename staged files into place (or remove sidecar when empty/erased).
//!    On a runtime failure during the sidecar step, roll back the primary file
//!    to its previous bytes (or remove if newly created), clean up temps and
//!    journal, and return the error.
//! 5. Remove the journal and sync the parent directory.

use crate::state::{ModStateFile, StateError, StateLimits, parse_mod_state_str_with_limits};
use kit_io::{StagedFile, sync_dir};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Filenames inside one directory for a paired `(primary, mod_state)` slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedSlotPaths {
    /// Directory containing the save slot and its journal.
    pub dir: PathBuf,
    /// Primary save filename (e.g. `"slot_1.sram"` or `"slot_1.json"`).
    pub primary_name: String,
    /// Mod state sidecar filename (e.g. `"slot_1.mod_state.json"`).
    pub sidecar_name: String,
    /// Write-ahead journal filename (e.g. `".slot_1.txn"`).
    pub journal_name: String,
    /// Staged temp filename prefix for primary saves (e.g. `".slot_1.primary.tmp"`).
    pub primary_stage_prefix: String,
    /// Staged temp filename prefix for sidecars (e.g. `".slot_1.mod_state.tmp"`).
    pub sidecar_stage_prefix: String,
}

impl PairedSlotPaths {
    /// Standard naming for a slot stem such as `"slot_1"` and primary extension
    /// such as `"sram"` or `"json"`.
    #[must_use]
    pub fn for_slot(dir: impl Into<PathBuf>, slot_stem: &str, primary_ext: &str) -> Self {
        Self {
            dir: dir.into(),
            primary_name: format!("{slot_stem}.{primary_ext}"),
            sidecar_name: format!("{slot_stem}.mod_state.json"),
            journal_name: format!(".{slot_stem}.txn"),
            primary_stage_prefix: format!(".{slot_stem}.{primary_ext}.tmp"),
            sidecar_stage_prefix: format!(".{slot_stem}.mod_state.tmp"),
        }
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
}

/// Logical contents of a paired save slot returned by [`read_paired_readonly`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedView {
    /// Primary save file bytes.
    pub primary_bytes: Vec<u8>,
    /// Validated mod state sidecar, or `None` if absent/empty.
    pub sidecar: Option<ModStateFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrimaryOp {
    Put(String),
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TxnJournal {
    primary: PrimaryOp,
    sidecar_tmp: Option<String>,
    remove_sidecar: bool,
}

impl TxnJournal {
    fn encode(&self) -> String {
        let primary_line = match &self.primary {
            PrimaryOp::Put(name) => format!("put:{name}"),
            PrimaryOp::Remove => "remove".to_owned(),
        };
        let sidecar_line = match (&self.sidecar_tmp, self.remove_sidecar) {
            (Some(name), _) => format!("put:{name}"),
            (None, true) => "remove".to_owned(),
            (None, false) => "keep".to_owned(),
        };
        format!("v1\nprimary={primary_line}\nsidecar={sidecar_line}\n")
    }

    fn decode(raw: &str) -> Result<Self, StateError> {
        let bad = |msg: &str| StateError::CorruptJournal(msg.to_owned());
        let mut lines = raw.lines();
        if lines.next() != Some("v1") {
            return Err(bad("unsupported version"));
        }
        let primary_line = lines.next().ok_or_else(|| bad("missing primary line"))?;
        // Accept both `primary=` and legacy `sram=` headers for drop-in compatibility.
        let primary_val = primary_line
            .strip_prefix("primary=")
            .or_else(|| primary_line.strip_prefix("sram="))
            .ok_or_else(|| bad("missing primary directive"))?;
        let primary = if primary_val == "remove" {
            PrimaryOp::Remove
        } else if let Some(name) = primary_val.strip_prefix("put:") {
            PrimaryOp::Put(name.to_owned())
        } else {
            return Err(bad("invalid primary directive"));
        };
        let sidecar_val = lines
            .next()
            .and_then(|l| l.strip_prefix("sidecar="))
            .ok_or_else(|| bad("missing sidecar line"))?;
        if lines.next().is_some() {
            return Err(bad("unexpected trailing lines"));
        }
        let (sidecar_tmp, remove_sidecar) = if sidecar_val == "remove" {
            (None, true)
        } else if sidecar_val == "keep" {
            (None, false)
        } else if let Some(name) = sidecar_val.strip_prefix("put:") {
            (Some(name.to_owned()), false)
        } else {
            return Err(bad("invalid sidecar directive"));
        };
        Ok(Self {
            primary,
            sidecar_tmp,
            remove_sidecar,
        })
    }
}

fn validate_staged_sibling(dir: &Path, prefix: &str, name: &str) -> Result<PathBuf, StateError> {
    let expected = format!("{prefix}.");
    let Some(suffix) = name.strip_prefix(&expected) else {
        return Err(StateError::CorruptJournal(format!(
            "staged filename `{name}` does not match `{expected}<pid>.<seq>`"
        )));
    };
    let Some((pid, seq)) = suffix.split_once('.') else {
        return Err(StateError::CorruptJournal(format!(
            "staged filename `{name}` missing nonce"
        )));
    };
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !is_digits(pid) || !is_digits(seq) {
        return Err(StateError::CorruptJournal(format!(
            "staged filename `{name}` has non-numeric nonce"
        )));
    }
    Ok(dir.join(name))
}

fn stage_exclusive_bytes(dir: &Path, prefix: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    static NONCE: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!("{prefix}.{pid}.{seq}"));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(mut file) => {
                let res = file.write_all(bytes).and_then(|()| file.sync_all());
                drop(file);
                if let Err(err) = res {
                    let _ = fs::remove_file(&candidate);
                    return Err(err);
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free temporary staging name",
    ))
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn file_name_string(path: &Path) -> Result<String, StateError> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| StateError::CorruptJournal("non-UTF-8 staged filename".to_owned()))
}

fn write_journal(paths: &PairedSlotPaths, journal: &TxnJournal) -> Result<(), StateError> {
    let journal_path = paths.journal_path();
    let mut staged = StagedFile::create(&journal_path)?;
    staged.file_mut().write_all(journal.encode().as_bytes())?;
    staged.commit_replace(&journal_path)?;
    let _ = sync_dir(&paths.dir);
    Ok(())
}

/// Replays any pending write-ahead journal left by an interrupted commit or
/// erase. Returns `Ok(true)` if a journal was recovered, `Ok(false)` if none
/// existed.
///
/// # Errors
///
/// Corrupt journal or filesystem I/O failure.
pub fn recover_paired(paths: &PairedSlotPaths) -> Result<bool, StateError> {
    let journal_path = paths.journal_path();
    let raw = match fs::read_to_string(&journal_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(StateError::Io(err)),
    };
    let txn = TxnJournal::decode(&raw)?;

    let primary_tmp = match &txn.primary {
        PrimaryOp::Put(name) => Some(validate_staged_sibling(
            &paths.dir,
            &paths.primary_stage_prefix,
            name,
        )?),
        PrimaryOp::Remove => None,
    };
    let sidecar_tmp = txn
        .sidecar_tmp
        .as_deref()
        .map(|name| validate_staged_sibling(&paths.dir, &paths.sidecar_stage_prefix, name))
        .transpose()?;

    match primary_tmp {
        Some(tmp) => {
            if tmp.try_exists()? {
                fs::rename(&tmp, paths.primary_path())?;
            }
        }
        None => remove_if_exists(&paths.primary_path())?,
    }
    if let Some(sidecar_tmp) = sidecar_tmp {
        if sidecar_tmp.try_exists()? {
            fs::rename(&sidecar_tmp, paths.sidecar_path())?;
        }
    } else if txn.remove_sidecar {
        remove_if_exists(&paths.sidecar_path())?;
    }
    remove_if_exists(&journal_path)?;
    let _ = sync_dir(&paths.dir);
    Ok(true)
}

/// Atomically commits `primary_bytes` and an optional [`ModStateFile`] sidecar.
/// When `sidecar` is `None` or empty, any existing sidecar is removed atomically.
///
/// # Errors
///
/// Validation failure, limit violation, or filesystem I/O failure (in which
/// case the prior primary save is restored).
pub fn commit_paired(
    paths: &PairedSlotPaths,
    primary_bytes: &[u8],
    sidecar: Option<&ModStateFile>,
    limits: &StateLimits,
) -> Result<(), StateError> {
    fs::create_dir_all(&paths.dir)?;
    recover_paired(paths)?;

    let primary_path = paths.primary_path();
    let sidecar_path = paths.sidecar_path();

    let prior_primary = match fs::read(&primary_path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(StateError::Io(err)),
    };

    let sidecar_bytes = match sidecar {
        Some(state) if !state.is_empty() => Some(state.to_json_bytes(limits)?),
        _ => None,
    };

    let primary_tmp =
        stage_exclusive_bytes(&paths.dir, &paths.primary_stage_prefix, primary_bytes)?;
    let sidecar_tmp = match &sidecar_bytes {
        Some(bytes) => {
            match stage_exclusive_bytes(&paths.dir, &paths.sidecar_stage_prefix, bytes) {
                Ok(tmp) => Some(tmp),
                Err(err) => {
                    let _ = fs::remove_file(&primary_tmp);
                    return Err(StateError::Io(err));
                }
            }
        }
        None => None,
    };

    let journal = TxnJournal {
        primary: PrimaryOp::Put(file_name_string(&primary_tmp)?),
        sidecar_tmp: sidecar_tmp.as_deref().map(file_name_string).transpose()?,
        remove_sidecar: sidecar_tmp.is_none(),
    };
    if let Err(err) = write_journal(paths, &journal) {
        let _ = fs::remove_file(&primary_tmp);
        if let Some(tmp) = &sidecar_tmp {
            let _ = fs::remove_file(tmp);
        }
        return Err(err);
    }

    if let Err(err) = fs::rename(&primary_tmp, &primary_path) {
        let _ = fs::remove_file(&primary_tmp);
        if let Some(tmp) = &sidecar_tmp {
            let _ = fs::remove_file(tmp);
        }
        let _ = remove_if_exists(&paths.journal_path());
        return Err(StateError::Io(err));
    }

    let sidecar_result = match &sidecar_tmp {
        Some(tmp) => fs::rename(tmp, &sidecar_path),
        None => remove_if_exists(&sidecar_path),
    };
    if let Err(err) = sidecar_result {
        if let Some(tmp) = &sidecar_tmp {
            let _ = fs::remove_file(tmp);
        }
        // Roll back primary file to its pre-commit state.
        match prior_primary {
            Some(old) => {
                if let Ok(rb) = stage_exclusive_bytes(&paths.dir, &paths.primary_stage_prefix, &old)
                    && fs::rename(&rb, &primary_path).is_err()
                {
                    let _ = fs::remove_file(&rb);
                }
            }
            None => {
                let _ = remove_if_exists(&primary_path);
            }
        }
        let _ = remove_if_exists(&paths.journal_path());
        return Err(StateError::Io(err));
    }

    remove_if_exists(&paths.journal_path())?;
    let _ = sync_dir(&paths.dir);
    Ok(())
}

/// Atomically erases both the primary save file and its mod state sidecar.
///
/// # Errors
///
/// Corrupt journal or filesystem I/O failure.
pub fn erase_paired(paths: &PairedSlotPaths) -> Result<(), StateError> {
    if !paths.dir.exists() {
        return Ok(());
    }
    recover_paired(paths)?;
    let journal = TxnJournal {
        primary: PrimaryOp::Remove,
        sidecar_tmp: None,
        remove_sidecar: true,
    };
    write_journal(paths, &journal)?;
    remove_if_exists(&paths.primary_path())?;
    remove_if_exists(&paths.sidecar_path())?;
    remove_if_exists(&paths.journal_path())?;
    let _ = sync_dir(&paths.dir);
    Ok(())
}

/// Reads the logical committed state of a paired slot **without mutating disk**,
/// even if an unrecovered `.txn` journal exists. Returns `Ok(None)` when the
/// slot does not exist (or was logically erased by a pending journal).
///
/// # Errors
///
/// Corrupt journal, invalid sidecar JSON, or filesystem I/O failure.
pub fn read_paired_readonly(
    paths: &PairedSlotPaths,
    limits: &StateLimits,
) -> Result<Option<PairedView>, StateError> {
    let journal = match fs::read_to_string(paths.journal_path()) {
        Ok(raw) => Some(TxnJournal::decode(&raw)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(StateError::Io(err)),
    };

    let primary_bytes = match &journal {
        Some(txn) => match &txn.primary {
            PrimaryOp::Remove => return Ok(None),
            PrimaryOp::Put(name) => {
                let staged =
                    validate_staged_sibling(&paths.dir, &paths.primary_stage_prefix, name)?;
                if staged.try_exists()? {
                    fs::read(&staged)?
                } else {
                    match fs::read(paths.primary_path()) {
                        Ok(bytes) => bytes,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                        Err(err) => return Err(StateError::Io(err)),
                    }
                }
            }
        },
        None => match fs::read(paths.primary_path()) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(StateError::Io(err)),
        },
    };

    let sidecar_raw = match &journal {
        Some(txn) => {
            if let Some(name) = txn.sidecar_tmp.as_deref() {
                let staged =
                    validate_staged_sibling(&paths.dir, &paths.sidecar_stage_prefix, name)?;
                if staged.try_exists()? {
                    Some(fs::read_to_string(&staged)?)
                } else {
                    read_optional_string(&paths.sidecar_path())?
                }
            } else if txn.remove_sidecar {
                None
            } else {
                read_optional_string(&paths.sidecar_path())?
            }
        }
        None => read_optional_string(&paths.sidecar_path())?,
    };

    let sidecar = sidecar_raw
        .as_deref()
        .map(|raw| parse_mod_state_str_with_limits(raw, limits))
        .transpose()?;

    Ok(Some(PairedView {
        primary_bytes,
        sidecar,
    }))
}

fn read_optional_string(path: &Path) -> std::io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
