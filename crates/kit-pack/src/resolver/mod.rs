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
//! - a pack newly dropped into `mods/` starts enabled, except a total
//!   conversion, which would replace the root and starts disabled;
//! - a candidate whose `mod.json` failed is isolated: it never loads and
//!   never blocks the other packs, and the player's entry for the id it
//!   claims keeps its flag and place until the pack is fixed;
//! - a player order that breaks a rule is refused with a suggested order;
//! - every cycle names each edge and its kind;
//! - the plan carries everything the mod-manager UI needs, so the UI holds
//!   no sorting or discovery logic of its own.

mod graph;
pub mod order;
mod present;
mod types;

use crate::manifest::{PackId, PackKind};
use graph::RuleGraph;
pub use present::ModDraft;
use std::collections::{BTreeMap, BTreeSet};
pub use types::{
    Adjustment, Candidate, Conflict, Displacement, Edge, EdgeKind, InvalidPack, MissingDependency,
    MissingProblem, ModEntry, ModInfo, PlanError, PlanRow, PlanStatus, ResolveInput, ResolvedPlan,
    RowState, Strategy, Suggestion,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Saved,
    Unverified,
    New,
}

struct Draft {
    id: PackId,
    enabled: bool,
    origin: Origin,
}

/// Resolves `input` with tie-breaker `strategy`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn resolve(input: &ResolveInput<'_>, strategy: Strategy) -> ResolvedPlan {
    let mut errors = Vec::new();
    let mut adjustments = Vec::new();

    // Roots and mods share one id space: a mod or a second root reusing a
    // root's id is a duplicate whether or not that root is the default.
    let mut by_id: BTreeMap<PackId, Vec<&ModInfo>> = BTreeMap::new();
    for root in input.roots {
        by_id.entry(root.id.clone()).or_default().push(root);
    }
    let mut invalid = Vec::new();
    let mut misplaced = Vec::new();
    for c in input.candidates {
        match c {
            Candidate::Valid(info) => {
                if matches!(info.kind, PackKind::Base | PackKind::Sandbox) {
                    misplaced.push(PlanError::RootInMods {
                        id: info.id.clone(),
                        kind: info.kind,
                    });
                }
                by_id.entry(info.id.clone()).or_default().push(info);
            }
            Candidate::Invalid { source, id, error } => invalid.push(InvalidPack {
                source: source.clone(),
                id: id.clone(),
                error: error.clone(),
            }),
        }
    }
    let is_root_id = |id: &PackId| input.roots.iter().any(|r| r.id == *id);
    let default_root: Option<&ModInfo> = input.default_root.and_then(|id| {
        let found = input.roots.iter().find(|r| r.id == *id);
        if found.is_none() {
            errors.push(PlanError::UnknownRoot { id: id.clone() });
        }
        found
    });
    // The first invalid candidate claiming each id. Where no valid pack has
    // the id, the player's entry for it stays and its dependents name it; a
    // valid pack with the id always wins.
    let mut broken: BTreeMap<PackId, usize> = BTreeMap::new();
    for (ix, p) in invalid.iter().enumerate() {
        if let Some(id) = &p.id {
            broken.entry(id.clone()).or_insert(ix);
        }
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
    misplaced.sort_by(|a, b| plan_error_id(a).cmp(&plan_error_id(b)));
    errors.extend(misplaced);

    // Draft: saved entries first (normalized), then new packs: enabled,
    // except total conversions.
    let incomplete = invalid.iter().any(InvalidPack::is_unreadable);
    let mut draft: Vec<Draft> = Vec::new();
    let mut seen = BTreeSet::new();
    for e in input.entries {
        if !seen.insert(e.id.clone()) {
            adjustments.push(Adjustment::DuplicateEntryDropped { id: e.id.clone() });
            continue;
        }
        let known = by_id.contains_key(&e.id) || broken.contains_key(&e.id);
        if is_root_id(&e.id) || (!known && !incomplete) {
            adjustments.push(Adjustment::StaleEntryDropped { id: e.id.clone() });
            continue;
        }
        draft.push(Draft {
            id: e.id.clone(),
            enabled: e.enabled,
            origin: if known {
                Origin::Saved
            } else {
                adjustments.push(Adjustment::UnverifiedEntryKept { id: e.id.clone() });
                Origin::Unverified
            },
        });
    }
    for (id, list) in &by_id {
        if seen.contains(id) || is_root_id(id) {
            continue;
        }
        let enabled = !list.iter().any(|m| m.kind == PackKind::TotalConversion);
        adjustments.push(if enabled {
            Adjustment::NewModEnabled { id: id.clone() }
        } else {
            Adjustment::NewModDisabled { id: id.clone() }
        });
        draft.push(Draft {
            id: id.clone(),
            enabled,
            origin: Origin::New,
        });
    }

    // Root.
    let tcs: Vec<&ModInfo> = draft
        .iter()
        .filter(|d| d.enabled)
        .filter_map(|d| info(&d.id))
        .filter(|i| i.kind == PackKind::TotalConversion)
        .collect();
    let root: Option<&ModInfo> = match tcs.as_slice() {
        [] => default_root,
        [tc] => {
            if let Some(d) = default_root {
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
    // A named root that is missing is already `UnknownRoot`.
    if root.is_none() && tcs.len() < 2 && input.default_root.is_none() {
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

    let inactive = |id: &PackId| {
        if (by_id.contains_key(id) && !duplicates.contains(id)) || is_root_id(id) {
            MissingProblem::Disabled
        } else if broken.contains_key(id) {
            MissingProblem::Invalid
        } else {
            MissingProblem::Absent
        }
    };
    let (missing, conflicts) = check_requirements(root, &active, &index_of, inactive);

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
        invalid,
    };
    if plan.errors.is_empty() && plan.missing.is_empty() && plan.conflicts.is_empty() {
        order_plan(&mut plan, &draft, &active, &graph, strategy);
    }
    // Mods reusing a root's id have no entry (a root is never one), but the
    // player still sees them, as duplicates.
    let shadowing: Vec<&ModInfo> = input
        .candidates
        .iter()
        .filter_map(|c| match c {
            Candidate::Valid(m) if is_root_id(&m.id) => Some(m),
            _ => None,
        })
        .collect();
    let found = Found {
        by_id: &by_id,
        duplicates: &duplicates,
        broken: &broken,
        shadowing: &shadowing,
    };
    plan.rows = rows(&plan, default_root, &found);
    plan
}

/// The id a misplaced-root error names, for a stable order.
fn plan_error_id(e: &PlanError) -> Option<&PackId> {
    match e {
        PlanError::RootInMods { id, .. } => Some(id),
        _ => None,
    }
}

/// What discovery found, as the rows read it.
struct Found<'a, 'b> {
    by_id: &'b BTreeMap<PackId, Vec<&'a ModInfo>>,
    duplicates: &'b BTreeSet<PackId>,
    /// The first invalid candidate claiming each id.
    broken: &'b BTreeMap<PackId, usize>,
    /// Mods reusing a root's id.
    shadowing: &'b [&'a ModInfo],
}

/// Unmet requirements and declared conflicts of the root and the active
/// overlays; `inactive` says why a pack that is not active is missing.
fn check_requirements(
    root: Option<&ModInfo>,
    active: &[(usize, &ModInfo)],
    index_of: &BTreeMap<&PackId, usize>,
    inactive: impl Fn(&PackId) -> MissingProblem,
) -> (Vec<MissingDependency>, Vec<Conflict>) {
    let mut missing = Vec::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    let active_info = |id: &PackId| -> Option<&ModInfo> {
        if root.is_some_and(|r| r.id == *id) {
            return root;
        }
        index_of.get(id).map(|&i| active[i].1)
    };
    let packs = root
        .into_iter()
        .map(|r| (true, r))
        .chain(active.iter().map(|(_, m)| (false, *m)));
    for (is_root, p) in packs {
        for (dep, range) in &p.relations.requires {
            let problem = if is_root {
                Some(MissingProblem::RootCannotRequire)
            } else if let Some(found) = active_info(dep) {
                (!range.matches(&found.version)).then(|| MissingProblem::Incompatible {
                    found: found.version.clone(),
                })
            } else {
                Some(inactive(dep))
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
        .map(|(i, _)| (draft[*i].origin == Origin::Saved).then_some(*i))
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
                .is_some_and(|i| draft[i].origin == Origin::New && i != index);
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

/// Strategy A gives every identified entry (disabled ones included)
/// a canonical order that forgets the player's arrangement. Only the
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
    // Sort only identified packs. A suggestion must leave unverified
    // entries in their original slots so accepting it is safe during an outage.
    let mut sorted = order
        .iter()
        .copied()
        .filter(|&i| draft[i].origin != Origin::Unverified);
    let entries = draft
        .iter()
        .map(|slot| {
            let item = if slot.origin == Origin::Unverified {
                slot
            } else {
                &draft[sorted.next().expect("one sorted item per identified pack")]
            };
            ModEntry {
                id: item.id.clone(),
                enabled: item.enabled,
            }
        })
        .collect();
    let active_order: Vec<usize> = order
        .iter()
        .filter_map(|&i| active.iter().position(|(d, _)| *d == i))
        .collect();
    (entries, active_order)
}

/// The mod manager's rows: the default root, the entries in order (an
/// invalid pack the player listed keeps its place), mods reusing a root's
/// id, then every other invalid candidate.
fn rows(
    plan: &ResolvedPlan,
    default_root: Option<&ModInfo>,
    found: &Found<'_, '_>,
) -> Vec<PlanRow> {
    let Found {
        by_id,
        duplicates,
        broken,
        shadowing,
    } = found;
    let mut rows = Vec::new();
    if let Some(d) = default_root {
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
    let mut listed = BTreeSet::new();
    let mut enabled_claims = BTreeSet::new();
    // A plan's entries are the draft until an order is found.
    for entry in &plan.entries {
        let (id, enabled) = (entry.id.clone(), entry.enabled);
        if enabled && broken.contains_key(&id) {
            enabled_claims.insert(&entry.id);
        }
        let Some(first) = by_id.get(&id).and_then(|l| l.first()) else {
            // An unverified entry has no source. The failed scan already
            // has its own diagnostic row and cannot claim this id.
            if let Some(&ix) = broken.get(&id) {
                listed.insert(ix);
                rows.push(PlanRow {
                    id: Some(id),
                    source: plan.invalid[ix].source.clone(),
                    version: None,
                    kind: None,
                    enabled,
                    state: RowState::Invalid,
                });
            }
            continue;
        };
        let state = if duplicates.contains(&id) {
            RowState::Duplicate
        } else if matches!(first.kind, PackKind::Base | PackKind::Sandbox) {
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
            source: first.source.clone(),
            version: Some(first.version.clone()),
            kind: Some(first.kind),
            id: Some(id),
            enabled,
            state,
        });
    }
    for m in *shadowing {
        rows.push(PlanRow {
            id: Some(m.id.clone()),
            source: m.source.clone(),
            version: Some(m.version.clone()),
            kind: Some(m.kind),
            enabled: false,
            state: RowState::Duplicate,
        });
    }
    for (ix, p) in plan.invalid.iter().enumerate() {
        if !listed.contains(&ix) {
            rows.push(PlanRow {
                id: p.id.clone(),
                source: p.source.clone(),
                version: None,
                kind: None,
                enabled: p.id.as_ref().is_some_and(|id| enabled_claims.contains(id)),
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
