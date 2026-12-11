//! Pure load-order resolution.
//!
//! [`resolve`] turns discovered packs plus the player's saved entries into a
//! complete, UI-ready [`ResolvedPlan`]: the active load order, the rows to
//! show, every adjustment the resolver made, conflicts, missing
//! dependencies, errors, and (when the player's order breaks a rule) a
//! one-click suggested order. It never reorders the player's arrangement
//! silently: a violation is *refused* with a suggestion.
//!
//! Owner decisions encoded here:
//! - a pack newly dropped into `mods/` starts enabled;
//! - a player order that breaks a rule is refused with a suggested order;
//! - every cycle names each edge and its kind;
//! - the plan carries everything the mod-manager UI needs, so the UI holds
//!   no sorting or discovery logic of its own.

mod graph;
pub mod order;

use crate::discovery::OpenPack;
use crate::manifest::{PackId, PackKind, Relations};
use crate::report::KitPackError;
use graph::RuleGraph;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One saved mod-list entry, in the player's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModEntry {
    /// Pack id.
    pub id: PackId,
    /// Whether the player wants it active.
    pub enabled: bool,
}

/// What the resolver needs to know about one pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModInfo {
    /// Pack id.
    pub id: PackId,
    /// Pack version.
    pub version: Version,
    /// Pack kind.
    pub kind: PackKind,
    /// Relations from `mod.json`.
    pub relations: Relations,
    /// Where it was found.
    pub source: String,
}

impl ModInfo {
    /// The resolver view of an opened pack.
    #[must_use]
    pub fn of<Ext>(pack: &OpenPack<Ext>) -> Self {
        Self {
            id: pack.manifest.id.clone(),
            version: pack.manifest.version.clone(),
            kind: pack.manifest.kind,
            relations: pack.manifest.relations.clone(),
            source: pack.source.label().to_owned(),
        }
    }
}

/// One discovered candidate.
#[derive(Debug, Clone)]
pub enum Candidate {
    /// A pack whose manifest validated.
    Valid(ModInfo),
    /// A pack candidate that failed to open.
    Invalid {
        /// Where it was found.
        source: String,
        /// Why.
        error: KitPackError,
    },
}

/// Tie-breaker used to order packs the rules leave free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// A: lexicographic Kahn.
    Lexicographic,
    /// B: minimal displacement from the player's order.
    MinimalDisplacement,
}

/// Resolver input.
#[derive(Debug, Clone, Copy)]
pub struct ResolveInput<'a> {
    /// Root used when no total conversion is enabled (base, else sandbox).
    pub default_root: Option<&'a ModInfo>,
    /// Everything discovered under `mods/`.
    pub candidates: &'a [Candidate],
    /// The player's saved entries.
    pub entries: &'a [ModEntry],
}

/// Kind of an ordering edge (`from` loads before `to`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeKind {
    /// `to` requires `from`.
    Requires,
    /// `to` declares `load_after: from`.
    LoadAfter,
    /// `from` declares `load_before: to`.
    LoadBefore,
    /// The player placed `from` before `to`.
    PlayerOrder,
}

/// An ordering edge: `from` must load before `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    /// Earlier pack.
    pub from: PackId,
    /// Later pack.
    pub to: PackId,
    /// Why.
    pub kind: EdgeKind,
}

/// Whether the plan can be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    /// `load_order` is valid and may be loaded.
    Ready,
    /// The player's order breaks a rule; `suggestion` fixes it in one click.
    NeedsReorder,
    /// Errors, conflicts or missing dependencies the order cannot fix.
    Blocked,
}

/// A change the resolver made to the saved entries (always reported).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Adjustment {
    /// A pack not in the saved entries was found and enabled.
    NewModEnabled {
        /// Pack id.
        id: PackId,
    },
    /// A new pack was placed to satisfy a rule (player order untouched).
    NewModPlaced {
        /// Pack id.
        id: PackId,
        /// Its index in the entries.
        index: usize,
    },
    /// A saved entry names a pack that is no longer present.
    StaleEntryDropped {
        /// Pack id.
        id: PackId,
    },
    /// A saved entry repeats an earlier one.
    DuplicateEntryDropped {
        /// Pack id.
        id: PackId,
    },
    /// An enabled total conversion replaces the default root.
    RootReplaced {
        /// The default root.
        default: PackId,
        /// The total conversion now acting as root.
        by: PackId,
    },
}

