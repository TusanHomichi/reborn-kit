//! Callback-owned live stereo audio transport with ordered, bounded command
//! delivery and explicit queue-saturation, shutdown, and device-loss semantics.
//!
//! Unlike sharing a `Mutex<Engine>` with the audio callback thread, the
//! synthesis engine is moved into the [`StereoStream`] closure and touched only
//! by the consumer pulling audio samples. The game/UI thread communicates via a
//! preallocated bounded ring buffer whose consumer path is wait-free (never
//! blocking or spinning on a preempted producer).

use std::fmt;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::StereoStream;

/// Default bounded command queue capacity (in commands).
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;

/// Default maximum commands drained per rendered audio block.
///
/// Bounding per-block drain keeps a command burst (or backlog discard on
/// shutdown) from stalling a single real-time audio callback; remaining queued
/// commands stay in strict FIFO order for the next block.
pub const DEFAULT_MAX_COMMANDS_PER_BLOCK: usize = 64;

/// Synthesis engine owned exclusively by a live [`StereoStream`] callback.
pub trait LiveAudioEngine: Send + 'static {
    /// Ordered control command sent from the game or UI thread.
    type Command: Send + 'static;

    /// Applies one queued command before the next rendered block.
    fn apply(&mut self, cmd: Self::Command);

    /// Renders interleaved stereo `f32` samples (`[L, R, L, R, ...]`).
    ///
    /// Every element of `interleaved_out` must be written.
    fn render_stereo(&mut self, interleaved_out: &mut [f32]);
}

/// Configuration for [`live_stereo_stream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveStreamConfig {
    /// Output sample rate in Hz.
    pub sample_rate: NonZeroU32,
    /// Maximum number of commands buffered between producer and audio callback.
    pub queue_capacity: NonZeroUsize,
    /// Maximum number of queued commands applied (or discarded on shutdown)
    /// per rendered block.
    pub max_commands_per_block: NonZeroUsize,
}

impl LiveStreamConfig {
    /// Creates a configuration with [`DEFAULT_QUEUE_CAPACITY`] and
    /// [`DEFAULT_MAX_COMMANDS_PER_BLOCK`].
    #[must_use]
    pub const fn new(sample_rate: NonZeroU32) -> Self {
        Self {
            sample_rate,
            queue_capacity: NonZeroUsize::new(DEFAULT_QUEUE_CAPACITY).unwrap(),
            max_commands_per_block: NonZeroUsize::new(DEFAULT_MAX_COMMANDS_PER_BLOCK).unwrap(),
        }
    }

    /// Sets the bounded command queue capacity.
    #[must_use]
    pub const fn with_queue_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.queue_capacity = capacity;
        self
    }

    /// Sets the maximum commands applied or discarded per rendered block.
    #[must_use]
    pub const fn with_max_commands_per_block(mut self, limit: NonZeroUsize) -> Self {
        self.max_commands_per_block = limit;
        self
    }
}

/// Error returned by [`LiveStreamHandle::try_send`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveSendError<C> {
    /// The bounded queue is full; the command was rejected without blocking.
    ///
    /// Callers caching persistent control state (such as mute, mix gains, or
    /// active track selection) should treat `Full` as undelivered and retry on
    /// a later tick instead of assuming the callback received the update.
    Full(C),
    /// The stream was shut down or dropped (for example due to sink despawn or
    /// audio device loss).
    Disconnected(C),
}

impl<C> LiveSendError<C> {
    /// Recovers the unsent command.
    #[must_use]
    pub fn into_inner(self) -> C {
        match self {
            Self::Full(cmd) | Self::Disconnected(cmd) => cmd,
        }
    }
}

impl<C> fmt::Display for LiveSendError<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(_) => f.write_str("live audio command queue is full"),
            Self::Disconnected(_) => f.write_str("live audio stream is disconnected"),
        }
    }
}

impl<C: fmt::Debug> std::error::Error for LiveSendError<C> {}

