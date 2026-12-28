//! High-level pack catalog: scan pack locations, separate trusted roots from
//! mod candidates, track unreadable gaps, resolve a load-order plan, and mount
//! using the catalog's own [`SourceMap`].
//!
//! Supports both selectable-root layouts (multiple discovered `base`/`sandbox`
//! roots) and fixed-installed-root layouts (one trusted installed root of any
//! root kind, with all mod-folder entries kept strictly as candidates so a
//! misplaced `"kind": "base"` mod cannot impersonate a root or bypass reserved
//! root IDs).

use crate::content::ContentSpec;
use crate::discovery::{DiscoveryEntry, IgnoredReason, OpenPack, ScanPath, discover, open_pack};
use crate::loader::{Content, LoadOptions, load, load_checked};
use crate::manifest::{GameExt, PackId, PackKind};
use crate::report::{KitPackError, KitPackErrorKind, Report};
use crate::resolver::{
    Candidate, InvalidPack, ModEntry, ModInfo, PlanStatus, ResolveInput, ResolvedPlan, RowState,
    Strategy, resolve,
};
use crate::source::{ContainerFormat, DirectorySource};
use kit_diag::SourceMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One opened pack together with its filesystem path (when backed by disk) and
/// display label.
#[derive(Debug)]
pub struct FoundPack<Ext> {
    /// Lossless filesystem path when backed by an on-disk directory or file.
    pub path: Option<PathBuf>,
    /// Human-readable source label.
    pub label: String,
    /// Validated manifest and file source.
    pub pack: OpenPack<Ext>,
    /// Whether this pack came from a trusted root discovery location.
    trusted_root: bool,
}

impl<Ext> FoundPack<Ext> {
    /// Whether this pack is a built-in default root kind (`base` or `sandbox`).
    #[must_use]
    pub const fn is_default_root_kind(&self) -> bool {
        matches!(self.pack.manifest.kind, PackKind::Base | PackKind::Sandbox)
    }

