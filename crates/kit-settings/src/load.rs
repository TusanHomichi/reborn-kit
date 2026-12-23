//! Loading never writes. A file this build cannot use is either moved
//! aside intact (damaged) or left untouched with saving locked (newer
//! version, unreadable, older than the oldest migration, or a migration
//! with incomplete pack discovery).
//!
//! Defaults include the list built by [`GameSettings::INITIAL_MODS`] when
//! a game supplies it. With incomplete discovery, that list is temporary.
//! An existing lock keeps its original reason.
//!
//! | File | Settings used | Persistence | Notice |
//! |---|---|---|---|
//! | missing | defaults | writable | none |
//! | missing, temporary initial list | defaults | locked | `Locked` |
//! | current | the file | writable | none |
//! | older, migratable | migrated | writable, original kept on first save | `Migrated` |
//! | migration with incomplete discovery | migrated, or defaults if a step failed | locked | `Locked` |
//! | newer, readable in part | what this build understands | locked | `Locked`, `NewerReadInPart` |
//! | newer, unreadable as this layout | defaults | locked | `Locked` |
//! | older than the oldest migration | defaults | locked | `Locked` |
//! | unreadable (I/O) | defaults | locked | `Locked` |
//! | not UTF-8, not JSON, no version, wrong layout | defaults | writable, file kept as `.damaged` | `Damaged` |
//! | damaged, temporary initial list | defaults | locked, file kept as `.damaged` | `Locked`, `Damaged` |
//! | damaged, and the move aside failed | defaults | locked | `Locked` |

use crate::file::{SettingsFile, move_to_backup, resolve_target};
use crate::migrate::{MigrationError, MigrationInput, RunError};
use crate::{GameSettings, Settings, VERSION_KEY};
use kit_diag::{DecodeError, FileId, JsonKind, JsonNode, JsonPointer, SyntaxError, decode_lenient};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Why a file was moved aside.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Damage {
    /// Not UTF-8 (after an optional byte-order mark).
    NotUtf8,
    /// Not JSON, or a member repeated.
    Syntax(SyntaxError),
    /// No usable version number.
    Version {
        /// Where the version was expected.
        pointer: JsonPointer,
    },
    /// Does not match its version's layout.
    Layout(DecodeError),
    /// Matches its layout but cannot be migrated.
    Migration(MigrationError),
}

/// Why saving is locked this session.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum LockReason {
    /// A game needs the installed packs to build its first mod list.
    IncompleteDefaults {
        /// Why the pack scan was incomplete.
        reason: String,
    },
    /// A migration ran without all the packs it might need.
    IncompleteContext {
        /// Why the pack scan was incomplete.
        reason: String,
        /// The step that refused the provisional input, if any.
        error: Option<MigrationError>,
    },
    /// Written by a newer build; the parts this build knows were read.
    Newer {
        /// Version found.
        found: u32,
        /// Newest this build writes.
        supported: u32,
    },
    /// Written by a newer build in a layout this build cannot read at all.
    NewerUnparseable {
        /// Version found.
        found: u32,
        /// Newest this build writes.
        supported: u32,
        /// Why the current layout does not fit.
        error: DecodeError,
    },
    /// Older than the oldest supported migration.
    TooOld {
        /// Version found.
        found: u32,
        /// Oldest this build reads.
        oldest: u32,
    },
    /// The file could not be read.
    Unreadable(io::ErrorKind),
    /// A damaged file could not be moved aside.
    BackupFailed {
        /// Why it was damaged.
        damage: Damage,
        /// The move error.
        error: io::ErrorKind,
    },
    /// Saving was explicitly disabled by the host for this session (for
    /// example an in-memory session or a host-level boot guard).
    Session {
        /// Human-readable reason shown in status notes.
        reason: String,
    },
}

impl std::fmt::Display for LockReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompleteDefaults { reason } => {
                write!(
                    f,
                    "the initial mod list needs a complete pack scan ({reason})"
                )
            }
            Self::IncompleteContext { reason, error } => {
                write!(
                    f,
                    "settings migration needs a complete pack scan ({reason})"
                )?;
                if error.is_some() {
                    f.write_str(", using defaults for this session")?;
                }
                Ok(())
            }
            Self::Newer { found, supported } => write!(
                f,
                "settings were written by a newer version ({found}, this build writes {supported})"
            ),
            Self::NewerUnparseable {
                found, supported, ..
            } => write!(
                f,
                "settings were written by a newer version ({found}, this build writes {supported}) in a layout this build cannot read"
            ),
            Self::TooOld { found, oldest } => write!(
                f,
                "settings version {found} is older than this build reads ({oldest})"
            ),
            Self::Unreadable(kind) => write!(f, "settings could not be read ({kind})"),
            Self::BackupFailed { error, .. } => {
                write!(f, "damaged settings could not be moved aside ({error})")
            }
            Self::Session { reason } => f.write_str(reason),
        }
    }
}

