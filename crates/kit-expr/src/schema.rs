//! Draft 2020-12 JSON Schemas for `kit-expr` rule tables and formula catalogs.

use crate::catalog::FormulaCatalog;
use serde_json::{Map, Value, json};

/// Draft 2020-12 JSON Schema for one [`crate::RuleEntry`] object.
#[must_use]
pub fn rule_entry_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "RuleEntry",
        "type": "object",
        "additionalProperties": false,
        "required": ["value"],
        "properties": {
            "id": { "type": "string" },
            "priority": {
                "type": "integer",
                "minimum": i32::MIN,
                "maximum": i32::MAX,
                "default": 0
            },
            "when": { "type": "string" },
            "value": { "type": "string" }
        }
    })
}

/// Draft 2020-12 JSON Schema for a JSON array of [`crate::RuleEntry`] objects.
#[must_use]
pub fn rule_table_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "RuleTable",
        "type": "array",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["value"],
            "properties": {
                "id": { "type": "string" },
                "priority": {
                    "type": "integer",
                    "minimum": i32::MIN,
                    "maximum": i32::MAX,
                    "default": 0
                },
                "when": { "type": "string" },
                "value": { "type": "string" }
            }
        }
    })
}

/// Draft 2020-12 JSON Schema for a formula-override map matching `catalog`.
///
/// Only slot IDs registered in `catalog` are permitted (`additionalProperties:
/// false`), and each value is an expression string with a description naming
/// its typed signature.
#[must_use]
pub fn formula_overrides_schema(catalog: &FormulaCatalog) -> Value {
    let mut properties = Map::new();
    for (slot_id, spec) in catalog.slots() {
        let params: Vec<String> = spec
            .signature
            .params
            .iter()
            .map(|(name, ty)| format!("{name}: {ty}"))
            .collect();
        let desc = format!("({}) -> {}", params.join(", "), spec.signature.ret);
        properties.insert(
            slot_id.clone(),
            json!({
                "type": "string",
                "description": desc
            }),
        );
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "FormulaOverrides",
        "type": "object",
        "additionalProperties": false,
        "properties": properties
    })
}
