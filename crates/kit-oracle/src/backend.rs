//! Interfaces for verification hosts. The adapter owns power-on, media,
//! input encoding and video conversion. Its licence and dependencies stay
//! in a separate workspace.
use crate::Rgb24;

/// The meaning of one successful call to [`EmulatorBackend::advance`].
/// Record this alongside the media, seed and input hashes. Two revisions
/// can stop at different points in a video interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity<'a> {
    /// Implementation and revision used to make this observation.
    pub producer: &'a str,
    /// Exact stopping point, including its relation to input sampling.
    pub boundary: &'a str,
}

/// A powered-on adapter. Each call observes exactly one host boundary.
/// The game can consume fewer inputs than the host presents.
pub trait EmulatorBackend {
    /// One held input, including all controllers or other devices.
    type Input;
    /// Host error, including incomplete or unavailable observations.
    type Error;

    /// Describe this instance for a recording.
    fn identity(&self) -> Identity<'_>;
    /// Number of completed boundaries since this adapter started.
    fn host_frame(&self) -> u64;
    /// Hold the input until the next boundary. A failed advance ends a run.
    fn advance(&mut self, input: &Self::Input) -> Result<(), Self::Error>;
}

/// Access to the full unscaled image at the most recent boundary.
pub trait Video: EmulatorBackend {
    /// Fail if this boundary has no completed image.
    fn video(&self) -> Result<Rgb24<'_>, Self::Error>;
}

/// Access to CPU work RAM in increasing address order.
pub trait WorkRam: EmulatorBackend {
    /// Replace the contents of `out` with the current bytes. Implementations
    /// with a word-addressed bus handle byte order before returning.
    fn work_ram(&self, out: &mut Vec<u8>) -> Result<(), Self::Error>;
}

/// Access to live persistent memory, independent of host save-file flushes.
pub trait SaveRam: EmulatorBackend {
    /// Return the machine's canonical byte representation, or `None` if
    /// this media has no save memory. Read failures are errors.
    fn save_ram(&mut self) -> Result<Option<Vec<u8>>, Self::Error>;
}

/// Direct memory writes for fixture setup. Replaying a lag frame must
/// never repeat a patch.
pub trait PatchRam: WorkRam {
    /// Check the entire range before modifying any byte.
    fn patch_ram(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Self::Error>;
}

/// Device-specific video state at the active boundary.
pub trait VideoInspect: EmulatorBackend {
    /// A snapshot whose format belongs to the adapter.
    type State;
    /// Sample video memory, registers or other device-specific state.
    fn video_state(&mut self) -> Result<Self::State, Self::Error>;
}

/// Optional observation of a device's bus or instruction stream.
pub trait EventTrace: EmulatorBackend {
    /// Which events to observe.
    type Filter;
    /// A typed device event.
    type Event;
    /// Start a new trace, dropping the previous buffer.
    fn start_trace(&mut self, filter: &Self::Filter) -> Result<(), Self::Error>;
    /// Replace `out` with events since the last drain. Lost events are an
    /// error, even if some of the buffer can still be read.
    fn drain_trace(&mut self, out: &mut Vec<Self::Event>) -> Result<(), Self::Error>;
}