/// Why a required dependency is unmet.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MissingProblem {
    /// Not installed.
    Absent,
    /// Installed but not active (disabled, or a replaced default root).
    Disabled,
    /// Active at a version outside the range.
    Incompatible {
        /// Version found.
        found: Version,
    },
    /// A root cannot require a pack (nothing loads before a root).
    RootCannotRequire,
}

/// An unmet `requires` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDependency {
    /// The pack declaring the requirement.
    pub dependent: PackId,
    /// The required pack.
    pub dependency: PackId,
    /// Accepted versions.
    pub range: VersionReq,
    /// What is wrong.
    pub problem: MissingProblem,
}

/// Two active packs that declare a conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The pack declaring the conflict.
    pub declared_by: PackId,
    /// The other active pack.
    pub other: PackId,
    /// Versions of `other` it conflicts with.
    pub range: VersionReq,
}

/// Errors no reordering can fix.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PlanError {
    /// A candidate whose `mod.json` failed (fix or remove it).
    InvalidPack {
        /// Where it was found.
        source: String,
        /// Why.
        error: KitPackError,
    },
    /// Two candidates share an id; neither loads.
    DuplicateId {
        /// The id.
        id: PackId,
        /// Every source declaring it.
        sources: Vec<String>,
    },
    /// A base or sandbox pack placed in `mods/`.
    RootInMods {
        /// Pack id.
        id: PackId,
        /// Its kind.
        kind: PackKind,
    },
    /// No root is available.
    NoRoot,
    /// More than one total conversion is enabled.
    MultipleTotalConversions {
        /// The enabled total conversions.
        ids: Vec<PackId>,
    },
    /// An overlay declares `load_before` the root.
    LoadBeforeRoot {
        /// The overlay.
        id: PackId,
        /// The root.
        root: PackId,
    },
    /// The rules alone form a cycle: every edge and its kind.
    RuleCycle {
        /// Edges around the cycle.
        edges: Vec<Edge>,
    },
}

/// How far a suggestion moves the player's arrangement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Displacement {
    /// Pairs of active packs whose relative order flips.
    pub inversions: usize,
    /// Active packs outside the longest run kept in order.
    pub moved: usize,
}

/// A one-click replacement for the saved entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// Entries to save.
    pub entries: Vec<ModEntry>,
    /// Cost against the player's order.
    pub displacement: Displacement,
}

/// What a UI row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    /// The active root.
    Root,
    /// The default root, replaced by a total conversion.
    Replaced,
    /// Loads at this position of `load_order`.
    Active {
        /// Index in `load_order`.
        position: usize,
    },
    /// Disabled by the player.
    Disabled,
    /// Enabled but not loading because the plan is not ready.
    Waiting,
    /// Shares its id with another candidate.
    Duplicate,
    /// A root kind found in `mods/`.
    Misplaced,
    /// `mod.json` failed.
    Invalid,
}

/// One row of the mod manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    /// Pack id (absent for invalid candidates).
    pub id: Option<PackId>,
    /// Where it was found.
    pub source: String,
    /// Version, when known.
    pub version: Option<Version>,
    /// Kind, when known.
    pub kind: Option<PackKind>,
    /// Whether the entry is enabled.
    pub enabled: bool,
    /// State to display.
    pub state: RowState,
}

/// The resolver's complete answer.
#[derive(Debug, Clone)]
pub struct ResolvedPlan {
    /// Whether `load_order` may be loaded.
    pub status: PlanStatus,
    /// Effective root.
    pub root: Option<PackId>,
    /// Root then overlays, in load order (empty unless `Ready`).
    pub load_order: Vec<PackId>,
    /// Normalized entries to persist (new packs added, stale ones dropped).
    pub entries: Vec<ModEntry>,
    /// Rows to display, in entry order, invalid candidates last.
    pub rows: Vec<PlanRow>,
    /// Every change made to the saved entries.
    pub adjustments: Vec<Adjustment>,
    /// Player-order violations, each a minimal cycle naming its edges.
    pub violations: Vec<Vec<Edge>>,
    /// One-click fix when `NeedsReorder`.
    pub suggestion: Option<Suggestion>,
    /// Declared conflicts between active packs.
    pub conflicts: Vec<Conflict>,
    /// Unmet requirements.
    pub missing: Vec<MissingDependency>,
    /// Errors no reorder can fix.
    pub errors: Vec<PlanError>,
}

