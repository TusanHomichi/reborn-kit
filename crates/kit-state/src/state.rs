//! Versioned mod state sidecar (`ModStateFile`), quotas, strict parsing, and
//! ordered per-module state migrations.

use crate::key::{StateKey, StateKeyError, validate_state_key};
use kit_diag::{FileId, decode, parse};
use kit_pack::PackId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// Current envelope schema version for [`ModStateFile`].
pub const MOD_STATE_SCHEMA_VERSION: u32 = 1;

/// Maximum module JSON nesting depth that stays readable under `kit-diag`'s
/// 128-container parser limit once wrapped in `root -> modules -> <id> -> state`.
pub const MAX_SAFE_MODULE_JSON_DEPTH: usize = 124;

/// Resource limits enforced when parsing, validating, or saving a paired slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateLimits {
    /// Maximum encoded sidecar JSON byte length.
    pub max_file_bytes: usize,
    /// Optional maximum primary save file byte length (`None` = unbounded).
    pub max_primary_bytes: Option<usize>,
    /// Maximum number of boolean flags.
    pub max_flags: usize,
    /// Maximum number of integer variables.
    pub max_vars: usize,
    /// Maximum number of per-module state entries.
    pub max_modules: usize,
    /// Maximum nesting depth of any module's JSON value (clamped to
    /// [`MAX_SAFE_MODULE_JSON_DEPTH`] so serialized saves always re-parse).
    pub max_json_depth: usize,
}

impl Default for StateLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 1024 * 1024,
            max_primary_bytes: Some(16 * 1024 * 1024),
            max_flags: 16_384,
            max_vars: 16_384,
            max_modules: 256,
            max_json_depth: 32,
        }
    }
}

impl StateLimits {
    /// Effective JSON depth limit, capped at [`MAX_SAFE_MODULE_JSON_DEPTH`] so
    /// written saves never exceed `kit-diag`'s parser limit.
    #[must_use]
    pub const fn effective_json_depth(&self) -> usize {
        if self.max_json_depth > MAX_SAFE_MODULE_JSON_DEPTH {
            MAX_SAFE_MODULE_JSON_DEPTH
        } else {
            self.max_json_depth
        }
    }
}

/// Typed failure reading, validating, migrating, or writing mod state.
#[derive(Debug)]
#[non_exhaustive]
pub enum StateError {
    /// Filesystem I/O failure.
    Io(std::io::Error),
    /// Invalid slot path configuration (traversal, aliasing, reserved name).
    InvalidSlotPaths(String),
    /// Invalid migrator configuration (zero target/step version or duplicate step).
    InvalidMigrator(String),
    /// Strict JSON syntax or schema decode failure.
    Decode(String),
    /// Envelope `schema_version` does not match [`MOD_STATE_SCHEMA_VERSION`].
    UnsupportedVersion {
        /// Version found on disk.
        found: u32,
        /// Expected version.
        expected: u32,
    },
    /// Invalid `<pack_id>:<name>` key.
    InvalidKey {
        /// Offending key text.
        key: String,
        /// Why it is invalid.
        reason: StateKeyError,
    },
    /// Payload exceeded a configured [`StateLimits`] bound.
    LimitExceeded {
        /// Which bound was exceeded.
        limit: &'static str,
        /// Observed value.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// A module state's `schema_version` is newer than the loaded module knows.
    NewerModuleVersion {
        /// Owning pack id.
        pack: PackId,
        /// Version found in save.
        found: u32,
        /// Current version supported by the module.
        supported: u32,
    },
    /// No migration step existed from `from` to `to` for a module's state.
    MissingModuleMigration {
        /// Owning pack id.
        pack: PackId,
        /// Starting version.
        from: u32,
        /// Target version.
        to: u32,
    },
    /// A module state migration callback rejected the payload.
    MigrationFailed {
        /// Owning pack id.
        pack: PackId,
        /// Version being migrated from.
        from: u32,
        /// Failure detail.
        reason: String,
    },
    /// Corrupt, impossible, or tampered write-ahead transaction journal.
    CorruptJournal(String),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "mod state I/O failed: {err}"),
            Self::InvalidSlotPaths(msg) => write!(f, "invalid save slot paths: {msg}"),
            Self::InvalidMigrator(msg) => write!(f, "invalid module migrator: {msg}"),
            Self::Decode(msg) => write!(f, "mod state decode failed: {msg}"),
            Self::UnsupportedVersion { found, expected } => write!(
                f,
                "unsupported mod state schema_version {found} (expected {expected})"
            ),
            Self::InvalidKey { key, reason } => {
                write!(f, "invalid mod state key `{key}`: {reason}")
            }
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "mod state {limit} exceeded ({found} > {max})")
            }
            Self::NewerModuleVersion {
                pack,
                found,
                supported,
            } => write!(
                f,
                "module `{pack}` state version {found} is newer than supported version {supported}"
            ),
            Self::MissingModuleMigration { pack, from, to } => write!(
                f,
                "module `{pack}` has no migration path from state version {from} to {to}"
            ),
            Self::MigrationFailed { pack, from, reason } => write!(
                f,
                "module `{pack}` migration from version {from} failed: {reason}"
            ),
            Self::CorruptJournal(msg) => write!(f, "corrupt save transaction journal: {msg}"),
        }
    }
}

