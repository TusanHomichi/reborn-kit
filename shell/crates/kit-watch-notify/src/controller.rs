//! Stateful F5/F6 + debounced auto-reload controller built on
//! [`DebouncedDirWatcher`], without depending on Bevy or imposing game-specific
//! toast/log strings.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::{DebouncedDirWatcher, WatchFilter};

/// Default coalescing window (120 ms) for editor save bursts.
pub const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_millis(120);

/// Action yielded by [`HotReloadController::poll_step`] on one host tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotReloadAction {
    /// Nothing to do this tick.
    None,
    /// Trigger a pack reload with a short human-readable reason (`"F5"` or
    /// `"Auto-reload"`).
    Reload {
        /// Cause of the reload request.
        reason: &'static str,
    },
    /// Player toggled automatic filesystem-driven reload via F6.
    ToggleAutoReload {
        /// New auto-reload state.
        enabled: bool,
    },
}

fn take_trigger_down(currently_down: bool, was_down: &mut bool) -> bool {
    let edge = currently_down && !*was_down;
    *was_down = currently_down;
    edge
}

/// Event-driven dev hot-reload controller managing enablement, auto-reload
/// toggle, F5/F6 edge detection, root synchronization, debounced watcher
/// polling, and non-fatal error accumulation.
pub struct HotReloadController {
    enabled: bool,
    auto_reload: bool,
    reload_count: u64,
    watcher: DebouncedDirWatcher,
    f5_down: bool,
    f6_down: bool,
    pending_errors: Vec<String>,
}

impl Default for HotReloadController {
    fn default() -> Self {
        Self::new(false, DEFAULT_DEBOUNCE_WINDOW)
    }
}

impl HotReloadController {
    /// Creates a controller with `enabled` (which also initializes
    /// `auto_reload`) and the given coalescing `debounce_window`.
    #[must_use]
    pub fn new(enabled: bool, debounce_window: Duration) -> Self {
        Self {
            enabled,
            auto_reload: enabled,
            reload_count: 0,
            watcher: DebouncedDirWatcher::new(debounce_window),
            f5_down: false,
            f6_down: false,
            pending_errors: Vec::new(),
        }
    }

    /// Whether hot reload is enabled for this session.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether automatic filesystem-triggered reload is active.
    #[must_use]
    pub const fn is_auto_reload(&self) -> bool {
        self.auto_reload
    }

    /// Number of successful reloads recorded via [`Self::record_reload_success`].
    #[must_use]
    pub const fn reload_count(&self) -> u64 {
        self.reload_count
    }

    /// Increments and returns the committed reload count after a successful swap.
    pub fn record_reload_success(&mut self) -> u64 {
        self.reload_count = self.reload_count.saturating_add(1);
        self.reload_count
    }

    /// Whether a debounced filesystem change is currently pending.
    #[must_use]
    pub const fn has_pending_change(&self) -> bool {
        self.watcher.has_pending_change()
    }