/// Snapshot of telemetry counters for a live audio stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveStreamStats {
    /// Commands successfully enqueued by handles.
    pub commands_sent: u64,
    /// Commands drained and applied by the audio callback.
    pub commands_applied: u64,
    /// Commands rejected because the bounded queue was full.
    pub commands_rejected_full: u64,
    /// Commands rejected because the stream was shut down or disconnected.
    pub commands_rejected_disconnected: u64,
    /// Audio blocks rendered by the callback.
    pub blocks_rendered: u64,
    /// Stereo frames rendered by the callback.
    pub frames_rendered: u64,
    /// Whether [`LiveStreamHandle::shutdown`] has been called.
    pub shutdown_requested: bool,
    /// Whether the stream callback has disconnected or dropped.
    pub disconnected: bool,
}

/// Preallocated bounded ring buffer with a single serialized producer side and
/// a wait-free consumer path.
///
/// Protocol invariant:
/// - Only the producer (holding `producer_lock`) writes `slots[tail % cap]`
///   and advances `tail` with `Ordering::Release` strictly *after* dropping the
///   slot's `MutexGuard`.
/// - Only the consumer reads `tail` with `Ordering::Acquire`, removes the
///   item from `slots[head % cap]` via non-blocking `try_lock()`, and advances
///   `head` with `Ordering::Release`.
/// - Because the producer releases the slot guard before publishing `tail + 1`,
///   every slot in `head..tail` is guaranteed uncontended when the consumer
///   accesses it, even if a producer thread is preempted mid-enqueue on the
///   next slot.
struct CommandRing<C> {
    slots: Box<[Mutex<Option<C>>]>,
    /// Consumer cursor in `0..(2 * cap)` (so wrap boundary is always divisible
    /// by `cap`, even for non-power-of-two capacities).
    head: AtomicUsize,
    /// Producer cursor in `0..(2 * cap)`.
    tail: AtomicUsize,
    producer_lock: Mutex<()>,
}

impl<C> CommandRing<C> {
    fn new(capacity: NonZeroUsize) -> Self {
        let cap = capacity.get().min(usize::MAX / 2);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(Mutex::new(None));
        }
        Self {
            slots: slots.into_boxed_slice(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            producer_lock: Mutex::new(()),
        }
    }

    fn capacity(&self) -> usize {
        self.slots.len()
    }

    fn slot_index(&self, cursor: usize) -> usize {
        let cap = self.capacity();
        if cursor >= cap { cursor - cap } else { cursor }
    }

    fn next_cursor(&self, cursor: usize) -> usize {
        let limit = self.capacity() * 2;
        let next = cursor + 1;
        if next == limit { 0 } else { next }
    }

    fn occupied(&self, head: usize, tail: usize) -> usize {
        if tail >= head {
            tail - head
        } else {
            self.capacity() * 2 - head + tail
        }
    }

    /// Enqueues `cmd` while the caller already holds `producer_lock`.
    ///
    /// `on_publish` runs immediately before the `Release` store to `tail`, so
    /// counters such as `commands_sent` are always visible before the callback
    /// can observe and apply the command.
    fn push_locked(
        &self,
        _guard: &std::sync::MutexGuard<'_, ()>,
        cmd: C,
        on_publish: impl FnOnce(),
    ) -> Result<(), C> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if self.occupied(head, tail) >= self.capacity() {
            return Err(cmd);
        }
        let idx = self.slot_index(tail);
        {
            let mut slot = self.slots[idx]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(cmd);
        }
        on_publish();
        // Release publishes the completed write, dropped slot guard, and
        // `on_publish` side effects before the consumer can observe `tail`.
        self.tail.store(self.next_cursor(tail), Ordering::Release);
        Ok(())
    }

    /// Wait-free pop on the consumer (audio callback) thread.
    fn try_pop(&self) -> Option<C> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let idx = self.slot_index(head);
        let item = match self.slots[idx].try_lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => return None,
        };
        self.head.store(self.next_cursor(head), Ordering::Release);
        item
    }
}

struct SharedLiveState<C> {
    ring: CommandRing<C>,
    live_handles: AtomicUsize,
    commands_sent: AtomicU64,
    commands_applied: AtomicU64,
    commands_rejected_full: AtomicU64,
    commands_rejected_disconnected: AtomicU64,
    blocks_rendered: AtomicU64,
    frames_rendered: AtomicU64,
    shutdown_requested: AtomicBool,
    handles_dropped: AtomicBool,
    disconnected: AtomicBool,
}

