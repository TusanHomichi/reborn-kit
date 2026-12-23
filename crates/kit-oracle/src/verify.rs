//! Generic lockstep verification helpers built directly on
//! [`crate::backend::{SaveRam, PatchRam, WorkRam}`]: byte-for-byte save-RAM
//! checks and fixture-patched work-RAM watch scenarios.
//!
//! These helpers carry no console or game assumptions. Raw save-RAM byte
//! values are omitted from mismatch messages so private save data cannot leak
//! into logs.

use crate::backend::{PatchRam, SaveRam};
use crate::lockstep::{self, Position, RunError};
use crate::sha256;
use std::fmt;
use std::num::NonZeroU32;

/// First difference between reference (`expected`) and candidate (`actual`)
/// battery-backed save-RAM snapshots.
///
/// Both [`fmt::Debug`] and [`fmt::Display`] redact classification values so
/// private save contents can never leak into logs or error diagnostics;
/// callers that need typed inspection can match on the enum fields directly.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SaveRamMismatch<C = ()> {
    /// One side reported `Some(save)` while the other reported `None`.
    Presence {
        /// Whether the reference reported save RAM.
        expected_present: bool,
        /// Whether the candidate reported save RAM.
        actual_present: bool,
    },
    /// Save-RAM byte lengths disagreed or failed an expected-length check.
    Length {
        /// Reference save-RAM length.
        expected: usize,
        /// Candidate save-RAM length.
        actual: usize,
    },
    /// First differing byte offset in the save-RAM image (raw byte values
    /// are intentionally omitted).
    Byte {
        /// Zero-based byte offset.
        offset: usize,
    },
    /// Optional caller-supplied classification disagreed.
    Classification {
        /// Reference classification.
        expected: C,
        /// Candidate classification.
        actual: C,
    },
}

impl<C> fmt::Debug for SaveRamMismatch<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Presence {
                expected_present,
                actual_present,
            } => f
                .debug_struct("Presence")
                .field("expected_present", expected_present)
                .field("actual_present", actual_present)
                .finish(),
            Self::Length { expected, actual } => f
                .debug_struct("Length")
                .field("expected", expected)
                .field("actual", actual)
                .finish(),
            Self::Byte { offset } => f.debug_struct("Byte").field("offset", offset).finish(),
            Self::Classification { .. } => f
                .debug_struct("Classification")
                .field("expected", &"<redacted>")
                .field("actual", &"<redacted>")
                .finish(),
        }
    }
}

impl<C> fmt::Display for SaveRamMismatch<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Presence {
                expected_present,
                actual_present,
            } => write!(
                f,
                "save RAM presence mismatch: expected present={expected_present}, actual present={actual_present}"
            ),
            Self::Length { expected, actual } => write!(
                f,
                "save RAM length mismatch: expected {expected} bytes, actual {actual} bytes"
            ),
            Self::Byte { offset } => write!(f, "save RAM byte mismatch at offset {offset:#06x}"),
            Self::Classification { .. } => f.write_str("save classification mismatch"),
        }
    }
}

/// Compares two optional save-RAM snapshots byte-for-byte.
///
/// If `expected_len` is `Some(len)`, both present slices must have length
/// `len`; otherwise their lengths only need to match each other.
#[must_use]
pub fn compare_save_ram(
    expected: Option<&[u8]>,
    actual: Option<&[u8]>,
    expected_len: Option<usize>,
) -> Option<SaveRamMismatch<()>> {
    match (expected, actual) {
        (None, None) => None,
        (Some(_), None) => Some(SaveRamMismatch::Presence {
            expected_present: true,
            actual_present: false,
        }),
        (None, Some(_)) => Some(SaveRamMismatch::Presence {
            expected_present: false,
            actual_present: true,
        }),
        (Some(exp), Some(act)) => {
            if let Some(req) = expected_len
                && (exp.len() != req || act.len() != req)
            {
                return Some(SaveRamMismatch::Length {
                    expected: exp.len(),
                    actual: act.len(),
                });
            }
            if exp.len() != act.len() {
                return Some(SaveRamMismatch::Length {
                    expected: exp.len(),
                    actual: act.len(),
                });
            }
            if let Some(offset) = exp.iter().zip(act).position(|(a, b)| a != b) {
                return Some(SaveRamMismatch::Byte { offset });
            }
            None
        }
    }
}

