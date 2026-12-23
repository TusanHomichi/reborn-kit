//! The live settings of a session, with saving checked at compile time.
//!
//! A [`SettingsStore<G, Writable>`] can save; a
//! [`SettingsStore<G, Locked>`] has no `save` method at all, so code that
//! holds a locked store cannot write the file by mistake:
//!
//! ```compile_fail,E0599
//! use kit_settings::{Chain, GameSettings, Locked, Settings, SettingsStore};
//! use kit_diag::DecodeMode;
//!
//! #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
//! struct Game;
//!
//! impl GameSettings for Game {
//!     fn migrations() -> Chain<Settings<Self>> {
//!         Chain::start(1, DecodeMode::Strict)
//!     }
//! }
//!
//! fn write_anyway(store: &mut SettingsStore<Game, Locked>) {
//!     store.save();
//! }
//! ```
//!
//! The same code with a writable store compiles:
//!
//! ```
//! use kit_settings::{Chain, GameSettings, SaveOutcome, Settings, SettingsStore, Writable};
//! use kit_diag::DecodeMode;
//!
//! #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
//! struct Game;
//!
//! impl GameSettings for Game {
//!     fn migrations() -> Chain<Settings<Self>> {
//!         Chain::start(1, DecodeMode::Strict)
//!     }
//! }
//!
//! fn write(store: &mut SettingsStore<Game, Writable>) -> SaveOutcome {
//!     store.save()
//! }
//! ```
//!
//! [`Store`] holds either state for code that decides at run time;
//! [`Store::save_if_dirty`] then reports [`SaveOutcome::Locked`] instead of
//! writing.

use crate::file::{SaveError, SaveWarning, SettingsFile};
use crate::load::{LockReason, Notice, Persistence, load};
use crate::migrate::MigrationInput;
use crate::{GameSettings, Settings};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Typestate: the file may be written.
#[derive(Debug)]
pub struct Writable(SettingsFile);

/// Typestate: the file must stay untouched this session.
#[derive(Debug, Clone)]
pub struct Locked(Arc<LockReason>);

/// What a save attempt did.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SaveOutcome {
    /// Nothing had changed.
    Clean,
    /// The file was written.
    Saved,
    /// The file was written, but could not be confirmed durable (see
    /// [`SaveWarning`]); the changes count as saved.
    SavedWithWarning(Arc<SaveWarning>),
    /// Saving is locked this session; changes stay in memory.
    Locked(Arc<LockReason>),
    /// The write failed; the previous file is intact and changes stay
    /// pending.
    Failed(Arc<SaveError>),
}

/// Live settings plus what the player was told and the last save failure.
#[derive(Debug)]
pub struct SettingsStore<G, S> {
    settings: Settings<G>,
    path: PathBuf,
    dirty: bool,
    from_file: bool,
    notices: Vec<Notice>,
    last_save_error: Option<Arc<SaveError>>,
    state: S,
}

impl<G: GameSettings, S> SettingsStore<G, S> {
    /// The settings in use.
    #[must_use]
    pub fn settings(&self) -> &Settings<G> {
        &self.settings
    }

    /// Changes the settings in memory and marks them for saving.
    pub fn edit(&mut self, f: impl FnOnce(&mut Settings<G>)) {
        f(&mut self.settings);
        self.dirty = true;
    }

    /// Whether there are unsaved changes.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Whether the settings came from the file (not defaults).
    #[must_use]
    pub fn from_file(&self) -> bool {
        self.from_file
    }

