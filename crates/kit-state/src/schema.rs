//! Draft 2020-12 JSON Schema for [`ModStateFile`](crate::ModStateFile).

use crate::state::MOD_STATE_SCHEMA_VERSION;
use serde_json::{Value, json};

/// Regex matching `<pack_id>:<name>` keys.
const STATE_KEY_PATTERN: &str = r"^[a-z0-9][a-z0-9._-]{0,63}:[A-Za-z0-9_][A-Za-z0-9._-]{0,63}$";

/// Regex matching a [`PackId`](kit_pack::PackId) key.
const PACK_ID_PATTERN: &str = r"^[a-z0-9][a-z0-9._-]{0,63}$";

/// Returns the Draft 2020-12 JSON Schema for [`ModStateFile`](crate::ModStateFile).
#[must_use]
pub fn mod_state_schema() -> Value {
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
                "additionalProperties": false,
                "patternProperties": {
                    STATE_KEY_PATTERN: {
                        "type": "boolean"
                    }
                }
            },
            "vars": {
                "type": "object",
                "description": "Nonzero mod-namespaced signed 64-bit counters (<pack_id>:<name>).",
                "additionalProperties": false,
                "patternProperties": {
                    STATE_KEY_PATTERN: {
                        "type": "integer",
                        "minimum": i64::MIN,
                        "maximum": i64::MAX
                    }
                }
            },
            "modules": {
                "type": "object",
                "description": "Versioned structured persistent state owned by each mod id.",
                "additionalProperties": false,
                "patternProperties": {
                    PACK_ID_PATTERN: {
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
        }
    })
}
