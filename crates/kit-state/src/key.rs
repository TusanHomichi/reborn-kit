//! Validated `<pack_id>:<name>` keys for mod-namespaced flags and variables.

use kit_pack::{PackId, PackIdError};
use std::fmt;

/// Maximum length in ASCII bytes of the `<name>` segment after `:`.
pub const MAX_NAME_LEN: usize = 64;

/// Why a string is not a valid [`StateKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateKeyError {
    /// Missing the `:` namespace separator.
    MissingSeparator,
    /// Contains more than one `:` separator.
    MultipleSeparators,
    /// The `<pack_id>` prefix failed [`PackId`] validation.
    InvalidPackId(PackIdError),
    /// The `<name>` segment is empty or longer than [`MAX_NAME_LEN`].
    NameLength,
    /// The `<name>` segment has an invalid starting or body character.
    NameCharacter,
}

impl fmt::Display for StateKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSeparator => f.write_str("missing `:` namespace separator"),
            Self::MultipleSeparators => f.write_str("must contain exactly one `:` separator"),
            Self::InvalidPackId(err) => write!(f, "invalid pack id prefix: {err}"),
            Self::NameLength => write!(f, "name segment must be 1..={MAX_NAME_LEN} ASCII bytes"),
            Self::NameCharacter => {
                f.write_str("name must start with `[a-zA-Z0-9_]` and contain only `[a-zA-Z0-9._-]`")
            }
        }
    }
}

impl std::error::Error for StateKeyError {}

/// Validates a namespaced `<pack_id>:<name>` key:
/// - `<pack_id>`: valid [`PackId`] (`1..=64` ASCII `[a-z0-9._-]`, starting with
///   `[a-z0-9]`, excluding reserved Windows device names).
/// - `<name>`: `1..=64` ASCII `[a-zA-Z0-9._-]`, starting with `[a-zA-Z0-9_]`.
/// - Exactly one `:` separator.
///
/// # Errors
///
/// The first grammar rule `raw` violates.
pub fn validate_state_key(raw: &str) -> Result<(&str, &str), StateKeyError> {
    let Some((pack_id, name)) = raw.split_once(':') else {
        return Err(StateKeyError::MissingSeparator);
    };
    if name.contains(':') {
        return Err(StateKeyError::MultipleSeparators);
    }
    PackId::new(pack_id).map_err(StateKeyError::InvalidPackId)?;
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(StateKeyError::NameLength);
    }
    let bytes = name.as_bytes();
    if !(bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_') {
        return Err(StateKeyError::NameCharacter);
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(StateKeyError::NameCharacter);
    }
    Ok((pack_id, name))
}

/// A validated `<pack_id>:<name>` key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StateKey(String);

impl StateKey {
    /// Parses and validates `raw` as a `<pack_id>:<name>` key.
    ///
    /// # Errors
    ///
    /// As [`validate_state_key`].
    pub fn parse(raw: &str) -> Result<Self, StateKeyError> {
        validate_state_key(raw)?;
        Ok(Self(raw.to_owned()))
    }

    /// Builds a validated key from a [`PackId`] and a local `name`.
    ///
    /// # Errors
    ///
    /// If `name` violates the name segment grammar.
    pub fn new(pack: &PackId, name: &str) -> Result<Self, StateKeyError> {
        let raw = format!("{pack}:{name}");
        Self::parse(&raw)
    }

    /// Full `<pack_id>:<name>` string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The owning pack id segment before `:`.
    #[must_use]
    pub fn pack_id(&self) -> &str {
        self.0
            .split_once(':')
            .expect("validated key contains ':'")
            .0
    }

    /// The local name segment after `:`.
    #[must_use]
    pub fn name(&self) -> &str {
        self.0
            .split_once(':')
            .expect("validated key contains ':'")
            .1
    }
}

impl fmt::Display for StateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