impl<C> SharedLiveState<C> {
    fn new(capacity: NonZeroUsize) -> Self {
        Self {
            ring: CommandRing::new(capacity),
            live_handles: AtomicUsize::new(1),
            commands_sent: AtomicU64::new(0),
            commands_applied: AtomicU64::new(0),
            commands_rejected_full: AtomicU64::new(0),
            commands_rejected_disconnected: AtomicU64::new(0),
            blocks_rendered: AtomicU64::new(0),
            frames_rendered: AtomicU64::new(0),
            shutdown_requested: AtomicBool::new(false),
            handles_dropped: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
        }
    }

    fn snapshot(&self) -> LiveStreamStats {
        LiveStreamStats {
            commands_sent: self.commands_sent.load(Ordering::Acquire),
            commands_applied: self.commands_applied.load(Ordering::Acquire),
            commands_rejected_full: self.commands_rejected_full.load(Ordering::Acquire),
            commands_rejected_disconnected: self
                .commands_rejected_disconnected
                .load(Ordering::Acquire),
            blocks_rendered: self.blocks_rendered.load(Ordering::Acquire),
            frames_rendered: self.frames_rendered.load(Ordering::Acquire),
            shutdown_requested: self.shutdown_requested.load(Ordering::Acquire),
            disconnected: self.disconnected.load(Ordering::Acquire),
        }
    }
}

/// Thread-safe (`Clone + Send + Sync`) producer handle for a live
/// [`StereoStream`].
///
/// Competing producer calls synchronize on a producer-only lock so shutdown
/// and enqueue ordering are well-defined; the audio callback thread never
/// acquires this lock.
pub struct LiveStreamHandle<C> {
    state: Arc<SharedLiveState<C>>,
}

impl<C> Clone for LiveStreamHandle<C> {
    fn clone(&self) -> Self {
        self.state.live_handles.fetch_add(1, Ordering::Relaxed);
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<C> Drop for LiveStreamHandle<C> {
    fn drop(&mut self) {
        if self.state.live_handles.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.state.handles_dropped.store(true, Ordering::Release);
        }
    }
}

impl<C> fmt::Debug for LiveStreamHandle<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveStreamHandle")
            .field("stats", &self.stats())
            .finish()
    }
}

impl<C> LiveStreamHandle<C> {
    /// Attempts to enqueue `cmd` without blocking on the audio callback.
    ///
    /// Synchronizes with [`Self::shutdown`] so no command can be accepted after
    /// `shutdown()` completes. Returns [`LiveSendError::Full`] when the bounded
    /// queue is saturated or [`LiveSendError::Disconnected`] when the stream
    /// has shut down or been dropped.
    pub fn try_send(&self, cmd: C) -> Result<(), LiveSendError<C>> {
        let guard = self
            .state
            .ring
            .producer_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if self.state.shutdown_requested.load(Ordering::Acquire)
            || self.state.disconnected.load(Ordering::Acquire)
        {
            self.state
                .commands_rejected_disconnected
                .fetch_add(1, Ordering::Relaxed);
            return Err(LiveSendError::Disconnected(cmd));
        }

        match self.state.ring.push_locked(&guard, cmd, || {
            self.state.commands_sent.fetch_add(1, Ordering::Relaxed);
        }) {
            Ok(()) => Ok(()),
            Err(cmd) => {
                self.state
                    .commands_rejected_full
                    .fetch_add(1, Ordering::Relaxed);
                Err(LiveSendError::Full(cmd))
            }
        }
    }

    /// Requests immediate clean shutdown of the stream.
    ///
    /// Synchronizes with concurrent producers so no command is enqueued after
    /// this call returns. Subsequent audio blocks output silence without
    /// invoking the engine (and discard any remaining backlog within the
    /// per-block command budget).
    pub fn shutdown(&self) {
        let _guard = self
            .state
            .ring
            .producer_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.state.shutdown_requested.store(true, Ordering::Release);
    }

