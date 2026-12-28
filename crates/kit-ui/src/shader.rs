//! Validated pack `.wgsl` shader overrides with WGSL-spec-compliant lexical
//! scanning, delimiter & entry-point validation, and fail-closed fallback to
//! built-in shaders.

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
    /// Maximum line count (using WGSL Section 4.1 line breaks).
    pub max_lines: usize,
    /// Whether `enable f16;` extension directives and `f16` tokens are permitted.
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

/// Static or pipeline-compile failure on a pack-supplied `.wgsl` shader.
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
    /// Source was empty, contained NUL, had an unclosed block comment, or had
    /// unbalanced delimiters.
    MalformedSource {
        /// Diagnostic detail.
        reason: String,
    },
    /// Source used a construct forbidden for this [`ShaderStage`] (such as
    /// `@compute`, `var<storage>`, `var<workgroup>`, atomics, or barriers).
    ForbiddenConstruct {
        /// Offending token/construct.
        construct: &'static str,
    },
    /// Required stage attribute or complete entry-point function was missing.
    MissingEntryPoint {
        /// Expected stage attribute (e.g. `"@fragment"`).
        stage_attr: &'static str,
        /// Expected function name.
        entry_name: String,
    },
    /// Backend shader compilation (for example Naga/wgpu) failed after static
    /// validation; reported via [`ShaderRegistry::mark_compile_failed`].
    CompileFailed {
        /// Backend compiler error message.
        reason: String,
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
            Self::CompileFailed { reason } => {
                write!(f, "WGSL shader failed backend compilation: {reason}")
            }
            Self::UnknownSlot { slot_id } => write!(f, "unknown shader slot `{slot_id}`"),
        }
    }
}

impl std::error::Error for ShaderError {}

/// Diagnostic recorded when a mod shader override fails validation or backend
/// compilation and falls back to the slot's built-in shader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderDiagnostic {
    /// Target shader slot id.
    pub slot_id: String,
    /// Owning mod pack that supplied the rejected shader.
    pub owner: PackId,
    /// Validation or compile errors explaining the fallback.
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

/// WGSL Section 4.1 Line Breaks (matching Naga's lexer).
const fn is_wgsl_line_break(ch: char) -> bool {
    matches!(
        ch,
        '\u{000A}' // LF
        | '\u{000B}' // VT
        | '\u{000C}' // FF
        | '\u{000D}' // CR
        | '\u{0085}' // NEL
        | '\u{2028}' // Line Separator
        | '\u{2029}' // Paragraph Separator
    )
}

/// WGSL Section 4.1 Blankspace (matching Naga's lexer).
const fn is_wgsl_blankspace(ch: char) -> bool {
    is_wgsl_line_break(ch)
        || matches!(
            ch,
            '\u{0020}' // Space
            | '\u{0009}' // Horizontal Tab
            | '\u{200E}' // Left-to-Right Mark
            | '\u{200F}' // Right-to-Left Mark
        )
}

/// Counts lines using exact WGSL Section 4.1 line breaks (`\r\n` counts as a
/// single line break; bare `\r`, VT, FF, NEL, LS, and PS each end a line).
fn count_wgsl_lines(src: &str) -> usize {
    if src.is_empty() {
        return 0;
    }
    let mut lines = 1usize;
    let mut chars = src.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            if chars.peek().is_some() {
                lines = lines.saturating_add(1);
            }
        } else if is_wgsl_line_break(ch) && chars.peek().is_some() {
            lines = lines.saturating_add(1);
        }
    }
    lines
}

