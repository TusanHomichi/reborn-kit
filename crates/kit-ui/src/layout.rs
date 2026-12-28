//! Bounded declarative UI layout trees with `{key}` data-binding templates
//! and reserved [`UiTrustZone::TrustedOverlay`] screen protection.

use crate::theme::{UiTrustZone, is_valid_token_key, truncate_snippet};
use kit_pack::source::RelPath;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Static safety limits for validating a [`UiScreenSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiLayoutLimits {
    /// Maximum nesting depth of [`UiNode`] children.
    pub max_depth: usize,
    /// Maximum total [`UiNode`] count in one screen tree.
    pub max_nodes: usize,
    /// Maximum byte length of any single text template.
    pub max_text_bytes: usize,
    /// Maximum byte length of any screen/node/token identifier.
    pub max_id_bytes: usize,
    /// Maximum byte length of any image asset stem.
    pub max_stem_bytes: usize,
    /// Maximum byte length produced by [`render_template`].
    pub max_rendered_bytes: usize,
    /// Maximum JSON input size in bytes for [`UiScreenSpec::from_json_bounded`].
    pub max_json_bytes: usize,
    /// Maximum validation diagnostics collected before stopping early
    /// (values below `1` are clamped to `1` so failures always report at least
    /// one diagnostic).
    pub max_diagnostics: usize,
}

impl Default for UiLayoutLimits {
    fn default() -> Self {
        Self {
            max_depth: 16,
            max_nodes: 512,
            max_text_bytes: 1024,
            max_id_bytes: 64,
            max_stem_bytes: 256,
            max_rendered_bytes: 2048,
            max_json_bytes: 256 * 1024,
            max_diagnostics: 64,
        }
    }
}

/// Validation error on a [`UiScreenSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiLayoutError {
    /// Input JSON failed strict deserialization or exceeded `max_json_bytes`.
    InvalidJson {
        /// Diagnostic detail (truncated).
        reason: String,
    },
    /// Screen or node identifier was invalid.
    InvalidId {
        /// Offending id (truncated).
        id: String,
    },
    /// A mod pack attempted to declare or override a reserved trusted overlay
    /// screen ID or claimed [`UiTrustZone::TrustedOverlay`].
    TrustedOverlayProtected {
        /// Screen id (truncated).
        screen_id: String,
    },
    /// Tree depth, node count, JSON size, or text length exceeded [`UiLayoutLimits`].
    LimitExceeded {
        /// Exceeded bound name.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Referenced asset stem was overly long or not a valid pack-relative path.
    InvalidAssetStem {
        /// Offending stem (truncated).
        stem: String,
    },
    /// Style color/spacing token or binding key was invalid.
    InvalidReference {
        /// Field name.
        field: &'static str,
        /// Rejected value (truncated).
        value: String,
    },
}

impl fmt::Display for UiLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson { reason } => write!(f, "invalid UI layout JSON: {reason}"),
            Self::InvalidId { id } => write!(f, "invalid UI identifier `{id}`"),
            Self::TrustedOverlayProtected { screen_id } => write!(
                f,
                "screen `{screen_id}` is a protected trusted overlay and cannot be overridden by mods"
            ),
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "UI layout {limit} ({found}) exceeds maximum of {max}")
            }
            Self::InvalidAssetStem { stem } => {
                write!(f, "invalid UI asset stem `{stem}`")
            }
            Self::InvalidReference { field, value } => {
                write!(f, "invalid UI {field} reference `{value}`")
            }
        }
    }
}

impl std::error::Error for UiLayoutError {}

/// Optional visual styling attached to a [`UiNode`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiStyle {
    /// Theme color token for node background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    /// Theme color token for foreground text/fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<String>,
    /// Theme color token for border stroke.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    /// Theme font token for text nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// Padding in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<u16>,
    /// Child gap in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<u16>,
    /// Fixed width in logical pixels (`None` = auto/flex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    /// Fixed height in logical pixels (`None` = auto/flex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
    /// Optional boolean binding key gating visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<String>,
}

