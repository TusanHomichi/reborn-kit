//! Deterministic PCM verification utilities shared across audio test suites.
//!
//! Provides stable IEEE-754 little-endian serialization, FNV-1a 64 and SHA-256
//! digest hashing, channel-aware finite-sample and DC-removed audibility
//! checks, and block-size invariance verification. Register expectations and
//! retail digest fixtures remain local to each engine.

use std::fmt;
use std::num::NonZeroUsize;

use sha2::{Digest, Sha256};

const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Per-channel summary metrics for an interleaved PCM buffer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelMetrics {
    /// Number of frames analyzed on this channel.
    pub frame_count: usize,
    /// Minimum sample value (`0.0` when empty or non-finite).
    pub min: f32,
    /// Maximum sample value (`0.0` when empty or non-finite).
    pub max: f32,
    /// `max - min` on this channel (`0.0` when empty, constant DC, or non-finite).
    pub peak_to_peak: f32,
    /// Arithmetic mean sample value on this channel.
    pub dc_offset: f64,
    /// Root-mean-square deviation around this channel's `dc_offset`.
    pub ac_rms: f64,
}

/// Summary metrics for an interleaved floating-point PCM buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct PcmMetrics {
    /// Total number of scalar samples analyzed (`frames * channels`).
    pub sample_count: usize,
    /// Number of interleaved channels.
    pub channels: usize,
    /// Whether every sample is finite (no `NaN` or `±Inf`).
    pub all_finite: bool,
    /// Global minimum sample value (`0.0` when empty or non-finite).
    pub min: f32,
    /// Global maximum sample value (`0.0` when empty or non-finite).
    pub max: f32,
    /// Maximum per-channel peak-to-peak excursion (`max_c(max_c - min_c)`).
    ///
    /// Computing peak-to-peak per channel guarantees that unequal constant
    /// stereo DC offsets (e.g. `[0.25, -0.25, 0.25, -0.25, ...]`) report
    /// `peak_to_peak == 0.0` instead of falsely passing as audible.
    pub peak_to_peak: f32,
    /// Arithmetic mean across all channels.
    pub dc_offset: f64,
    /// Root-mean-square deviation across all samples after removing each
    /// channel's own DC offset.
    pub ac_rms: f64,
    /// Per-channel breakdown in channel order.
    pub per_channel: Vec<ChannelMetrics>,
}

impl PcmMetrics {
    /// Returns `true` when the buffer is non-empty, completely finite, and at
    /// least one channel exhibits peak-to-peak variation strictly above
    /// `min_peak_to_peak`.
    ///
    /// Constant non-zero DC offsets (even unequal across stereo channels) have
    /// `peak_to_peak == 0.0` and fail this check.
    #[must_use]
    pub fn is_audible(&self, min_peak_to_peak: f32) -> bool {
        self.sample_count > 0
            && self.all_finite
            && min_peak_to_peak.is_finite()
            && min_peak_to_peak >= 0.0
            && self.peak_to_peak > min_peak_to_peak
    }
}

/// Error returned when analyzing an invalid interleaved PCM buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmAnalysisError {
    /// Buffer length is not a whole multiple of `channels`.
    IncompleteFrame {
        /// Number of scalar samples provided.
        sample_count: usize,
        /// Interleaved channel count requested.
        channels: usize,
    },
}

impl fmt::Display for PcmAnalysisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompleteFrame {
                sample_count,
                channels,
            } => write!(
                f,
                "PCM buffer length {sample_count} is not a multiple of {channels} channel(s)"
            ),
        }
    }
}

impl std::error::Error for PcmAnalysisError {}

