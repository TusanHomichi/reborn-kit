//! Bevy-free filesystem directory watcher built on [`notify`] and [`kit_watch`].
//!
//! Each engine keeps its own activation gates, debouncing, hotkeys, and reload
//! execution. This crate owns only mutating event-kind classification,
//! root-relative relevance filtering, canonical root synchronization, and
//! non-blocking event draining.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod controller;
mod debounce;

use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, mpsc};

pub use controller::{DEFAULT_DEBOUNCE_WINDOW, HotReloadAction, HotReloadController};
pub use debounce::{DebouncePoll, DebouncedDirWatcher};
pub use kit_watch::WatchFilter;
use notify::event::ModifyKind;
pub use notify::{Event, EventKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher, recommended_watcher};

/// Returns `true` for filesystem event kinds that can mutate content on disk.
#[must_use]
pub fn is_mutating_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Any
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
    )
}

/// Returns `true` when `event` has a mutating kind and carries either no paths
/// or at least one path not ignored by `filter` relative to `roots`.
#[must_use]
pub fn is_relevant_event(roots: &[PathBuf], filter: &WatchFilter<'_>, event: &Event) -> bool {
    is_mutating_event_kind(&event.kind) && filter.has_relevant_paths_under(roots, &event.paths)
}

/// Result of draining queued filesystem events from [`DirWatcher`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DrainOutcome {
    /// Whether at least one relevant mutating event was observed.
    pub changed: bool,
    /// Non-fatal errors reported by the underlying watcher channel.
    pub errors: Vec<String>,
}

/// Event-driven recursive directory watcher filtering events via [`WatchFilter`].
#[derive(Default)]
pub struct DirWatcher {
    watched_roots: Vec<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    rx: Option<Mutex<mpsc::Receiver<notify::Result<Event>>>>,
}