/// Failure during [`verify_save_ram`] observation or comparison.
///
/// Both [`fmt::Debug`] and [`fmt::Display`] redact backend and classifier
/// error details so save contents cannot leak into logs; callers may inspect
/// the enum variants directly when needed.
#[derive(Clone, PartialEq, Eq)]
pub enum SaveObserveError<RE, CE, C = ()> {
    /// Reading reference save RAM failed.
    ReferenceSaveRam(RE),
    /// Reading candidate save RAM failed.
    CandidateSaveRam(CE),
    /// Caller-supplied classifier failed.
    Classify(String),
    /// First presence, length, byte, or classification mismatch.
    Mismatch(SaveRamMismatch<C>),
}

impl<RE, CE, C> fmt::Debug for SaveObserveError<RE, CE, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReferenceSaveRam(_) => f
                .debug_tuple("ReferenceSaveRam")
                .field(&"<redacted>")
                .finish(),
            Self::CandidateSaveRam(_) => f
                .debug_tuple("CandidateSaveRam")
                .field(&"<redacted>")
                .finish(),
            Self::Classify(_) => f.debug_tuple("Classify").field(&"<redacted>").finish(),
            Self::Mismatch(m) => f.debug_tuple("Mismatch").field(m).finish(),
        }
    }
}

impl<RE, CE, C> fmt::Display for SaveObserveError<RE, CE, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReferenceSaveRam(_) => f.write_str("reference save_ram failed"),
            Self::CandidateSaveRam(_) => f.write_str("candidate save_ram failed"),
            Self::Classify(_) => f.write_str("save classification failed"),
            Self::Mismatch(m) => m.fmt(f),
        }
    }
}

impl<RE, CE, C> std::error::Error for SaveObserveError<RE, CE, C> {}

/// Error returned by [`verify_save_ram`].
pub type SaveVerifyError<RE, CE, C = ()> = RunError<RE, CE, SaveObserveError<RE, CE, C>>;

/// Summary returned when every `SaveRam` observation matches byte-for-byte.
///
/// [`fmt::Debug`] redacts [`Self::final_classification`] so save-derived
/// values cannot leak into logs; callers may inspect the field directly.
#[derive(Clone, PartialEq, Eq)]
pub struct SaveRamVerified<C = ()> {
    /// Final verified lockstep position.
    pub position: Position,
    /// Lowercase SHA-256 of the final save-RAM image, or `None` if absent.
    pub final_sha256: Option<String>,
    /// Final classification when a classifier was supplied.
    pub final_classification: Option<C>,
}