struct Draft {
    id: PackId,
    enabled: bool,
    from_player: bool,
}

/// Resolves `input` with tie-breaker `strategy`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn resolve(input: &ResolveInput<'_>, strategy: Strategy) -> ResolvedPlan {
    let mut errors = Vec::new();
    let mut adjustments = Vec::new();

    let mut by_id: BTreeMap<PackId, Vec<&ModInfo>> = BTreeMap::new();
    for c in input.candidates {
        match c {
            Candidate::Valid(info) => by_id.entry(info.id.clone()).or_default().push(info),
            Candidate::Invalid { source, error } => errors.push(PlanError::InvalidPack {
                source: source.clone(),
                error: error.clone(),
            }),
        }
    }
    if let Some(root) = input.default_root
        && let Some(list) = by_id.get_mut(&root.id)
    {
        list.push(root);
    }
    let duplicates: BTreeSet<PackId> = by_id
        .iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(id, _)| id.clone())
        .collect();
    for id in &duplicates {
        errors.push(PlanError::DuplicateId {
            id: id.clone(),
            sources: by_id[id].iter().map(|i| i.source.clone()).collect(),
        });
    }
    let info = |id: &PackId| -> Option<&ModInfo> {
        (!duplicates.contains(id))
            .then(|| by_id.get(id).and_then(|v| v.first().copied()))
            .flatten()
    };
    for list in by_id.values() {
        for i in list
            .iter()
            .filter(|i| matches!(i.kind, PackKind::Base | PackKind::Sandbox))
        {
            if input.default_root.is_none_or(|r| !std::ptr::eq(r, *i)) {
                errors.push(PlanError::RootInMods {
                    id: i.id.clone(),
                    kind: i.kind,
                });
            }
        }
    }

    // Draft: saved entries first (normalized), then new packs, enabled.
    let mut draft: Vec<Draft> = Vec::new();
    let mut seen = BTreeSet::new();
    for e in input.entries {
        if !seen.insert(e.id.clone()) {
            adjustments.push(Adjustment::DuplicateEntryDropped { id: e.id.clone() });
        } else if by_id.contains_key(&e.id) && input.default_root.is_none_or(|r| r.id != e.id) {
            draft.push(Draft {
                id: e.id.clone(),
                enabled: e.enabled,
                from_player: true,
            });
        } else {
            adjustments.push(Adjustment::StaleEntryDropped { id: e.id.clone() });
        }
    }
    for id in by_id.keys() {
        if !seen.contains(id) && input.default_root.is_none_or(|r| r.id != *id) {
            adjustments.push(Adjustment::NewModEnabled { id: id.clone() });
            draft.push(Draft {
                id: id.clone(),
                enabled: true,
                from_player: false,
            });
        }
    }

    // Root.
    let tcs: Vec<&ModInfo> = draft
        .iter()
        .filter(|d| d.enabled)
        .filter_map(|d| info(&d.id))
        .filter(|i| i.kind == PackKind::TotalConversion)
        .collect();
    let root: Option<&ModInfo> = match tcs.as_slice() {
        [] => input.default_root,
        [tc] => {
            if let Some(d) = input.default_root {
                adjustments.push(Adjustment::RootReplaced {
                    default: d.id.clone(),
                    by: tc.id.clone(),
                });
            }
            Some(*tc)
        }
        many => {
            errors.push(PlanError::MultipleTotalConversions {
                ids: many.iter().map(|i| i.id.clone()).collect(),
            });
            None
        }
    };
    if root.is_none() && tcs.len() < 2 {
        errors.push(PlanError::NoRoot);
    }

    // Active overlays in draft order.
    let active: Vec<(usize, &ModInfo)> = draft
        .iter()
        .enumerate()
        .filter(|(_, d)| d.enabled)
        .filter_map(|(i, d)| info(&d.id).map(|m| (i, m)))
        .filter(|(_, m)| m.kind == PackKind::Overlay)
        .collect();
    let active_ids: Vec<PackId> = active.iter().map(|(_, m)| m.id.clone()).collect();
    let index_of: BTreeMap<&PackId, usize> = active_ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id, i))
        .collect();

    let installed = |id: &PackId| {
        (by_id.contains_key(id) && !duplicates.contains(id))
            || input.default_root.is_some_and(|r| r.id == *id)
    };
    let (missing, conflicts) = check_requirements(root, &active, &index_of, installed);

    let mut graph = RuleGraph {
        ids: &active_ids,
        edges: BTreeMap::new(),
    };
    for (a, (_, m)) in active.iter().enumerate() {
        let r = &m.relations;
        let mut add = |u: usize, v: usize, kind| {
            graph.edges.entry((u, v)).or_default().insert(kind);
        };
        for dep in r.requires.keys() {
            if let Some(&d) = index_of.get(dep) {
                add(d, a, EdgeKind::Requires);
            }
        }
        for t in &r.load_after {
            if let Some(&d) = index_of.get(t) {
                add(d, a, EdgeKind::LoadAfter);
            }
        }
        for t in &r.load_before {
            if let Some(&d) = index_of.get(t) {
                add(a, d, EdgeKind::LoadBefore);
            } else if root.is_some_and(|root| root.id == *t) {
                errors.push(PlanError::LoadBeforeRoot {
                    id: m.id.clone(),
                    root: t.clone(),
                });
            }
        }
    }
    for edges in graph.rule_cycles() {
        errors.push(PlanError::RuleCycle { edges });
    }

    let mut plan = ResolvedPlan {
        status: PlanStatus::Blocked,
        root: root.map(|r| r.id.clone()),
        load_order: Vec::new(),
        entries: draft
            .iter()
            .map(|d| ModEntry {
                id: d.id.clone(),
                enabled: d.enabled,
            })
            .collect(),
        rows: Vec::new(),
        adjustments,
        violations: Vec::new(),
        suggestion: None,
        conflicts,
        missing,
        errors,
    };
    if plan.errors.is_empty() && plan.missing.is_empty() && plan.conflicts.is_empty() {
        order_plan(&mut plan, &draft, &active, &graph, strategy);
    }
    plan.rows = rows(&plan, input, &draft, &by_id, &duplicates);
    plan
}