    /// The settings file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Everything the load had to say.
    #[must_use]
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// The load notices as one line for the player, if there are any.
    #[must_use]
    pub fn load_notice(&self) -> Option<String> {
        (!self.notices.is_empty()).then(|| {
            self.notices
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    /// Why the last save failed, until a save succeeds.
    #[must_use]
    pub fn last_save_error(&self) -> Option<&SaveError> {
        self.last_save_error.as_deref()
    }
}

impl<G: GameSettings> SettingsStore<G, Writable> {
    /// Writes the settings now.
    pub fn save(&mut self) -> SaveOutcome {
        match self.state.0.save(&self.settings) {
            Ok(warning) => {
                self.dirty = false;
                self.last_save_error = None;
                warning.map_or(SaveOutcome::Saved, |w| {
                    SaveOutcome::SavedWithWarning(Arc::new(w))
                })
            }
            Err(e) => {
                let e = Arc::new(e);
                self.last_save_error = Some(Arc::clone(&e));
                SaveOutcome::Failed(e)
            }
        }
    }

    /// Writes the settings if they changed.
    pub fn save_if_dirty(&mut self) -> SaveOutcome {
        if self.dirty {
            self.save()
        } else {
            SaveOutcome::Clean
        }
    }

    /// A note for the settings screen while the last save failed.
    #[must_use]
    pub fn status_note(&self) -> Option<String> {
        self.last_save_error
            .as_ref()
            .map(|e| format!("{e}; changes are kept in memory and will be retried"))
    }
}

impl<G: GameSettings> SettingsStore<G, Locked> {
    /// Why saving is locked.
    #[must_use]
    pub fn reason(&self) -> &LockReason {
        &self.state.0
    }

    /// The standing note for the settings screen.
    #[must_use]
    pub fn status_note(&self) -> Option<String> {
        Some(format!(
            "{}; changes this session will not be saved",
            self.state.0
        ))
    }
}

/// A store in whichever state the load found.
#[derive(Debug)]
pub enum Store<G> {
    /// Saving works.
    Writable(SettingsStore<G, Writable>),
    /// Saving is locked.
    Locked(SettingsStore<G, Locked>),
}

impl<G: GameSettings> Store<G> {
    /// Loads `path` (see [`crate::load`]).
    #[must_use]
    pub fn open<'a>(path: &Path, cx: impl Into<MigrationInput<'a>>) -> Self {
        let loaded = load::<G>(path, cx);
        fn store<G, S>(
            settings: Settings<G>,
            path: &Path,
            from_file: bool,
            notices: Vec<Notice>,
            state: S,
        ) -> SettingsStore<G, S> {
            SettingsStore {
                settings,
                path: path.to_path_buf(),
                dirty: false,
                from_file,
                notices,
                last_save_error: None,
                state,
            }
        }
        let (settings, from_file, notices) = (loaded.settings, loaded.from_file, loaded.notices);
        match loaded.persistence {
            Persistence::Writable(file) => {
                Self::Writable(store(settings, path, from_file, notices, Writable(file)))
            }
            Persistence::Locked(reason) => {
                Self::Locked(store(settings, path, from_file, notices, Locked(reason)))
            }
        }
    }

    /// Creates a session-only in-memory store with saving locked from the
    /// start (never reads or writes disk).
    #[must_use]
    pub fn in_memory(settings: Settings<G>, reason: impl Into<String>) -> Self {
        let lock = Arc::new(LockReason::Session {
            reason: reason.into(),
        });
        Self::Locked(SettingsStore {
            settings,
            path: PathBuf::new(),
            dirty: false,
            from_file: false,
            notices: Vec::new(),
            last_save_error: None,
            state: Locked(lock),
        })
    }

    /// Transitions a [`Self::Writable`] store into [`Self::Locked`] for the
    /// remainder of the session, preserving settings, dirty flag, path, and
    /// notices. If already locked, keeps the original lock reason so an
    /// earlier guard is never weakened.
    pub fn lock(&mut self, reason: LockReason) {
        let Self::Writable(_) = self else {
            return;
        };
        let lock = Arc::new(reason);
        // Replace temporarily with a dummy locked store to move fields out safely.
        let placeholder = Self::Locked(SettingsStore {
            settings: Settings::default(),
            path: PathBuf::new(),
            dirty: false,
            from_file: false,
            notices: Vec::new(),
            last_save_error: None,
            state: Locked(Arc::clone(&lock)),
        });
        let prev = std::mem::replace(self, placeholder);
        if let Self::Writable(s) = prev {
            *self = Self::Locked(SettingsStore {
                settings: s.settings,
                path: s.path,
                dirty: s.dirty,
                from_file: s.from_file,
                notices: s.notices,
                last_save_error: s.last_save_error,
                state: Locked(lock),
            });
        }
    }

    /// Whether saving is currently locked.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        matches!(self, Self::Locked(_))
    }

    /// Whether there are unsaved changes in memory.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        match self {
            Self::Writable(s) => s.is_dirty(),
            Self::Locked(s) => s.is_dirty(),
        }
    }

    /// The settings in use.
    #[must_use]
    pub fn settings(&self) -> &Settings<G> {
        match self {
            Self::Writable(s) => s.settings(),
            Self::Locked(s) => s.settings(),
        }
    }

    /// Changes the settings in memory and marks them for saving.
    pub fn edit(&mut self, f: impl FnOnce(&mut Settings<G>)) {
        match self {
            Self::Writable(s) => s.edit(f),
            Self::Locked(s) => s.edit(f),
        }
    }

    /// Writes the settings if they changed and the file is writable.
    pub fn save_if_dirty(&mut self) -> SaveOutcome {
        match self {
            Self::Writable(s) => s.save_if_dirty(),
            Self::Locked(s) if s.is_dirty() => SaveOutcome::Locked(Arc::clone(&s.state.0)),
            Self::Locked(_) => SaveOutcome::Clean,
        }
    }

    /// The load notices as one line for the player, if there are any.
    #[must_use]
    pub fn load_notice(&self) -> Option<String> {
        match self {
            Self::Writable(s) => s.load_notice(),
            Self::Locked(s) => s.load_notice(),
        }
    }

    /// Why the last save failed, until a save succeeds.
    #[must_use]
    pub fn last_save_error(&self) -> Option<&SaveError> {
        match self {
            Self::Writable(s) => s.last_save_error(),
            Self::Locked(s) => s.last_save_error(),
        }
    }

    /// A note for the settings screen: why saving is locked, or why the
    /// last save failed.
    #[must_use]
    pub fn status_note(&self) -> Option<String> {
        match self {
            Self::Writable(s) => s.status_note(),
            Self::Locked(s) => s.status_note(),
        }
    }
}

