//! The shareability guard: what an author must know, or may not do, before
//! exporting an overlay for other players.
//!
//! - A `Base` pack is never shareable; only overlays are audited.
//! - `assets/<path>` that is byte for byte the root's file is a leak and
//!   always refused, and so is a new family member (`patches/<path>` with
//!   no root file there) whose JSON value equals another member the root
//!   ships: a copy of root data under a new name.
//! - Content derived from the root (a replaced root asset, a whole
//!   replacement of a non-empty root list or table, a resized root grid) is
//!   refused by the strict export unless the author passes the explicit
//!   derived-content opt-in, and is a note in the plain audit.

use crate::compose::{DocPatch, parse_doc_patch};
use crate::content::{ASSETS_DIR, ContentSpec, PATCHES_DIR, Placement};
use crate::discovery::OpenPack;
use crate::error::Seg;
use crate::loader::Content;
use crate::manifest::{GameExt, PackId, PackKind};
use crate::node::Node;
use crate::patch::{Patch, TablePatch};
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{RelPath, read_json};
use kit_diag::SourceMap;

/// Something an author must know before sharing a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShareNotice {
    /// `assets/<path>` is byte for byte the root's file (a leak; refused).
    IdenticalRootAsset {
        /// Asset path.
        path: RelPath,
    },
    /// `patches/<path>` adds a family member whose JSON value equals root
    /// member `of` (a leak; refused).
    CopiedRootMember {
        /// The added member.
        path: RelPath,
        /// The root member it copies.
        of: RelPath,
    },
    /// `assets/<path>` replaces a root file.
    ReplacedRootAsset {
        /// Asset path.
        path: RelPath,
    },
    /// A patch writes a whole list over a non-empty root list.
    WholeRootList {
        /// Patch file.
        file: RelPath,
        /// Where, inside the document.
        path: Vec<Seg>,
    },
    /// A patch replaces a whole non-empty root table.
    WholeRootTable {
        /// Patch file.
        file: RelPath,
        /// Where, inside the document.
        path: Vec<Seg>,
    },
    /// A patch writes a grid whose dimensions differ from the root's.
    ResizedRootGrid {
        /// Patch file.
        file: RelPath,
        /// Where, inside the document.
        path: Vec<Seg>,
    },
}

impl ShareNotice {
    /// Whether this notice always blocks sharing (an unmodified root copy).
    #[must_use]
    pub const fn is_leak(&self) -> bool {
        matches!(
            self,
            Self::IdenticalRootAsset { .. } | Self::CopiedRootMember { .. }
        )
    }

    /// Whether this notice marks content derived from the root, which the
    /// strict export refuses without the derived-content opt-in.
    #[must_use]
    pub const fn is_derived(&self) -> bool {
        !self.is_leak()
    }

    fn file(&self) -> &RelPath {
        match self {
            Self::IdenticalRootAsset { path }
            | Self::ReplacedRootAsset { path }
            | Self::CopiedRootMember { path, .. } => path,
            Self::WholeRootList { file, .. }
            | Self::WholeRootTable { file, .. }
            | Self::ResizedRootGrid { file, .. } => file,
        }
    }
}

/// Why a pack cannot be shared.
#[derive(Debug)]
#[non_exhaustive]
pub enum ShareError {
    /// `Base` packs hold the game's own data and are never shareable.
    BaseKind {
        /// Pack id.
        id: PackId,
    },
    /// The audit compares overlays against a root; this pack is not one.
    NotAnOverlay {
        /// Pack id.
        id: PackId,
        /// Its kind.
        kind: PackKind,
    },
    /// Blocking notices: leaks, and derived content without the opt-in
    /// (each also as a [`KitPackErrorKind::DerivedContent`] error).
    Refused {
        /// Every blocking notice.
        notices: Vec<ShareNotice>,
        /// One located error per derived notice.
        errors: Vec<KitPackError>,
    },
    /// A file could not be read or parsed.
    Read(KitPackError),
}

/// Whether the strict export accepts content derived from the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Derived {
    /// Refuse it (the default).
    #[default]
    Refuse,
    /// The author attests the derived content is theirs to share.
    Allow,
}

