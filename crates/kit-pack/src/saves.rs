//! Save isolation by pack kind and by what packs actually touched.
//!
//! The scope is decided from the loader's own record of every file each
//! active pack contributed ([`Content::packs`]), never from a second
//! directory walk or a manifest flag the author could get wrong:
//!
//! - a `Base` root with no save-affecting overlay keeps the vanilla save
//!   folder (`saves/` itself, never `saves/mods/base/`);
//! - an overlay whose every file is an asset matching the game's
//!   [`PresentationPolicy`] or a patch to (or new member of) a document the
//!   content spec marks presentation only (and whose game extension does
//!   not change what a save means) is *art-only* and keeps the vanilla
//!   folder;
//! - any other document patch, extra-directory file, non-presentation
//!   asset, game extension that affects saves, or non-`Base` root isolates
//!   saves into a profile keyed by the save-affecting pack ids in load
//!   order.

use crate::loader::{Content, FileRole};
use crate::manifest::{PackId, PackKind};
use crate::source::RelPath;
use std::path::{Path, PathBuf};

/// Folder (below the saves root) holding per-profile save folders.
pub const PROFILES_DIR: &str = "mods";

/// Longest joined profile slug before it is shortened with a hash.
pub const MAX_PLAIN_SLUG_LEN: usize = 48;

/// Assets under `dir` with one of `extensions` are presentation only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetPattern {
    /// Pack directory (`*` matches any one segment, e.g. `maps/*`).
    pub dir: &'static str,
    /// Accepted lowercase extensions, without the dot.
    pub extensions: &'static [&'static str],
}

impl AssetPattern {
    fn matches(&self, path: &RelPath) -> bool {
        let segs: Vec<&str> = path.segments().collect();
        let dir: Vec<&str> = self.dir.split('/').filter(|s| !s.is_empty()).collect();
        segs.len() > dir.len()
            && dir.iter().zip(&segs).all(|(d, s)| *d == "*" || d == s)
            && path
                .extension()
                .is_some_and(|e| self.extensions.iter().any(|x| x.eq_ignore_ascii_case(e)))
    }
}

/// The game's declaration of which assets cannot change game state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentationPolicy {
    /// Presentation-only asset patterns.
    pub patterns: &'static [AssetPattern],
}

impl PresentationPolicy {
    /// Whether an asset at `target` is presentation only.
    #[must_use]
    pub fn is_presentation(&self, target: &RelPath) -> bool {
        self.patterns.iter().any(|p| p.matches(target))
    }
}

/// Why a pack isolates saves.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveCause {
    /// A non-`Base` root replaces the game data.
    Root {
        /// The root's kind.
        kind: PackKind,
    },
    /// A document patch.
    Patch {
        /// Document file it patches.
        target: RelPath,
    },
    /// A new member of an open family.
    Added {
        /// Document file it adds.
        target: RelPath,
    },
    /// A file in a game extra directory (scripts, for example).
    Extra {
        /// File path.
        path: RelPath,
    },
    /// An asset outside the presentation policy.
    Asset {
        /// Asset path.
        target: RelPath,
    },
    /// The game extension block changes what a save means.
    GameExtension,
}

/// Where saves for the active set go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveScope {
    /// The vanilla save folder.
    Vanilla,
    /// An isolated profile folder.
    Profile {
        /// Folder name below [`PROFILES_DIR`].
        slug: String,
    },
}

/// The save decision with its evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePlan {
    /// Where saves go.
    pub scope: SaveScope,
    /// Active packs that only changed presentation.
    pub art_only: Vec<PackId>,
    /// Save-affecting packs (load order) and every file or flag that made
    /// them so.
    pub affecting: Vec<(PackId, Vec<SaveCause>)>,
}

/// Decides the save scope for loaded `content`.
#[must_use]
pub fn save_plan(content: &Content, policy: &PresentationPolicy) -> SavePlan {
    let mut art_only = Vec::new();
    let mut affecting = Vec::new();
    for pack in &content.packs {
        let mut causes = Vec::new();
        if pack.kind.is_root() {
            if pack.kind != PackKind::Base {
                causes.push(SaveCause::Root { kind: pack.kind });
            }
        } else {
            let presentation = |target: &RelPath| {
                content.spec.owner(target).is_some_and(|o| {
                    content
                        .spec
                        .docs
                        .get(o.spec)
                        .is_some_and(|e| e.presentation)
                })
            };
            for file in &pack.files {
                match file.role {
                    FileRole::Patch | FileRole::Doc | FileRole::Added
                        if presentation(&file.target) => {}
                    FileRole::Patch | FileRole::Doc => causes.push(SaveCause::Patch {
                        target: file.target.clone(),
                    }),
                    FileRole::Added => causes.push(SaveCause::Added {
                        target: file.target.clone(),
                    }),
                    FileRole::Extra => causes.push(SaveCause::Extra {
                        path: file.path.clone(),
                    }),
                    FileRole::Asset if !policy.is_presentation(&file.target) => {
                        causes.push(SaveCause::Asset {
                            target: file.target.clone(),
                        });
                    }
                    FileRole::Asset => {}
                }
            }
        }
        if pack.ext_affects_saves {
            causes.push(SaveCause::GameExtension);
        }
        if !causes.is_empty() {
            affecting.push((pack.id.clone(), causes));
        } else if !pack.kind.is_root() {
            art_only.push(pack.id.clone());
        }
    }
    let ids: Vec<&PackId> = affecting.iter().map(|(id, _)| id).collect();
    let scope = profile_slug(&ids).map_or(SaveScope::Vanilla, |slug| SaveScope::Profile { slug });
    SavePlan {
        scope,
        art_only,
        affecting,
    }
}