impl<C> fmt::Debug for SaveRamVerified<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveRamVerified")
            .field("position", &self.position)
            .field("final_sha256", &self.final_sha256)
            .field(
                "final_classification",
                &self.final_classification.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Verifies byte-for-byte [`SaveRam`] equality at every host boundary in
/// `inputs`, optionally enforcing a fixed byte length `expected_len` and
/// asserting identical classification via `classify`.
///
/// # Errors
///
/// Stops immediately on the first save-RAM mismatch, classifier error, or
/// backend error.
pub fn verify_save_ram<R, C, Cls, F>(
    reference: &mut R,
    candidate: &mut C,
    inputs: impl IntoIterator<Item = R::Input>,
    expected_len: Option<usize>,
    mut classify: Option<F>,
) -> Result<SaveRamVerified<Cls>, SaveVerifyError<R::Error, C::Error, Cls>>
where
    R: SaveRam,
    C: SaveRam<Input = R::Input>,
    Cls: Eq,
    F: FnMut(Option<&[u8]>) -> Result<Cls, String>,
{
    let mut final_sha256 = None;
    let mut final_classification = None;
    let position = lockstep::run_with_setup(
        lockstep::by_boundary(reference),
        lockstep::by_boundary(candidate),
        inputs,
        NonZeroU32::MIN,
        |_, _, _, _| Ok(()),
        |_, reference, candidate| {
            let exp = reference
                .save_ram()
                .map_err(SaveObserveError::ReferenceSaveRam)?;
            let act = candidate
                .save_ram()
                .map_err(SaveObserveError::CandidateSaveRam)?;
            if let Some(mismatch) = compare_save_ram(exp.as_deref(), act.as_deref(), expected_len) {
                let mapped = match mismatch {
                    SaveRamMismatch::Presence {
                        expected_present,
                        actual_present,
                    } => SaveRamMismatch::Presence {
                        expected_present,
                        actual_present,
                    },
                    SaveRamMismatch::Length { expected, actual } => {
                        SaveRamMismatch::Length { expected, actual }
                    }
                    SaveRamMismatch::Byte { offset } => SaveRamMismatch::Byte { offset },
                    SaveRamMismatch::Classification { .. } => unreachable!(),
                };
                return Err(SaveObserveError::Mismatch(mapped));
            }
            if let Some(cls) = classify.as_mut() {
                let exp_c = cls(exp.as_deref()).map_err(SaveObserveError::Classify)?;
                let act_c = cls(act.as_deref()).map_err(SaveObserveError::Classify)?;
                if exp_c != act_c {
                    return Err(SaveObserveError::Mismatch(
                        SaveRamMismatch::Classification {
                            expected: exp_c,
                            actual: act_c,
                        },
                    ));
                }
                final_classification = Some(act_c);
            }
            final_sha256 = act.as_deref().map(sha256);
            Ok(())
        },
    )?;

    Ok(SaveRamVerified {
        position,
        final_sha256,
        final_classification,
    })
}

/// Contiguous work-RAM fixture patch applied once before input 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamPatch {
    /// Starting CPU work-RAM byte offset.
    pub offset: usize,
    /// Exact bytes written starting at `offset`.
    pub bytes: Vec<u8>,
}

/// Named contiguous work-RAM span verified on every host frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamWatch {
    /// Human-readable label for the watched slice.
    pub label: &'static str,
    /// Starting CPU work-RAM byte offset.
    pub offset: usize,
    /// Number of bytes to compare.
    pub len: usize,
}

/// First mismatch observed inside a [`RamWatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamWatchMismatch {
    /// Watch label.
    pub label: &'static str,
    /// Absolute work-RAM byte offset (`watch.offset + byte_index`).
    pub offset: usize,
    /// Reference byte.
    pub expected: u8,
    /// Candidate byte.
    pub actual: u8,
}

impl fmt::Display for RamWatchMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "watch `{}` mismatch at {:#06x}: expected {:#04x}, actual {:#04x}",
            self.label, self.offset, self.expected, self.actual
        )
    }
}

/// Failure during [`verify_patched_scenario`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScenarioObserveError<RE, CE> {
    /// Patching reference work RAM failed.
    ReferencePatch(RE),
    /// Patching candidate work RAM failed.
    CandidatePatch(CE),
    /// Reading reference work RAM failed.
    ReferenceRam(RE),
    /// Reading candidate work RAM failed.
    CandidateRam(CE),
    /// A watch extended beyond the returned work-RAM buffer.
    WatchOutOfBounds {
        /// Offending watch label.
        label: &'static str,
        /// Required minimum work-RAM length.
        required: usize,
        /// `true` = reference, `false` = candidate.
        from_reference: bool,
        /// Returned length.
        actual: usize,
    },
    /// First differing byte across the configured watches.
    Mismatch(RamWatchMismatch),
}

impl<RE: fmt::Display, CE: fmt::Display> fmt::Display for ScenarioObserveError<RE, CE> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReferencePatch(err) => write!(f, "reference patch_ram failed: {err}"),
            Self::CandidatePatch(err) => write!(f, "candidate patch_ram failed: {err}"),
            Self::ReferenceRam(err) => write!(f, "reference work_ram failed: {err}"),
            Self::CandidateRam(err) => write!(f, "candidate work_ram failed: {err}"),
            Self::WatchOutOfBounds {
                label,
                required,
                from_reference,
                actual,
            } => write!(
                f,
                "watch `{label}` requires {required} work_ram bytes, {} returned {actual}",
                if *from_reference {
                    "reference"
                } else {
                    "candidate"
                }
            ),
            Self::Mismatch(m) => m.fmt(f),
        }
    }
}

