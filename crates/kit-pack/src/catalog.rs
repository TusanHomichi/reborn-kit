//! High-level pack catalog: scan pack locations, track unreadable gaps,
//! resolve a load-order plan, and gather the opened packs for mounting.
//!
//! Unifies the scan -> plan -> mount pipeline shared across games without
//! hardcoding any game's folder layout, root IDs, or manifest extension.

use crate::discovery::{DiscoveryEntry, IgnoredReason, OpenPack, ScanPath, discover, open_pack};
use crate::manifest::{GameExt, PackId, PackKind};
use crate::report::KitPackError;
use crate::resolver::{
    Candidate, InvalidPack, ModEntry, ModInfo, PlanStatus, ResolveInput, ResolvedPlan, Strategy,
    resolve,
};
use crate::source::{ContainerFormat, DirectorySource};
use kit_diag::SourceMap;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One opened pack together with the path label it was opened from.
#[derive(Debug)]
pub struct FoundPack<Ext> {
    /// Directory or archive path label.
    pub dir: PathBuf,
    /// Validated manifest and file source.
    pub pack: OpenPack<Ext>,
}

impl<Ext> FoundPack<Ext> {
    /// Whether this pack is a built-in default root kind (`base` or `sandbox`).
    #[must_use]
    pub const fn is_default_root_kind(&self) -> bool {
        matches!(self.pack.manifest.kind, PackKind::Base | PackKind::Sandbox)
    }
}

/// An entry skipped during discovery (not a pack candidate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredPack {
    /// Entry path label.
    pub label: String,
    /// Why it was ignored.
    pub reason: IgnoredReason,
}

/// Discovered or explicitly opened packs ready for load-order resolution and
/// mounting.
#[derive(Debug)]
pub struct PackCatalog<Ext> {
    found: Vec<FoundPack<Ext>>,
    invalid: Vec<InvalidPack>,
    ignored: Vec<IgnoredPack>,
    sources: SourceMap,
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl<Ext: GameExt> PackCatalog<Ext> {
    /// Scans `places` through [`discover`], collecting valid packs, invalid
    /// candidates, ignored entries, and parsed manifests in one pass.
    #[must_use]
    pub fn scan(places: &[ScanPath], containers: &[&dyn ContainerFormat]) -> Self {
        let mut sources = SourceMap::new();
        let mut found = Vec::new();
        let mut invalid = Vec::new();
        let mut ignored = Vec::new();

        for entry in discover::<Ext>(places, containers, &mut sources) {
            match entry {
                DiscoveryEntry::Pack(pack) => {
                    let dir = PathBuf::from(pack.source.label());
                    found.push(FoundPack { dir, pack });
                }
                DiscoveryEntry::Invalid { label, id, error } => {
                    invalid.push(InvalidPack {
                        source: label,
                        id,
                        error,
                    });
                }
                DiscoveryEntry::Ignored { label, reason } => {
                    ignored.push(IgnoredPack { label, reason });
                }
            }
        }

        Self {
            found,
            invalid,
            ignored,
            sources,
        }
    }

    /// Opens an explicit ordered list of pack directories (for example CLI
    /// `--pack` arguments), deduplicating canonical paths. Every directory must
    /// hold a valid `mod.json`.
    ///
    /// # Errors
    ///
    /// The first directory whose `mod.json` fails to open or validate, paired
    /// with its path.
    pub fn open_dirs<I, P>(dirs: I) -> Result<Self, (PathBuf, KitPackError)>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut sources = SourceMap::new();
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        for dir in dirs {
            let dir = dir.as_ref();
            if !seen.insert(canonical_or_owned(dir)) {
                continue;
            }
            let pack = open_pack::<Ext>(Arc::new(DirectorySource::new(dir)), &mut sources)
                .map_err(|err| (dir.to_path_buf(), err))?;
            found.push(FoundPack {
                dir: dir.to_path_buf(),
                pack,
            });
        }
        Ok(Self {
            found,
            invalid: Vec::new(),
            ignored: Vec::new(),
            sources,
        })
    }

    /// Every valid opened pack, roots included.
    #[must_use]
    pub fn found(&self) -> &[FoundPack<Ext>] {
        &self.found
    }

    /// Candidates whose `mod.json` failed to open or validate.
    #[must_use]
    pub fn invalid(&self) -> &[InvalidPack] {
        &self.invalid
    }

    /// Non-pack entries skipped during discovery.
    #[must_use]
    pub fn ignored(&self) -> &[IgnoredPack] {
        &self.ignored
    }

    /// Source map holding parsed manifests (and ready to pass to
    /// [`crate::load`] / [`crate::check`]).
    #[must_use]
    pub const fn sources(&self) -> &SourceMap {
        &self.sources
    }

    /// Mutable access to the catalog's [`SourceMap`].
    #[must_use]
    pub fn sources_mut(&mut self) -> &mut SourceMap {
        &mut self.sources
    }

    /// Consumes the catalog and returns its [`SourceMap`].
    #[must_use]
    pub fn into_sources(self) -> SourceMap {
        self.sources
    }