    /// Returns `true` while the stream has not been shut down or dropped.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        !self.state.disconnected.load(Ordering::Acquire)
            && !self.state.shutdown_requested.load(Ordering::Acquire)
    }

    /// Returns live stream telemetry sampled from independent atomic counters.
    ///
    /// Counters are monotonic and preserve `commands_applied <= commands_sent`,
    /// but individual fields are loaded independently without locking the audio
    /// callback, so cross-field totals (such as `blocks_rendered` vs
    /// `frames_rendered`) are approximate while the callback is actively
    /// rendering.
    #[must_use]
    pub fn stats(&self) -> LiveStreamStats {
        self.state.snapshot()
    }
}

struct CallbackSession<E: LiveAudioEngine> {
    engine: E,
    state: Arc<SharedLiveState<E::Command>>,
    max_commands_per_block: usize,
}

impl<E: LiveAudioEngine> CallbackSession<E> {
    fn discard_bounded(&self) {
        for _ in 0..self.max_commands_per_block {
            if self.state.ring.try_pop().is_none() {
                break;
            }
        }
    }

    fn render_block(&mut self, out: &mut [f32]) {
        if self.state.handles_dropped.load(Ordering::Acquire) {
            self.state.disconnected.store(true, Ordering::Release);
        }
        if self.state.shutdown_requested.load(Ordering::Acquire)
            || self.state.disconnected.load(Ordering::Acquire)
        {
            self.discard_bounded();
            out.fill(0.0);
            return;
        }

        let mut applied = 0u64;
        for _ in 0..self.max_commands_per_block {
            let Some(cmd) = self.state.ring.try_pop() else {
                break;
            };
            self.engine.apply(cmd);
            applied += 1;
        }

        if applied > 0 {
            self.state
                .commands_applied
                .fetch_add(applied, Ordering::Relaxed);
        }

        self.engine.render_stereo(out);
        self.state.blocks_rendered.fetch_add(1, Ordering::Relaxed);
        self.state
            .frames_rendered
            .fetch_add((out.len() / 2) as u64, Ordering::Relaxed);
    }
}

impl<E: LiveAudioEngine> Drop for CallbackSession<E> {
    fn drop(&mut self) {
        self.state.disconnected.store(true, Ordering::Release);
    }
}

