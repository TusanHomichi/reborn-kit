//! Shared Tiled 1.10 `.tmj` constants, custom property lookups, and bounded
//! tile-layer data decoding.
//!
//! Each engine keeps its own map, tileset, layer, and object schema types,
//! header rules, layer flattening, and game-specific property coercions. This
//! crate holds only the wire-identical Tiled 1.10 primitives shared across
//! engines: format and GID bitmask constants, `TiledProperty` with unique
//! string/boolean lookups, and `TiledLayerData` with bounded array/CSV
//! decoding.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Tiled JSON map format version string emitted on export.
pub const TILED_VERSION: &str = "1.10";

/// Tiled editor version string emitted on export.
pub const TILED_EDITOR_VERSION: &str = "1.10.2";

/// Standard Tiled GID horizontal flip bit (`1 << 31`).
pub const TILED_FLIP_H: u32 = 0x8000_0000;

/// Standard Tiled GID vertical flip bit (`1 << 30`).
pub const TILED_FLIP_V: u32 = 0x4000_0000;

/// Standard Tiled GID anti-diagonal flip bit (`1 << 29`).
pub const TILED_FLIP_D: u32 = 0x2000_0000;

/// Bitmask covering all Tiled GID flip/rotation flags (`bits 28..=31`).
pub const TILED_FLIP_ALL: u32 = 0xF000_0000;

/// Default value (`"map"`) for a Tiled `.tmj` document's `type` field.
#[must_use]
pub fn default_map_type() -> String {
    "map".to_owned()
}

/// Default value ([`TILED_VERSION`]) for a Tiled `.tmj` document's `version` field.
#[must_use]
pub fn default_version() -> String {
    TILED_VERSION.to_owned()
}

/// Default value ([`TILED_EDITOR_VERSION`]) for a Tiled `.tmj` document's `tiledversion` field.
#[must_use]
pub fn default_tiledversion() -> String {
    TILED_EDITOR_VERSION.to_owned()
}

/// Default value (`"orthogonal"`) for a Tiled `.tmj` document's `orientation` field.
#[must_use]
pub fn default_orientation() -> String {
    "orthogonal".to_owned()
}

/// Default value (`"right-down"`) for a Tiled `.tmj` document's `renderorder` field.
#[must_use]
pub fn default_renderorder() -> String {
    "right-down".to_owned()
}

/// Default value (`-1`) for a Tiled `.tmj` document's `compressionlevel` field.
#[must_use]
pub const fn default_compressionlevel() -> i32 {
    -1
}

fn default_string_prop_type() -> String {
    "string".to_owned()
}

/// One Tiled custom property (`name`, `type`, `value`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiledProperty {
    /// Property key.
    pub name: String,
    /// Tiled property type (`"string"`, `"int"`, `"bool"`, `"color"`, ...).
    ///
    /// Defaults to `"string"` when omitted during JSON deserialization.
    #[serde(rename = "type", default = "default_string_prop_type")]
    pub property_type: String,
    /// JSON value payload.
    pub value: Value,
}

/// Constructs a `"string"` [`TiledProperty`].
#[must_use]
pub fn prop_str(name: impl Into<String>, value: impl Into<String>) -> TiledProperty {
    TiledProperty {
        name: name.into(),
        property_type: "string".to_owned(),
        value: Value::String(value.into()),
    }
}

/// Constructs an `"int"` [`TiledProperty`].
#[must_use]
pub fn prop_int(name: impl Into<String>, value: i64) -> TiledProperty {
    TiledProperty {
        name: name.into(),
        property_type: "int".to_owned(),
        value: Value::from(value),
    }
}

/// Constructs a `"bool"` [`TiledProperty`].
#[must_use]
pub fn prop_bool(name: impl Into<String>, value: bool) -> TiledProperty {
    TiledProperty {
        name: name.into(),
        property_type: "bool".to_owned(),
        value: Value::Bool(value),
    }
}

/// Error returned by unique [`TiledProperty`] lookup helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PropertyError {
    /// More than one property with the requested name was present.
    Duplicate,
    /// The named value is present but is not a JSON string.
    ExpectedString,
    /// The named value is present but is not a JSON boolean.
    ExpectedBool,
}

impl fmt::Display for PropertyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Duplicate => f.write_str("duplicate property"),
            Self::ExpectedString => f.write_str("expected string value"),
            Self::ExpectedBool => f.write_str("expected bool value"),
        }
    }
}

impl std::error::Error for PropertyError {}