impl DirWatcher {
    /// Creates an inactive watcher with no registered roots.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` once an underlying OS watcher has been initialized.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.watcher.is_some()
    }

    /// Returns the canonical roots currently registered with the watcher.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        &self.watched_roots
    }

    /// Synchronizes the watcher with `roots`.
    ///
    /// Missing roots (`ErrorKind::NotFound`) are skipped; other canonicalize or
    /// watch errors are collected and returned in `Err`. When an OS watcher is
    /// already active and the canonical root list is unchanged with no
    /// canonicalize errors, this returns `Ok(())` without recreating it.
    ///
    /// # Errors
    ///
    /// Returns all canonicalization, watcher creation, or watch registration
    /// errors encountered during synchronization.
    pub fn sync_roots(&mut self, roots: &[PathBuf]) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        let canonical_roots: Vec<PathBuf> = roots
            .iter()
            .filter_map(|root| match root.canonicalize() {
                Ok(path) => Some(path),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => {
                    errors.push(format!("'{}': {err}", root.display()));
                    None
                }
            })
            .collect();

        if self.watcher.is_some() && self.watched_roots == canonical_roots && errors.is_empty() {
            return Ok(());
        }

        let (tx, rx) = mpsc::channel();
        let mut watcher = match recommended_watcher(move |res| {
            let _ = tx.send(res);
        }) {
            Ok(w) => w,
            Err(err) => {
                errors.push(format!("failed to create filesystem watcher: {err}"));
                return Err(errors);
            }
        };

        let mut watched_roots = Vec::with_capacity(canonical_roots.len());
        for root in canonical_roots {
            match watcher.watch(&root, RecursiveMode::Recursive) {
                Ok(()) => watched_roots.push(root),
                Err(err) => errors.push(format!("'{}': {err}", root.display())),
            }
        }

        self.watched_roots = watched_roots;
        self.watcher = Some(watcher);
        self.rx = Some(Mutex::new(rx));

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Non-blockingly drains queued events and reports whether any relevant
    /// mutation occurred alongside any non-fatal watcher errors.
    #[must_use]
    pub fn drain_relevant(&self, filter: &WatchFilter<'_>) -> DrainOutcome {
        let mut outcome = DrainOutcome::default();
        let Some(rx_lock) = self.rx.as_ref() else {
            return outcome;
        };
        let Ok(rx) = rx_lock.lock() else {
            outcome
                .errors
                .push("watcher event channel lock poisoned".to_string());
            return outcome;
        };
        while let Ok(item) = rx.try_recv() {
            match item {
                Ok(event) => {
                    if is_relevant_event(&self.watched_roots, filter, &event) {
                        outcome.changed = true;
                    }
                }
                Err(err) => outcome.errors.push(format!("watcher event error: {err}")),
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use notify::event::{
        AccessKind, AccessMode, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode,
    };

    use super::*;

    #[test]
    fn classifies_mutating_and_non_mutating_event_kinds() {
        assert!(is_mutating_event_kind(&EventKind::Create(CreateKind::File)));
        assert!(is_mutating_event_kind(&EventKind::Remove(RemoveKind::File)));
        assert!(is_mutating_event_kind(&EventKind::Any));
        assert!(is_mutating_event_kind(&EventKind::Modify(
            ModifyKind::Data(DataChange::Content)
        )));
        assert!(is_mutating_event_kind(&EventKind::Modify(
            ModifyKind::Name(RenameMode::Both)
        )));
        assert!(is_mutating_event_kind(&EventKind::Modify(ModifyKind::Any)));

        assert!(!is_mutating_event_kind(&EventKind::Access(
            AccessKind::Open(AccessMode::Read)
        )));
        assert!(!is_mutating_event_kind(&EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::AccessTime)
        )));
        assert!(!is_mutating_event_kind(&EventKind::Other));
    }

    #[test]
    fn filters_relevant_events_with_root_relative_rules() {
        let filter = WatchFilter::new().with_ignored_filenames(&["profile.json"]);

        let access = Event::new(EventKind::Access(AccessKind::Any))
            .add_path(PathBuf::from("pack/data.json"));
        assert!(!is_relevant_event(&[], &filter, &access));

        let meta = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
            .add_path(PathBuf::from("pack/data.json"));
        assert!(!is_relevant_event(&[], &filter, &meta));

        let swap = Event::new(EventKind::Create(CreateKind::File))
            .add_path(PathBuf::from("pack/data.json.swp"));
        assert!(!is_relevant_event(&[], &filter, &swap));

        let extra_ignored = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(PathBuf::from("pack/profile.json"));
        assert!(!is_relevant_event(&[], &filter, &extra_ignored));

        // Root inside `target/` must still treat pack files as relevant.
        let root = PathBuf::from("/workspace/target/pack");
        let under_target = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(root.join("maps/room.json"));
        assert!(!is_relevant_event(&[], &filter, &under_target));
        assert!(is_relevant_event(
            std::slice::from_ref(&root),
            &filter,
            &under_target
        ));

        let nested_ignored = Event::new(EventKind::Remove(RemoveKind::File))
            .add_path(root.join("target/cache.json"));
        assert!(!is_relevant_event(
            std::slice::from_ref(&root),
            &filter,
            &nested_ignored
        ));

        // Rename triggers when either side is relevant.
        let rename = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(root.join(".tmp"))
            .add_path(root.join("data/script.json"));
        assert!(is_relevant_event(&[root], &filter, &rename));

        // Pathless Any event triggers a rescan.
        assert!(is_relevant_event(&[], &filter, &Event::new(EventKind::Any)));
    }

    #[test]
    fn sync_roots_skips_missing_canonicalizes_and_reuses_unchanged_watcher() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pack = tmp.path().join("target/pack");
        fs::create_dir_all(&pack).expect("create pack");
        let canonical = pack.canonicalize().expect("canonicalize pack");
        let missing = tmp.path().join("does-not-exist");

        let mut watcher = DirWatcher::new();
        assert!(!watcher.is_active());
        assert!(watcher.watched_roots().is_empty());
        assert_eq!(
            watcher.drain_relevant(&WatchFilter::DEFAULT),
            DrainOutcome::default()
        );

        #[cfg(unix)]
        let requested = {
            let alias = tmp.path().join("alias");
            std::os::unix::fs::symlink(&pack, &alias).expect("symlink");
            alias
        };
        #[cfg(not(unix))]
        let requested = pack.clone();

        watcher
            .sync_roots(&[requested, missing])
            .expect("sync should skip missing roots");
        assert!(watcher.is_active());
        assert_eq!(watcher.watched_roots(), std::slice::from_ref(&canonical));

        // Re-syncing identical canonical roots keeps the existing watcher and channel.
        let (tx, rx) = mpsc::channel();
        watcher.rx = Some(Mutex::new(rx));
        watcher
            .sync_roots(std::slice::from_ref(&pack))
            .expect("no-op resync");
        tx.send(Ok(Event::new(EventKind::Any)))
            .expect("send on preserved channel");
        assert_eq!(
            watcher.drain_relevant(&WatchFilter::DEFAULT),
            DrainOutcome {
                changed: true,
                errors: Vec::new(),
            }
        );

        // A queued watcher error is surfaced via DrainOutcome::errors.
        tx.send(Err(notify::Error::generic("synthetic error")))
            .expect("send error");
        let outcome = watcher.drain_relevant(&WatchFilter::DEFAULT);
        assert!(!outcome.changed);
        assert_eq!(outcome.errors.len(), 1);
        assert!(outcome.errors[0].contains("synthetic error"));
    }

    #[test]
    fn sync_roots_reports_partial_error_while_keeping_valid_roots() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let valid = tmp.path().join("valid");
        fs::create_dir_all(&valid).expect("create valid");
        let valid_canonical = valid.canonicalize().expect("canonicalize valid");

        let mut watcher = DirWatcher::new();
        // A path with an interior NUL byte fails canonicalize with InvalidInput (not NotFound).
        let bad = PathBuf::from("bad\0root");
        let err = watcher
            .sync_roots(&[valid, bad])
            .expect_err("invalid root must report error");
        assert_eq!(err.len(), 1);
        assert!(watcher.is_active());
        assert_eq!(
            watcher.watched_roots(),
            std::slice::from_ref(&valid_canonical)
        );
    }

    #[test]
    fn drain_relevant_filters_ignored_events_under_watched_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("target/pack");
        fs::create_dir_all(&root).expect("create pack root");

        let mut watcher = DirWatcher::new();
        watcher
            .sync_roots(std::slice::from_ref(&root))
            .expect("sync pack root");
        let canonical = watcher.watched_roots()[0].clone();

        // Replace the live OS channel so filtering assertions stay deterministic
        // and immune to delayed watcher setup events (e.g. macOS FSEvents).
        let (tx, rx) = mpsc::channel();
        watcher.rx = Some(Mutex::new(rx));

        let filter = WatchFilter::new().with_ignored_filenames(&["ignored_meta.json"]);

        let ignored_events = [
            Event::new(EventKind::Create(CreateKind::File)).add_path(canonical.join("draft.tmp")),
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                .add_path(canonical.join("ignored_meta.json")),
            Event::new(EventKind::Create(CreateKind::File))
                .add_path(canonical.join("target/build.json")),
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                .add_path(canonical.join(".git/HEAD")),
            Event::new(EventKind::Access(AccessKind::Open(AccessMode::Read)))
                .add_path(canonical.join("data.json")),
            Event::new(EventKind::Modify(ModifyKind::Metadata(
                MetadataKind::WriteTime,
            )))
            .add_path(canonical.join("data.json")),
        ];
        for event in ignored_events {
            tx.send(Ok(event)).expect("send ignored event");
        }
        assert_eq!(
            watcher.drain_relevant(&filter),
            DrainOutcome {
                changed: false,
                errors: Vec::new(),
            }
        );

        tx.send(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(canonical.join("data.json"))))
            .expect("send data write");
        assert_eq!(
            watcher.drain_relevant(&filter),
            DrainOutcome {
                changed: true,
                errors: Vec::new(),
            }
        );

        tx.send(Ok(Event::new(EventKind::Modify(ModifyKind::Name(
            RenameMode::Both,
        )))
        .add_path(canonical.join("data.json"))
        .add_path(canonical.join(".tmp"))))
            .expect("send rename event");
        assert_eq!(
            watcher.drain_relevant(&filter),
            DrainOutcome {
                changed: true,
                errors: Vec::new(),
            }
        );
    }

    #[test]
    fn detects_real_file_changes_through_os_watcher() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("target/pack");
        fs::create_dir_all(&root).expect("create pack root");

        let mut watcher = DirWatcher::new();
        watcher
            .sync_roots(std::slice::from_ref(&root))
            .expect("sync pack root");

        let filter = WatchFilter::new().with_ignored_filenames(&["ignored_meta.json"]);

        // Real write inside `target/pack` must be detected via drain_relevant.
        fs::write(root.join("data.json"), "{\"ok\":true}").expect("write data");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_change = false;
        while Instant::now() < deadline {
            let outcome = watcher.drain_relevant(&filter);
            assert!(
                outcome.errors.is_empty(),
                "unexpected watcher errors: {:?}",
                outcome.errors
            );
            if outcome.changed {
                saw_change = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_change, "expected real file change to be reported");
    }
}
