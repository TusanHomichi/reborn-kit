//! Replay by consumed inputs, allowing two hosts to encounter lag at
//! different times. Both endpoints start at caller-established anchors.
//! No amount of matching output proves the choice of those anchors.
use std::fmt;
use std::num::NonZeroU32;

use crate::backend::EmulatorBackend;

/// A sampled unsigned counter with its original wrapping width. Convert
/// directly from the value the machine reads, before widening it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counter {
    value: u64,
    mask: u64,
}

macro_rules! counter {
    ($($t:ty),+) => {$(
        impl From<$t> for Counter {
            fn from(value: $t) -> Self {
                Self { value: u64::from(value), mask: u64::from(<$t>::MAX) }
            }
        }
    )+};
}

counter!(u8, u16, u32, u64);

impl Counter {
    fn next(self) -> Self {
        Self {
            value: self.value.wrapping_add(1) & self.mask,
            ..self
        }
    }
}

/// A host and its rule for determining whether the held input was
/// consumed. The clock must remain unchanged or increment once at each
/// boundary. Its raw origin can differ between hosts.
pub struct Clocked<'a, B, F> {
    host: &'a mut B,
    read: F,
}

/// Observe a game-specific input counter after each host boundary. The
/// reader is called once at the anchor before any inputs are supplied.
/// This is where a consumer decodes its own memory map and endianness.
/// Repeated reads at the same boundary must agree.
pub fn by_counter<B, F>(host: &mut B, read: F) -> Clocked<'_, B, F>
where
    B: EmulatorBackend,
    F: FnMut(&B) -> Result<Counter, B::Error>,
{
    Clocked { host, read }
}

/// Explicitly choose one input per boundary. Only use this when the input
/// tape and the backend agree on the meaning of that boundary.
pub fn by_boundary<B: EmulatorBackend>(
    host: &mut B,
) -> Clocked<'_, B, impl FnMut(&B) -> Result<Counter, B::Error>> {
    by_counter(host, |b| Ok(b.host_frame().into()))
}

/// Position of a comparison. The input ordinal begins at one relative to
/// the chosen anchor. The host frame numbers are absolute for each device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// Number of inputs consumed by both sides.
    pub input: u64,
    /// Reference boundary at which this input was consumed.
    pub reference: u64,
    /// Candidate boundary at which this input was consumed.
    pub candidate: u64,
}

/// Why one side could not reach its next observation.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Fault<E> {
    /// The producer or observation boundary was unnamed.
    UnknownOrigin,
    /// The adapter refused to step or its clock was unreadable.
    Backend(E),
    /// The host did not advance by exactly one boundary.
    HostStep {
        /// Count before the call.
        before: u64,
        /// Count after the call.
        after: u64,
    },
    /// Setup or observation changed the clock outside an advance.
    HookMovedClock,
    /// A counter skipped a tick, moved backwards or changed width.
    CounterJump {
        /// Reading before the call.
        before: Counter,
        /// Reading after the call.
        after: Counter,
    },
    /// Even the final permitted boundary consumed no input.
    Stalled(NonZeroU32),
}

/// The first failure. An input ordinal of zero denotes the anchor check.
/// A comparison failure carries the observer's own typed evidence.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RunError<L, R, D> {
    /// A successful verification requires at least one observation.
    Empty,
    /// No more input ordinals are representable.
    InputOverflow,
    /// One-based input ordinal and the reference host's error.
    Reference(u64, Fault<L>),
    /// One-based input ordinal and the candidate host's error.
    Candidate(u64, Fault<R>),
    /// Setup failed before the first attempt at this one-based input.
    Setup(u64, D),
    /// The observer rejected a completed pair.
    Observation(Position, D),
}

impl<E: fmt::Display> fmt::Display for Fault<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOrigin => f.write_str("missing producer or boundary"),
            Self::Backend(err) => err.fmt(f),
            Self::HookMovedClock => f.write_str("hook changed a clock outside advance"),
            Self::HostStep { before, after } => write!(f, "host advanced from {before} to {after}"),
            Self::CounterJump { before, after } => {
                write!(f, "invalid clock transition from {before:?} to {after:?}")
            }
            Self::Stalled(limit) => write!(f, "input unconsumed after {limit} host boundaries"),
        }
    }
}

impl<L: fmt::Display, R: fmt::Display, D: fmt::Display> fmt::Display for RunError<L, R, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("no inputs to compare"),
            Self::InputOverflow => f.write_str("input ordinal overflow"),
            Self::Reference(n, err) => write!(f, "reference at input {n}: {err}"),
            Self::Candidate(n, err) => write!(f, "candidate at input {n}: {err}"),
            Self::Setup(n, err) => write!(f, "setup at input {n}: {err}"),
            Self::Observation(pos, err) => write!(
                f,
                "observation at input {} (frames {}, {}): {err}",
                pos.input, pos.reference, pos.candidate
            ),
        }
    }
}

impl<L: std::error::Error, R: std::error::Error, D: std::error::Error> std::error::Error
    for RunError<L, R, D>
{
}