    /// Canonical roots currently registered with the OS watcher.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        self.watcher.watched_roots()
    }

    /// Drains any non-fatal watcher errors accumulated during polling.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_errors)
    }

    /// Synchronizes watched roots when enabled.
    ///
    /// # Errors
    ///
    /// Propagates errors from [`DebouncedDirWatcher::sync_roots`].
    pub fn sync_roots(&mut self, roots: &[PathBuf]) -> Result<(), Vec<String>> {
        if !self.enabled {
            return Ok(());
        }
        self.watcher.sync_roots(roots)
    }

    /// Records an externally observed relevant change at `now` when enabled
    /// and auto-reload is active.
    pub fn record_relevant_change(&mut self, now: Instant) {
        if self.enabled && self.auto_reload {
            self.watcher.note_change(now);
        }
    }

    /// Clears any pending or ready debounced change.
    pub fn acknowledge(&mut self) {
        self.watcher.acknowledge();
    }

    /// Non-blockingly drains queued OS watcher events at `now` without
    /// evaluating hotkeys.
    pub fn drain_events(&mut self, now: Instant, filter: &WatchFilter<'_>) {
        if !self.enabled {
            return;
        }
        let poll = self.watcher.poll(now, filter);
        self.pending_errors.extend(poll.errors);
        if !self.auto_reload {
            self.watcher.acknowledge();
        }
    }

    /// Advances hotkey edge detection, non-blocking watcher draining, and
    /// debounce evaluation for one frame tick.
    ///
    /// Raw F5/F6 key states are tracked continuously even while
    /// `overlay_blocking` is `true`, so holding a key across an overlay
    /// open/close never synthesizes a duplicate edge. If both F5 and F6 rise
    /// on the same tick, F6 (`ToggleAutoReload`) takes priority.
    pub fn poll_step(
        &mut self,
        now: Instant,
        overlay_blocking: bool,
        f5_down: bool,
        f6_down: bool,
        filter: &WatchFilter<'_>,
    ) -> HotReloadAction {
        if !self.enabled {
            return HotReloadAction::None;
        }
        let poll = self.watcher.poll(now, filter);
        self.pending_errors.extend(poll.errors);
        if !self.auto_reload {
            self.watcher.acknowledge();
        }

        let f5_edge = take_trigger_down(f5_down, &mut self.f5_down) && !overlay_blocking;
        let f6_edge = take_trigger_down(f6_down, &mut self.f6_down) && !overlay_blocking;

        if f6_edge {
            self.auto_reload = !self.auto_reload;
            self.watcher.acknowledge();
            return HotReloadAction::ToggleAutoReload {
                enabled: self.auto_reload,
            };
        }
        if f5_edge {
            self.watcher.acknowledge();
            return HotReloadAction::Reload { reason: "F5" };
        }
        if !overlay_blocking && self.auto_reload && poll.ready {
            self.watcher.acknowledge();
            return HotReloadAction::Reload {
                reason: "Auto-reload",
            };
        }
        HotReloadAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_f5_f6_edges_overlay_blocking_and_debounced_auto_reload() {
        let mut ctrl = HotReloadController::new(true, DEFAULT_DEBOUNCE_WINDOW);
        let t0 = Instant::now();

        // Held F5 triggers once on rising edge only.
        assert_eq!(
            ctrl.poll_step(t0, false, true, false, &WatchFilter::DEFAULT),
            HotReloadAction::Reload { reason: "F5" }
        );
        assert_eq!(
            ctrl.poll_step(t0, false, true, false, &WatchFilter::DEFAULT),
            HotReloadAction::None
        );
        assert_eq!(
            ctrl.poll_step(t0, false, false, false, &WatchFilter::DEFAULT),
            HotReloadAction::None
        );

        // Mature change while overlay is open is retained until overlay closes.
        ctrl.record_relevant_change(t0);
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(200),
                true,
                false,
                false,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::None
        );
        assert!(ctrl.has_pending_change());
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(220),
                false,
                false,
                false,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::Reload {
                reason: "Auto-reload"
            }
        );
        assert!(!ctrl.has_pending_change());
        assert_eq!(ctrl.record_reload_success(), 1);

        // F6 toggles auto-reload off and suppresses pending auto-reload.
        ctrl.record_relevant_change(t0 + Duration::from_millis(300));
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(310),
                false,
                false,
                true,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::ToggleAutoReload { enabled: false }
        );
        assert!(!ctrl.is_auto_reload());
        assert!(!ctrl.has_pending_change());

        // Holding F6 while an overlay opens and closes must NOT synthesize a second toggle.
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(320),
                true,
                false,
                true,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::None
        );
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(330),
                false,
                false,
                true,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::None
        );
        // Release both keys, then press F5 and F6 simultaneously: F6 wins.
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(340),
                false,
                false,
                false,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::None
        );
        assert_eq!(
            ctrl.poll_step(
                t0 + Duration::from_millis(350),
                false,
                true,
                true,
                &WatchFilter::DEFAULT
            ),
            HotReloadAction::ToggleAutoReload { enabled: true }
        );
    }

    #[test]
    fn disabled_controller_is_a_noop() {
        let mut ctrl = HotReloadController::default();
        let t0 = Instant::now();
        ctrl.record_relevant_change(t0);
        assert!(!ctrl.has_pending_change());
        assert_eq!(
            ctrl.poll_step(t0, false, true, true, &WatchFilter::DEFAULT),
            HotReloadAction::None
        );
    }
}
