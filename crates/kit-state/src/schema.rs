//! Draft 2020-12 JSON Schema for [`ModStateFile`](crate::ModStateFile).

use crate::key::MAX_NAME_LEN;
use crate::state::MOD_STATE_SCHEMA_VERSION;
use kit_pack::schema::pack_id_schema;
use serde_json::{Value, json};

/// Reserved Windows device stems excluded from `<pack_id>` prefixes (mirrors
/// `kit_pack::manifest::PackId`).
const WINDOWS_RESERVED_PREFIX: &str = r"^(con|prn|aux|nul|com1|com2|com3|com4|com5|com6|com7|com8|com9|lpt1|lpt2|lpt3|lpt4|lpt5|lpt6|lpt7|lpt8|lpt9)(\.|:)";

/// Returns the Draft 2020-12 schema for a `<pack_id>:<name>` state key, matching
/// [`validate_state_key`](crate::validate_state_key) including reserved Windows
/// device-name exclusions.
#[must_use]
pub fn state_key_schema() -> Value {
    let pattern = format!(
        r"^[a-z0-9][a-z0-9._-]{{0,63}}:[A-Za-z0-9_][A-Za-z0-9._-]{{0,{}}}$",
        MAX_NAME_LEN - 1
    );
    json!({
        "type": "string",
        "pattern": pattern,
        "not": { "pattern": WINDOWS_RESERVED_PREFIX }
    })
}

/// Returns the Draft 2020-12 JSON Schema for [`ModStateFile`](crate::ModStateFile).
#[must_use]
pub fn mod_state_schema() -> Value {
    let key_schema = state_key_schema();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "ModStateFile",
        "description": "Per-slot mod-namespaced persistent save state sidecar.",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema_version"],
        "properties": {
            "schema_version": {
                "type": "integer",
                "const": MOD_STATE_SCHEMA_VERSION
            },
            "flags": {
                "type": "object",
                "description": "Set mod-namespaced boolean flags (<pack_id>:<name>).",
                "propertyNames": key_schema,
                "additionalProperties": {
                    "type": "boolean"
                }
            },
            "vars": {
                "type": "object",
                "description": "Nonzero mod-namespaced signed 64-bit counters (<pack_id>:<name>).",
                "propertyNames": state_key_schema(),
                "additionalProperties": {
                    "type": "integer",
                    "minimum": i64::MIN,
                    "maximum": i64::MAX
                }
            },
            "modules": {
                "type": "object",
                "description": "Versioned structured persistent state owned by each mod id.",
                "propertyNames": pack_id_schema(),
                "additionalProperties": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["schema_version", "state"],
                    "properties": {
                        "schema_version": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": u32::MAX
                        },
                        "state": {}
                    }
                }
            }
        }
    })
}