/// Strips WGSL `//` line comments (terminated by ANY WGSL Section 4.1 line
/// break) and nested `/* ... */` block comments, replacing comments with ASCII
/// spaces/newlines so adjacent tokens never merge.
fn strip_wgsl_comments(src: &str) -> Result<String, ShaderError> {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut block_depth = 0usize;

    while let Some(ch) = chars.next() {
        if block_depth == 0 {
            if ch == '/' {
                match chars.peek() {
                    Some('/') => {
                        chars.next();
                        out.push(' ');
                        while let Some(&next) = chars.peek() {
                            if is_wgsl_line_break(next) {
                                break;
                            }
                            chars.next();
                        }
                        continue;
                    }
                    Some('*') => {
                        chars.next();
                        block_depth = 1;
                        out.push(' ');
                        continue;
                    }
                    _ => {}
                }
            }
            out.push(ch);
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            block_depth += 1;
        } else if ch == '*' && chars.peek() == Some(&'/') {
            chars.next();
            block_depth -= 1;
            if block_depth == 0 {
                out.push(' ');
            }
        } else if is_wgsl_line_break(ch) {
            out.push('\n');
        }
    }

    if block_depth != 0 {
        return Err(ShaderError::MalformedSource {
            reason: "unclosed /* block comment".to_owned(),
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WgslToken<'a> {
    At,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    LAngle,
    RAngle,
    Ident(&'a str),
    Number(&'a str),
    Punct(char),
}

fn is_wgsl_ident_start(ch: char) -> bool {
    ch == '_' || unicode_ident::is_xid_start(ch)
}

fn is_wgsl_ident_continue(ch: char) -> bool {
    ch == '_' || unicode_ident::is_xid_continue(ch)
}

/// Tokenizes comment-stripped WGSL source using exact WGSL Section 4.1
/// blankspace rules.
fn tokenize_wgsl(stripped: &str) -> Vec<WgslToken<'_>> {
    let mut tokens = Vec::new();
    let mut iter = stripped.char_indices().peekable();

    while let Some((idx, ch)) = iter.next() {
        if is_wgsl_blankspace(ch) {
            continue;
        }
        match ch {
            '@' => tokens.push(WgslToken::At),
            '(' => tokens.push(WgslToken::LParen),
            ')' => tokens.push(WgslToken::RParen),
            '{' => tokens.push(WgslToken::LBrace),
            '}' => tokens.push(WgslToken::RBrace),
            '[' => tokens.push(WgslToken::LBracket),
            ']' => tokens.push(WgslToken::RBracket),
            '<' => tokens.push(WgslToken::LAngle),
            '>' => tokens.push(WgslToken::RAngle),
            c if c.is_ascii_digit() => {
                let mut end = idx + c.len_utf8();
                while let Some(&(next_idx, next_ch)) = iter.peek() {
                    if next_ch.is_ascii_alphanumeric() || next_ch == '_' || next_ch == '.' {
                        end = next_idx + next_ch.len_utf8();
                        iter.next();
                    } else {
                        break;
                    }
                }
                tokens.push(WgslToken::Number(&stripped[idx..end]));
            }
            c if is_wgsl_ident_start(c) => {
                let mut end = idx + c.len_utf8();
                while let Some(&(next_idx, next_ch)) = iter.peek() {
                    if is_wgsl_ident_continue(next_ch) {
                        end = next_idx + next_ch.len_utf8();
                        iter.next();
                    } else {
                        break;
                    }
                }
                tokens.push(WgslToken::Ident(&stripped[idx..end]));
            }
            other => tokens.push(WgslToken::Punct(other)),
        }
    }

    tokens
}

fn check_balanced_delimiters(tokens: &[WgslToken<'_>]) -> Result<(), ShaderError> {
    let mut stack: Vec<char> = Vec::new();
    for &tok in tokens {
        match tok {
            WgslToken::LParen => stack.push('('),
            WgslToken::LBrace => stack.push('{'),
            WgslToken::LBracket => stack.push('['),
            WgslToken::RParen | WgslToken::RBrace | WgslToken::RBracket => {
                let (expected, closing) = match tok {
                    WgslToken::RParen => ('(', ')'),
                    WgslToken::RBrace => ('{', '}'),
                    _ => ('[', ']'),
                };
                if stack.pop() != Some(expected) {
                    return Err(ShaderError::MalformedSource {
                        reason: format!("unmatched `{closing}` delimiter"),
                    });
                }
            }
            _ => {}
        }
    }
    if let Some(open) = stack.pop() {
        return Err(ShaderError::MalformedSource {
            reason: format!("unclosed `{open}` delimiter"),
        });
    }
    Ok(())
}

fn has_attribute_tok(tokens: &[WgslToken<'_>], attr_name: &str) -> bool {
    tokens
        .windows(2)
        .any(|w| matches!(w, [WgslToken::At, WgslToken::Ident(name)] if *name == attr_name))
}

fn contains_var_address_space_tok(tokens: &[WgslToken<'_>], space: &str) -> bool {
    tokens.windows(3).any(|w| {
        matches!(
            w,
            [
                WgslToken::Ident("var"),
                WgslToken::LAngle,
                WgslToken::Ident(s)
            ] if *s == space
        )
    })
}

fn contains_ident_tok(tokens: &[WgslToken<'_>], name: &str) -> bool {
    tokens
        .iter()
        .any(|t| matches!(t, WgslToken::Ident(id) if *id == name))
}

fn contains_ident_prefix_tok(tokens: &[WgslToken<'_>], prefix: &str) -> bool {
    tokens
        .iter()
        .any(|t| matches!(t, WgslToken::Ident(id) if id.starts_with(prefix)))
}

fn skip_balanced(
    tokens: &[WgslToken<'_>],
    start: usize,
    open: WgslToken<'_>,
    close: WgslToken<'_>,
) -> Option<usize> {
    if tokens.get(start) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    let mut idx = start;
    while idx < tokens.len() {
        if tokens[idx] == open {
            depth += 1;
        } else if tokens[idx] == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx + 1);
            }
        }
        idx += 1;
    }
    None
}

/// Verifies a top-level entry point exists with a contiguous attribute list
/// containing `@<stage_attr>`, followed by `fn <fn_name>(<balanced>) ... { <balanced> }`.
fn has_complete_staged_entry_fn(tokens: &[WgslToken<'_>], stage_attr: &str, fn_name: &str) -> bool {
    let mut i = 0usize;
    let mut brace_depth = 0usize;

    while i < tokens.len() {
        match tokens[i] {
            WgslToken::LBrace => {
                brace_depth += 1;
                i += 1;
                continue;
            }
            WgslToken::RBrace => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            WgslToken::At if brace_depth == 0 => {}
            _ => {
                i += 1;
                continue;
            }
        }

        // Parse contiguous attributes at module scope.
        let mut cur = i;
        let mut saw_stage = false;
        while cur < tokens.len() && tokens[cur] == WgslToken::At {
            cur += 1;
            if let Some(WgslToken::Ident(attr)) = tokens.get(cur) {
                if *attr == stage_attr {
                    saw_stage = true;
                }
                cur += 1;
                if tokens.get(cur) == Some(&WgslToken::LParen) {
                    let Some(after_args) =
                        skip_balanced(tokens, cur, WgslToken::LParen, WgslToken::RParen)
                    else {
                        return false;
                    };
                    cur = after_args;
                }
            } else {
                break;
            }
        }

        if saw_stage
            && tokens.get(cur) == Some(&WgslToken::Ident("fn"))
            && tokens.get(cur + 1) == Some(&WgslToken::Ident(fn_name))
            && tokens.get(cur + 2) == Some(&WgslToken::LParen)
            && let Some(mut sig_cur) =
                skip_balanced(tokens, cur + 2, WgslToken::LParen, WgslToken::RParen)
        {
            // Either `{` immediately follows the parameter list, or a `-> <ret_type>`
            // return clause precedes `{`. Reject other module-level declaration
            // keywords so `@fragment fn fs_main() fn helper() {}` cannot borrow
            // `helper`'s body.
            if tokens.get(sig_cur) == Some(&WgslToken::LBrace) {
                if skip_balanced(tokens, sig_cur, WgslToken::LBrace, WgslToken::RBrace).is_some() {
                    return true;
                }
                return false;
            }
            if tokens.get(sig_cur) == Some(&WgslToken::Punct('-'))
                && tokens.get(sig_cur + 1) == Some(&WgslToken::RAngle)
            {
                sig_cur += 2;
                // Consume zero or more return attributes (`@location(0)`, `@builtin(...)`, etc.).
                while sig_cur < tokens.len() && tokens[sig_cur] == WgslToken::At {
                    sig_cur += 1;
                    if !matches!(tokens.get(sig_cur), Some(WgslToken::Ident(_))) {
                        sig_cur = tokens.len();
                        break;
                    }
                    sig_cur += 1;
                    if tokens.get(sig_cur) == Some(&WgslToken::LParen) {
                        let Some(after_args) =
                            skip_balanced(tokens, sig_cur, WgslToken::LParen, WgslToken::RParen)
                        else {
                            return false;
                        };
                        sig_cur = after_args;
                    }
                }
                // Require an actual return type identifier (not a keyword or literal),
                // optionally followed by balanced template arguments `<...>`, then `{`.
                if let Some(WgslToken::Ident(ty_name)) = tokens.get(sig_cur)
                    && !matches!(
                        *ty_name,
                        "fn" | "var"
                            | "struct"
                            | "const"
                            | "override"
                            | "alias"
                            | "enable"
                            | "diagnostic"
                            | "requires"
                            | "let"
                            | "return"
                            | "if"
                            | "else"
                            | "for"
                            | "while"
                            | "loop"
                            | "switch"
                    )
                {
                    sig_cur += 1;
                    if tokens.get(sig_cur) == Some(&WgslToken::LAngle) {
                        let Some(after_ty_args) =
                            skip_balanced(tokens, sig_cur, WgslToken::LAngle, WgslToken::RAngle)
                        else {
                            return false;
                        };
                        sig_cur = after_ty_args;
                    }
                    if tokens.get(sig_cur) == Some(&WgslToken::LBrace)
                        && skip_balanced(tokens, sig_cur, WgslToken::LBrace, WgslToken::RBrace)
                            .is_some()
                    {
                        return true;
                    }
                }
            }
        }

        i = cur.max(i + 1);
    }

    false
}

/// Statically validates pack-supplied WGSL `source` against `spec` and `limits`
/// using WGSL Section 4.1 line-break and blankspace rules, balanced delimiter
/// checking, forbidden-construct rejection, and complete entry-point checks.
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
    let lines = count_wgsl_lines(source);
    if lines > limits.max_lines {
        errors.push(ShaderError::LimitExceeded {
            limit: "line count",
            found: lines,
            max: limits.max_lines,
        });
    }
    if source.chars().all(is_wgsl_blankspace) {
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

    let tokens = tokenize_wgsl(&stripped);
    if let Err(err) = check_balanced_delimiters(&tokens) {
        errors.push(err);
    }

    // Reject compute/storage/workgroup/atomic/barrier constructs across all render-only slots.
    if has_attribute_tok(&tokens, "compute") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "@compute",
        });
    }
    if has_attribute_tok(&tokens, "workgroup_size") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "@workgroup_size",
        });
    }
    if contains_var_address_space_tok(&tokens, "storage") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "var<storage>",
        });
    }
    if contains_var_address_space_tok(&tokens, "workgroup") {
        errors.push(ShaderError::ForbiddenConstruct {
            construct: "var<workgroup>",
        });
    }
    if contains_ident_prefix_tok(&tokens, "texture_storage_") {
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
        if contains_ident_tok(&tokens, forbidden) {
            errors.push(ShaderError::ForbiddenConstruct {
                construct: forbidden,
            });
        }
    }
    if !limits.allow_f16 && contains_ident_tok(&tokens, "f16") {
        errors.push(ShaderError::ForbiddenConstruct { construct: "f16" });
    }

    // Require complete top-level staged entry points for the slot's pipeline stage.
    if !has_complete_staged_entry_fn(&tokens, "fragment", &spec.fragment_entry) {
        errors.push(ShaderError::MissingEntryPoint {
            stage_attr: "@fragment",
            entry_name: spec.fragment_entry.clone(),
        });
    }
    if spec.stage == ShaderStage::VertexAndFragment {
        let vert_name = spec.vertex_entry.as_deref().unwrap_or("vs_main");
        if !has_complete_staged_entry_fn(&tokens, "vertex", vert_name) {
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
    /// On validation failure, clears any active override (reverting fail-closed
    /// to the slot's built-in shader), records a [`ShaderDiagnostic`], and
    /// returns `Ok(false)`. Returns `Err(ShaderError::UnknownSlot)` only when
    /// `slot_id` is not registered.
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

    /// Records a backend compilation failure (for example from Naga/wgpu) for
    /// the active override on `slot_id`, reverting fail-closed to the built-in
    /// shader and recording a [`ShaderDiagnostic`] attributing the failure to
    /// the override's owning pack.
    ///
    /// Returns `Ok(true)` if an active mod override was reverted to fallback,
    /// `Ok(false)` if the slot was already using its built-in shader, or
    /// `Err(ShaderError::UnknownSlot)` if `slot_id` is not registered.
    pub fn mark_compile_failed(
        &mut self,
        slot_id: &str,
        reason: impl Into<String>,
    ) -> Result<bool, ShaderError> {
        let Some(entry) = self.slots.get_mut(slot_id) else {
            return Err(ShaderError::UnknownSlot {
                slot_id: slot_id.to_owned(),
            });
        };
        let Some((owner, _)) = entry.override_src.take() else {
            return Ok(false);
        };
        entry.used_fallback = true;
        self.diagnostics.push(ShaderDiagnostic {
            slot_id: slot_id.to_owned(),
            owner,
            errors: vec![ShaderError::CompileFailed {
                reason: reason.into(),
            }],
        });
        Ok(true)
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

    /// All fallback diagnostics recorded during override validation or backend
    /// compilation failures.
    #[must_use]
    pub fn diagnostics(&self) -> &[ShaderDiagnostic] {
        &self.diagnostics
    }
}