impl<RE: std::error::Error, CE: std::error::Error> std::error::Error
    for ScenarioObserveError<RE, CE>
{
}

/// Error returned by [`verify_patched_scenario`].
pub type ScenarioVerifyError<RE, CE> = RunError<RE, CE, ScenarioObserveError<RE, CE>>;

/// Summary returned when a patched scenario passes every watch on every frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioVerified {
    /// Final verified lockstep position.
    pub position: Position,
    /// Lowercase SHA-256 of the concatenated final watch slices.
    pub final_watch_sha256: String,
}

/// Applies `initial_patches` to both `reference` and `candidate` once before
/// input 1, then runs both in lockstep and asserts every [`RamWatch`] matches
/// byte-for-byte on every frame.
///
/// # Errors
///
/// Stops immediately on the first patch error, out-of-bounds watch, or RAM
/// mismatch.
pub fn verify_patched_scenario<R, C>(
    reference: &mut R,
    candidate: &mut C,
    initial_patches: &[RamPatch],
    watches: &[RamWatch],
    inputs: impl IntoIterator<Item = R::Input>,
) -> Result<ScenarioVerified, ScenarioVerifyError<R::Error, C::Error>>
where
    R: PatchRam,
    C: PatchRam<Input = R::Input>,
{
    let mut patched = false;
    let mut ref_ram = Vec::new();
    let mut cand_ram = Vec::new();
    let mut final_watch_bytes = Vec::new();

    let position = lockstep::run_with_setup(
        lockstep::by_boundary(reference),
        lockstep::by_boundary(candidate),
        inputs,
        NonZeroU32::MIN,
        |_, _, reference, candidate| {
            if !patched {
                for patch in initial_patches {
                    reference
                        .patch_ram(patch.offset, &patch.bytes)
                        .map_err(ScenarioObserveError::ReferencePatch)?;
                    candidate
                        .patch_ram(patch.offset, &patch.bytes)
                        .map_err(ScenarioObserveError::CandidatePatch)?;
                }
                patched = true;
            }
            Ok(())
        },
        |_, reference, candidate| {
            ref_ram.clear();
            cand_ram.clear();
            reference
                .work_ram(&mut ref_ram)
                .map_err(ScenarioObserveError::ReferenceRam)?;
            candidate
                .work_ram(&mut cand_ram)
                .map_err(ScenarioObserveError::CandidateRam)?;

            final_watch_bytes.clear();
            for watch in watches {
                let Some(end) = watch.offset.checked_add(watch.len) else {
                    return Err(ScenarioObserveError::WatchOutOfBounds {
                        label: watch.label,
                        required: usize::MAX,
                        from_reference: true,
                        actual: ref_ram.len(),
                    });
                };
                if end > ref_ram.len() {
                    return Err(ScenarioObserveError::WatchOutOfBounds {
                        label: watch.label,
                        required: end,
                        from_reference: true,
                        actual: ref_ram.len(),
                    });
                }
                if end > cand_ram.len() {
                    return Err(ScenarioObserveError::WatchOutOfBounds {
                        label: watch.label,
                        required: end,
                        from_reference: false,
                        actual: cand_ram.len(),
                    });
                }
                let exp = &ref_ram[watch.offset..end];
                let act = &cand_ram[watch.offset..end];
                if let Some(i) = exp.iter().zip(act).position(|(a, b)| a != b) {
                    return Err(ScenarioObserveError::Mismatch(RamWatchMismatch {
                        label: watch.label,
                        offset: watch.offset + i,
                        expected: exp[i],
                        actual: act[i],
                    }));
                }
                final_watch_bytes.extend_from_slice(act);
            }
            Ok(())
        },
    )?;

    Ok(ScenarioVerified {
        position,
        final_watch_sha256: sha256(&final_watch_bytes),
    })
}