impl std::error::Error for StateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for StateError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Versioned structured state owned by one mod namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleState {
    /// Mod-defined schema version for `state` (must be `>= 1`).
    pub schema_version: u32,
    /// Structured JSON payload owned by this mod.
    pub state: Value,
}

/// On-disk JSON payload for a per-slot mod state sidecar (`slot_N.mod_state.json`).
///
/// When `modules` is empty, the wire format contains only `schema_version`,
/// `flags`, and `vars`, remaining wire-compatible with simple flag/var sidecars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModStateFile {
    /// Envelope version; must equal [`MOD_STATE_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Set mod-namespaced boolean flags (`<pack_id>:<name>` -> `true`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<String, bool>,
    /// Nonzero mod-namespaced signed 64-bit integer counters (`<pack_id>:<name>` -> `i64`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, i64>,
    /// Structured per-module persistent state, keyed by owning [`PackId`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modules: BTreeMap<PackId, ModuleState>,
}

impl Default for ModStateFile {
    fn default() -> Self {
        Self::empty()
    }
}

impl ModStateFile {
    /// Creates an empty [`ModStateFile`] at [`MOD_STATE_SCHEMA_VERSION`].
    #[must_use]
    pub fn empty() -> Self {
        Self {
            schema_version: MOD_STATE_SCHEMA_VERSION,
            flags: BTreeMap::new(),
            vars: BTreeMap::new(),
            modules: BTreeMap::new(),
        }
    }

    /// Constructs and validates a canonical [`ModStateFile`] from flag and var maps.
    /// Validation runs before canonicalization so invalid keys with `false` or
    /// `0` values are refused rather than silently dropped.
    ///
    /// # Errors
    ///
    /// If any key is invalid or exceeds [`StateLimits::default`].
    pub fn from_flags_and_vars(
        flags: BTreeMap<String, bool>,
        vars: BTreeMap<String, i64>,
    ) -> Result<Self, StateError> {
        let mut file = Self {
            schema_version: MOD_STATE_SCHEMA_VERSION,
            flags,
            vars,
            modules: BTreeMap::new(),
        };
        file.validate(&StateLimits::default())?;
        file.canonicalize();
        Ok(file)
    }

    /// Drops default-valued entries (`false` flags and `0` vars) so serialized
    /// sidecars stay compact and canonical.
    pub fn canonicalize(&mut self) {
        self.flags.retain(|_, v| *v);
        self.vars.retain(|_, v| *v != 0);
    }

