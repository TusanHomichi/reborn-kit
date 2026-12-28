//! Logical audio cue routing tables with bounded gain/pitch parameters and
//! deterministic [`kit_pack::Content::resolve_candidates`] lookup.

use crate::theme::{is_valid_token_key, truncate_snippet};
use kit_pack::loader::Content;
use kit_pack::manifest::PackId;
use kit_pack::source::RelPath;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Logical audio mixing bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioBus {
    /// Background music track.
    Music,
    /// Short sound effect.
    Sfx,
    /// Voice/dialogue clip.
    Voice,
    /// Ambient environment loop.
    Ambient,
    /// UI navigation/confirmation feedback.
    Ui,
}

/// Static validation limits for [`AudioCueTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioCueLimits {
    /// Maximum logical cue entries in one table.
    pub max_cues: usize,
    /// Maximum cue id length in bytes.
    pub max_id_bytes: usize,
    /// Maximum asset stem length in bytes.
    pub max_stem_bytes: usize,
    /// Maximum allowed volume percentage (`100` = unity gain).
    pub max_volume_pct: u16,
    /// Maximum absolute pitch shift in cents (`1200` = one octave).
    pub max_abs_pitch_cents: i16,
    /// Maximum JSON input size in bytes for [`AudioCueTable::from_json_bounded`].
    pub max_json_bytes: usize,
    /// Maximum validation diagnostics collected before stopping early
    /// (values below `1` are clamped to `1` so failures always report at least
    /// one diagnostic).
    pub max_diagnostics: usize,
}

impl Default for AudioCueLimits {
    fn default() -> Self {
        Self {
            max_cues: 1024,
            max_id_bytes: 64,
            max_stem_bytes: 256,
            max_volume_pct: 200,
            max_abs_pitch_cents: 1200,
            max_json_bytes: 512 * 1024,
            max_diagnostics: 64,
        }
    }
}

/// Validation failure on an [`AudioCueTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioCueError {
    /// Input JSON failed to deserialize or exceeded `max_json_bytes`.
    InvalidJson {
        /// Diagnostic detail.
        reason: String,
    },
    /// Cue count exceeded `AudioCueLimits::max_cues`.
    TooManyCues {
        /// Observed cue count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Cue identifier was invalid.
    InvalidCueId {
        /// Offending cue id (truncated).
        cue_id: String,
    },
    /// Primary or fallback asset stem was overly long or not a valid pack-relative path.
    InvalidAssetStem {
        /// Cue id (truncated).
        cue_id: String,
        /// Rejected stem (truncated).
        stem: String,
    },
    /// Volume percentage exceeded `max_volume_pct`.
    VolumeOutOfRange {
        /// Cue id (truncated).
        cue_id: String,
        /// Observed percentage.
        volume_pct: u16,
        /// Allowed maximum.
        max: u16,
    },
    /// Pitch shift fell outside `[-max_abs_pitch_cents, +max_abs_pitch_cents]`.
    PitchOutOfRange {
        /// Cue id (truncated).
        cue_id: String,
        /// Observed cents.
        pitch_cents: i16,
        /// Allowed absolute maximum.
        max_abs: i16,
    },
}

impl fmt::Display for AudioCueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson { reason } => write!(f, "invalid audio cue JSON: {reason}"),
            Self::TooManyCues { found, max } => {
                write!(f, "audio cue count ({found}) exceeds maximum of {max}")
            }
            Self::InvalidCueId { cue_id } => write!(f, "invalid audio cue id `{cue_id}`"),
            Self::InvalidAssetStem { cue_id, stem } => {
                write!(f, "audio cue `{cue_id}` has invalid asset stem `{stem}`")
            }
            Self::VolumeOutOfRange {
                cue_id,
                volume_pct,
                max,
            } => write!(
                f,
                "audio cue `{cue_id}` volume {volume_pct}% exceeds maximum of {max}%"
            ),
            Self::PitchOutOfRange {
                cue_id,
                pitch_cents,
                max_abs,
            } => write!(
                f,
                "audio cue `{cue_id}` pitch {pitch_cents} cents exceeds ±{max_abs} cents"
            ),
        }
    }
}