/// Computes finite, range, per-channel DC offset, and per-channel DC-removed
/// AC RMS metrics for an interleaved buffer with `channels` channels.
///
/// # Errors
///
/// Returns [`PcmAnalysisError::IncompleteFrame`] if `samples.len()` is not a
/// multiple of `channels`.
pub fn analyze_interleaved_pcm(
    samples: &[f32],
    channels: NonZeroUsize,
) -> Result<PcmMetrics, PcmAnalysisError> {
    let ch_count = channels.get();
    if !samples.len().is_multiple_of(ch_count) {
        return Err(PcmAnalysisError::IncompleteFrame {
            sample_count: samples.len(),
            channels: ch_count,
        });
    }

    let frames = samples.len() / ch_count;
    if frames == 0 {
        return Ok(PcmMetrics {
            sample_count: 0,
            channels: ch_count,
            all_finite: true,
            min: 0.0,
            max: 0.0,
            peak_to_peak: 0.0,
            dc_offset: 0.0,
            ac_rms: 0.0,
            per_channel: vec![
                ChannelMetrics {
                    frame_count: 0,
                    min: 0.0,
                    max: 0.0,
                    peak_to_peak: 0.0,
                    dc_offset: 0.0,
                    ac_rms: 0.0,
                };
                ch_count
            ],
        });
    }

    let mut ch_min = vec![f32::INFINITY; ch_count];
    let mut ch_max = vec![f32::NEG_INFINITY; ch_count];
    let mut ch_sum = vec![0.0f64; ch_count];
    let mut global_min = f32::INFINITY;
    let mut global_max = f32::NEG_INFINITY;

    for frame in samples.chunks_exact(ch_count) {
        for (c, &sample) in frame.iter().enumerate() {
            if !sample.is_finite() {
                return Ok(PcmMetrics {
                    sample_count: samples.len(),
                    channels: ch_count,
                    all_finite: false,
                    min: 0.0,
                    max: 0.0,
                    peak_to_peak: 0.0,
                    dc_offset: 0.0,
                    ac_rms: 0.0,
                    per_channel: vec![
                        ChannelMetrics {
                            frame_count: frames,
                            min: 0.0,
                            max: 0.0,
                            peak_to_peak: 0.0,
                            dc_offset: 0.0,
                            ac_rms: 0.0,
                        };
                        ch_count
                    ],
                });
            }
            ch_min[c] = ch_min[c].min(sample);
            ch_max[c] = ch_max[c].max(sample);
            ch_sum[c] += f64::from(sample);
            global_min = global_min.min(sample);
            global_max = global_max.max(sample);
        }
    }

    let frames_f64 = frames as f64;
    let ch_dc: Vec<f64> = ch_sum.iter().map(|&sum| sum / frames_f64).collect();
    let mut ch_var_sum = vec![0.0f64; ch_count];
    for frame in samples.chunks_exact(ch_count) {
        for (c, &sample) in frame.iter().enumerate() {
            let ac = f64::from(sample) - ch_dc[c];
            ch_var_sum[c] += ac * ac;
        }
    }

    let mut per_channel = Vec::with_capacity(ch_count);
    let mut max_channel_p2p = 0.0f32;
    for c in 0..ch_count {
        let p2p = ch_max[c] - ch_min[c];
        max_channel_p2p = max_channel_p2p.max(p2p);
        per_channel.push(ChannelMetrics {
            frame_count: frames,
            min: ch_min[c],
            max: ch_max[c],
            peak_to_peak: p2p,
            dc_offset: ch_dc[c],
            ac_rms: (ch_var_sum[c] / frames_f64).sqrt(),
        });
    }

    let total_samples_f64 = samples.len() as f64;
    let total_sum: f64 = ch_sum.iter().sum();
    let total_var_sum: f64 = ch_var_sum.iter().sum();

    Ok(PcmMetrics {
        sample_count: samples.len(),
        channels: ch_count,
        all_finite: true,
        min: global_min,
        max: global_max,
        peak_to_peak: max_channel_p2p,
        dc_offset: total_sum / total_samples_f64,
        ac_rms: (total_var_sum / total_samples_f64).sqrt(),
        per_channel,
    })
}

/// Convenience wrapper over [`analyze_interleaved_pcm`] for mono (1-channel)
/// PCM slices.
#[must_use]
pub fn analyze_pcm(samples: &[f32]) -> PcmMetrics {
    analyze_interleaved_pcm(samples, NonZeroUsize::new(1).unwrap())
        .expect("mono slice length is always divisible by 1")
}