    /// Whether the sidecar carries no flags, no nonzero variables, and no
    /// per-module state.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.flags.is_empty() && self.vars.is_empty() && self.modules.is_empty()
    }

    /// Reads a flag (`false` if unset).
    #[must_use]
    pub fn flag(&self, key: &StateKey) -> bool {
        self.flags.get(key.as_str()).copied().unwrap_or(false)
    }

    /// Sets or clears a flag (clearing removes the key).
    pub fn set_flag(&mut self, key: &StateKey, value: bool) {
        if value {
            self.flags.insert(key.as_str().to_owned(), true);
        } else {
            self.flags.remove(key.as_str());
        }
    }

    /// Reads a counter variable (`0` if unset).
    #[must_use]
    pub fn var(&self, key: &StateKey) -> i64 {
        self.vars.get(key.as_str()).copied().unwrap_or(0)
    }

    /// Sets a counter variable (`0` removes the key).
    pub fn set_var(&mut self, key: &StateKey, value: i64) {
        if value == 0 {
            self.vars.remove(key.as_str());
        } else {
            self.vars.insert(key.as_str().to_owned(), value);
        }
    }

    /// Adds `delta` to a counter variable using saturating `i64` arithmetic.
    pub fn add_var_saturating(&mut self, key: &StateKey, delta: i64) -> i64 {
        let next = self.var(key).saturating_add(delta);
        self.set_var(key, next);
        next
    }

    /// Reads a module's structured state, if present.
    #[must_use]
    pub fn module(&self, pack: &PackId) -> Option<&ModuleState> {
        self.modules.get(pack)
    }

    /// Inserts or replaces a module's structured state.
    ///
    /// # Errors
    ///
    /// If `schema_version == 0` or `state` exceeds the effective JSON depth
    /// or module count limit.
    pub fn set_module(
        &mut self,
        pack: PackId,
        schema_version: u32,
        state: Value,
        limits: &StateLimits,
    ) -> Result<(), StateError> {
        if schema_version == 0 {
            return Err(StateError::UnsupportedVersion {
                found: 0,
                expected: 1,
            });
        }
        check_json_depth(&state, 0, limits.effective_json_depth())?;
        if !self.modules.contains_key(&pack) && self.modules.len() >= limits.max_modules {
            return Err(StateError::LimitExceeded {
                limit: "module count",
                found: self.modules.len() + 1,
                max: limits.max_modules,
            });
        }
        self.modules.insert(
            pack,
            ModuleState {
                schema_version,
                state,
            },
        );
        Ok(())
    }

    /// Removes a module's structured state.
    pub fn remove_module(&mut self, pack: &PackId) -> Option<ModuleState> {
        self.modules.remove(pack)
    }

    /// Validates `schema_version`, every `<pack_id>:<name>` key, structural
    /// counts/depths, and encoded byte size against `limits`.
    ///
    /// # Errors
    ///
    /// The first schema, key, or quota violation found.
    pub fn validate(&self, limits: &StateLimits) -> Result<(), StateError> {
        self.validate_structure(limits)?;
        let encoded_len =
            serde_json::to_vec_pretty(self).map_err(|err| StateError::Decode(err.to_string()))?;
        let total_len = encoded_len.len() + 1;
        if total_len > limits.max_file_bytes {
            return Err(StateError::LimitExceeded {
                limit: "encoded byte size",
                found: total_len,
                max: limits.max_file_bytes,
            });
        }
        Ok(())
    }

    fn validate_structure(&self, limits: &StateLimits) -> Result<(), StateError> {
        if self.schema_version != MOD_STATE_SCHEMA_VERSION {
            return Err(StateError::UnsupportedVersion {
                found: self.schema_version,
                expected: MOD_STATE_SCHEMA_VERSION,
            });
        }
        if self.flags.len() > limits.max_flags {
            return Err(StateError::LimitExceeded {
                limit: "flag count",
                found: self.flags.len(),
                max: limits.max_flags,
            });
        }
        if self.vars.len() > limits.max_vars {
            return Err(StateError::LimitExceeded {
                limit: "var count",
                found: self.vars.len(),
                max: limits.max_vars,
            });
        }
        if self.modules.len() > limits.max_modules {
            return Err(StateError::LimitExceeded {
                limit: "module count",
                found: self.modules.len(),
                max: limits.max_modules,
            });
        }
        for key in self.flags.keys().chain(self.vars.keys()) {
            validate_state_key(key).map_err(|reason| StateError::InvalidKey {
                key: key.clone(),
                reason,
            })?;
        }
        let max_depth = limits.effective_json_depth();
        for module in self.modules.values() {
            if module.schema_version == 0 {
                return Err(StateError::UnsupportedVersion {
                    found: 0,
                    expected: 1,
                });
            }
            check_json_depth(&module.state, 0, max_depth)?;
        }
        Ok(())
    }

    /// Serializes this file to pretty JSON and verifies all `limits` bounds.
    ///
    /// # Errors
    ///
    /// Validation, serialization, or size limit failure.
    pub fn to_json_bytes(&self, limits: &StateLimits) -> Result<Vec<u8>, StateError> {
        self.validate_structure(limits)?;
        let mut bytes =
            serde_json::to_vec_pretty(self).map_err(|err| StateError::Decode(err.to_string()))?;
        bytes.push(b'\n');
        if bytes.len() > limits.max_file_bytes {
            return Err(StateError::LimitExceeded {
                limit: "encoded byte size",
                found: bytes.len(),
                max: limits.max_file_bytes,
            });
        }
        Ok(bytes)
    }
}