/// Finds the unique property named `name` in `props`.
///
/// Returns `Ok(None)` when absent, `Ok(Some(prop))` when present once, and
/// `Err(PropertyError::Duplicate)` when two or more entries share `name`.
pub fn find_prop<'a>(
    props: &'a [TiledProperty],
    name: &str,
) -> Result<Option<&'a TiledProperty>, PropertyError> {
    let mut matches = props.iter().filter(|prop| prop.name == name);
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(PropertyError::Duplicate);
    }
    Ok(Some(first))
}

/// Looks up a unique string property named `name` without allocating.
///
/// Checks uniqueness before checking value type.
pub fn get_str_prop<'a>(
    props: &'a [TiledProperty],
    name: &str,
) -> Result<Option<&'a str>, PropertyError> {
    let Some(prop) = find_prop(props, name)? else {
        return Ok(None);
    };
    prop.value
        .as_str()
        .map(Some)
        .ok_or(PropertyError::ExpectedString)
}

/// Looks up a unique boolean property named `name`.
///
/// Checks uniqueness before checking value type.
pub fn get_bool_prop(props: &[TiledProperty], name: &str) -> Result<Option<bool>, PropertyError> {
    let Some(prop) = find_prop(props, name)? else {
        return Ok(None);
    };
    prop.value
        .as_bool()
        .map(Some)
        .ok_or(PropertyError::ExpectedBool)
}

/// Tile layer GID payload as either a JSON integer array or an encoded string
/// (such as `"csv"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TiledLayerData {
    /// Uncompressed row-major array of tile GIDs.
    Array(Vec<u32>),
    /// Encoded string payload (`"csv"` supported by [`decode_tilelayer_data`]).
    Encoded(String),
}

/// Borrowed tile-layer fields validated and decoded by [`decode_tilelayer_data`].
///
/// Named fields prevent transposing map dimensions, layer dimensions,
/// encoding, and compression across call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileLayerRef<'a> {
    /// Expected map width in tiles.
    pub map_width: u32,
    /// Expected map height in tiles.
    pub map_height: u32,
    /// Optional layer-level width override; rejected if present and not equal to `map_width`.
    pub layer_width: Option<u32>,
    /// Optional layer-level height override; rejected if present and not equal to `map_height`.
    pub layer_height: Option<u32>,
    /// Optional layer data encoding (`None` or `Some("csv")`).
    pub encoding: Option<&'a str>,
    /// Optional layer compression (`None` or `Some("")`).
    pub compression: Option<&'a str>,
    /// Optional tile GID payload.
    pub data: Option<&'a TiledLayerData>,
}

/// Error returned by [`decode_tilelayer_data`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TileLayerDataError {
    /// Layer `encoding` was set to a value other than `"csv"`.
    UnsupportedEncoding(String),
    /// Layer `compression` was set to a non-empty value.
    UnsupportedCompression(String),
    /// Layer `width` did not match the map width.
    LayerWidthMismatch {
        /// Expected map width.
        expected: u32,
        /// Layer `width` field value.
        actual: u32,
    },
    /// Layer `height` did not match the map height.
    LayerHeightMismatch {
        /// Expected map height.
        expected: u32,
        /// Layer `height` field value.
        actual: u32,
    },
    /// `map_width * map_height` overflowed `usize`.
    DimensionOverflow {
        /// Map width.
        width: u32,
        /// Map height.
        height: u32,
    },
    /// Layer `data` field was absent.
    MissingData {
        /// Expected number of tile GIDs (`map_width * map_height`).
        expected: usize,
    },
    /// Array length or CSV token count did not equal `map_width * map_height`.
    DataLengthMismatch {
        /// Expected number of tile GIDs.
        expected: usize,
        /// Actual array length or CSV token count.
        actual: usize,
    },
    /// The decoded GIDs would exceed the allocator or address-space limit.
    AllocationFailed {
        /// Number of GIDs in the checked CSV payload.
        count: usize,
    },
    /// A CSV token could not be parsed as an unsigned 32-bit GID.
    InvalidCsvGid {
        /// Trimmed token text that failed to parse as `u32`.
        token: String,
    },
}

