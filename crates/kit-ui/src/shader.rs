//! Validated pack `.wgsl` shader overrides with comment-aware static checks
//! and fail-closed fallback to built-in shaders.

use kit_pack::manifest::PackId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Permitted pipeline stage profile for a shader slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderStage {
    /// Fullscreen post-processing fragment shader (no compute/storage buffers).
    FragmentPostProcess,
    /// 2D sprite/tile fragment shader (no compute/storage buffers).
    FragmentSprite,
    /// Custom vertex + fragment material shader (no compute/storage buffers).
    VertexAndFragment,
}

/// Static safety bounds for pack-supplied `.wgsl` shader sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderLimits {
    /// Maximum source size in bytes.
    pub max_wgsl_bytes: usize,
    /// Maximum line count.
    pub max_lines: usize,
    /// Whether `enable f16;` extension directives are permitted.
    pub allow_f16: bool,
}

impl Default for ShaderLimits {
    fn default() -> Self {
        Self {
            max_wgsl_bytes: 64 * 1024,
            max_lines: 2048,
            allow_f16: false,
        }
    }
}

/// Registration descriptor for one moddable shader slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderSlotSpec {
    /// Stable slot identifier (e.g. `"post.crt"`, `"sprite.palette"`).
    pub slot_id: String,
    /// Pipeline stage contract enforced on overrides.
    pub stage: ShaderStage,
    /// Required fragment entry point name (e.g. `"fs_main"`).
    pub fragment_entry: String,
    /// Optional required vertex entry point name (for [`ShaderStage::VertexAndFragment`]).
    pub vertex_entry: Option<String>,
    /// Built-in trusted WGSL fallback source.
    pub builtin_wgsl: String,
}

/// Static validation failure on a pack-supplied `.wgsl` shader.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShaderError {
    /// Shader source exceeded byte or line limits.
    LimitExceeded {
        /// Exceeded bound name.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Source was empty or contained NUL / unclosed block comment.
    MalformedSource {
        /// Diagnostic detail.
        reason: String,
    },
    /// Source used a construct forbidden for this [`ShaderStage`] (such as
    /// `@compute`, `var<storage>`, or barriers).
    ForbiddenConstruct {
        /// Offending token/construct.
        construct: &'static str,
    },
    /// Required stage attribute or entry-point function was missing.
    MissingEntryPoint {
        /// Expected stage attribute (e.g. `"@fragment"`).
        stage_attr: &'static str,
        /// Expected function name.
        entry_name: String,
    },
    /// Target slot was not registered in [`ShaderRegistry`].
    UnknownSlot {
        /// Requested slot id.
        slot_id: String,
    },
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "shader {limit} ({found}) exceeds maximum of {max}")
            }
            Self::MalformedSource { reason } => write!(f, "malformed WGSL shader: {reason}"),
            Self::ForbiddenConstruct { construct } => {
                write!(f, "forbidden WGSL construct `{construct}` in shader slot")
            }
            Self::MissingEntryPoint {
                stage_attr,
                entry_name,
            } => write!(
                f,
                "WGSL shader missing required {stage_attr} entry point `fn {entry_name}`"
            ),
            Self::UnknownSlot { slot_id } => write!(f, "unknown shader slot `{slot_id}`"),
        }
    }
}

impl std::error::Error for ShaderError {}

/// Diagnostic recorded when a mod shader override fails validation and falls
/// back to the slot's built-in shader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderDiagnostic {
    /// Target shader slot id.
    pub slot_id: String,
    /// Owning mod pack that supplied the rejected shader.
    pub owner: PackId,
    /// Static validation errors explaining the fallback.
    pub errors: Vec<ShaderError>,
}

/// Active resolved shader for one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedShader<'a> {
    /// Active WGSL source (either validated mod override or built-in fallback).
    pub wgsl: &'a str,
    /// Owning pack if a mod override is active, or `None` for the built-in shader.
    pub owner: Option<&'a PackId>,
    /// Whether this slot fell back to its built-in shader after rejecting an override.
    pub used_fallback: bool,
}

/// Strips WGSL `//` line comments and nested `/* ... */` block comments (WGSL
/// supports nested block comments per spec), preserving newlines so line
/// structure stays intact.
fn strip_wgsl_comments(src: &str) -> Result<String, ShaderError> {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut block_depth = 0usize;

    while i < bytes.len() {
        if block_depth == 0 {
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth = 1;
                out.push(' ');
                i += 2;
                continue;
            }
            let ch = src[i..].chars().next().expect("valid utf-8");
            out.push(ch);
            i += ch.len_utf8();
        } else {
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
                continue;
            }
            if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                continue;
            }
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
    }

    if block_depth != 0 {
        return Err(ShaderError::MalformedSource {
            reason: "unclosed /* block comment".to_owned(),
        });
    }
    Ok(out)
}

