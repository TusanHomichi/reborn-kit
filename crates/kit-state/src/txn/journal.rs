//! Write-ahead journal encoding, decoding, and digest-checked stage resolution.

use super::PairedSlotPaths;
use super::lock::read_optional_regular_bounded;
use crate::state::StateError;
use kit_io::{StagedFile, check_regular_or_missing, sync_dir};
use sha2::{Digest as _, Sha256};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Maximum allowed write-ahead journal byte length.
const MAX_JOURNAL_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagedExpectation {
    pub(super) name: String,
    /// Expected byte length and lowercase SHA-256 hex digest (present in v2
    /// journals; `None` only for legacy v1 rollback journals).
    pub(super) digest: Option<(u64, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PrimaryOp {
    Put(StagedExpectation),
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidecarOp {
    Put(StagedExpectation),
    Remove,
    Keep,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TxnJournal {
    pub(super) primary: PrimaryOp,
    pub(super) sidecar: SidecarOp,
}

pub(super) struct ValidatedTxn {
    pub(super) primary: ValidatedPrimary,
    pub(super) sidecar: ValidatedSidecar,
}

pub(super) enum ValidatedPrimary {
    Put {
        exp: StagedExpectation,
        staged_path: PathBuf,
    },
    Remove,
}

pub(super) enum ValidatedSidecar {
    Put {
        exp: StagedExpectation,
        staged_path: PathBuf,
    },
    Remove,
    Keep,
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for &b in &digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl StagedExpectation {
    pub(super) fn from_bytes(name: String, bytes: &[u8]) -> Self {
        Self {
            name,
            digest: Some((bytes.len() as u64, sha256_hex(bytes))),
        }
    }

    fn encode_v2(&self) -> String {
        match &self.digest {
            Some((len, hex)) => format!("put:{}:{len}:{hex}", self.name),
            None => format!("put:{}", self.name),
        }
    }

    fn decode(version: &str, raw: &str) -> Result<Self, StateError> {
        let Some(rest) = raw.strip_prefix("put:") else {
            return Err(StateError::CorruptJournal(format!(
                "invalid put directive `{raw}`"
            )));
        };
        if version == "v2" {
            let mut parts = rest.split(':');
            let name = parts
                .next()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| StateError::CorruptJournal("missing staged filename".to_owned()))?;
            let len_str = parts
                .next()
                .ok_or_else(|| StateError::CorruptJournal("missing staged length".to_owned()))?;
            let hex = parts
                .next()
                .ok_or_else(|| StateError::CorruptJournal("missing staged sha256".to_owned()))?;
            if parts.next().is_some() {
                return Err(StateError::CorruptJournal(
                    "unexpected trailing fields in staged directive".to_owned(),
                ));
            }
            let len = len_str
                .parse::<u64>()
                .map_err(|_| StateError::CorruptJournal("invalid staged length".to_owned()))?;
            if !is_valid_sha256_hex(hex) {
                return Err(StateError::CorruptJournal(
                    "invalid staged sha256 digest".to_owned(),
                ));
            }
            Ok(Self {
                name: name.to_owned(),
                digest: Some((len, hex.to_owned())),
            })
        } else {
            if rest.is_empty() || rest.contains(':') {
                return Err(StateError::CorruptJournal(
                    "invalid v1 staged filename".to_owned(),
                ));
            }
            Ok(Self {
                name: rest.to_owned(),
                digest: None,
            })
        }
    }
}

impl TxnJournal {
    fn encode(&self) -> String {
        let primary_line = match &self.primary {
            PrimaryOp::Put(exp) => exp.encode_v2(),
            PrimaryOp::Remove => "remove".to_owned(),
        };
        let sidecar_line = match &self.sidecar {
            SidecarOp::Put(exp) => exp.encode_v2(),
            SidecarOp::Remove => "remove".to_owned(),
            SidecarOp::Keep => "keep".to_owned(),
        };
        format!("v2\nprimary={primary_line}\nsidecar={sidecar_line}\n")
    }

    fn decode(raw: &str) -> Result<Self, StateError> {
        let bad = |msg: &str| StateError::CorruptJournal(msg.to_owned());
        let mut lines = raw.lines();
        let version = match lines.next() {
            Some(v @ ("v1" | "v2")) => v,
            _ => return Err(bad("unsupported journal version")),
        };
        let primary_line = lines.next().ok_or_else(|| bad("missing primary line"))?;
        let primary_val = if version == "v1" {
            primary_line
                .strip_prefix("primary=")
                .or_else(|| primary_line.strip_prefix("sram="))
        } else {
            primary_line.strip_prefix("primary=")
        }
        .ok_or_else(|| bad("missing primary directive"))?;

        let primary = if primary_val == "remove" {
            PrimaryOp::Remove
        } else {
            PrimaryOp::Put(StagedExpectation::decode(version, primary_val)?)
        };

        let sidecar_val = lines
            .next()
            .and_then(|l| l.strip_prefix("sidecar="))
            .ok_or_else(|| bad("missing sidecar line"))?;
        if lines.next().is_some() {
            return Err(bad("unexpected trailing lines"));
        }
        let sidecar = if sidecar_val == "remove" {
            SidecarOp::Remove
        } else if sidecar_val == "keep" {
            SidecarOp::Keep
        } else {
            SidecarOp::Put(StagedExpectation::decode(version, sidecar_val)?)
        };

        // Reject impossible combinations: removing the primary save cannot
        // install or keep an orphaned sidecar.
        if matches!(primary, PrimaryOp::Remove) && !matches!(sidecar, SidecarOp::Remove) {
            return Err(bad(
                "impossible journal combination: primary=remove requires sidecar=remove",
            ));
        }

        Ok(Self { primary, sidecar })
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

fn verify_bytes_against(
    exp: &StagedExpectation,
    bytes: &[u8],
    context: &str,
) -> Result<(), StateError> {
    if let Some((expected_len, expected_hex)) = &exp.digest {
        if bytes.len() as u64 != *expected_len {
            return Err(StateError::CorruptJournal(format!(
                "{context} byte length mismatch (expected {expected_len}, found {})",
                bytes.len()
            )));
        }
        if sha256_hex(bytes) != *expected_hex {
            return Err(StateError::CorruptJournal(format!(
                "{context} digest mismatch"
            )));
        }
    }
    Ok(())
}

/// Distinguishes a journal write failure *before* the journal became visible
/// from a directory sync failure *after* publication (where referenced stages
/// MUST be retained on disk so recovery succeeds).
pub(super) enum JournalPublishError {
    BeforePublish(StateError),
    SyncAfterPublish(std::io::Error),
}

impl JournalPublishError {
    pub(super) fn into_state_error(self) -> StateError {
        match self {
            Self::BeforePublish(err) => err,
            Self::SyncAfterPublish(err) => StateError::Io(err),
        }
    }
}

pub(super) fn write_journal_durable(
    paths: &PairedSlotPaths,
    journal: &TxnJournal,
) -> Result<(), JournalPublishError> {
    write_journal_durable_with_sync(paths, journal, sync_dir)
}

pub(super) fn write_journal_durable_with_sync(
    paths: &PairedSlotPaths,
    journal: &TxnJournal,
    sync_fn: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), JournalPublishError> {
    let journal_path = paths.journal_path();
    let _ = check_regular_or_missing(&journal_path)
        .map_err(|e| JournalPublishError::BeforePublish(StateError::Io(e)))?;
    let mut staged = StagedFile::create(&journal_path)
        .map_err(|e| JournalPublishError::BeforePublish(StateError::Io(e)))?;
    staged
        .file_mut()
        .write_all(journal.encode().as_bytes())
        .map_err(|e| JournalPublishError::BeforePublish(StateError::Io(e)))?;
    staged
        .commit_replace(&journal_path)
        .map_err(|e| JournalPublishError::BeforePublish(StateError::Io(e)))?;
    sync_fn(paths.dir()).map_err(JournalPublishError::SyncAfterPublish)?;
    Ok(())
}

pub(super) fn read_and_validate_journal(
    paths: &PairedSlotPaths,
) -> Result<Option<ValidatedTxn>, StateError> {
    let journal_path = paths.journal_path();
    let Some(raw_bytes) =
        read_optional_regular_bounded(&journal_path, Some(MAX_JOURNAL_BYTES), "journal byte size")?
    else {
        return Ok(None);
    };
    let raw = String::from_utf8(raw_bytes)
        .map_err(|_| StateError::CorruptJournal("journal is not valid UTF-8".to_owned()))?;
    let txn = TxnJournal::decode(&raw)?;

    let primary = match txn.primary {
        PrimaryOp::Put(exp) => {
            let staged_path =
                validate_staged_sibling(paths.dir(), paths.primary_stage_prefix(), &exp.name)?;
            ValidatedPrimary::Put { exp, staged_path }
        }
        PrimaryOp::Remove => ValidatedPrimary::Remove,
    };
    let sidecar = match txn.sidecar {
        SidecarOp::Put(exp) => {
            let staged_path =
                validate_staged_sibling(paths.dir(), paths.sidecar_stage_prefix(), &exp.name)?;
            ValidatedSidecar::Put { exp, staged_path }
        }
        SidecarOp::Remove => ValidatedSidecar::Remove,
        SidecarOp::Keep => ValidatedSidecar::Keep,
    };

    Ok(Some(ValidatedTxn { primary, sidecar }))
}

pub(super) fn verify_staged_or_installed(
    staged_path: &Path,
    live_path: &Path,
    exp: &StagedExpectation,
    max_bytes: Option<usize>,
    limit_name: &'static str,
    allow_v1_live_without_digest: bool,
) -> Result<(bool, Vec<u8>), StateError> {
    if let Some(bytes) = read_optional_regular_bounded(staged_path, max_bytes, limit_name)? {
        verify_bytes_against(exp, &bytes, "staged file")?;
        return Ok((true, bytes));
    }
    let Some(live_bytes) = read_optional_regular_bounded(live_path, max_bytes, limit_name)? else {
        return Err(StateError::CorruptJournal(format!(
            "staged file `{}` missing and live file does not exist",
            exp.name
        )));
    };
    if exp.digest.is_some() {
        verify_bytes_against(exp, &live_bytes, "live file")?;
        Ok((false, live_bytes))
    } else if allow_v1_live_without_digest {
        Ok((false, live_bytes))
    } else {
        Err(StateError::CorruptJournal(format!(
            "v1 staged file `{}` missing without digest verification",
            exp.name
        )))
    }
}