    /// Whether this pack was opened from a trusted root location.
    #[must_use]
    pub const fn is_trusted_root(&self) -> bool {
        self.trusted_root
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
    fixed_root: Option<PackId>,
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn found_from_open<Ext>(pack: OpenPack<Ext>, trusted_root: bool) -> FoundPack<Ext> {
    let path = pack.path().map(Path::to_path_buf);
    let label = pack.source.label().to_owned();
    FoundPack {
        path,
        label,
        pack,
        trusted_root,
    }
}

impl<Ext: GameExt> PackCatalog<Ext> {
    /// Scans `places` in selectable-root mode (any `base` or `sandbox` pack
    /// discovered in `places` may serve as a root; overlays and total
    /// conversions are mod candidates). Prefer [`Self::scan_with_roots`] when
    /// mod folders must never supply trusted roots.
    #[must_use]
    pub fn scan(places: &[ScanPath], containers: &[&dyn ContainerFormat]) -> Self {
        let mut sources = SourceMap::new();
        let mut found = Vec::new();
        let mut invalid = Vec::new();
        let mut ignored = Vec::new();

        for entry in discover::<Ext>(places, containers, &mut sources) {
            match entry {
                DiscoveryEntry::Pack(pack) => {
                    let trusted = matches!(pack.manifest.kind, PackKind::Base | PackKind::Sandbox);
                    found.push(found_from_open(pack, trusted));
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
            fixed_root: None,
        }
    }

    /// Scans `root_places` for trusted roots (`base` or `sandbox`) and
    /// `mod_places` strictly for mod candidates.
    ///
    /// A pack inside `mod_places` declaring `"kind": "base"` or
    /// `"kind": "sandbox"` stays a mod candidate (never promoted to a root and
    /// never suppressing `reserved_roots`), so the resolver rejects it cleanly.
    #[must_use]
    pub fn scan_with_roots(
        root_places: &[ScanPath],
        mod_places: &[ScanPath],
        containers: &[&dyn ContainerFormat],
    ) -> Self {
        let mut sources = SourceMap::new();
        let mut found = Vec::new();
        let mut invalid = Vec::new();
        let mut ignored = Vec::new();
        let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();

        for entry in discover::<Ext>(root_places, containers, &mut sources) {
            match entry {
                DiscoveryEntry::Pack(pack) => {
                    if let Some(p) = pack.path() {
                        seen_paths.insert(canonical_or_owned(p));
                    }
                    // Selectable-root discovery trusts only built-in root kinds
                    // (`base`/`sandbox`); a `total_conversion` stays a mod
                    // candidate so it starts disabled until enabled.
                    let trusted = matches!(pack.manifest.kind, PackKind::Base | PackKind::Sandbox);
                    found.push(found_from_open(pack, trusted));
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

        for entry in discover::<Ext>(mod_places, containers, &mut sources) {
            match entry {
                DiscoveryEntry::Pack(pack) => {
                    if let Some(p) = pack.path()
                        && !seen_paths.insert(canonical_or_owned(p))
                    {
                        continue;
                    }
                    found.push(found_from_open(pack, false));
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
            fixed_root: None,
        }
    }

    /// Opens one trusted installed root directory (`base`, `sandbox`, or
    /// `total_conversion`) and scans `mod_places` strictly for mod candidates.
    ///
    /// # Errors
    ///
    /// If `root_dir` fails to open or is an overlay instead of a root pack.
    pub fn open_with_fixed_root(
        root_dir: &Path,
        mod_places: &[ScanPath],
        containers: &[&dyn ContainerFormat],
    ) -> Result<Self, KitPackError> {
        let mut sources = SourceMap::new();
        let root_pack = open_pack::<Ext>(Arc::new(DirectorySource::new(root_dir)), &mut sources)?;
        if !root_pack.manifest.kind.is_root() {
            return Err(KitPackError::from(KitPackErrorKind::BadLoadOrder {
                index: 0,
                kind: root_pack.manifest.kind,
            })
            .in_pack(&root_pack.manifest.id));
        }
        let root_id = root_pack.manifest.id.clone();
        let mut seen_paths = BTreeSet::new();
        seen_paths.insert(canonical_or_owned(root_dir));

        let mut found = vec![found_from_open(root_pack, true)];
        let mut invalid = Vec::new();
        let mut ignored = Vec::new();

        for entry in discover::<Ext>(mod_places, containers, &mut sources) {
            match entry {
                DiscoveryEntry::Pack(pack) => {
                    if let Some(p) = pack.path()
                        && !seen_paths.insert(canonical_or_owned(p))
                    {
                        continue;
                    }
                    found.push(found_from_open(pack, false));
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

        Ok(Self {
            found,
            invalid,
            ignored,
            sources,
            fixed_root: Some(root_id),
        })
    }

    /// Opens an explicit ordered list of pack directories (for example CLI
    /// `--pack` arguments), deduplicating canonical paths. Every directory must
    /// hold a valid `mod.json`.
    ///
    /// Selectable root kinds (`base` and `sandbox`) are marked as trusted
    /// roots; `total_conversion` and `overlay` packs remain mod candidates so
    /// explicit lists containing a total conversion in any position or multiple
    /// total conversions obey the resolver's exact total-conversion rules.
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
            let trusted = matches!(pack.manifest.kind, PackKind::Base | PackKind::Sandbox);
            found.push(found_from_open(pack, trusted));
        }
        Ok(Self {
            found,
            invalid: Vec::new(),
            ignored: Vec::new(),
            sources,
            fixed_root: None,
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

    /// Source map holding parsed manifests (and ready for [`Self::load_plan`]
    /// or [`Self::check_plan`]).
    #[must_use]
    pub const fn sources(&self) -> &SourceMap {
        &self.sources
    }

    /// Mutable access to the catalog's [`SourceMap`].
    #[must_use]
    pub fn sources_mut(&mut self) -> &mut SourceMap {
        &mut self.sources
    }

    /// Split-borrows the discovered packs alongside a mutable reference to this
    /// catalog's [`SourceMap`].
    #[must_use]
    pub fn parts_mut(&mut self) -> (&[FoundPack<Ext>], &mut SourceMap) {
        (&self.found, &mut self.sources)
    }

    /// Consumes the catalog and returns its [`SourceMap`].
    #[must_use]
    pub fn into_sources(self) -> SourceMap {
        self.sources
    }

    /// Looks up the unique valid pack with identifier `id`, or `None` if zero
    /// or multiple valid packs share `id`.
    #[must_use]
    pub fn get(&self, id: &PackId) -> Option<&FoundPack<Ext>> {
        let mut matches = self.found.iter().filter(|f| f.pack.manifest.id == *id);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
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

    /// Selects the default root among trusted roots: the fixed installed root
    /// (if opened with [`Self::open_with_fixed_root`]), else `chosen` if it
    /// names a trusted root here, else the first `base` trusted root, else the
    /// first remaining trusted root.
    #[must_use]
    pub fn default_root(&self, chosen: Option<&PackId>) -> Option<&FoundPack<Ext>> {
        let roots = || self.found.iter().filter(|f| f.trusted_root);
        if let Some(fixed) = &self.fixed_root {
            return roots().find(|f| f.pack.manifest.id == *fixed);
        }
        chosen
            .and_then(|id| roots().find(|f| f.pack.manifest.id == *id))
            .or_else(|| roots().find(|f| f.pack.manifest.kind == PackKind::Base))
            .or_else(|| roots().next())
    }

    /// Resolves the player's saved `entries` over trusted roots (plus any
    /// `reserved_roots` the game ships that are not currently installed as a
    /// trusted root, so a mod reusing a reserved root id is always reported as
    /// a duplicate).
    #[must_use]
    pub fn plan(
        &self,
        reserved_roots: &[ModInfo],
        chosen_root: Option<&PackId>,
        entries: &[ModEntry],
    ) -> ResolvedPlan {
        let default_root = self.default_root(chosen_root);
        let (trusted_roots, mods): (Vec<&FoundPack<Ext>>, Vec<&FoundPack<Ext>>) =
            self.found.iter().partition(|f| f.trusted_root);
        self.resolve_with(
            &trusted_roots,
            reserved_roots,
            default_root.map(|r| &r.pack.manifest.id),
            &mods,
            entries,
        )
    }

    /// Resolves packs in explicit order (as from `--pack` flags): the fixed
    /// root (if opened with [`Self::open_with_fixed_root`]) or the first
    /// trusted selectable root (`base` or `sandbox`) in supplied order loads
    /// as the default root, and every remaining pack is treated as an enabled
    /// entry in the order supplied.
    #[must_use]
    pub fn plan_in_order(&self, reserved_roots: &[ModInfo]) -> ResolvedPlan {
        let default_root = if self.fixed_root.is_some() {
            self.default_root(None)
        } else {
            self.found.iter().find(|f| f.trusted_root)
        };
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

    /// Returns the uniquely matched opened packs for a [`PlanStatus::Ready`]
    /// plan's `load_order`, or `None` if the plan is not ready, empty, has
    /// missing/ambiguous pack ids, or has an incompatible root/overlay layout.
    #[must_use]
    pub fn packs_for_plan(&self, plan: &ResolvedPlan) -> Option<Vec<&OpenPack<Ext>>> {
        resolve_packs_for_plan(&self.found, self.fixed_root.as_ref(), plan)
    }

    /// Mounts a [`PlanStatus::Ready`] plan using this catalog's own
    /// [`SourceMap`] so manifest and document file IDs share one map.
    ///
    /// # Errors
    ///
    /// Loader errors from [`load`], or a [`KitPackErrorKind::BadLoadOrder`]
    /// report if `plan` is not ready or does not uniquely match this catalog.
    pub fn load_plan(
        &mut self,
        spec: &ContentSpec,
        plan: &ResolvedPlan,
        options: &LoadOptions,
    ) -> Result<Content, Report> {
        let Some(packs) = resolve_packs_for_plan(&self.found, self.fixed_root.as_ref(), plan)
        else {
            return Err(Report {
                errors: vec![KitPackError::from(KitPackErrorKind::BadLoadOrder {
                    index: 0,
                    kind: PackKind::Overlay,
                })],
            });
        };
        load(spec, &packs, options, &mut self.sources)
    }

    /// Runs offline validation ([`load_checked`]) on a [`PlanStatus::Ready`]
    /// plan using this catalog's own [`SourceMap`].
    ///
    /// # Errors
    ///
    /// Validation errors from [`load_checked`], or a
    /// [`KitPackErrorKind::BadLoadOrder`] report if `plan` is not ready or does
    /// not uniquely match this catalog.
    pub fn check_plan(
        &mut self,
        spec: &ContentSpec,
        plan: &ResolvedPlan,
        options: &LoadOptions,
    ) -> Result<Content, Report> {
        let Some(packs) = resolve_packs_for_plan(&self.found, self.fixed_root.as_ref(), plan)
        else {
            return Err(Report {
                errors: vec![KitPackError::from(KitPackErrorKind::BadLoadOrder {
                    index: 0,
                    kind: PackKind::Overlay,
                })],
            });
        };
        load_checked(spec, &packs, options, &mut self.sources)
    }

    fn resolve_with(
        &self,
        trusted_roots: &[&FoundPack<Ext>],
        reserved_roots: &[ModInfo],
        default_root: Option<&PackId>,
        mods: &[&FoundPack<Ext>],
        entries: &[ModEntry],
    ) -> ResolvedPlan {
        let mut roots: Vec<ModInfo> = trusted_roots.iter().map(|r| ModInfo::of(&r.pack)).collect();
        let trusted_ids: BTreeSet<&PackId> =
            trusted_roots.iter().map(|r| &r.pack.manifest.id).collect();
        for reserved in reserved_roots {
            if !trusted_ids.contains(&reserved.id) {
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

fn resolve_packs_for_plan<'a, Ext>(
    found: &'a [FoundPack<Ext>],
    fixed_root: Option<&PackId>,
    plan: &ResolvedPlan,
) -> Option<Vec<&'a OpenPack<Ext>>> {
    if plan.status != PlanStatus::Ready || plan.load_order.is_empty() {
        return None;
    }
    if plan.root.as_ref() != Some(&plan.load_order[0]) {
        return None;
    }
    let mut seen_order = BTreeSet::new();
    let mut packs = Vec::with_capacity(plan.load_order.len());
    for (idx, id) in plan.load_order.iter().enumerate() {
        if !seen_order.insert(id) {
            return None;
        }
        let mut matches = found.iter().filter(|f| f.pack.manifest.id == *id);
        let entry = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let kind = entry.pack.manifest.kind;
        if idx == 0 {
            if !kind.is_root() {
                return None;
            }
            if matches!(kind, PackKind::Base | PackKind::Sandbox) {
                if !entry.trusted_root {
                    return None;
                }
                if let Some(fixed) = fixed_root
                    && id != fixed
                {
                    return None;
                }
            } else if kind == PackKind::TotalConversion && !entry.trusted_root {
                // An untrusted TotalConversion from a mod folder may serve as
                // root ONLY when the supplied plan explicitly enabled it as a
                // TotalConversion root (never via a stale plan for a base root
                // that happened to share its id).
                let enabled_tc_root = plan.rows.iter().any(|row| {
                    row.id.as_ref() == Some(id)
                        && row.kind == Some(PackKind::TotalConversion)
                        && row.enabled
                        && row.state == RowState::Root
                });
                if !enabled_tc_root {
                    return None;
                }
            }
        } else if kind.is_root() {
            return None;
        }
        packs.push(&entry.pack);
    }

    // Revalidate every manifest relation across the resolved load order so a
    // stale ready plan from an earlier catalog cannot bypass newly introduced
    // missing dependencies, version mismatches, ordering constraints, or conflicts.
    let positions: BTreeMap<&PackId, (usize, &OpenPack<Ext>)> = packs
        .iter()
        .enumerate()
        .map(|(idx, pack)| (&pack.manifest.id, (idx, *pack)))
        .collect();
    for (idx, pack) in packs.iter().enumerate() {
        let rel = &pack.manifest.relations;
        for (dep_id, req) in &rel.requires {
            let &(dep_idx, dep_pack) = positions.get(dep_id)?;
            if dep_idx >= idx || !req.matches(&dep_pack.manifest.version) {
                return None;
            }
        }
        for other_id in &rel.load_after {
            if let Some(&(other_idx, _)) = positions.get(other_id)
                && other_idx >= idx
            {
                return None;
            }
        }
        for other_id in &rel.load_before {
            if let Some(&(other_idx, _)) = positions.get(other_id)
                && idx >= other_idx
            {
                return None;
            }
        }
        for (other_id, req) in &rel.conflicts {
            if let Some(&(_, other_pack)) = positions.get(other_id)
                && other_id != &pack.manifest.id
                && req.matches(&other_pack.manifest.version)
            {
                return None;
            }
        }
    }

    Some(packs)
}