impl std::error::Error for AudioCueError {}

/// One logical audio cue routing rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioCueSpec {
    /// Target mixing bus.
    pub bus: AudioBus,
    /// Primary logical asset stem without extension (e.g. `"audio/sfx/confirm"`).
    pub asset_stem: String,
    /// Gain percentage (`100` = unity gain, `0` = muted).
    #[serde(default = "default_volume_pct")]
    pub volume_pct: u16,
    /// Pitch shift in cents (`0` = unmodified).
    #[serde(default)]
    pub pitch_cents: i16,
    /// Whether playback loops.
    #[serde(default)]
    pub looping: bool,
    /// Optional fallback asset stem if `asset_stem` is absent from mounted packs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_stem: Option<String>,
}

const fn default_volume_pct() -> u16 {
    100
}

/// Resolved logical audio cue ready for playback or decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAudioCue {
    /// Requested cue id.
    pub cue_id: String,
    /// Target mixing bus.
    pub bus: AudioBus,
    /// Winning logical asset path (pass to [`Content::asset`] to read bytes).
    pub asset_path: RelPath,
    /// Path of the asset file inside the winning pack (`<path>` in a root,
    /// `assets/<path>` in an overlay).
    pub pack_file: RelPath,
    /// Winning pack id.
    pub pack: PackId,
    /// Winning layer index inside the mounted pack stack.
    pub layer: usize,
    /// Gain percentage.
    pub volume_pct: u16,
    /// Pitch shift in cents.
    pub pitch_cents: i16,
    /// Whether playback loops.
    pub looping: bool,
    /// Whether resolution fell back to `fallback_stem`.
    pub used_fallback: bool,
}

/// Table mapping logical cue identifiers to [`AudioCueSpec`] routing rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioCueTable {
    /// Cue map keyed by logical cue id (e.g. `"bgm.title"`, `"sfx.confirm"`).
    #[serde(default)]
    pub cues: BTreeMap<String, AudioCueSpec>,
}

impl AudioCueTable {
    /// Parses a JSON byte slice bounded by `limits.max_json_bytes` and
    /// validates the resulting [`AudioCueTable`] against `limits`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioCueError`]s if input size, decoding, or validation fails.
    pub fn from_json_bounded(
        bytes: &[u8],
        limits: &AudioCueLimits,
    ) -> Result<Self, Vec<AudioCueError>> {
        if bytes.len() > limits.max_json_bytes {
            return Err(vec![AudioCueError::InvalidJson {
                reason: format!(
                    "audio cue JSON size ({} bytes) exceeds maximum of {} bytes",
                    bytes.len(),
                    limits.max_json_bytes
                ),
            }]);
        }
        let table: Self = serde_json::from_slice(bytes).map_err(|err| {
            vec![AudioCueError::InvalidJson {
                reason: truncate_snippet(&err.to_string()),
            }]
        })?;
        table.validate(limits)?;
        Ok(table)
    }

