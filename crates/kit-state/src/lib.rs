//! Namespaced persistent mod save state (`<pack_id>:<name>`), versioned
//! per-module state with ordered migrations, and crash-safe paired two-file
//! save transactions.
//!
//! Each game keeps its own primary save format (`.sram`, `.json`, `.sav`, …);
//! `kit-state` provides the shared sidecar (`ModStateFile`) and write-ahead
//! transaction ([`PairedSlotPaths`]) so primary saves and mod state stay
//! mutually consistent across runtime I/O errors, concurrent writers, and
//! mid-commit crashes.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod key;
pub mod schema;
pub mod state;
pub mod txn;

pub use key::{MAX_NAME_LEN, StateKey, StateKeyError, validate_state_key};
pub use schema::{mod_state_schema, state_key_schema};
pub use state::{
    MAX_SAFE_MODULE_JSON_DEPTH, MOD_STATE_SCHEMA_VERSION, ModStateFile, ModuleMigrator,
    ModuleState, StateError, StateLimits, parse_mod_state_str, parse_mod_state_str_with_limits,
};
pub use txn::{
    CommitOutcome, PairedSlotPaths, PairedView, commit_paired, erase_paired, read_paired_readonly,
    recover_paired,
};