/// Sends the load notice, if any, to `sink` (a log, a toast, stderr) and
/// returns whether there was one.
pub fn emit_load_notice<G: GameSettings>(store: &Store<G>, sink: &mut dyn FnMut(&str)) -> bool {
    match store.load_notice() {
        Some(notice) => {
            sink(&notice);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Chain;
    use kit_diag::DecodeMode;

    #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
    struct Tiny {
        #[serde(default)]
        level: u8,
    }

    impl GameSettings for Tiny {
        fn migrations() -> Chain<Settings<Self>> {
            Chain::start(1, DecodeMode::Strict)
        }
    }

    #[test]
    fn a_save_whose_directory_sync_fails_still_counts_as_saved() {
        let d = tempfile::tempdir().expect("tempdir");
        let path = d.path().join("settings.json");
        let Store::Writable(mut store) =
            Store::<Tiny>::open(&path, &crate::MigrationContext::default())
        else {
            panic!("a missing file is writable");
        };
        store.state.0.sync = |_| Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
        store.edit(|s| s.game.level = 3);
        let outcome = store.save_if_dirty();
        assert!(
            matches!(
                &outcome,
                SaveOutcome::SavedWithWarning(w)
                    if matches!(**w, SaveWarning::DirectoryNotSynced { .. })
            ),
            "{outcome:?}"
        );
        assert!(!store.is_dirty());
        assert!(store.last_save_error().is_none());
        assert!(
            std::fs::read_to_string(&path)
                .expect("read")
                .contains("\"level\": 3")
        );
        assert!(matches!(store.save_if_dirty(), SaveOutcome::Clean));
    }
}