/// Something the player should be told after loading.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Notice {
    /// A damaged file was kept as `kept_as`; defaults are in use.
    Damaged {
        /// Why.
        damage: Damage,
        /// Backup path.
        kept_as: PathBuf,
    },
    /// Saving is locked; the file stays as it is.
    Locked(Arc<LockReason>),
    /// A newer file was read as far as this build understands it.
    NewerReadInPart {
        /// Keys this build ignored.
        ignored: Vec<JsonPointer>,
    },
    /// A legacy file was migrated in memory (written on the first save,
    /// after keeping the original as `settings.json.v<from>.bak`).
    Migrated {
        /// Version read.
        from: u32,
        /// Version it will be saved as.
        to: u32,
        /// Keys the legacy layout carried that no longer exist.
        dropped: Vec<JsonPointer>,
    },
}

impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Damaged { kept_as, .. } => write!(
                f,
                "settings were damaged; they were kept as {} and defaults are in use",
                kept_as.display()
            ),
            Self::Locked(reason) => write!(f, "{reason}; changes this session will not be saved"),
            Self::NewerReadInPart { ignored } => write!(
                f,
                "{} setting(s) from the newer version were ignored",
                ignored.len()
            ),
            Self::Migrated { from, to, .. } => write!(
                f,
                "settings were upgraded from version {from} to {to}; the original is kept on the first save"
            ),
        }
    }
}

/// Whether this session may write the file.
#[derive(Debug)]
pub enum Persistence {
    /// Saving works through this handle.
    Writable(SettingsFile),
    /// The file must stay untouched; changes live in memory only.
    Locked(Arc<LockReason>),
}

/// The result of [`load`].
#[derive(Debug)]
pub struct Loaded<G> {
    /// Settings to use.
    pub settings: Settings<G>,
    /// Whether `settings` came from the file (not defaults).
    pub from_file: bool,
    /// Whether and how the session may save.
    pub persistence: Persistence,
    /// What to tell the player.
    pub notices: Vec<Notice>,
}

enum Probe {
    Version(u32),
    Damaged(Damage),
}

fn probe<G: GameSettings>(root: &JsonNode) -> Probe {
    let Some(members) = root.as_object() else {
        return Probe::Damaged(Damage::Version {
            pointer: JsonPointer::root(),
        });
    };
    let key = [Some(VERSION_KEY), G::LEGACY_VERSION_KEY]
        .into_iter()
        .flatten()
        .find(|k| members.iter().any(|m| m.key == *k));
    let Some(key) = key else {
        return G::MISSING_VERSION.map_or_else(
            || {
                Probe::Damaged(Damage::Version {
                    pointer: JsonPointer::root().child(VERSION_KEY),
                })
            },
            Probe::Version,
        );
    };
    let version = root.get(key).and_then(|node| match &node.kind {
        JsonKind::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        _ => None,
    });
    version.map_or_else(
        || {
            Probe::Damaged(Damage::Version {
                pointer: JsonPointer::root().child(key),
            })
        },
        Probe::Version,
    )
}

/// Loads `path`, never discarding or rewriting a file it cannot use.
/// Pass the [`crate::MigrationContext`] by reference for a complete scan or
/// mark it [incomplete](crate::MigrationContext::incomplete) to keep any
/// migration or pack-dependent defaults provisional until the next successful scan.
#[must_use]
pub fn load<'a, G: GameSettings>(path: &Path, cx: impl Into<MigrationInput<'a>>) -> Loaded<G> {
    let input = cx.into();
    let mut loaded = load_file::<G>(path, &input);
    if !loaded.from_file
        && let Some(initial_mods) = G::INITIAL_MODS
    {
        loaded.settings.mods = initial_mods(input.context);
        if matches!(loaded.persistence, Persistence::Writable(_))
            && let Some(reason) = input.incomplete
        {
            loaded.persistence = lock(
                LockReason::IncompleteDefaults { reason },
                &mut loaded.notices,
            );
        }
    }
    loaded
}