fn check_json_depth(value: &Value, depth: usize, max_depth: usize) -> Result<(), StateError> {
    if depth > max_depth {
        return Err(StateError::LimitExceeded {
            limit: "module JSON depth",
            found: depth,
            max: max_depth,
        });
    }
    match value {
        Value::Array(items) => {
            for item in items {
                check_json_depth(item, depth + 1, max_depth)?;
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                check_json_depth(val, depth + 1, max_depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Strictly parses and validates a [`ModStateFile`] from JSON text using
/// [`StateLimits::default`]. Rejects duplicate JSON members and unknown fields.
///
/// # Errors
///
/// Syntax, duplicate member, unknown field, version, key, or limit violation.
pub fn parse_mod_state_str(raw: &str) -> Result<ModStateFile, StateError> {
    parse_mod_state_str_with_limits(raw, &StateLimits::default())
}

/// Strictly parses and validates a [`ModStateFile`] under custom `limits`.
///
/// # Errors
///
/// As [`parse_mod_state_str`].
pub fn parse_mod_state_str_with_limits(
    raw: &str,
    limits: &StateLimits,
) -> Result<ModStateFile, StateError> {
    if raw.len() > limits.max_file_bytes {
        return Err(StateError::LimitExceeded {
            limit: "encoded byte size",
            found: raw.len(),
            max: limits.max_file_bytes,
        });
    }
    let node = parse(FileId::SYNTHETIC, raw).map_err(|err| StateError::Decode(err.to_string()))?;
    let mut parsed: ModStateFile =
        decode(&node).map_err(|err| StateError::Decode(err.to_string()))?;
    parsed.validate_structure(limits)?;
    parsed.canonicalize();
    Ok(parsed)
}

type MigrationFn = Box<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

/// Ordered single-step migration chain for one mod's structured [`ModuleState`].
///
/// Fails closed if `target_version == 0`, if duplicate/out-of-range steps are
/// registered, if a saved `schema_version` is newer than `target_version`, or
/// if any intermediate step `v -> v + 1` is missing.
pub struct ModuleMigrator {
    pack: PackId,
    target_version: u32,
    steps: BTreeMap<u32, MigrationFn>,
}

impl ModuleMigrator {
    /// Creates a migrator targeting `target_version` (`>= 1`) for `pack`.
    ///
    /// # Errors
    ///
    /// [`StateError::InvalidMigrator`] if `target_version == 0`.
    pub fn new(pack: PackId, target_version: u32) -> Result<Self, StateError> {
        if target_version == 0 {
            return Err(StateError::InvalidMigrator(
                "target_version must be >= 1".to_owned(),
            ));
        }
        Ok(Self {
            pack,
            target_version,
            steps: BTreeMap::new(),
        })
    }

    /// Registers a migration step from `from_version` to `from_version + 1`.
    ///
    /// # Errors
    ///
    /// [`StateError::InvalidMigrator`] if `from_version == 0`,
    /// `from_version >= target_version`, or a step for `from_version` was
    /// already registered.
    pub fn step(
        mut self,
        from_version: u32,
        migrate: impl Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Result<Self, StateError> {
        if from_version == 0 || from_version >= self.target_version {
            return Err(StateError::InvalidMigrator(format!(
                "migration step from_version {from_version} must be in 1..{}",
                self.target_version
            )));
        }
        if self.steps.contains_key(&from_version) {
            return Err(StateError::InvalidMigrator(format!(
                "duplicate migration step for version {from_version}"
            )));
        }
        self.steps.insert(from_version, Box::new(migrate));
        Ok(self)
    }

    /// Migrates `entry` up to `target_version`, validating input and output
    /// depth against `limits.effective_json_depth()` (including no-op passes).
    ///
    /// # Errors
    ///
    /// [`StateError::UnsupportedVersion`], [`StateError::NewerModuleVersion`],
    /// [`StateError::MissingModuleMigration`], [`StateError::MigrationFailed`],
    /// or [`StateError::LimitExceeded`].
    pub fn migrate(
        &self,
        entry: &ModuleState,
        limits: &StateLimits,
    ) -> Result<ModuleState, StateError> {
        if entry.schema_version == 0 {
            return Err(StateError::UnsupportedVersion {
                found: 0,
                expected: 1,
            });
        }
        if entry.schema_version > self.target_version {
            return Err(StateError::NewerModuleVersion {
                pack: self.pack.clone(),
                found: entry.schema_version,
                supported: self.target_version,
            });
        }
        let max_depth = limits.effective_json_depth();
        check_json_depth(&entry.state, 0, max_depth)?;

        let mut version = entry.schema_version;
        let mut value = entry.state.clone();
        while version < self.target_version {
            let Some(step) = self.steps.get(&version) else {
                return Err(StateError::MissingModuleMigration {
                    pack: self.pack.clone(),
                    from: version,
                    to: version + 1,
                });
            };
            value = step(value).map_err(|reason| StateError::MigrationFailed {
                pack: self.pack.clone(),
                from: version,
                reason,
            })?;
            check_json_depth(&value, 0, max_depth)?;
            version += 1;
        }
        Ok(ModuleState {
            schema_version: version,
            state: value,
        })
    }
}