/// Convenience wrapper over [`analyze_interleaved_pcm`] for interleaved stereo
/// (2-channel) PCM slices.
///
/// # Errors
///
/// Returns [`PcmAnalysisError::IncompleteFrame`] if `samples.len()` is odd.
pub fn analyze_stereo_pcm(samples: &[f32]) -> Result<PcmMetrics, PcmAnalysisError> {
    analyze_interleaved_pcm(samples, NonZeroUsize::new(2).unwrap())
}

/// Encodes `samples` as deterministic IEEE-754 little-endian bytes.
#[must_use]
pub fn pcm_f32_le_bytes(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(std::mem::size_of_val(samples));
    for &sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Computes the FNV-1a 64-bit digest of `samples` encoded via
/// [`f32::to_le_bytes`].
#[must_use]
pub fn pcm_fnv1a64(samples: &[f32]) -> u64 {
    let mut hash = FNV1A_64_OFFSET;
    for &sample in samples {
        for byte in sample.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV1A_64_PRIME);
        }
    }
    hash
}

/// Computes the lowercase hex SHA-256 digest of `samples` encoded via
/// [`f32::to_le_bytes`].
#[must_use]
pub fn pcm_sha256_hex(samples: &[f32]) -> String {
    let mut hasher = Sha256::new();
    for &sample in samples {
        hasher.update(sample.to_le_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// First sample disagreement detected by [`verify_block_size_invariance`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockSizeMismatch {
    /// Stereo-frame block size that disagreed with the single-shot reference.
    pub block_size: usize,
    /// Scalar index in the interleaved stereo buffer (`0..total_frames * 2`).
    pub sample_index: usize,
    /// Sample produced by the single-shot reference render.
    pub reference: f32,
    /// Sample produced by the chunked render.
    pub actual: f32,
}

impl fmt::Display for BlockSizeMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "block size {} diverged at sample {}: reference={} (0x{:08x}), actual={} (0x{:08x})",
            self.block_size,
            self.sample_index,
            self.reference,
            self.reference.to_bits(),
            self.actual,
            self.actual.to_bits(),
        )
    }
}

impl std::error::Error for BlockSizeMismatch {}

/// Failure returned by [`verify_block_size_invariance`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BlockSizeError {
    /// Caller supplied a zero-frame block size.
    ZeroBlockSize,
    /// `total_frames * 2` overflowed `usize`.
    SizeOverflow {
        /// Requested total stereo frames.
        total_frames: usize,
    },
    /// The reference render produced a non-finite sample (`NaN` or `±Inf`).
    NonFinite {
        /// First scalar sample index that was non-finite.
        sample_index: usize,
        /// The non-finite sample value.
        value: f32,
    },
    /// Chunked rendering diverged from the single-shot reference.
    Mismatch(BlockSizeMismatch),
}

impl fmt::Display for BlockSizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroBlockSize => f.write_str("block size must be non-zero"),
            Self::SizeOverflow { total_frames } => {
                write!(f, "stereo sample count overflow for {total_frames} frames")
            }
            Self::NonFinite {
                sample_index,
                value,
            } => write!(
                f,
                "reference render produced non-finite sample {value} at index {sample_index}"
            ),
            Self::Mismatch(mismatch) => mismatch.fmt(f),
        }
    }
}

impl std::error::Error for BlockSizeError {}