fn load_file<G: GameSettings>(path: &Path, input: &MigrationInput<'_>) -> Loaded<G> {
    let chain = G::migrations();
    let writable = |backup: Option<u32>| Persistence::Writable(SettingsFile::new(path, backup));
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Loaded {
                settings: Settings::default(),
                from_file: false,
                persistence: writable(None),
                notices: Vec::new(),
            };
        }
        Err(e) => return locked(LockReason::Unreadable(e.kind()), None, Vec::new()),
    };
    // Editors on some platforms write a byte-order mark; invalid UTF-8 is
    // damage, not a reason to lock.
    let Ok(text) = std::str::from_utf8(kit_diag::strip_bom(&bytes)) else {
        return damaged(path, Damage::NotUtf8);
    };
    let root = match kit_diag::parse(FileId::SYNTHETIC, text) {
        Ok(root) => root,
        Err(e) => return damaged(path, Damage::Syntax(e)),
    };
    let version = match probe::<G>(&root) {
        Probe::Version(v) => v,
        Probe::Damaged(d) => return damaged(path, d),
    };
    let current = chain.current();
    if version > current {
        return match decode_lenient::<Settings<G>>(&root) {
            Ok((settings, ignored)) => locked(
                LockReason::Newer {
                    found: version,
                    supported: current,
                },
                Some(settings),
                vec![Notice::NewerReadInPart { ignored }],
            ),
            Err(error) => locked(
                LockReason::NewerUnparseable {
                    found: version,
                    supported: current,
                    error,
                },
                None,
                Vec::new(),
            ),
        };
    }
    match chain.run(version, &root, input.context) {
        Ok((settings, dropped)) => {
            let migrated = version < current;
            if migrated && let Some(reason) = &input.incomplete {
                return locked(
                    LockReason::IncompleteContext {
                        reason: reason.clone(),
                        error: None,
                    },
                    Some(settings.at_current()),
                    Vec::new(),
                );
            }
            Loaded {
                settings: settings.at_current(),
                from_file: true,
                persistence: writable(migrated.then_some(version)),
                notices: if migrated {
                    vec![Notice::Migrated {
                        from: version,
                        to: current,
                        dropped,
                    }]
                } else {
                    Vec::new()
                },
            }
        }
        Err(RunError::Decode(e)) => damaged(path, Damage::Layout(e)),
        // A missing pack can make a step reject a valid file. Keep the
        // original in place for a retry instead of declaring it damaged.
        Err(RunError::Migration(e)) => match &input.incomplete {
            Some(reason) => locked(
                LockReason::IncompleteContext {
                    reason: reason.clone(),
                    error: Some(e),
                },
                None,
                Vec::new(),
            ),
            None => match &e {
                // Even a scan that opened every directory can miss a
                // required pack, for example on a disconnected drive.
                MigrationError::UnresolvedPack { pointer } => locked(
                    LockReason::IncompleteContext {
                        reason: format!("missing pack at {pointer}"),
                        error: Some(e),
                    },
                    None,
                    Vec::new(),
                ),
                MigrationError::Invalid { .. } => damaged(path, Damage::Migration(e)),
            },
        },
        Err(RunError::TooOld { found, oldest }) => {
            locked(LockReason::TooOld { found, oldest }, None, Vec::new())
        }
        Err(RunError::TooNew { found, newest }) => locked(
            LockReason::Newer {
                found,
                supported: newest,
            },
            None,
            Vec::new(),
        ),
    }
}

fn lock(reason: LockReason, notices: &mut Vec<Notice>) -> Persistence {
    let reason = Arc::new(reason);
    notices.insert(0, Notice::Locked(reason.clone()));
    Persistence::Locked(reason)
}

fn locked<G: GameSettings>(
    reason: LockReason,
    settings: Option<Settings<G>>,
    mut notices: Vec<Notice>,
) -> Loaded<G> {
    Loaded {
        from_file: settings.is_some(),
        settings: settings.unwrap_or_default(),
        persistence: lock(reason, &mut notices),
        notices,
    }
}

/// Moves the damaged file aside: the file a symlink at `path` points to,
/// not the link, so the next save writes through the link again.
fn damaged<G: GameSettings>(path: &Path, damage: Damage) -> Loaded<G> {
    match resolve_target(path).and_then(|target| move_to_backup(&target)) {
        Ok(kept_as) => Loaded {
            settings: Settings::default(),
            from_file: false,
            persistence: Persistence::Writable(SettingsFile::new(path, None)),
            notices: vec![Notice::Damaged { damage, kept_as }],
        },
        Err(error) => locked(
            LockReason::BackupFailed {
                damage,
                error: error.kind(),
            },
            None,
            Vec::new(),
        ),
    }
}
