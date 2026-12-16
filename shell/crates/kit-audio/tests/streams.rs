//! Synthesizer pulls, PCM cursor bounds and device format conversion.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kit_audio::{DecodedPcm, PcmSampleSource, Source, StereoStream};

const BLOCK_FLOATS: usize = 512 * 2;

#[test]
fn stereo_stream_resamples_to_device_rate_without_length_overflow() {
    let source = StereoStream::silent(NonZeroU32::new(32_000).unwrap());
    let converted = rodio::source::UniformSourceIterator::new(
        source,
        std::num::NonZeroU16::new(2).unwrap(),
        NonZeroU32::new(48_000).unwrap(),
    );
    assert_eq!(converted.take(16).collect::<Vec<_>>(), [0.0; 16]);
}

#[test]
fn looping_effect_can_expand_to_stereo_without_length_overflow() {
    let pcm = DecodedPcm::new(1, 22_050, vec![0.25, -0.25]).unwrap();
    let source = PcmSampleSource::new(Arc::new(pcm), true);
    let converted = rodio::source::UniformSourceIterator::new(
        source,
        std::num::NonZeroU16::new(2).unwrap(),
        NonZeroU32::new(22_050).unwrap(),
    );
    assert_eq!(
        converted.take(16).collect::<Vec<_>>(),
        [0.25, 0.25, -0.25, -0.25].repeat(4)
    );
}

fn expected_sample(index: usize) -> f32 {
    let frame = f32::from(u16::try_from(index / 2).expect("frame fits in u16"));
    if index.is_multiple_of(2) {
        frame
    } else {
        -frame - 0.5
    }
}

fn take_n(source: &mut impl Iterator<Item = f32>, count: usize) -> Vec<f32> {
    source.take(count).collect()
}

fn make_pcm(channels: u16, sample_rate: u32, samples: &[f32]) -> Arc<DecodedPcm> {
    Arc::new(DecodedPcm::new(channels, sample_rate, samples.to_vec()).unwrap())
}

