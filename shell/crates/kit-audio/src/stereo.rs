use std::{num::NonZeroU32, time::Duration};

use rodio::{ChannelCount, SampleRate, Source};

const BLOCK_SAMPLES: usize = 512 * 2;
type Render = dyn FnMut(&mut [f32]) + Send;

/// An infinite stereo source with one reusable synthesis block.
///
/// The consumer can pull one sample at a time. The generator always gets
/// whole stereo frames, even if a device buffer splits a left/right pair.
pub struct StereoStream {
    rate: NonZeroU32,
    render: Box<Render>,
    samples: [f32; BLOCK_SAMPLES],
    cursor: usize,
}

impl StereoStream {
    /// Call `render` on demand to fill 512 interleaved stereo frames.
    /// Write every sample in the buffer, starting with the left channel.
    pub fn new(rate: NonZeroU32, render: impl FnMut(&mut [f32]) + Send + 'static) -> Self {
        Self {
            rate,
            render: Box::new(render),
            samples: [0.0; BLOCK_SAMPLES],
            cursor: BLOCK_SAMPLES,
        }
    }

    /// Keep a stream at the requested rate while producing silence.
    #[must_use]
    pub fn silent(rate: NonZeroU32) -> Self {
        Self::new(rate, |out| out.fill(0.0))
    }
}

impl Iterator for StereoStream {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor == BLOCK_SAMPLES {
            (self.render)(&mut self.samples);
            self.cursor = 0;
        }
        let sample = self.samples[self.cursor];
        self.cursor += 1;
        Some(sample)
    }
}

impl Source for StereoStream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }

    fn sample_rate(&self) -> SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
