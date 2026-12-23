//! Debounced directory watcher built on [`DirWatcher`].
//!
//! Coalesces burst editor writes (temp-file + rename sequences) into a
//! readiness signal after a caller-chosen quiet window, without depending on
//! Bevy or imposing hotkey/toast/reload policies.
//!
//! Readiness is intentionally separated from acknowledgment so callers whose
//! reload is temporarily blocked (for example while a modal overlay is open)
//! retain the mature change until they call [`DebouncedDirWatcher::acknowledge`].

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::{DirWatcher, WatchFilter};

/// Result of one [`DebouncedDirWatcher::poll`] or
/// [`DebouncedDirWatcher::take_ready`] call.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DebouncePoll {
    /// `true` once a coalesced burst has waited at least the debounce window.
    pub ready: bool,
    /// `true` while a burst has been detected and has not yet been acknowledged.
    pub pending: bool,
    /// Non-fatal errors reported while draining OS watcher notifications.
    pub errors: Vec<String>,
}

/// Combines [`DirWatcher`] with deterministic burst debouncing.
pub struct DebouncedDirWatcher {
    watcher: DirWatcher,
    debounce_window: Duration,
    pending_since: Option<Instant>,
}

impl DebouncedDirWatcher {
    /// Creates an inactive debounced watcher with the given coalescing window.
    #[must_use]
    pub fn new(debounce_window: Duration) -> Self {
        Self {
            watcher: DirWatcher::new(),
            debounce_window,
            pending_since: None,
        }
    }

    /// Returns the underlying [`DirWatcher`].
    #[must_use]
    pub fn watcher(&self) -> &DirWatcher {
        &self.watcher
    }

    /// Returns `true` once an underlying OS watcher has been initialized.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.watcher.is_active()
    }

    /// Returns the canonical roots currently registered with the watcher.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        self.watcher.watched_roots()
    }

    /// Returns `true` while a relevant filesystem change is pending debounce
    /// or waiting to be acknowledged.
    #[must_use]
    pub const fn has_pending_change(&self) -> bool {
        self.pending_since.is_some()
    }

    /// Synchronizes watched roots via [`DirWatcher::sync_roots`].
    ///
    /// Clears any pending change whenever the effective watched root set
    /// changes (or the watcher initializes for the first time) so stale events
    /// from a previously mounted pack cannot trigger a reload on newly mounted
    /// roots.
    ///
    /// # Errors
    ///
    /// Propagates all canonicalization, watcher creation, or watch registration
    /// errors from [`DirWatcher::sync_roots`].
    pub fn sync_roots(&mut self, roots: &[PathBuf]) -> Result<(), Vec<String>> {
        let was_active = self.watcher.is_active();
        let prev_roots = self.watcher.watched_roots().to_vec();
        let result = self.watcher.sync_roots(roots);
        if !was_active || self.watcher.watched_roots() != prev_roots.as_slice() {
            self.pending_since = None;
        }
        result
    }

    /// Records an externally observed change timestamp (or refreshes an active
    /// burst window).
    pub fn note_change(&mut self, now: Instant) {
        self.pending_since = Some(now);
    }

    /// Acknowledges and clears any pending/ready debounced change (for example
    /// once a reload runs or is cancelled).
    pub fn acknowledge(&mut self) {
        self.pending_since = None;
    }

    /// Drains queued OS notifications and checks whether a debounced burst is
    /// ready at `now` **without** consuming readiness.
    ///
    /// Call [`Self::acknowledge`] once the reload is actually dispatched, or
    /// use [`Self::take_ready`] when reloads are never deferred.
    pub fn poll(&mut self, now: Instant, filter: &WatchFilter<'_>) -> DebouncePoll {
        let outcome = self.watcher.drain_relevant(filter);
        if outcome.changed {
            self.pending_since = Some(now);
        }

        let ready = self
            .pending_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.debounce_window);

        DebouncePoll {
            ready,
            pending: self.pending_since.is_some(),
            errors: outcome.errors,
        }
    }

    /// Convenience wrapper around [`Self::poll`] that immediately calls
    /// [`Self::acknowledge`] when `ready` is `true`.
    pub fn take_ready(&mut self, now: Instant, filter: &WatchFilter<'_>) -> DebouncePoll {
        let mut poll = self.poll(now, filter);
        if poll.ready {
            self.acknowledge();
            poll.pending = false;
        }
        poll
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn coalesces_burst_writes_retains_readiness_until_acknowledged() {
        let window = Duration::from_millis(120);
        let mut debounced = DebouncedDirWatcher::new(window);
        let t0 = Instant::now();

        assert_eq!(
            debounced.poll(t0, &WatchFilter::DEFAULT),
            DebouncePoll {
                ready: false,
                pending: false,
                errors: Vec::new(),
            }
        );

        debounced.note_change(t0);
        assert!(debounced.has_pending_change());

        // Still inside the debounce window.
        let p1 = debounced.poll(t0 + Duration::from_millis(80), &WatchFilter::DEFAULT);
        assert!(!p1.ready);
        assert!(p1.pending);

        // Another write extends the quiet window from t0 + 80ms.
        debounced.note_change(t0 + Duration::from_millis(80));
        let p2 = debounced.poll(t0 + Duration::from_millis(150), &WatchFilter::DEFAULT);
        assert!(!p2.ready);
        assert!(p2.pending);

        // Reaching t0 + 200ms (>= 120ms after 80ms) reports ready and keeps it
        // ready if a caller defers reload (e.g. while an overlay is open).
        let p3 = debounced.poll(t0 + Duration::from_millis(200), &WatchFilter::DEFAULT);
        assert!(p3.ready);
        assert!(p3.pending);
        let p4 = debounced.poll(t0 + Duration::from_millis(250), &WatchFilter::DEFAULT);
        assert!(p4.ready);
        assert!(p4.pending);

        // Acknowledging clears readiness cleanly.
        debounced.acknowledge();
        let p5 = debounced.poll(t0 + Duration::from_millis(400), &WatchFilter::DEFAULT);
        assert!(!p5.ready);
        assert!(!p5.pending);
    }

    #[test]
    fn take_ready_consumes_once_and_sync_roots_clears_stale_pending_changes() {
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();

        let mut debounced = DebouncedDirWatcher::new(Duration::from_millis(50));
        debounced.sync_roots(&[dir_a.path().to_path_buf()]).unwrap();

        let t0 = Instant::now();
        debounced.note_change(t0);
        assert!(debounced.has_pending_change());

        // Replacing watched roots clears stale pending events from dir_a.
        debounced.sync_roots(&[dir_b.path().to_path_buf()]).unwrap();
        assert!(!debounced.has_pending_change());
        let after_swap =
            debounced.take_ready(t0 + Duration::from_millis(100), &WatchFilter::DEFAULT);
        assert!(!after_swap.ready);
        assert!(!after_swap.pending);

        // Same-root sync preserves pending changes; take_ready consumes once.
        debounced.note_change(t0 + Duration::from_millis(120));
        debounced.sync_roots(&[dir_b.path().to_path_buf()]).unwrap();
        assert!(debounced.has_pending_change());
        let fired = debounced.take_ready(t0 + Duration::from_millis(200), &WatchFilter::DEFAULT);
        assert!(fired.ready);
        assert!(!fired.pending);
        let next = debounced.take_ready(t0 + Duration::from_millis(300), &WatchFilter::DEFAULT);
        assert!(!next.ready);
    }
}