/// Audits `overlay` against the `root` it was authored for;
/// `root_content` is `root` loaded alone.
///
/// Bound shorthand keys (and `$add` rows using shorthands) are stripped from
/// patches without expanding codecs before checking shareability; use
/// [`crate::loader::load`] or [`crate::loader::check`] to validate
/// shorthand expansion and semantics.
///
/// # Errors
///
/// A file of either pack could not be read or parsed, or a patch (after
/// stripping valid record and `$add` shorthands) does not parse or places
/// a shorthand inside a complete value (`$replace`, enclosing `$add`).
pub fn audit_shareability<Ext: GameExt>(
    spec: &ContentSpec,
    overlay: &OpenPack<Ext>,
    root: &OpenPack<Ext>,
    root_content: &mut Content,
    sources: &mut SourceMap,
) -> Result<Vec<ShareNotice>, KitPackError> {
    let mut notices = Vec::new();
    let files = overlay
        .source
        .list()
        .map_err(|e| KitPackError::from(KitPackErrorKind::Source(e)))?;
    for path in files {
        if let Some(target) = path.strip_dir(ASSETS_DIR) {
            let Ok(root_bytes) = root.source.read(&target) else {
                continue;
            };
            let bytes = overlay
                .source
                .read(&path)
                .map_err(|e| KitPackError::from(KitPackErrorKind::Source(e)))?;
            notices.push(if bytes == root_bytes {
                ShareNotice::IdenticalRootAsset { path: target }
            } else {
                ShareNotice::ReplacedRootAsset { path: target }
            });
        } else if let Some(target) = path.strip_dir(PATCHES_DIR) {
            let Some(owner) = spec.owner(&target) else {
                continue;
            };
            if root.source.read(&target).is_err() && is_family(spec, owner.spec) {
                if let Some(of) = copied_member(spec, owner.spec, overlay, root, &path, sources)? {
                    notices.push(ShareNotice::CopiedRootMember { path: target, of });
                }
                continue;
            }
            let Ok(base) = root_content.doc(&owner.doc, sources) else {
                continue;
            };
            let base = base.clone();
            let (file, node) =
                read_json(sources, overlay.source.as_ref(), &path).map_err(KitPackError::file)?;
            let doc = &spec.pack().docs[owner.spec];
            let bindings: Vec<_> = spec.bindings(owner.spec).collect();
            let mut values =
                std::collections::BTreeMap::from([(owner.member.clone(), node.to_value())]);
            if !bindings.is_empty() {
                crate::loader::shorthand::strip(doc, &bindings, &mut values).map_err(|f| {
                    let at = crate::report::locate(sources, file, f.pointer);
                    KitPackError::new(*f.kind, Some(at))
                })?;
            }
            let wire = crate::loader::doc::wire_of(doc.layout, values);
            let patch = parse_doc_patch(doc, &wire, &overlay.manifest.capabilities)
                .map_err(|e| KitPackError::patch(sources, file, &e))?;
            let mut found = Vec::new();
            match &patch {
                DocPatch::File(p) => walk(p, &base, &mut Vec::new(), &mut found),
                DocPatch::Dir(tables) => {
                    for tp in tables.values() {
                        walk_table(tp, &base, &mut Vec::new(), &mut found);
                    }
                }
            }
            notices.extend(found.into_iter().map(|(kind, at)| kind(path.clone(), at)));
        }
    }
    Ok(notices)
}

