//! Round-trippable authoring shorthands for record patches.
//!
//! A [`ShorthandCodec`] owns a few patch keys (`"lines"`, `"palette"`) and
//! the stored fields they rewrite. When a pack loads, `expand` turns the
//! shorthand into the whole stored record against the record as composed
//! so far; the kit then diffs that record into an ordinary sparse patch, so
//! provenance, conflicts and the patch schema see plain writes. `encode` is
//! the inverse for diff and export, and may decline. The law, checked by
//! [`round_trip`]: `expand(base, encode(base, edited)) == edited` whenever
//! `encode` answers.
//!
//! Codecs see the asset layering ([`CodecCx::assets`]) because some
//! shorthands depend on which pack replaced which file (a redirect is only
//! valid if its target is at least as new as the file it redirects).

use crate::key::Key;
use crate::source::RelPath;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::error::Error;

/// Boxed consumer error returned by a codec (downcast to the codec's type).
pub type CodecError = Box<dyn Error + Send + Sync>;

/// What a codec may know about the record it is expanding.
#[derive(Debug, Clone, Copy)]
pub struct CodecCx<'a> {
    /// Document the record lives in.
    pub doc: &'a str,
    /// Record key; `None` when the codec is bound to a document root.
    pub key: Option<&'a Key>,
    /// Layer of the pack applying the patch (0 is the root).
    pub layer: usize,
    /// Every asset supplied so far and the newest layer that supplied it.
    pub assets: &'a BTreeMap<RelPath, usize>,
}

/// An authoring shorthand inside record patches of one site.
pub trait ShorthandCodec: Send + Sync {
    /// Codec name for diagnostics.
    fn name(&self) -> &'static str;

    /// Patch keys this codec consumes. They must not be field names of the
    /// record type (the content spec rejects a collision).
    fn keys(&self) -> &'static [&'static str];

    /// Stored fields the codec rewrites; a plain edit of one of them in the
    /// same patch is a shorthand conflict, and an expansion that changes
    /// any other field is rejected.
    fn writes(&self) -> &'static [&'static str];

    /// Applies `shorthand` (only this codec's keys) to `base`, returning the
    /// whole stored record.
    ///
    /// # Errors
    ///
    /// The consumer's typed error for shorthand it cannot expand.
    fn expand(
        &self,
        cx: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError>;

    /// The shorthand that turns `base` into `edited`, or `None` when the
    /// change is not expressible (or touches fields outside [`Self::writes`]).
    fn encode(&self, cx: &CodecCx<'_>, base: &Value, edited: &Value) -> Option<Map<String, Value>>;

    /// Expands a shorthand used when adding a new record under `$add`, given
    /// the codec's `shorthand` keys and any other `plain` fields provided on
    /// that added row. Returns `None` if this codec only supports editing
    /// existing records.
    ///
    /// The result is the complete added row as a patch writes it (no key
    /// fields: the key is [`CodecCx::key`]). It must carry every `plain`
    /// member unchanged and nothing else outside [`Self::writes`]; the
    /// engine then decodes it like any other added row.
    ///
    /// # Errors
    ///
    /// The consumer's typed error for shorthand it cannot expand.
    fn expand_new(
        &self,
        _cx: &CodecCx<'_>,
        _shorthand: &Map<String, Value>,
        _plain: &Map<String, Value>,
    ) -> Option<Result<Value, CodecError>> {
        None
    }

    /// Draft 2020-12 schema of each patch key, for the codec-aware patch
    /// schema ([`crate::content::ContentSpec::patch_schema`]). Every key
    /// accepts any JSON value unless the codec narrows it.
    fn patch_key_schemas(&self) -> Vec<(&'static str, Value)> {
        self.keys()
            .iter()
            .map(|k| (*k, json!({ "$ref": "#/$defs/any" })))
            .collect()
    }

    /// A further Draft 2020-12 constraint on a record patch at this site
    /// (combinations of keys the codec refuses, say), applied with `allOf`.
    /// The schema already refuses a shorthand key beside a field the codec
    /// writes.
    fn patch_constraints(&self) -> Option<Value> {
        None
    }

    /// Draft 2020-12 schema of a row added under `$add` with this codec's
    /// shorthand, offered beside the complete row schema; `None` when
    /// [`Self::expand_new`] declines. A row added under `$add` carries no
    /// key fields in any table encoding.
    fn add_row_schema(&self) -> Option<Value> {
        None
    }
}

/// Outcome of checking the round-trip law on one `(base, edited)` pair.
#[derive(Debug, Clone, PartialEq)]
pub enum RoundTrip {
    /// `encode` declined; nothing to check.
    Declined,
    /// `expand(base, encode(base, edited)) == edited`; the shorthand used.
    Exact(Map<String, Value>),
    /// The law failed: the shorthand and what it expanded to.
    Mismatch {
        /// Shorthand produced by `encode`.
        shorthand: Map<String, Value>,
        /// What `expand` returned instead of `edited` (or its error text).
        expanded: Result<Value, String>,
    },
}

/// Checks the round-trip law for `codec` on one pair.
#[must_use]
pub fn round_trip(
    codec: &dyn ShorthandCodec,
    cx: &CodecCx<'_>,
    base: &Value,
    edited: &Value,
) -> RoundTrip {
    let Some(shorthand) = codec.encode(cx, base, edited) else {
        return RoundTrip::Declined;
    };
    match codec.expand(cx, base, &shorthand) {
        Ok(expanded) if expanded == *edited => RoundTrip::Exact(shorthand),
        Ok(expanded) => RoundTrip::Mismatch {
            shorthand,
            expanded: Ok(expanded),
        },
        Err(e) => RoundTrip::Mismatch {
            shorthand,
            expanded: Err(e.to_string()),
        },
    }
}