/// Declarative widget kind for a [`UiNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiNodeKind {
    /// Generic container panel.
    Panel,
    /// Horizontal flex row.
    Row,
    /// Vertical flex column.
    Column,
    /// Overlapping stack container.
    Stack,
    /// Text widget supporting `{key}` template substitution.
    Text {
        /// Static text or `{key}` template string.
        template: String,
    },
    /// Progress/meter bar bound to current and max keys (e.g. HP, fuel, clock).
    Bar {
        /// Binding key for current value.
        value_key: String,
        /// Binding key for maximum value.
        max_key: String,
    },
    /// Logical image/icon resolved via `kit_pack::Content::resolve_candidates`.
    Image {
        /// Logical asset stem without extension (e.g. `"ui/icon"`).
        asset_stem: String,
    },
    /// Repeating list container bound to a data-source key.
    List {
        /// Binding key naming the list items collection.
        items_key: String,
    },
    /// Fixed-size empty spacer.
    Spacer {
        /// Spacer extent in logical pixels.
        size: u16,
    },
}

/// One node in a declarative [`UiScreenSpec`] tree.
///
/// Serializes and deserializes as a strict internally tagged JSON object
/// (`{"kind": "panel", "id": ..., "style": ..., "children": [...]}`) with
/// unknown fields rejected at every node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiNode {
    /// Optional stable node identifier for patching/inspection.
    pub id: Option<String>,
    /// Widget kind and payload.
    pub kind: UiNodeKind,
    /// Visual style references.
    pub style: UiStyle,
    /// Child nodes.
    pub children: Vec<UiNode>,
}

fn is_default_style(style: &UiStyle) -> bool {
    *style == UiStyle::default()
}