impl<B: EmulatorBackend, F: FnMut(&B) -> Result<Counter, B::Error>> Clocked<'_, B, F> {
    fn anchor(&mut self) -> Result<Counter, Fault<B::Error>> {
        let id = self.host.identity();
        if id.producer.trim().is_empty() || id.boundary.trim().is_empty() {
            return Err(Fault::UnknownOrigin);
        }
        (self.read)(self.host).map_err(Fault::Backend)
    }

    fn still_at(&mut self, frame: u64, counter: Counter) -> Result<(), Fault<B::Error>> {
        if self.host.host_frame() != frame
            || (self.read)(self.host).map_err(Fault::Backend)? != counter
        {
            return Err(Fault::HookMovedClock);
        }
        Ok(())
    }

    fn consume(
        &mut self,
        counter: &mut Counter,
        input: &B::Input,
        limit: NonZeroU32,
    ) -> Result<u64, Fault<B::Error>> {
        for _ in 0..limit.get() {
            let before = self.host.host_frame();
            self.host.advance(input).map_err(Fault::Backend)?;
            let after = self.host.host_frame();
            if before.checked_add(1) != Some(after) {
                return Err(Fault::HostStep { before, after });
            }
            let now = (self.read)(self.host).map_err(Fault::Backend)?;
            if now == counter.next() {
                *counter = now;
                return Ok(after);
            }
            if now != *counter {
                return Err(Fault::CounterJump {
                    before: *counter,
                    after: now,
                });
            }
        }
        Err(Fault::Stalled(limit))
    }
}

/// Supply each input to both machines until both consume it. Observe that
/// pair exactly once, **before** requesting the next input. The limit
/// applies to each input on each host independently. The first adapter,
/// clock or observation failure ends the run without advancing either side
/// again. Discard a failed pair or explicitly re-establish both anchors.
///
/// The observer chooses which RAM, video or state to check. It can return
/// any error type. Success records the last position, not a claim that the
/// clocks, games or observation rules were appropriate for a given tape.
pub fn run<L, R, A, B, D>(
    reference: Clocked<'_, L, A>,
    candidate: Clocked<'_, R, B>,
    inputs: impl IntoIterator<Item = L::Input>,
    limit: NonZeroU32,
    mut observe: impl FnMut(Position, &L, &R) -> Result<(), D>,
) -> Result<Position, RunError<L::Error, R::Error, D>>
where
    L: EmulatorBackend,
    R: EmulatorBackend<Input = L::Input>,
    A: FnMut(&L) -> Result<Counter, L::Error>,
    B: FnMut(&R) -> Result<Counter, R::Error>,
{
    run_with_setup(
        reference,
        candidate,
        inputs,
        limit,
        |_, _, _, _| Ok(()),
        |p, a, b| observe(p, a, b),
    )
}

/// Like [`run`], with one setup call per input and mutable access for
/// snapshots and trace drains. The setup callback receives the one-based
/// ordinal, held input and both hosts. Apply any fixture writes here, so
/// repeating a held input on a stalled host never repeats the write.
///
/// Both hooks run with the clocks stopped. Advancing either the host or
/// its sampled game clock outside `advance` is an error. The clock reader
/// must return the same value when polled twice at the same boundary.
pub fn run_with_setup<L, R, A, B, D>(
    mut reference: Clocked<'_, L, A>,
    mut candidate: Clocked<'_, R, B>,
    inputs: impl IntoIterator<Item = L::Input>,
    limit: NonZeroU32,
    mut setup: impl FnMut(u64, &L::Input, &mut L, &mut R) -> Result<(), D>,
    mut observe: impl FnMut(Position, &mut L, &mut R) -> Result<(), D>,
) -> Result<Position, RunError<L::Error, R::Error, D>>
where
    L: EmulatorBackend,
    R: EmulatorBackend<Input = L::Input>,
    A: FnMut(&L) -> Result<Counter, L::Error>,
    B: FnMut(&R) -> Result<Counter, R::Error>,
{
    let mut left = reference.anchor().map_err(|e| RunError::Reference(0, e))?;
    let mut right = candidate.anchor().map_err(|e| RunError::Candidate(0, e))?;
    let mut last = None;
    let mut input = 0u64;
    for held in inputs {
        input = input.checked_add(1).ok_or(RunError::InputOverflow)?;
        let before = (reference.host.host_frame(), candidate.host.host_frame());
        setup(input, &held, reference.host, candidate.host)
            .map_err(|e| RunError::Setup(input, e))?;
        reference
            .still_at(before.0, left)
            .map_err(|e| RunError::Reference(input, e))?;
        candidate
            .still_at(before.1, right)
            .map_err(|e| RunError::Candidate(input, e))?;
        let position = Position {
            input,
            reference: reference
                .consume(&mut left, &held, limit)
                .map_err(|e| RunError::Reference(input, e))?,
            candidate: candidate
                .consume(&mut right, &held, limit)
                .map_err(|e| RunError::Candidate(input, e))?,
        };
        observe(position, reference.host, candidate.host)
            .map_err(|e| RunError::Observation(position, e))?;
        reference
            .still_at(position.reference, left)
            .map_err(|e| RunError::Reference(input, e))?;
        candidate
            .still_at(position.candidate, right)
            .map_err(|e| RunError::Candidate(input, e))?;
        last = Some(position);
    }
    last.ok_or(RunError::Empty)
}