/// The save folder for `scope` below `saves_root`.
#[must_use]
pub fn save_dir(saves_root: &Path, scope: &SaveScope) -> PathBuf {
    match scope {
        SaveScope::Vanilla => saves_root.to_path_buf(),
        SaveScope::Profile { slug } => saves_root.join(PROFILES_DIR).join(slug),
    }
}

/// The profile slug: `None` for none; one id as is; several joined with
/// `+` up to [`MAX_PLAIN_SLUG_LEN`] bytes, else
/// `<first 16 bytes>~<n>mods~<fnv1a64 hex>`. Ids never contain `+` or `~`,
/// so the three forms cannot collide. Versions never enter the slug, so
/// updating a pack keeps its saves.
#[must_use]
pub fn profile_slug(ids: &[&PackId]) -> Option<String> {
    match ids {
        [] => None,
        [one] => Some(one.as_str().to_owned()),
        many => {
            let joined = many
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<_>>()
                .join("+");
            if joined.len() <= MAX_PLAIN_SLUG_LEN {
                return Some(joined);
            }
            let first = many[0].as_str();
            let prefix = &first[..first.len().min(16)];
            Some(format!(
                "{prefix}~{}mods~{:016x}",
                many.len(),
                fnv1a64(many)
            ))
        }
    }
}

fn fnv1a64(ids: &[&PackId]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for id in ids {
        for &byte in id.as_str().as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
        // Separator: ["a-b", "c"] and ["a", "b-c"] must differ.
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: &str) -> PackId {
        PackId::new(raw).expect("id")
    }

    #[test]
    fn slugs_follow_the_three_disjoint_forms() {
        assert_eq!(profile_slug(&[]), None);
        assert_eq!(
            profile_slug(&[&id("hard-mode")]).as_deref(),
            Some("hard-mode")
        );
        assert_eq!(
            profile_slug(&[&id("alpha"), &id("beta")]).as_deref(),
            Some("alpha+beta")
        );
        let long: Vec<PackId> = (0..6)
            .map(|i| id(&format!("a-rather-long-pack-{i}")))
            .collect();
        let refs: Vec<&PackId> = long.iter().collect();
        let slug = profile_slug(&refs).expect("slug");
        assert!(slug.starts_with("a-rather-long-pa~6mods~"), "{slug}");
        assert_eq!(slug.len(), 16 + "~6mods~".len() + 16);
        let ab = [id("a-b"), id("c")];
        let a_bc = [id("a"), id("b-c")];
        assert_ne!(
            fnv1a64(&ab.iter().collect::<Vec<_>>()),
            fnv1a64(&a_bc.iter().collect::<Vec<_>>())
        );
    }

    #[test]
    fn vanilla_is_the_saves_root_itself() {
        let root = Path::new("/user/saves");
        assert_eq!(save_dir(root, &SaveScope::Vanilla), root);
        assert_eq!(
            save_dir(root, &SaveScope::Profile { slug: "x+y".into() }),
            Path::new("/user/saves/mods/x+y")
        );
    }

    #[test]
    fn presentation_patterns_match_directory_and_extension() {
        let policy = PresentationPolicy {
            patterns: &[AssetPattern {
                dir: "maps/*",
                extensions: &["png"],
            }],
        };
        let p = |raw: &str| RelPath::parse(raw).expect("path");
        assert!(policy.is_presentation(&p("maps/town/art.png")));
        assert!(policy.is_presentation(&p("maps/town/ART.PNG")));
        assert!(
            !policy.is_presentation(&p("maps/art.png")),
            "needs the wildcard segment"
        );
        assert!(!policy.is_presentation(&p("maps/town/art.json")));
        assert!(!policy.is_presentation(&p("audio/town/art.png")));
    }
}
