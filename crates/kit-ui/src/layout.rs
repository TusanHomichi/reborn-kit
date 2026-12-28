//! Bounded declarative UI layout trees with `{key}` data-binding templates
//! and reserved [`UiTrustZone::TrustedOverlay`] screen protection.

use crate::theme::{UiTrustZone, is_valid_token_key};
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
    /// Maximum byte length produced by [`render_template`].
    pub max_rendered_bytes: usize,
}

impl Default for UiLayoutLimits {
    fn default() -> Self {
        Self {
            max_depth: 16,
            max_nodes: 512,
            max_text_bytes: 1024,
            max_id_bytes: 64,
            max_rendered_bytes: 2048,
        }
    }
}

/// Validation error on a [`UiScreenSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiLayoutError {
    /// Screen or node identifier was invalid.
    InvalidId {
        /// Offending id.
        id: String,
    },
    /// A mod pack attempted to declare or override a reserved trusted overlay
    /// screen ID or claimed [`UiTrustZone::TrustedOverlay`].
    TrustedOverlayProtected {
        /// Screen id.
        screen_id: String,
    },
    /// Tree depth, node count, or text length exceeded [`UiLayoutLimits`].
    LimitExceeded {
        /// Exceeded bound name.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Referenced asset stem was not a valid pack-relative path.
    InvalidAssetStem {
        /// Offending stem.
        stem: String,
    },
    /// Style color/spacing token or binding key was invalid.
    InvalidReference {
        /// Field name.
        field: &'static str,
        /// Rejected value.
        value: String,
    },
}

impl fmt::Display for UiLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNode {
    /// Optional stable node identifier for patching/inspection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Widget kind and payload.
    #[serde(flatten)]
    pub kind: UiNodeKind,
    /// Visual style references.
    #[serde(default)]
    pub style: UiStyle,
    /// Child nodes.
    #[serde(default)]
    pub children: Vec<UiNode>,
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
    /// Validates this screen specification against `limits`.
    ///
    /// When `from_mod_pack` is `true`, rejects any screen claiming
    /// [`UiTrustZone::TrustedOverlay`] or matching `reserved_trusted_ids`.
    ///
    /// # Errors
    ///
    /// Returns every [`UiLayoutError`] found.
    pub fn validate(
        &self,
        limits: &UiLayoutLimits,
        from_mod_pack: bool,
        reserved_trusted_ids: &BTreeSet<String>,
    ) -> Result<(), Vec<UiLayoutError>> {
        let mut errors = Vec::new();
        if !is_valid_token_key(&self.id, limits.max_id_bytes) {
            errors.push(UiLayoutError::InvalidId {
                id: self.id.clone(),
            });
        }
        if from_mod_pack
            && (self.trust_zone == UiTrustZone::TrustedOverlay
                || reserved_trusted_ids.contains(&self.id))
        {
            errors.push(UiLayoutError::TrustedOverlayProtected {
                screen_id: self.id.clone(),
            });
        }

        let mut node_count = 0usize;
        let mut hit_node_limit = false;
        validate_node(
            &self.root,
            1,
            limits,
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

fn validate_node(
    node: &UiNode,
    depth: usize,
    limits: &UiLayoutLimits,
    node_count: &mut usize,
    hit_node_limit: &mut bool,
    errors: &mut Vec<UiLayoutError>,
) {
    *node_count = node_count.saturating_add(1);
    if *node_count > limits.max_nodes {
        if !*hit_node_limit {
            *hit_node_limit = true;
            errors.push(UiLayoutError::LimitExceeded {
                limit: "node count",
                found: *node_count,
                max: limits.max_nodes,
            });
        }
        return;
    }
    if depth > limits.max_depth {
        errors.push(UiLayoutError::LimitExceeded {
            limit: "tree depth",
            found: depth,
            max: limits.max_depth,
        });
        return;
    }

    if let Some(id) = &node.id
        && !is_valid_token_key(id, limits.max_id_bytes)
    {
        errors.push(UiLayoutError::InvalidId { id: id.clone() });
    }

    let check_ref = |field: &'static str, opt: &Option<String>, errs: &mut Vec<UiLayoutError>| {
        if let Some(val) = opt
            && !is_valid_token_key(val, limits.max_id_bytes)
        {
            errs.push(UiLayoutError::InvalidReference {
                field,
                value: val.clone(),
            });
        }
    };
    check_ref("bg", &node.style.bg, errors);
    check_ref("fg", &node.style.fg, errors);
    check_ref("border", &node.style.border, errors);
    check_ref("font", &node.style.font, errors);
    check_ref("visible_when", &node.style.visible_when, errors);

    match &node.kind {
        UiNodeKind::Text { template } => {
            if template.len() > limits.max_text_bytes {
                errors.push(UiLayoutError::LimitExceeded {
                    limit: "text template bytes",
                    found: template.len(),
                    max: limits.max_text_bytes,
                });
            }
        }
        UiNodeKind::Bar { value_key, max_key } => {
            if !is_valid_token_key(value_key, limits.max_id_bytes) {
                errors.push(UiLayoutError::InvalidReference {
                    field: "value_key",
                    value: value_key.clone(),
                });
            }
            if !is_valid_token_key(max_key, limits.max_id_bytes) {
                errors.push(UiLayoutError::InvalidReference {
                    field: "max_key",
                    value: max_key.clone(),
                });
            }
        }
        UiNodeKind::Image { asset_stem } => {
            if RelPath::parse(asset_stem).is_err() {
                errors.push(UiLayoutError::InvalidAssetStem {
                    stem: asset_stem.clone(),
                });
            }
        }
        UiNodeKind::List { items_key } => {
            if !is_valid_token_key(items_key, limits.max_id_bytes) {
                errors.push(UiLayoutError::InvalidReference {
                    field: "items_key",
                    value: items_key.clone(),
                });
            }
        }
        UiNodeKind::Panel
        | UiNodeKind::Row
        | UiNodeKind::Column
        | UiNodeKind::Stack
        | UiNodeKind::Spacer { .. } => {}
    }

    for child in &node.children {
        validate_node(child, depth + 1, limits, node_count, hit_node_limit, errors);
    }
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
    let bytes = template.as_bytes();
    let mut i = 0usize;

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

    while i < bytes.len() && out.len() < max_bytes {
        if bytes[i] == b'{' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if !push_bounded(&mut out, "{") {
                    break;
                }
                i += 2;
                continue;
            }
            if let Some(rel_end) = template[i + 1..].find(['}', '{'])
                && template.as_bytes()[i + 1 + rel_end] == b'}'
            {
                let key = &template[i + 1..i + 1 + rel_end];
                let replacement = bindings
                    .get(key)
                    .map(String::as_str)
                    .unwrap_or(&template[i..=i + 1 + rel_end]);
                if !push_bounded(&mut out, replacement) {
                    break;
                }
                i += rel_end + 2;
                continue;
            }
        } else if bytes[i] == b'}' && i + 1 < bytes.len() && bytes[i + 1] == b'}' {
            if !push_bounded(&mut out, "}") {
                break;
            }
            i += 2;
            continue;
        }

        let ch = template[i..].chars().next().expect("valid utf-8 boundary");
        let len = ch.len_utf8();
        if !push_bounded(&mut out, &template[i..i + len]) {
            break;
        }
        i += len;
    }

    out
}