    /// Validates every cue id, asset stem, volume, and pitch bound. Oversized
    /// tables return early without iterating every entry, and diagnostics are
    /// capped at `limits.max_diagnostics`.
    ///
    /// # Errors
    ///
    /// Returns up to `limits.max_diagnostics` [`AudioCueError`]s found.
    pub fn validate(&self, limits: &AudioCueLimits) -> Result<(), Vec<AudioCueError>> {
        if self.cues.len() > limits.max_cues {
            return Err(vec![AudioCueError::TooManyCues {
                found: self.cues.len(),
                max: limits.max_cues,
            }]);
        }

        let cap = limits.max_diagnostics.max(1);
        let mut errors = Vec::new();
        let push_err = |errs: &mut Vec<AudioCueError>, err: AudioCueError| -> bool {
            if errs.len() < cap {
                errs.push(err);
            }
            errs.len() < cap
        };

        for (cue_id, spec) in &self.cues {
            if !is_valid_token_key(cue_id, limits.max_id_bytes)
                && !push_err(
                    &mut errors,
                    AudioCueError::InvalidCueId {
                        cue_id: truncate_snippet(cue_id),
                    },
                )
            {
                return Err(errors);
            }
            if (spec.asset_stem.len() > limits.max_stem_bytes
                || RelPath::parse(&spec.asset_stem).is_err())
                && !push_err(
                    &mut errors,
                    AudioCueError::InvalidAssetStem {
                        cue_id: truncate_snippet(cue_id),
                        stem: truncate_snippet(&spec.asset_stem),
                    },
                )
            {
                return Err(errors);
            }
            if let Some(fb) = &spec.fallback_stem
                && (fb.len() > limits.max_stem_bytes || RelPath::parse(fb).is_err())
                && !push_err(
                    &mut errors,
                    AudioCueError::InvalidAssetStem {
                        cue_id: truncate_snippet(cue_id),
                        stem: truncate_snippet(fb),
                    },
                )
            {
                return Err(errors);
            }
            if spec.volume_pct > limits.max_volume_pct
                && !push_err(
                    &mut errors,
                    AudioCueError::VolumeOutOfRange {
                        cue_id: truncate_snippet(cue_id),
                        volume_pct: spec.volume_pct,
                        max: limits.max_volume_pct,
                    },
                )
            {
                return Err(errors);
            }
            let abs_pitch = i32::from(spec.pitch_cents).unsigned_abs();
            if abs_pitch > i32::from(limits.max_abs_pitch_cents).unsigned_abs()
                && !push_err(
                    &mut errors,
                    AudioCueError::PitchOutOfRange {
                        cue_id: truncate_snippet(cue_id),
                        pitch_cents: spec.pitch_cents,
                        max_abs: limits.max_abs_pitch_cents,
                    },
                )
            {
                return Err(errors);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Resolves `cue_id` against `content` using `preferred_extensions` (for
    /// example `&["ogg", "wav"]`), trying `asset_stem` first and then
    /// `fallback_stem` if primary resolution misses.
    ///
    /// Resolution follows [`Content::resolve_candidates`] layer-first
    /// precedence: the highest load-order layer that supplies any preferred
    /// extension wins, and within that layer the first matching extension wins.
    #[must_use]
    pub fn resolve(
        &self,
        cue_id: &str,
        content: &Content,
        preferred_extensions: &[&str],
    ) -> Option<ResolvedAudioCue> {
        let spec = self.cues.get(cue_id)?;
        if let Some((asset_path, pack_file, pack, layer)) =
            resolve_stem(content, &spec.asset_stem, preferred_extensions)
        {
            return Some(ResolvedAudioCue {
                cue_id: cue_id.to_owned(),
                bus: spec.bus,
                asset_path,
                pack_file,
                pack,
                layer,
                volume_pct: spec.volume_pct,
                pitch_cents: spec.pitch_cents,
                looping: spec.looping,
                used_fallback: false,
            });
        }
        if let Some(fb) = &spec.fallback_stem
            && let Some((asset_path, pack_file, pack, layer)) =
                resolve_stem(content, fb, preferred_extensions)
        {
            return Some(ResolvedAudioCue {
                cue_id: cue_id.to_owned(),
                bus: spec.bus,
                asset_path,
                pack_file,
                pack,
                layer,
                volume_pct: spec.volume_pct,
                pitch_cents: spec.pitch_cents,
                looping: spec.looping,
                used_fallback: true,
            });
        }
        None
    }
}

fn resolve_stem(
    content: &Content,
    stem: &str,
    preferred_extensions: &[&str],
) -> Option<(RelPath, RelPath, PackId, usize)> {
    let mut candidates = Vec::with_capacity(preferred_extensions.len());
    for ext in preferred_extensions {
        let ext = ext.trim_start_matches('.');
        if ext.is_empty() || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        if let Ok(path) = RelPath::parse(&format!("{stem}.{ext}")) {
            candidates.push(path);
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let refs: Vec<&RelPath> = candidates.iter().collect();
    let found = content.resolve_candidates(&refs)?;
    // Recover the logical path (strip `assets/` for overlay layers).
    let logical = if found.layer == 0 {
        found.file.clone()
    } else {
        found
            .file
            .strip_dir(kit_pack::content::ASSETS_DIR)
            .unwrap_or_else(|| found.file.clone())
    };
    Some((logical, found.file, found.pack.clone(), found.layer))
}