/// [`audit_shareability`] for export: refuses `Base` packs and leaks
/// always, and derived content unless `derived` is [`Derived::Allow`].
/// Returns the non-blocking notes on success.
///
/// # Errors
///
/// See [`ShareError`].
pub fn ensure_shareable<Ext: GameExt>(
    spec: &ContentSpec,
    pack: &OpenPack<Ext>,
    root: &OpenPack<Ext>,
    root_content: &mut Content,
    derived: Derived,
    sources: &mut SourceMap,
) -> Result<Vec<ShareNotice>, ShareError> {
    let id = pack.manifest.id.clone();
    match pack.manifest.kind {
        PackKind::Base => return Err(ShareError::BaseKind { id }),
        PackKind::Overlay => {}
        kind => return Err(ShareError::NotAnOverlay { id, kind }),
    }
    let notices =
        audit_shareability(spec, pack, root, root_content, sources).map_err(ShareError::Read)?;
    let blocks = |n: &ShareNotice| n.is_leak() || (n.is_derived() && derived == Derived::Refuse);
    let (blocking, notes): (Vec<_>, Vec<_>) = notices.into_iter().partition(blocks);
    if blocking.is_empty() {
        return Ok(notes);
    }
    let errors = blocking
        .iter()
        .filter(|n| n.is_derived())
        .map(|n| {
            KitPackError::from(KitPackErrorKind::DerivedContent {
                path: n.file().clone(),
            })
            .in_pack(&id)
        })
        .collect();
    Err(ShareError::Refused {
        notices: blocking,
        errors,
    })
}

fn is_family(spec: &ContentSpec, doc: &str) -> bool {
    spec.docs()
        .get(doc)
        .is_some_and(|e| matches!(e.placement, Placement::EachFile { .. }))
}

/// The root member of family `family` whose JSON value equals the member
/// `overlay` adds at `path`, if any.
fn copied_member<Ext>(
    spec: &ContentSpec,
    family: &str,
    overlay: &OpenPack<Ext>,
    root: &OpenPack<Ext>,
    path: &RelPath,
    sources: &mut SourceMap,
) -> Result<Option<RelPath>, KitPackError> {
    let (_, added) =
        read_json(sources, overlay.source.as_ref(), path).map_err(KitPackError::file)?;
    let added = added.to_value();
    let files = root
        .source
        .list()
        .map_err(|e| KitPackError::from(KitPackErrorKind::Source(e)))?;
    for member in files {
        if spec.owner(&member).is_none_or(|o| o.spec != family) {
            continue;
        }
        let (_, node) =
            read_json(sources, root.source.as_ref(), &member).map_err(KitPackError::file)?;
        if node.to_value() == added {
            return Ok(Some(member));
        }
    }
    Ok(None)
}

type NoticeOf = fn(RelPath, Vec<Seg>) -> ShareNotice;

fn walk(p: &Patch, base: &Node, at: &mut Vec<Seg>, out: &mut Vec<(NoticeOf, Vec<Seg>)>) {
    match (p, base) {
        (Patch::Set(Node::List(_)), Node::List(items)) if !items.is_empty() => {
            out.push((
                |file, path| ShareNotice::WholeRootList { file, path },
                at.clone(),
            ));
        }
        (Patch::Replace(Node::Grid(new)), Node::Grid(old)) => {
            let dims = |g: &Vec<Vec<serde_json::Value>>| (g.len(), g.first().map_or(0, Vec::len));
            if dims(new) != dims(old) {
                out.push((
                    |file, path| ShareNotice::ResizedRootGrid { file, path },
                    at.clone(),
                ));
            }
        }
        (Patch::Replace(_), Node::Table(t)) if !t.rows.is_empty() => {
            out.push((
                |file, path| ShareNotice::WholeRootTable { file, path },
                at.clone(),
            ));
        }
        (Patch::Fields(fields), Node::Struct(members)) => {
            for (name, sub) in fields {
                if let Some(b) = members.get(name) {
                    at.push(Seg::Field(name.clone()));
                    walk(sub, b, at, out);
                    at.pop();
                }
            }
        }
        (Patch::Table(tp), _) => walk_table(tp, base, at, out),
        _ => {}
    }
}

fn walk_table(
    tp: &TablePatch,
    base: &Node,
    at: &mut Vec<Seg>,
    out: &mut Vec<(NoticeOf, Vec<Seg>)>,
) {
    let Node::Table(table) = base else {
        return;
    };
    for (key, sub) in &tp.edits {
        if let Some(row) = table.rows.get(key) {
            at.push(Seg::Key(key.clone()));
            walk(sub, row, at, out);
            at.pop();
        }
    }
}