fn contains_identifier_token(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = ident.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return false;
    }
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0usize;
    while let Some(rel) = haystack[pos..].find(ident) {
        let start = pos + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn has_attribute(stripped: &str, attr_name: &str) -> bool {
    let bytes = stripped.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if stripped[j..].starts_with(attr_name) {
                let end = j + attr_name.len();
                if end == bytes.len() || !is_ident(bytes[end]) {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Checks whether a WGSL function `fn <name>(` is directly preceded by an
/// attribute list containing `@<stage_attr>` (allowing additional `@...` or
/// `@...(...)` attributes and whitespace between them).
fn has_staged_entry_fn(stripped: &str, stage_attr: &str, fn_name: &str) -> bool {
    let bytes = stripped.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }

        // Parse a contiguous run of attributes starting at `i`.
        let mut cursor = i;
        let mut saw_stage = false;
        while cursor < bytes.len() {
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= bytes.len() || bytes[cursor] != b'@' {
                break;
            }
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let ident_start = cursor;
            while cursor < bytes.len() && is_ident(bytes[cursor]) {
                cursor += 1;
            }
            if &stripped[ident_start..cursor] == stage_attr {
                saw_stage = true;
            }
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            // Skip balanced attribute argument list `(...)` if present.
            if cursor < bytes.len() && bytes[cursor] == b'(' {
                let mut depth = 0usize;
                while cursor < bytes.len() {
                    if bytes[cursor] == b'(' {
                        depth += 1;
                    } else if bytes[cursor] == b')' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            cursor += 1;
                            break;
                        }
                    }
                    cursor += 1;
                }
            }
        }

        if saw_stage {
            let rest = stripped[cursor..].trim_start();
            if let Some(after_fn) = rest.strip_prefix("fn")
                && after_fn
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_whitespace())
            {
                let after_ws = after_fn.trim_start();
                if let Some(after_name) = after_ws.strip_prefix(fn_name)
                    && after_name.trim_start().starts_with('(')
                {
                    return true;
                }
            }
        }

        i = cursor.max(i + 1);
    }

    false
}