type ByIdRef<'a, 'b> = &'b BTreeMap<PackId, Vec<&'a ModInfo>>;

fn check_requirements(
    root: Option<&ModInfo>,
    active: &[(usize, &ModInfo)],
    index_of: &BTreeMap<&PackId, usize>,
    installed: impl Fn(&PackId) -> bool,
) -> (Vec<MissingDependency>, Vec<Conflict>) {
    let mut missing = Vec::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    let active_info = |id: &PackId| -> Option<&ModInfo> {
        if root.is_some_and(|r| r.id == *id) {
            return root;
        }
        index_of.get(id).map(|&i| active[i].1)
    };
    let packs = root.into_iter().chain(active.iter().map(|(_, m)| *m));
    for p in packs {
        let is_root = root.is_some_and(|r| std::ptr::eq(r, p));
        for (dep, range) in &p.relations.requires {
            let problem = if is_root {
                Some(MissingProblem::RootCannotRequire)
            } else if let Some(found) = active_info(dep) {
                (!range.matches(&found.version)).then(|| MissingProblem::Incompatible {
                    found: found.version.clone(),
                })
            } else if installed(dep) {
                Some(MissingProblem::Disabled)
            } else {
                Some(MissingProblem::Absent)
            };
            if let Some(problem) = problem {
                missing.push(MissingDependency {
                    dependent: p.id.clone(),
                    dependency: dep.clone(),
                    range: range.clone(),
                    problem,
                });
            }
        }
        for (other, range) in &p.relations.conflicts {
            let Some(found) = active_info(other) else {
                continue;
            };
            let already = conflicts
                .iter()
                .any(|c| c.declared_by == *other && c.other == p.id);
            if range.matches(&found.version) && !already {
                conflicts.push(Conflict {
                    declared_by: p.id.clone(),
                    other: other.clone(),
                    range: range.clone(),
                });
            }
        }
    }
    (missing, conflicts)
}