    /// Looks up the first valid pack with identifier `id`.
    #[must_use]
    pub fn get(&self, id: &PackId) -> Option<&FoundPack<Ext>> {
        self.found.iter().find(|f| f.pack.manifest.id == *id)
    }

    /// Why this scan may have missed packs: returns `Some(reason)` when at
    /// least one candidate failed with an unreadable I/O error before its id
    /// could be determined ([`InvalidPack::is_unreadable`]).
    #[must_use]
    pub fn incomplete(&self) -> Option<String> {
        let unreadable: Vec<&str> = self
            .invalid
            .iter()
            .filter(|pack| pack.is_unreadable())
            .map(|pack| pack.source.as_str())
            .collect();
        (!unreadable.is_empty()).then(|| format!("could not read {}", unreadable.join(", ")))
    }

    /// Selects the default root: `chosen` if it names a discovered `base` or
    /// `sandbox` pack, otherwise the first `base` pack, otherwise the first
    /// `sandbox` pack.
    #[must_use]
    pub fn default_root(&self, chosen: Option<&PackId>) -> Option<&FoundPack<Ext>> {
        let roots = || self.found.iter().filter(|f| f.is_default_root_kind());
        chosen
            .and_then(|id| roots().find(|f| f.pack.manifest.id == *id))
            .or_else(|| roots().find(|f| f.pack.manifest.kind == PackKind::Base))
            .or_else(|| roots().next())
    }

    /// Resolves the player's saved `entries` over discovered roots (plus any
    /// `reserved_roots` the game ships that are not currently installed, so a
    /// mod reusing a reserved root id is still reported as a duplicate).
    #[must_use]
    pub fn plan(
        &self,
        reserved_roots: &[ModInfo],
        chosen_root: Option<&PackId>,
        entries: &[ModEntry],
    ) -> ResolvedPlan {
        let default_root = self.default_root(chosen_root);
        let (discovered_roots, mods): (Vec<&FoundPack<Ext>>, Vec<&FoundPack<Ext>>) =
            self.found.iter().partition(|f| f.is_default_root_kind());
        self.resolve_with(
            &discovered_roots,
            reserved_roots,
            default_root.map(|r| &r.pack.manifest.id),
            &mods,
            entries,
        )
    }

    /// Resolves packs in explicit order (as from `--pack` flags): the first
    /// `base` or `sandbox` pack is the default root, and every remaining pack
    /// is treated as an enabled entry in the order supplied.
    #[must_use]
    pub fn plan_in_order(&self, reserved_roots: &[ModInfo]) -> ResolvedPlan {
        let default_root = self.found.iter().find(|f| f.is_default_root_kind());
        let mods: Vec<&FoundPack<Ext>> = self
            .found
            .iter()
            .filter(|f| default_root.is_none_or(|r| !std::ptr::eq(r, *f)))
            .collect();
        let entries: Vec<ModEntry> = mods
            .iter()
            .map(|f| ModEntry {
                id: f.pack.manifest.id.clone(),
                enabled: true,
            })
            .collect();
        let roots: Vec<&FoundPack<Ext>> = default_root.into_iter().collect();
        self.resolve_with(
            &roots,
            reserved_roots,
            default_root.map(|r| &r.pack.manifest.id),
            &mods,
            &entries,
        )
    }

    /// Returns the opened packs corresponding to a [`PlanStatus::Ready`]
    /// plan's `load_order`, or `None` if the plan is not ready or any pack id
    /// is missing from this catalog.
    #[must_use]
    pub fn packs_for_plan(&self, plan: &ResolvedPlan) -> Option<Vec<&OpenPack<Ext>>> {
        if plan.status != PlanStatus::Ready {
            return None;
        }
        plan.load_order
            .iter()
            .map(|id| self.get(id).map(|found| &found.pack))
            .collect()
    }

    fn resolve_with(
        &self,
        discovered_roots: &[&FoundPack<Ext>],
        reserved_roots: &[ModInfo],
        default_root: Option<&PackId>,
        mods: &[&FoundPack<Ext>],
        entries: &[ModEntry],
    ) -> ResolvedPlan {
        let mut roots: Vec<ModInfo> = discovered_roots
            .iter()
            .map(|r| ModInfo::of(&r.pack))
            .collect();
        let discovered_ids: BTreeSet<&PackId> = discovered_roots
            .iter()
            .map(|r| &r.pack.manifest.id)
            .collect();
        for reserved in reserved_roots {
            if !discovered_ids.contains(&reserved.id) {
                roots.push(reserved.clone());
            }
        }
        let mut candidates: Vec<Candidate> = mods
            .iter()
            .map(|f| Candidate::Valid(ModInfo::of(&f.pack)))
            .collect();
        candidates.extend(self.invalid.iter().map(|i| Candidate::Invalid {
            source: i.source.clone(),
            id: i.id.clone(),
            error: i.error.clone(),
        }));
        resolve(
            &ResolveInput {
                roots: &roots,
                default_root,
                candidates: &candidates,
                entries,
            },
            Strategy::MinimalDisplacement,
        )
    }
}