/// Strict wire representation avoiding `#[serde(flatten)]` + `deny_unknown_fields`
/// incompatibilities while preserving the clean flat JSON node schema.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum UiNodeWire {
    Panel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Row {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Column {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Stack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Text {
        template: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Bar {
        value_key: String,
        max_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Image {
        asset_stem: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    List {
        items_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
    Spacer {
        size: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_style")]
        style: UiStyle,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<UiNode>,
    },
}

impl From<UiNodeWire> for UiNode {
    fn from(wire: UiNodeWire) -> Self {
        match wire {
            UiNodeWire::Panel {
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Panel,
                style,
                children,
            },
            UiNodeWire::Row {
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Row,
                style,
                children,
            },
            UiNodeWire::Column {
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Column,
                style,
                children,
            },
            UiNodeWire::Stack {
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Stack,
                style,
                children,
            },
            UiNodeWire::Text {
                template,
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Text { template },
                style,
                children,
            },
            UiNodeWire::Bar {
                value_key,
                max_key,
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Bar { value_key, max_key },
                style,
                children,
            },
            UiNodeWire::Image {
                asset_stem,
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Image { asset_stem },
                style,
                children,
            },
            UiNodeWire::List {
                items_key,
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::List { items_key },
                style,
                children,
            },
            UiNodeWire::Spacer {
                size,
                id,
                style,
                children,
            } => Self {
                id,
                kind: UiNodeKind::Spacer { size },
                style,
                children,
            },
        }
    }
}

impl Serialize for UiNode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let id = self.id.clone();
        let style = self.style.clone();
        let children = self.children.clone();
        let wire = match &self.kind {
            UiNodeKind::Panel => UiNodeWire::Panel {
                id,
                style,
                children,
            },
            UiNodeKind::Row => UiNodeWire::Row {
                id,
                style,
                children,
            },
            UiNodeKind::Column => UiNodeWire::Column {
                id,
                style,
                children,
            },
            UiNodeKind::Stack => UiNodeWire::Stack {
                id,
                style,
                children,
            },
            UiNodeKind::Text { template } => UiNodeWire::Text {
                template: template.clone(),
                id,
                style,
                children,
            },
            UiNodeKind::Bar { value_key, max_key } => UiNodeWire::Bar {
                value_key: value_key.clone(),
                max_key: max_key.clone(),
                id,
                style,
                children,
            },
            UiNodeKind::Image { asset_stem } => UiNodeWire::Image {
                asset_stem: asset_stem.clone(),
                id,
                style,
                children,
            },
            UiNodeKind::List { items_key } => UiNodeWire::List {
                items_key: items_key.clone(),
                id,
                style,
                children,
            },
            UiNodeKind::Spacer { size } => UiNodeWire::Spacer {
                size: *size,
                id,
                style,
                children,
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for UiNode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UiNodeWire::deserialize(deserializer).map(Self::from)
    }
}

/// Declarative specification for one UI screen or HUD panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiScreenSpec {
    /// Unique logical screen identifier (e.g. `"hud.battle"`, `"menu.title"`).
    pub id: String,
    /// Trust zone (defaults to [`UiTrustZone::Moddable`]).
    #[serde(default = "default_moddable")]
    pub trust_zone: UiTrustZone,
    /// Root node of the screen layout tree.
    pub root: UiNode,
}

const fn default_moddable() -> UiTrustZone {
    UiTrustZone::Moddable
}

impl UiScreenSpec {
    /// Parses a JSON byte slice bounded by `limits.max_json_bytes` and
    /// validates the resulting [`UiScreenSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`UiLayoutError`]s if input size, strict JSON decoding, trust
    /// zone rules, or layout limits fail.
    pub fn from_json_bounded(
        bytes: &[u8],
        limits: &UiLayoutLimits,
        from_mod_pack: bool,
        reserved_trusted_ids: &BTreeSet<String>,
    ) -> Result<Self, Vec<UiLayoutError>> {
        if bytes.len() > limits.max_json_bytes {
            return Err(vec![UiLayoutError::LimitExceeded {
                limit: "json input bytes",
                found: bytes.len(),
                max: limits.max_json_bytes,
            }]);
        }
        let screen: Self = serde_json::from_slice(bytes).map_err(|err| {
            vec![UiLayoutError::InvalidJson {
                reason: truncate_snippet(&err.to_string()),
            }]
        })?;
        screen.validate(limits, from_mod_pack, reserved_trusted_ids)?;
        Ok(screen)
    }

    /// Validates this screen specification against `limits`.
    ///
    /// When `from_mod_pack` is `true`, rejects any screen claiming
    /// [`UiTrustZone::TrustedOverlay`] or matching `reserved_trusted_ids`.
    /// Stops collecting diagnostics at `limits.max_diagnostics`.
    ///
    /// # Errors
    ///
    /// Returns up to `limits.max_diagnostics` [`UiLayoutError`]s found.
    pub fn validate(
        &self,
        limits: &UiLayoutLimits,
        from_mod_pack: bool,
        reserved_trusted_ids: &BTreeSet<String>,
    ) -> Result<(), Vec<UiLayoutError>> {
        let cap = limits.max_diagnostics.max(1);
        let mut errors = Vec::new();
        if !is_valid_token_key(&self.id, limits.max_id_bytes) {
            push_layout_err(
                &mut errors,
                cap,
                UiLayoutError::InvalidId {
                    id: truncate_snippet(&self.id),
                },
            );
        }
        if from_mod_pack
            && (self.trust_zone == UiTrustZone::TrustedOverlay
                || reserved_trusted_ids.contains(&self.id))
        {
            push_layout_err(
                &mut errors,
                cap,
                UiLayoutError::TrustedOverlayProtected {
                    screen_id: truncate_snippet(&self.id),
                },
            );
        }

        let mut node_count = 0usize;
        let mut hit_node_limit = false;
        validate_node(
            &self.root,
            1,
            limits,
            cap,
            &mut node_count,
            &mut hit_node_limit,
            &mut errors,
        );

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn push_layout_err(errors: &mut Vec<UiLayoutError>, cap: usize, err: UiLayoutError) -> bool {
    if errors.len() < cap {
        errors.push(err);
    }
    errors.len() < cap
}

fn validate_node(
    node: &UiNode,
    depth: usize,
    limits: &UiLayoutLimits,
    cap: usize,
    node_count: &mut usize,
    hit_node_limit: &mut bool,
    errors: &mut Vec<UiLayoutError>,
) {
    if errors.len() >= cap {
        return;
    }
    *node_count = node_count.saturating_add(1);
    if *node_count > limits.max_nodes {
        if !*hit_node_limit {
            *hit_node_limit = true;
            push_layout_err(
                errors,
                cap,
                UiLayoutError::LimitExceeded {
                    limit: "node count",
                    found: *node_count,
                    max: limits.max_nodes,
                },
            );
        }
        return;
    }
    if depth > limits.max_depth {
        push_layout_err(
            errors,
            cap,
            UiLayoutError::LimitExceeded {
                limit: "tree depth",
                found: depth,
                max: limits.max_depth,
            },
        );
        return;
    }

    if let Some(id) = &node.id
        && !is_valid_token_key(id, limits.max_id_bytes)
        && !push_layout_err(
            errors,
            cap,
            UiLayoutError::InvalidId {
                id: truncate_snippet(id),
            },
        )
    {
        return;
    }

    let style_refs: [(&'static str, &Option<String>); 5] = [
        ("bg", &node.style.bg),
        ("fg", &node.style.fg),
        ("border", &node.style.border),
        ("font", &node.style.font),
        ("visible_when", &node.style.visible_when),
    ];
    for (field, opt) in style_refs {
        if let Some(val) = opt
            && !is_valid_token_key(val, limits.max_id_bytes)
            && !push_layout_err(
                errors,
                cap,
                UiLayoutError::InvalidReference {
                    field,
                    value: truncate_snippet(val),
                },
            )
        {
            return;
        }
    }

    match &node.kind {
        UiNodeKind::Text { template } => {
            if template.len() > limits.max_text_bytes {
                if !push_layout_err(
                    errors,
                    cap,
                    UiLayoutError::LimitExceeded {
                        limit: "text template bytes",
                        found: template.len(),
                        max: limits.max_text_bytes,
                    },
                ) {
                    return;
                }
            } else {
                for seg in parse_template_segments(template) {
                    if let TemplateSegment::Placeholder { key, .. } = seg
                        && !is_valid_token_key(key, limits.max_id_bytes)
                        && !push_layout_err(
                            errors,
                            cap,
                            UiLayoutError::InvalidReference {
                                field: "template_placeholder",
                                value: truncate_snippet(key),
                            },
                        )
                    {
                        return;
                    }
                }
            }
        }
        UiNodeKind::Bar { value_key, max_key } => {
            if !is_valid_token_key(value_key, limits.max_id_bytes)
                && !push_layout_err(
                    errors,
                    cap,
                    UiLayoutError::InvalidReference {
                        field: "value_key",
                        value: truncate_snippet(value_key),
                    },
                )
            {
                return;
            }
            if !is_valid_token_key(max_key, limits.max_id_bytes)
                && !push_layout_err(
                    errors,
                    cap,
                    UiLayoutError::InvalidReference {
                        field: "max_key",
                        value: truncate_snippet(max_key),
                    },
                )
            {
                return;
            }
        }
        UiNodeKind::Image { asset_stem } => {
            if (asset_stem.len() > limits.max_stem_bytes || RelPath::parse(asset_stem).is_err())
                && !push_layout_err(
                    errors,
                    cap,
                    UiLayoutError::InvalidAssetStem {
                        stem: truncate_snippet(asset_stem),
                    },
                )
            {
                return;
            }
        }
        UiNodeKind::List { items_key } => {
            if !is_valid_token_key(items_key, limits.max_id_bytes)
                && !push_layout_err(
                    errors,
                    cap,
                    UiLayoutError::InvalidReference {
                        field: "items_key",
                        value: truncate_snippet(items_key),
                    },
                )
            {
                return;
            }
        }
        UiNodeKind::Panel
        | UiNodeKind::Row
        | UiNodeKind::Column
        | UiNodeKind::Stack
        | UiNodeKind::Spacer { .. } => {}
    }

    for child in &node.children {
        if errors.len() >= cap || *hit_node_limit {
            break;
        }
        validate_node(
            child,
            depth + 1,
            limits,
            cap,
            node_count,
            hit_node_limit,
            errors,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemplateSegment<'a> {
    Literal(&'a str),
    Placeholder { key: &'a str, raw: &'a str },
}

/// Shared template scanner used by both layout validation and
/// [`render_template`] so placeholder boundaries always agree.
fn parse_template_segments(template: &str) -> Vec<TemplateSegment<'_>> {
    let mut segments = Vec::new();
    let bytes = template.as_bytes();
    let mut i = 0usize;
    let mut lit_start = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'{' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if lit_start < i {
                    segments.push(TemplateSegment::Literal(&template[lit_start..i]));
                }
                segments.push(TemplateSegment::Literal("{"));
                i += 2;
                lit_start = i;
                continue;
            }
            if let Some(rel_end) = template[i + 1..].find(['}', '{'])
                && bytes[i + 1 + rel_end] == b'}'
            {
                if lit_start < i {
                    segments.push(TemplateSegment::Literal(&template[lit_start..i]));
                }
                let end = i + 1 + rel_end;
                segments.push(TemplateSegment::Placeholder {
                    key: &template[i + 1..end],
                    raw: &template[i..=end],
                });
                i = end + 1;
                lit_start = i;
                continue;
            }
        } else if bytes[i] == b'}' && i + 1 < bytes.len() && bytes[i + 1] == b'}' {
            if lit_start < i {
                segments.push(TemplateSegment::Literal(&template[lit_start..i]));
            }
            segments.push(TemplateSegment::Literal("}"));
            i += 2;
            lit_start = i;
            continue;
        }
        let ch = template[i..].chars().next().expect("valid utf-8 boundary");
        i += ch.len_utf8();
    }

    if lit_start < bytes.len() {
        segments.push(TemplateSegment::Literal(&template[lit_start..]));
    }
    segments
}

/// Renders a `{key}` UI template deterministically against `bindings`,
/// truncating cleanly on UTF-8 char boundaries at `max_bytes`.
///
/// Escaped `{{` and `}}` render literal `{` and `}`. Unknown `{key}`
/// placeholders render literally so missing bindings remain diagnosable.
#[must_use]
pub fn render_template(
    template: &str,
    bindings: &BTreeMap<String, String>,
    max_bytes: usize,
) -> String {
    let mut out = String::new();
    let push_bounded = |out: &mut String, piece: &str| -> bool {
        if out.len().saturating_add(piece.len()) <= max_bytes {
            out.push_str(piece);
            true
        } else {
            let rem = max_bytes.saturating_sub(out.len());
            let mut cut = 0usize;
            for (idx, ch) in piece.char_indices() {
                let end = idx + ch.len_utf8();
                if end <= rem {
                    cut = end;
                } else {
                    break;
                }
            }
            out.push_str(&piece[..cut]);
            false
        }
    };

    for seg in parse_template_segments(template) {
        let piece = match seg {
            TemplateSegment::Literal(lit) => lit,
            TemplateSegment::Placeholder { key, raw } => {
                bindings.get(key).map(String::as_str).unwrap_or(raw)
            }
        };
        if !push_bounded(&mut out, piece) {
            break;
        }
    }
    out
}