impl fmt::Display for TileLayerDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedEncoding(enc) => write!(f, "unsupported tile layer encoding '{enc}'"),
            Self::UnsupportedCompression(comp) => {
                write!(f, "unsupported tile layer compression '{comp}'")
            }
            Self::LayerWidthMismatch { expected, actual } => {
                write!(
                    f,
                    "layer width {actual} does not match map width {expected}"
                )
            }
            Self::LayerHeightMismatch { expected, actual } => {
                write!(
                    f,
                    "layer height {actual} does not match map height {expected}"
                )
            }
            Self::DimensionOverflow { width, height } => {
                write!(f, "map dimensions {width}x{height} overflow usize")
            }
            Self::MissingData { expected } => {
                write!(f, "missing tile layer data (expected {expected} GIDs)")
            }
            Self::DataLengthMismatch { expected, actual } => {
                write!(
                    f,
                    "tile layer data length {actual} does not match expected {expected}"
                )
            }
            Self::AllocationFailed { count } => {
                write!(f, "cannot allocate space for {count} tile GIDs")
            }
            Self::InvalidCsvGid { token } => write!(f, "invalid CSV tile GID '{token}'"),
        }
    }
}

impl std::error::Error for TileLayerDataError {}

/// Validates tile-layer metadata and decodes its GID payload as a zero-copy
/// borrowed slice (`Array`) or bounded owned vector (`Encoded` CSV).
///
/// Evaluation order:
/// 1. `encoding`: rejects `Some(enc)` unless `enc == "csv"`.
/// 2. `compression`: rejects `Some(comp)` unless `comp.is_empty()`.
/// 3. `layer_width`: rejects `Some(w)` unless `w == map_width`.
/// 4. `layer_height`: rejects `Some(h)` unless `h == map_height`.
/// 5. Checked `usize` product `map_width * map_height`.
/// 6. Presence of `data`.
/// 7. Payload length check before any CSV allocation, then CSV `u32` parsing.
pub fn decode_tilelayer_data<'a>(
    layer: TileLayerRef<'a>,
) -> Result<Cow<'a, [u32]>, TileLayerDataError> {
    if let Some(enc) = layer.encoding
        && enc != "csv"
    {
        return Err(TileLayerDataError::UnsupportedEncoding(enc.to_owned()));
    }
    if let Some(comp) = layer.compression
        && !comp.is_empty()
    {
        return Err(TileLayerDataError::UnsupportedCompression(comp.to_owned()));
    }
    if let Some(actual) = layer.layer_width
        && actual != layer.map_width
    {
        return Err(TileLayerDataError::LayerWidthMismatch {
            expected: layer.map_width,
            actual,
        });
    }
    if let Some(actual) = layer.layer_height
        && actual != layer.map_height
    {
        return Err(TileLayerDataError::LayerHeightMismatch {
            expected: layer.map_height,
            actual,
        });
    }

    let expected = usize::try_from(layer.map_width)
        .ok()
        .and_then(|w| {
            usize::try_from(layer.map_height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .ok_or(TileLayerDataError::DimensionOverflow {
            width: layer.map_width,
            height: layer.map_height,
        })?;

    let Some(payload) = layer.data else {
        return Err(TileLayerDataError::MissingData { expected });
    };

    match payload {
        TiledLayerData::Array(arr) => {
            if arr.len() != expected {
                return Err(TileLayerDataError::DataLengthMismatch {
                    expected,
                    actual: arr.len(),
                });
            }
            Ok(Cow::Borrowed(arr.as_slice()))
        }
        TiledLayerData::Encoded(raw) => {
            let trimmed = raw.trim();
            let token_count = if trimmed.is_empty() {
                0
            } else {
                trimmed.bytes().filter(|&b| b == b',').count() + 1
            };
            if token_count != expected {
                return Err(TileLayerDataError::DataLengthMismatch {
                    expected,
                    actual: token_count,
                });
            }
            if trimmed.is_empty() {
                return Ok(Cow::Owned(Vec::new()));
            }
            let mut parsed = gid_buffer(token_count)?;
            for token in trimmed.split(',') {
                let trimmed_token = token.trim();
                let gid = trimmed_token.parse::<u32>().map_err(|_| {
                    TileLayerDataError::InvalidCsvGid {
                        token: trimmed_token.to_owned(),
                    }
                })?;
                parsed.push(gid);
            }
            Ok(Cow::Owned(parsed))
        }
    }
}

// A count that fits usize can still exceed the maximum byte size of a
// Vec<u32>, especially on 32-bit hosts. Only reserve after validating it
// against the input, and keep an allocation failure on the error path.
fn gid_buffer(count: usize) -> Result<Vec<u32>, TileLayerDataError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(count)
        .map_err(|_| TileLayerDataError::AllocationFailed { count })?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excessive_byte_capacity_is_a_decode_error() {
        let count = isize::MAX as usize / size_of::<u32>() + 1;
        assert_eq!(
            gid_buffer(count),
            Err(TileLayerDataError::AllocationFailed { count })
        );
    }
}