fn satisfies(order: &[usize], preds: &[Vec<usize>]) -> bool {
    let mut at = vec![0; order.len()];
    for (i, &item) in order.iter().enumerate() {
        at[item] = i;
    }
    preds
        .iter()
        .enumerate()
        .all(|(v, ps)| ps.iter().all(|&u| at[u] < at[v]))
}

fn order_plan(
    plan: &mut ResolvedPlan,
    draft: &[Draft],
    active: &[(usize, &ModInfo)],
    graph: &RuleGraph<'_>,
    strategy: Strategy,
) {
    let preds = graph.preds();
    let draft_pos: Vec<usize> = active.iter().map(|(i, _)| *i).collect();
    let player_pos: Vec<Option<usize>> = active
        .iter()
        .map(|(i, _)| draft[*i].from_player.then_some(*i))
        .collect();
    let by_draft: Vec<usize> = {
        let mut v: Vec<usize> = (0..active.len()).collect();
        v.sort_by_key(|&i| draft_pos[i]);
        v
    };
    let mut violations = graph.violations(&player_pos);
    let mut final_order = None;
    if violations.is_empty() {
        if satisfies(&by_draft, &preds) {
            final_order = Some(by_draft.clone());
        } else if strategy == Strategy::MinimalDisplacement {
            // Only new packs break a rule: place them, keeping the player's
            // arrangement fixed (player edges are hard here).
            let mut with_player = preds.clone();
            let placed: Vec<usize> = by_draft
                .iter()
                .copied()
                .filter(|&i| player_pos[i].is_some())
                .collect();
            for pair in placed.windows(2) {
                with_player[pair[1]].push(pair[0]);
            }
            final_order = order::minimal_displacement(&draft_pos, &with_player);
        }
        if final_order.is_none() {
            let all_pos: Vec<Option<usize>> = draft_pos.iter().copied().map(Some).collect();
            violations = graph.violations(&all_pos);
        }
    }
    if let Some(order) = final_order {
        let entries = merged_entries(draft, active, &order);
        for (index, e) in entries.iter().enumerate() {
            let moved_new = draft
                .iter()
                .position(|d| d.id == e.id)
                .is_some_and(|i| !draft[i].from_player && i != index);
            if moved_new {
                plan.adjustments.push(Adjustment::NewModPlaced {
                    id: e.id.clone(),
                    index,
                });
            }
        }
        plan.entries = entries;
        plan.load_order = plan
            .root
            .iter()
            .cloned()
            .chain(order.iter().map(|&i| active[i].1.id.clone()))
            .collect();
        plan.status = PlanStatus::Ready;
        return;
    }
    plan.violations = violations;
    plan.status = PlanStatus::NeedsReorder;
    let (entries, active_order) = match strategy {
        Strategy::MinimalDisplacement => {
            let order = order::minimal_displacement(&draft_pos, &preds).expect("acyclic rules");
            (merged_entries(draft, active, &order), order)
        }
        Strategy::Lexicographic => lexicographic_entries(draft, active, &preds),
    };
    plan.suggestion = Some(Suggestion {
        entries,
        displacement: Displacement {
            inversions: order::inversions(&active_order, &draft_pos),
            moved: order::moved(&active_order, &draft_pos),
        },
    });
}

/// Draft entries with the active slots refilled in `order`; disabled and
/// inactive entries keep their positions.
fn merged_entries(draft: &[Draft], active: &[(usize, &ModInfo)], order: &[usize]) -> Vec<ModEntry> {
    let mut out: Vec<ModEntry> = draft
        .iter()
        .map(|d| ModEntry {
            id: d.id.clone(),
            enabled: d.enabled,
        })
        .collect();
    let mut slots: Vec<usize> = active.iter().map(|(i, _)| *i).collect();
    slots.sort_unstable();
    for (slot, &item) in slots.into_iter().zip(order) {
        out[slot] = ModEntry {
            id: active[item].1.id.clone(),
            enabled: true,
        };
    }
    out
}