/// Verifies that rendering `total_frames` interleaved stereo frames produces
/// finite, bit-identical PCM whether rendered in one shot or split across each
/// block size in `block_sizes` (in stereo frames).
///
/// - When `total_frames == 0`, validates `block_sizes` (rejecting `0`), runs
///   each render closure once on an empty slice, and returns `Ok(Vec::new())`.
/// - Block sizes larger than `total_frames` (including `usize::MAX`) are
///   clamped to `total_frames` rather than overflowing.
/// - Non-finite reference samples fail closed with [`BlockSizeError::NonFinite`]
///   even if all block sizes reproduce the same `NaN`/`Inf` bits.
///
/// `make_render` is invoked once for the single-shot reference and once per
/// block size to obtain a fresh, identically initialized renderer closure.
/// Returns the verified interleaved stereo reference buffer on success.
pub fn verify_block_size_invariance<F, R>(
    total_frames: usize,
    block_sizes: &[usize],
    mut make_render: F,
) -> Result<Vec<f32>, BlockSizeError>
where
    F: FnMut() -> R,
    R: FnMut(&mut [f32]),
{
    if block_sizes.contains(&0) {
        return Err(BlockSizeError::ZeroBlockSize);
    }

    let total_samples = total_frames
        .checked_mul(2)
        .filter(|&samples| {
            samples
                .checked_mul(size_of::<f32>())
                .is_some_and(|bytes| bytes <= isize::MAX as usize)
        })
        .ok_or(BlockSizeError::SizeOverflow { total_frames })?;

    let mut reference = vec![0.0f32; total_samples];
    {
        let mut render = make_render();
        render(&mut reference);
    }

    if let Some((sample_index, &value)) = reference
        .iter()
        .enumerate()
        .find(|(_, sample)| !sample.is_finite())
    {
        return Err(BlockSizeError::NonFinite {
            sample_index,
            value,
        });
    }

    if total_frames == 0 {
        for _ in block_sizes {
            let mut render = make_render();
            render(&mut []);
        }
        return Ok(reference);
    }

    let mut actual = vec![0.0f32; total_samples];
    for &block_size in block_sizes {
        actual.fill(0.0);
        let mut render = make_render();
        // Clamp before multiplying by 2 so oversized block sizes like
        // `usize::MAX` behave as a single full-buffer chunk without overflow.
        let chunk_samples = block_size.min(total_frames) * 2;
        for chunk in actual.chunks_mut(chunk_samples) {
            render(chunk);
        }
        for (sample_index, (&ref_sample, &act_sample)) in
            reference.iter().zip(actual.iter()).enumerate()
        {
            if ref_sample.to_bits() != act_sample.to_bits() {
                return Err(BlockSizeError::Mismatch(BlockSizeMismatch {
                    block_size,
                    sample_index,
                    reference: ref_sample,
                    actual: act_sample,
                }));
            }
        }
    }

    Ok(reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_constant_dc_unequal_stereo_dc_and_non_finite_are_not_audible() {
        assert!(!analyze_pcm(&[]).is_audible(1e-4));
        assert!(!analyze_pcm(&[0.0; 64]).is_audible(1e-4));
        // Constant non-zero mono DC offset.
        let dc = analyze_pcm(&[0.015; 128]);
        assert!(dc.all_finite);
        assert_eq!(dc.peak_to_peak, 0.0);
        assert!(dc.ac_rms.abs() < 1e-12);
        assert!(!dc.is_audible(1e-4));

        // Unequal constant stereo DC offsets ([0.25, -0.25, 0.25, -0.25, ...]):
        // each channel is flat DC, so stereo analysis must reject it as silent.
        let mut unequal_dc = Vec::with_capacity(128);
        for _ in 0..64 {
            unequal_dc.push(0.25);
            unequal_dc.push(-0.25);
        }
        let stereo_dc = analyze_stereo_pcm(&unequal_dc).unwrap();
        assert!(stereo_dc.all_finite);
        assert_eq!(stereo_dc.peak_to_peak, 0.0);
        assert!(stereo_dc.ac_rms.abs() < 1e-12);
        assert_eq!(stereo_dc.per_channel.len(), 2);
        assert_eq!(stereo_dc.per_channel[0].peak_to_peak, 0.0);
        assert_eq!(stereo_dc.per_channel[1].peak_to_peak, 0.0);
        assert!(!stereo_dc.is_audible(1e-4));

        // Odd-length slice fails stereo analysis explicitly.
        assert_eq!(
            analyze_stereo_pcm(&[0.1, 0.2, 0.3]),
            Err(PcmAnalysisError::IncompleteFrame {
                sample_count: 3,
                channels: 2,
            })
        );

        // Non-finite samples must be rejected even with wide finite excursion.
        assert!(!analyze_pcm(&[-0.5, f32::NAN, 0.5]).is_audible(1e-4));
        assert!(!analyze_pcm(&[-0.5, f32::INFINITY, 0.5]).is_audible(1e-4));
        assert!(!analyze_pcm(&[-0.5, f32::NEG_INFINITY, 0.5]).is_audible(1e-4));
    }

    #[test]
    fn oscillating_stereo_channel_passes_even_when_other_channel_is_silent() {
        let mut hard_panned = Vec::with_capacity(200);
        for i in 0..100 {
            hard_panned.push(if i % 2 == 0 { 0.25 } else { -0.25 });
            hard_panned.push(0.015); // constant DC on right channel
        }
        let metrics = analyze_stereo_pcm(&hard_panned).unwrap();
        assert!(metrics.all_finite);
        assert_eq!(metrics.per_channel[0].peak_to_peak, 0.5);
        assert_eq!(metrics.per_channel[1].peak_to_peak, 0.0);
        assert_eq!(metrics.peak_to_peak, 0.5);
        assert!(metrics.is_audible(1e-4));
    }

    #[test]
    fn fnv1a64_and_sha256_match_little_endian_pcm_bytes() {
        let samples = [0.0f32, 0.5, -0.5, 1.0];
        let bytes = pcm_f32_le_bytes(&samples);
        assert_eq!(bytes.len(), 16);

        let expected_sha = {
            let digest = Sha256::digest(&bytes);
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(pcm_sha256_hex(&samples), expected_sha);

        let mut expected_fnv = FNV1A_64_OFFSET;
        for &b in &bytes {
            expected_fnv ^= u64::from(b);
            expected_fnv = expected_fnv.wrapping_mul(FNV1A_64_PRIME);
        }
        assert_eq!(pcm_fnv1a64(&samples), expected_fnv);
    }

    #[test]
    fn block_size_invariance_handles_edge_cases_and_catches_divergence_and_nan() {
        // Normal invariant render including oversized block size `usize::MAX`.
        let verified =
            verify_block_size_invariance(1024, &[1, 13, 127, 512, 513, usize::MAX], || {
                let mut phase = 0u32;
                move |out: &mut [f32]| {
                    for pair in out.as_chunks_mut::<2>().0 {
                        let s = ((phase % 32) as f32 - 16.0) / 32.0;
                        pair[0] = s;
                        pair[1] = -s;
                        phase = phase.wrapping_add(1);
                    }
                }
            })
            .expect("invariant renderer must match across all block sizes");
        assert_eq!(verified.len(), 2048);

        // Zero frames returns empty without panicking.
        let empty = verify_block_size_invariance(0, &[1, usize::MAX], || {
            |out: &mut [f32]| assert!(out.is_empty())
        })
        .unwrap();
        assert!(empty.is_empty());

        // Overflowing total_frames (including values that pass `* 2` but exceed
        // Rust's `isize::MAX` byte allocation ceiling for `Vec<f32>`) returns a
        // typed error instead of panicking.
        let byte_boundary = isize::MAX as usize / (2 * size_of::<f32>()) + 1;
        for too_large in [byte_boundary, usize::MAX] {
            assert_eq!(
                verify_block_size_invariance(too_large, &[1], || |_out: &mut [f32]| {}),
                Err(BlockSizeError::SizeOverflow {
                    total_frames: too_large,
                })
            );
        }

        // Identical NaN outputs must still fail closed.
        assert!(matches!(
            verify_block_size_invariance(4, &[1, 2], || |out: &mut [f32]| out.fill(f32::NAN)),
            Err(BlockSizeError::NonFinite {
                sample_index: 0,
                ..
            })
        ));

        // Negative control: renderer whose output depends on chunk length.
        let err = verify_block_size_invariance(64, &[16, 13], || {
            move |out: &mut [f32]| {
                let value = out.len() as f32;
                out.fill(value);
            }
        })
        .expect_err("chunk-length-dependent renderer must fail");
        assert_eq!(
            err,
            BlockSizeError::Mismatch(BlockSizeMismatch {
                block_size: 16,
                sample_index: 0,
                reference: 128.0,
                actual: 32.0,
            })
        );

        assert_eq!(
            verify_block_size_invariance(8, &[0], || |out: &mut [f32]| out.fill(0.0)),
            Err(BlockSizeError::ZeroBlockSize)
        );
    }
}