/// Creates a callback-owned [`StereoStream`] and its thread-safe
/// [`LiveStreamHandle`].
#[must_use]
pub fn live_stereo_stream<E: LiveAudioEngine>(
    engine: E,
    config: LiveStreamConfig,
) -> (LiveStreamHandle<E::Command>, StereoStream) {
    let state = Arc::new(SharedLiveState::new(config.queue_capacity));
    let mut session = CallbackSession {
        engine,
        state: Arc::clone(&state),
        max_commands_per_block: config.max_commands_per_block.get(),
    };
    let stream = StereoStream::new(config.sample_rate, move |out| {
        session.render_block(out);
    });
    let handle = LiveStreamHandle { state };
    (handle, stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum TestCmd {
        SetLevel(f32),
        PushTag(u32),
    }

    #[derive(Default)]
    struct TestEngine {
        level: f32,
        tags: Vec<u32>,
    }

    impl LiveAudioEngine for TestEngine {
        type Command = TestCmd;

        fn apply(&mut self, cmd: Self::Command) {
            match cmd {
                TestCmd::SetLevel(v) => self.level = v,
                TestCmd::PushTag(tag) => self.tags.push(tag),
            }
        }

        fn render_stereo(&mut self, interleaved_out: &mut [f32]) {
            let right = self.tags.last().copied().unwrap_or(0) as f32;
            for pair in interleaved_out.as_chunks_mut::<2>().0 {
                pair[0] = self.level;
                pair[1] = right;
            }
        }
    }

    fn pull_block(stream: &mut StereoStream) -> Vec<f32> {
        stream.take(512 * 2).collect()
    }

    #[test]
    fn commands_apply_in_fifo_order_and_update_stats() {
        let rate = NonZeroU32::new(48_000).unwrap();
        let (handle, mut stream) = live_stereo_stream(
            TestEngine::default(),
            LiveStreamConfig::new(rate)
                .with_queue_capacity(NonZeroUsize::new(8).unwrap())
                .with_max_commands_per_block(NonZeroUsize::new(2).unwrap()),
        );
        assert!(handle.is_connected());

        handle.try_send(TestCmd::PushTag(1)).unwrap();
        handle.try_send(TestCmd::PushTag(2)).unwrap();
        handle.try_send(TestCmd::PushTag(3)).unwrap();
        handle.try_send(TestCmd::SetLevel(0.5)).unwrap();

        // max_commands_per_block == 2: first block applies tags 1 and 2 only.
        let block1 = pull_block(&mut stream);
        assert_eq!(block1[0], 0.0);
        assert_eq!(block1[1], 2.0);
        let stats1 = handle.stats();
        assert_eq!(stats1.commands_sent, 4);
        assert_eq!(stats1.commands_applied, 2);
        assert_eq!(stats1.blocks_rendered, 1);
        assert_eq!(stats1.frames_rendered, 512);

        // Second block drains tag 3 and SetLevel(0.5) in order.
        let block2 = pull_block(&mut stream);
        assert_eq!(block2[0], 0.5);
        assert_eq!(block2[1], 3.0);
        let stats2 = handle.stats();
        assert_eq!(stats2.commands_applied, 4);
        assert_eq!(stats2.blocks_rendered, 2);
        assert_eq!(stats2.frames_rendered, 1024);
    }

    #[test]
    fn bounded_queue_saturation_rejects_new_commands_without_blocking() {
        let rate = NonZeroU32::new(44_100).unwrap();
        let (handle, mut stream) = live_stereo_stream(
            TestEngine::default(),
            LiveStreamConfig::new(rate).with_queue_capacity(NonZeroUsize::new(2).unwrap()),
        );

        assert_eq!(handle.try_send(TestCmd::SetLevel(0.25)), Ok(()));
        assert_eq!(handle.try_send(TestCmd::PushTag(10)), Ok(()));
        assert_eq!(
            handle.try_send(TestCmd::PushTag(99)),
            Err(LiveSendError::Full(TestCmd::PushTag(99)))
        );
        assert_eq!(handle.stats().commands_rejected_full, 1);

        let block = pull_block(&mut stream);
        assert_eq!(block[0], 0.25);
        assert_eq!(block[1], 10.0);
        assert_eq!(handle.try_send(TestCmd::PushTag(42)), Ok(()));
    }

    #[test]
    fn shutdown_silences_stream_respects_work_budget_and_rejects_sends() {
        #[derive(Debug)]
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        struct DropEngine;
        impl LiveAudioEngine for DropEngine {
            type Command = DropCounter;
            fn apply(&mut self, _cmd: Self::Command) {}
            fn render_stereo(&mut self, interleaved_out: &mut [f32]) {
                interleaved_out.fill(0.5);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let rate = NonZeroU32::new(48_000).unwrap();
        let (handle, mut stream) = live_stereo_stream(
            DropEngine,
            LiveStreamConfig::new(rate)
                .with_queue_capacity(NonZeroUsize::new(8).unwrap())
                .with_max_commands_per_block(NonZeroUsize::new(2).unwrap()),
        );
        for _ in 0..5 {
            handle.try_send(DropCounter(Arc::clone(&dropped))).unwrap();
        }

        handle.shutdown();
        assert!(!handle.is_connected());
        assert!(handle.stats().shutdown_requested);
        assert!(matches!(
            handle.try_send(DropCounter(Arc::clone(&dropped))),
            Err(LiveSendError::Disconnected(_))
        ));
        assert_eq!(handle.stats().commands_rejected_disconnected, 1);

        // First shutdown block outputs silence and discards at most 2 commands.
        let silent1 = pull_block(&mut stream);
        assert!(silent1.iter().all(|&s| s == 0.0));
        assert_eq!(dropped.load(Ordering::Relaxed), 3); // 1 rejected + 2 discarded

        let silent2 = pull_block(&mut stream);
        assert!(silent2.iter().all(|&s| s == 0.0));
        assert_eq!(dropped.load(Ordering::Relaxed), 5); // +2 discarded

        let silent3 = pull_block(&mut stream);
        assert!(silent3.iter().all(|&s| s == 0.0));
        assert_eq!(dropped.load(Ordering::Relaxed), 6); // +1 final discarded
    }

    #[test]
    fn non_power_of_two_capacity_preserves_fifo_order_across_cursor_wraparound() {
        let rate = NonZeroU32::new(48_000).unwrap();
        let (handle, mut stream) = live_stereo_stream(
            TestEngine::default(),
            LiveStreamConfig::new(rate)
                .with_queue_capacity(NonZeroUsize::new(3).unwrap())
                .with_max_commands_per_block(NonZeroUsize::new(2).unwrap()),
        );

        // Exercise several full `2 * cap` (= 6) wraparound cycles with a
        // non-power-of-two capacity (3), mixing partial drains and saturation.
        let mut expected_applied = 0u32;
        for round in 0..8u32 {
            let base = round * 3 + 1;
            handle.try_send(TestCmd::PushTag(base)).unwrap();
            handle.try_send(TestCmd::PushTag(base + 1)).unwrap();
            handle.try_send(TestCmd::PushTag(base + 2)).unwrap();
            assert_eq!(
                handle.try_send(TestCmd::PushTag(999)),
                Err(LiveSendError::Full(TestCmd::PushTag(999)))
            );

            // First block applies 2 of 3; queue still holds 1 item.
            let b1 = pull_block(&mut stream);
            expected_applied += 2;
            assert_eq!(b1[1], (base + 1) as f32);

            // Second block drains the 3rd item cleanly across cursor wrap.
            let b2 = pull_block(&mut stream);
            expected_applied += 1;
            assert_eq!(b2[1], (base + 2) as f32);

            let stats = handle.stats();
            assert!(stats.commands_applied <= stats.commands_sent);
            assert_eq!(stats.commands_applied, u64::from(expected_applied));
        }
    }

    #[test]
    fn stream_drop_marks_disconnected_for_device_loss() {
        let rate = NonZeroU32::new(48_000).unwrap();
        let (handle, stream) =
            live_stereo_stream(TestEngine::default(), LiveStreamConfig::new(rate));
        assert!(handle.is_connected());
        drop(stream);

        assert!(!handle.is_connected());
        assert!(handle.stats().disconnected);
        assert_eq!(
            handle.try_send(TestCmd::SetLevel(0.5)),
            Err(LiveSendError::Disconnected(TestCmd::SetLevel(0.5)))
        );
    }

    #[test]
    fn last_handle_drop_silences_next_block_regardless_of_queue_depth() {
        let rate = NonZeroU32::new(48_000).unwrap();
        // Test both below and at/above max_commands_per_block (2): 1, 2, and 4 queued commands.
        for queued in [1usize, 2, 4] {
            let (handle, mut stream) = live_stereo_stream(
                TestEngine::default(),
                LiveStreamConfig::new(rate)
                    .with_queue_capacity(NonZeroUsize::new(8).unwrap())
                    .with_max_commands_per_block(NonZeroUsize::new(2).unwrap()),
            );
            handle.try_send(TestCmd::SetLevel(0.5)).unwrap();
            let active = pull_block(&mut stream);
            assert_eq!(active[0], 0.5);

            for tag in 0..queued {
                handle.try_send(TestCmd::PushTag(tag as u32)).unwrap();
            }
            let cloned = handle.clone();
            drop(handle);
            // Cloned handle still alive -> stream stays active.
            let still_active = pull_block(&mut stream);
            assert_eq!(still_active[0], 0.5);

            // Re-queue `queued` items and drop the final handle.
            for tag in 0..queued {
                let _ = cloned.try_send(TestCmd::PushTag(100 + tag as u32));
            }
            drop(cloned);

            let silent = pull_block(&mut stream);
            assert!(
                silent.iter().all(|&s| s == 0.0),
                "queued={queued}: dropping the last handle must silence the very next block"
            );
        }
    }
}