/// Strategy A over every entry (disabled ones included, as a typical
/// auto-sort does): a canonical order that forgets the player's arrangement. Only the
/// active packs' rules constrain it; a disabled pack's rules do not load, so
/// they can neither block nor bend the suggestion.
fn lexicographic_entries(
    draft: &[Draft],
    active: &[(usize, &ModInfo)],
    active_preds: &[Vec<usize>],
) -> (Vec<ModEntry>, Vec<usize>) {
    let ids: Vec<PackId> = draft.iter().map(|d| d.id.clone()).collect();
    let mut preds = vec![Vec::new(); ids.len()];
    for (v, ps) in active_preds.iter().enumerate() {
        preds[active[v].0].extend(ps.iter().map(|&u| active[u].0));
    }
    let order = order::lexicographic(&ids, &preds)
        .expect("active rules are acyclic once rule cycles are ruled out");
    let entries: Vec<ModEntry> = order
        .iter()
        .map(|&i| ModEntry {
            id: ids[i].clone(),
            enabled: draft[i].enabled,
        })
        .collect();
    let active_order: Vec<usize> = order
        .iter()
        .filter_map(|&i| active.iter().position(|(d, _)| *d == i))
        .collect();
    (entries, active_order)
}

fn rows(
    plan: &ResolvedPlan,
    input: &ResolveInput<'_>,
    draft: &[Draft],
    by_id: ByIdRef<'_, '_>,
    duplicates: &BTreeSet<PackId>,
) -> Vec<PlanRow> {
    let mut rows = Vec::new();
    if let Some(d) = input.default_root {
        let state = if plan.root.as_ref() == Some(&d.id) {
            RowState::Root
        } else {
            RowState::Replaced
        };
        rows.push(PlanRow {
            id: Some(d.id.clone()),
            source: d.source.clone(),
            version: Some(d.version.clone()),
            kind: Some(d.kind),
            enabled: true,
            state,
        });
    }
    let entries: Vec<(PackId, bool)> = if plan.status == PlanStatus::Ready {
        plan.entries
            .iter()
            .map(|e| (e.id.clone(), e.enabled))
            .collect()
    } else {
        draft.iter().map(|d| (d.id.clone(), d.enabled)).collect()
    };
    for (id, enabled) in entries {
        let first = by_id.get(&id).and_then(|l| l.first());
        let state = if duplicates.contains(&id) {
            RowState::Duplicate
        } else if first.is_some_and(|m| matches!(m.kind, PackKind::Base | PackKind::Sandbox)) {
            RowState::Misplaced
        } else if !enabled {
            RowState::Disabled
        } else if plan.root.as_ref() == Some(&id) {
            RowState::Root
        } else if let Some(position) = plan.load_order.iter().position(|x| *x == id) {
            RowState::Active { position }
        } else {
            RowState::Waiting
        };
        rows.push(PlanRow {
            source: first.map_or_else(String::new, |m| m.source.clone()),
            version: first.map(|m| m.version.clone()),
            kind: first.map(|m| m.kind),
            id: Some(id),
            enabled,
            state,
        });
    }
    for c in input.candidates {
        if let Candidate::Invalid { source, .. } = c {
            rows.push(PlanRow {
                id: None,
                source: source.clone(),
                version: None,
                kind: None,
                enabled: true,
                state: RowState::Invalid,
            });
        }
    }
    rows
}

/// Moves the entry `id` to `index` (a drag in the UI). Returns whether it moved.
pub fn move_entry(entries: &mut Vec<ModEntry>, id: &PackId, index: usize) -> bool {
    let Some(from) = entries.iter().position(|e| e.id == *id) else {
        return false;
    };
    let entry = entries.remove(from);
    entries.insert(index.min(entries.len()), entry);
    true
}

/// Sets the enabled flag of `id`. Returns whether the entry exists.
pub fn set_enabled(entries: &mut [ModEntry], id: &PackId, enabled: bool) -> bool {
    entries
        .iter_mut()
        .find(|e| e.id == *id)
        .map(|e| e.enabled = enabled)
        .is_some()
}