#[test]
fn stereo_stream_lazy_batching_metadata_and_continuity() {
    for rate_hz in [32_000u32, 44_100] {
        let rate = NonZeroU32::new(rate_hz).expect("non-zero sample rate");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_render = Arc::clone(&calls);
        let mut frame = 0u16;

        let mut stream = StereoStream::new(rate, move |buf| {
            assert_eq!(buf.len(), BLOCK_FLOATS);
            calls_in_render.fetch_add(1, Ordering::SeqCst);
            for pair in buf.as_chunks_mut::<2>().0 {
                let value = f32::from(frame);
                pair[0] = value;
                pair[1] = -value - 0.5;
                frame += 1;
            }
        });

        assert_eq!(stream.channels().get(), 2);
        assert_eq!(stream.sample_rate().get(), rate_hz);
        assert_eq!(stream.total_duration(), None);
        assert_eq!(stream.current_span_len(), None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let mut offset = 0usize;
        for (pull, expected_calls) in [(1, 1), (317, 1), (706, 1), (1, 2), (1_535, 3), (513, 4)] {
            let expected: Vec<f32> = (offset..offset + pull).map(expected_sample).collect();
            assert_eq!(take_n(&mut stream, pull), expected);
            assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
            offset += pull;
        }
    }
}

#[test]
fn stereo_stream_silent_is_infinite_zeros() {
    for rate_hz in [32_000u32, 44_100] {
        let mut stream = StereoStream::silent(NonZeroU32::new(rate_hz).expect("non-zero rate"));
        assert_eq!(stream.channels().get(), 2);
        assert_eq!(stream.sample_rate().get(), rate_hz);
        assert_eq!(stream.total_duration(), None);
        assert_eq!(stream.current_span_len(), None);
        assert_eq!(take_n(&mut stream, 2_500), vec![0.0; 2_500]);
        assert_eq!(take_n(&mut stream, 1), [0.0]);
    }
}

#[test]
fn pcm_must_have_a_rate_and_complete_finite_frames() {
    assert!(DecodedPcm::new(0, 44_100, vec![]).is_err());
    assert!(DecodedPcm::new(2, 0, vec![0.0, 0.0]).is_err());
    assert!(DecodedPcm::new(2, 44_100, vec![0.0]).is_err());
    assert!(DecodedPcm::new(1, 44_100, vec![f32::NAN]).is_err());
}

#[test]
fn pcm_finite_and_looping_span_lengths() {
    let pcm = make_pcm(2, 44_100, &[0.25, -0.25, 0.5, -0.5]);
    let mut finite = PcmSampleSource::new(Arc::clone(&pcm), false);
    assert_eq!(finite.channels().get(), 2);
    assert_eq!(finite.sample_rate().get(), 44_100);
    assert_eq!(finite.current_span_len(), Some(4));
    assert_eq!(take_n(&mut finite, 1), [0.25]);
    // Rodio reports the whole span in samples. The iterator reports the
    // remaining sample count, which may be odd between the two channels.
    assert_eq!(finite.current_span_len(), Some(4));
    assert_eq!(finite.size_hint(), (3, Some(3)));
    assert_eq!(take_n(&mut finite, 3), [-0.25, 0.5, -0.5]);
    assert_eq!(finite.current_span_len(), Some(0));
    assert_eq!(finite.next(), None);
    assert_eq!(finite.current_span_len(), Some(0));

    let mut looped = PcmSampleSource::new(Arc::clone(&pcm), true);
    assert_eq!(looped.channels().get(), 2);
    assert_eq!(looped.sample_rate().get(), 44_100);
    assert_eq!(looped.current_span_len(), None);
    assert_eq!(
        take_n(&mut looped, 10),
        [0.25, -0.25, 0.5, -0.5, 0.25, -0.25, 0.5, -0.5, 0.25, -0.25]
    );
    assert_eq!(looped.current_span_len(), None);
}

#[test]
fn pcm_empty_is_exhausted_for_finite_and_looping() {
    let pcm = make_pcm(1, 22_050, &[]);
    for looping in [false, true] {
        let mut source = PcmSampleSource::new(Arc::clone(&pcm), looping);
        assert_eq!(source.channels().get(), 1);
        assert_eq!(source.sample_rate().get(), 22_050);
        assert_eq!(source.current_span_len(), Some(0));
        assert_eq!(source.next(), None);
        assert_eq!(source.current_span_len(), Some(0));
    }
}

#[test]
fn pcm_cloned_arc_cursors_are_independent() {
    let pcm = make_pcm(1, 32_000, &[1.0, 2.0, 3.0, 4.0]);
    let mut a = PcmSampleSource::new(Arc::clone(&pcm), false);
    let mut b = PcmSampleSource::new(Arc::clone(&pcm), false);
    let mut c = PcmSampleSource::new(Arc::clone(&pcm), true);

    assert_eq!(take_n(&mut a, 3), [1.0, 2.0, 3.0]);
    assert_eq!(a.current_span_len(), Some(4));
    assert_eq!(a.size_hint(), (1, Some(1)));
    assert_eq!(b.current_span_len(), Some(4));
    assert_eq!(c.current_span_len(), None);

    assert_eq!(take_n(&mut b, 2), [1.0, 2.0]);
    assert_eq!(b.current_span_len(), Some(4));
    assert_eq!(b.size_hint(), (2, Some(2)));
    assert_eq!(take_n(&mut a, 2), [4.0]);
    assert_eq!(a.next(), None);

    assert_eq!(take_n(&mut c, 5), [1.0, 2.0, 3.0, 4.0, 1.0]);
    assert_eq!(take_n(&mut b, 3), [3.0, 4.0]);
    assert_eq!(take_n(&mut c, 2), [2.0, 3.0]);
}