fn contains_var_address_space(stripped: &str, space: &str) -> bool {
    let mut rest = stripped;
    while let Some(idx) = rest.find("var") {
        let before_ok = idx == 0
            || !(rest.as_bytes()[idx - 1].is_ascii_alphanumeric()
                || rest.as_bytes()[idx - 1] == b'_');
        let after = &rest[idx + 3..];
        if before_ok {
            let trimmed = after.trim_start();
            if let Some(inside) = trimmed.strip_prefix('<') {
                let inside_trimmed = inside.trim_start();
                if inside_trimmed.starts_with(space)
                    && inside_trimmed
                        .as_bytes()
                        .get(space.len())
                        .is_none_or(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
                {
                    return true;
                }
            }
        }
        rest = &rest[idx + 3..];
    }
    false
}

fn contains_ident_prefix(haystack: &str, prefix: &str) -> bool {
    let bytes = haystack.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0usize;
    while let Some(rel) = haystack[pos..].find(prefix) {
        let start = pos + rel;
        if start == 0 || !is_ident(bytes[start - 1]) {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Statically validates pack-supplied WGSL `source` against `spec` and `limits`.
///
/// # Errors
///
/// Returns every [`ShaderError`] detected.
pub fn validate_wgsl_source(
    source: &str,
    spec: &ShaderSlotSpec,
    limits: &ShaderLimits,
) -> Result<(), Vec<ShaderError>> {
    let mut errors = Vec::new();
    if source.len() > limits.max_wgsl_bytes {
        errors.push(ShaderError::LimitExceeded {
            limit: "source size (bytes)",
            found: source.len(),
            max: limits.max_wgsl_bytes,
        });
        return Err(errors);
    }
    let lines = source.lines().count();
    if lines > limits.max_lines {
        errors.push(ShaderError::LimitExceeded {
            limit: "line count",
            found: lines,
            max: limits.max_lines,
        });
    }
    if source.trim().is_empty() {
        errors.push(ShaderError::MalformedSource {
            reason: "shader source is empty".to_owned(),
        });
        return Err(errors);
    }
    if source.bytes().any(|b| b == 0) {
        errors.push(ShaderError::MalformedSource {
            reason: "shader source contains NUL byte".to_owned(),
        });
    }

    let stripped = match strip_wgsl_comments(source) {
        Ok(s) => s,
        Err(err) => {
            errors.push(err);
            return Err(errors);
        }
    };

    // Reject compute/storage/workgroup/atomic/barrier constructs across all render-only slots.
    if has_attribute(&stripped, "compute") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "@compute",
        });
    }
    if has_attribute(&stripped, "workgroup_size") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "@workgroup_size",
        });
    }
    if contains_var_address_space(&stripped, "storage") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "var<storage>",
        });
    }
    if contains_var_address_space(&stripped, "workgroup") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "var<workgroup>",
        });
    }
    if contains_ident_prefix(&stripped, "texture_storage_") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "texture_storage_*",
        });
    }
    for forbidden in [
        "atomic",
        "storageBarrier",
        "workgroupBarrier",
        "textureBarrier",
        "workgroupUniformLoad",
    ] {
        if contains_identifier_token(&stripped, forbidden) {
            errors.push(ShaderError::ForbiddenConstruct {
                construct: forbidden,
            });
        }
    }
    if !limits.allow_f16 && contains_identifier_token(&stripped, "f16") {
        errors.push(ShaderError::ForbiddenConstruct { construct: "f16" });
    }

    // Require expected staged entry points for the slot's pipeline stage.
    if !has_staged_entry_fn(&stripped, "fragment", &spec.fragment_entry) {
        errors.push(ShaderError::MissingEntryPoint {
            stage_attr: "@fragment",
            entry_name: spec.fragment_entry.clone(),
        });
    }
    if spec.stage == ShaderStage::VertexAndFragment {
        let vert_name = spec.vertex_entry.as_deref().unwrap_or("vs_main");
        if !has_staged_entry_fn(&stripped, "vertex", vert_name) {
            errors.push(ShaderError::MissingEntryPoint {
                stage_attr: "@vertex",
                entry_name: vert_name.to_owned(),
            });
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[derive(Debug, Clone)]
struct ShaderSlotEntry {
    spec: ShaderSlotSpec,
    override_src: Option<(PackId, String)>,
    used_fallback: bool,
}

/// Registry of moddable shader slots with fail-closed fallback to built-in WGSL.
#[derive(Debug, Clone, Default)]
pub struct ShaderRegistry {
    slots: BTreeMap<String, ShaderSlotEntry>,
    diagnostics: Vec<ShaderDiagnostic>,
}

impl ShaderRegistry {
    /// Creates an empty shader registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a built-in shader slot.
    pub fn register_slot(&mut self, spec: ShaderSlotSpec) {
        let id = spec.slot_id.clone();
        self.slots.insert(
            id,
            ShaderSlotEntry {
                spec,
                override_src: None,
                used_fallback: false,
            },
        );
    }

    /// Validates and applies a mod shader override to `slot_id`.
    ///
    /// On validation failure, retains the built-in fallback shader, records a
    /// [`ShaderDiagnostic`], and returns `Ok(false)` (fail-closed fallback).
    /// Returns `Err(ShaderError::UnknownSlot)` only when `slot_id` is not
    /// registered.
    pub fn apply_override(
        &mut self,
        slot_id: &str,
        owner: PackId,
        wgsl_source: String,
        limits: &ShaderLimits,
    ) -> Result<bool, ShaderError> {
        let Some(entry) = self.slots.get_mut(slot_id) else {
            return Err(ShaderError::UnknownSlot {
                slot_id: slot_id.to_owned(),
            });
        };
        match validate_wgsl_source(&wgsl_source, &entry.spec, limits) {
            Ok(()) => {
                entry.override_src = Some((owner, wgsl_source));
                entry.used_fallback = false;
                Ok(true)
            }
            Err(errors) => {
                entry.override_src = None;
                entry.used_fallback = true;
                self.diagnostics.push(ShaderDiagnostic {
                    slot_id: slot_id.to_owned(),
                    owner,
                    errors,
                });
                Ok(false)
            }
        }
    }

    /// Resolves the active WGSL source for `slot_id`.
    #[must_use]
    pub fn resolve(&self, slot_id: &str) -> Option<ResolvedShader<'_>> {
        let entry = self.slots.get(slot_id)?;
        match &entry.override_src {
            Some((owner, src)) => Some(ResolvedShader {
                wgsl: src,
                owner: Some(owner),
                used_fallback: false,
            }),
            None => Some(ResolvedShader {
                wgsl: &entry.spec.builtin_wgsl,
                owner: None,
                used_fallback: entry.used_fallback,
            }),
        }
    }

    /// All fallback diagnostics recorded during override validation.
    #[must_use]
    pub fn diagnostics(&self) -> &[ShaderDiagnostic] {
        &self.diagnostics
    }
}
