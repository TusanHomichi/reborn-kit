//! The resolver scenario matrix, shared by `tests/resolver_matrix.rs` (which
//! asserts it and checks `docs/DESIGN.md` carries the rendered table) and
//! `examples/resolver_matrix.rs` (which prints it).
//!
//! Every pack, id and version here is invented.

#![allow(
    dead_code,
    reason = "shared between a test and an example that each use part of it"
)]

use kit_pack::manifest::{PackId, PackKind, Relations};
use kit_pack::report::{KitPackError, KitPackErrorKind};
use kit_pack::resolver::order;
use kit_pack::resolver::{
    Adjustment, Candidate, MissingProblem, ModEntry, ModInfo, PlanError, PlanStatus, ResolveInput,
    ResolvedPlan, Strategy, resolve,
};
use semver::{Version, VersionReq};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Parses a test id.
pub fn id(raw: &str) -> PackId {
    PackId::new(raw).expect("valid test id")
}

/// Builder for a resolver view of one pack.
pub struct M(pub ModInfo);

impl M {
    /// Overlay `raw` at 1.0.0.
    pub fn overlay(raw: &str) -> Self {
        Self(ModInfo {
            id: id(raw),
            version: Version::new(1, 0, 0),
            kind: PackKind::Overlay,
            relations: Relations::default(),
            source: format!("mods/{raw}"),
        })
    }
    /// The default base root.
    pub fn base() -> Self {
        let mut m = Self::overlay("base");
        m.0.kind = PackKind::Base;
        m.0.source = "data/base".into();
        m
    }
    /// The sandbox root the game ships besides its base.
    pub fn sandbox() -> Self {
        let mut m = Self::overlay("sandbox");
        m.0.kind = PackKind::Sandbox;
        m.0.source = "data/sandbox".into();
        m
    }
    /// Sets the kind.
    pub fn kind(mut self, kind: PackKind) -> Self {
        self.0.kind = kind;
        self
    }
    /// Sets the version.
    pub fn v(mut self, raw: &str) -> Self {
        self.0.version = Version::parse(raw).expect("version");
        self
    }
    /// Sets the source label.
    pub fn src(mut self, raw: &str) -> Self {
        self.0.source = raw.into();
        self
    }
    /// Adds `requires`.
    pub fn requires(mut self, dep: &str, range: &str) -> Self {
        self.0
            .relations
            .requires
            .insert(id(dep), VersionReq::parse(range).expect("range"));
        self
    }
    /// Adds `load_after`.
    pub fn after(mut self, dep: &str) -> Self {
        self.0.relations.load_after.insert(id(dep));
        self
    }
    /// Adds `load_before`.
    pub fn before(mut self, dep: &str) -> Self {
        self.0.relations.load_before.insert(id(dep));
        self
    }
    /// Adds `conflicts`.
    pub fn conflicts(mut self, dep: &str, range: &str) -> Self {
        self.0
            .relations
            .conflicts
            .insert(id(dep), VersionReq::parse(range).expect("range"));
        self
    }
}

/// Saved entries from `"a b ~c"` (`~` = disabled).
pub fn saved(list: &str) -> Vec<ModEntry> {
    list.split_whitespace()
        .map(|w| match w.strip_prefix('~') {
            Some(rest) => ModEntry {
                id: id(rest),
                enabled: false,
            },
            None => ModEntry {
                id: id(w),
                enabled: true,
            },
        })
        .collect()
}

/// One row of the matrix.
pub struct Scenario {
    /// Short name.
    pub name: &'static str,
    /// What it exercises.
    pub about: &'static str,
    /// Default root.
    pub root: Option<ModInfo>,
    /// The game's other roots.
    pub other_roots: Vec<ModInfo>,
    /// Valid candidates in `mods/`.
    pub mods: Vec<ModInfo>,
    /// Candidates whose `mod.json` failed: source and the id it claims.
    pub invalid: Vec<(&'static str, Option<&'static str>)>,
    /// The player's saved entries.
    pub saved: Vec<ModEntry>,
    /// Expected outcome under A, as rendered by [`outcome`].
    pub expect_a: &'static str,
    /// Expected outcome under B.
    pub expect_b: &'static str,
}

impl Scenario {
    /// The resolver candidates.
    pub fn candidates(&self) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = self.mods.iter().cloned().map(Candidate::Valid).collect();
        for (source, claims) in &self.invalid {
            out.push(Candidate::Invalid {
                source: (*source).to_owned(),
                id: claims.map(id),
                error: KitPackError::new(KitPackErrorKind::MissingManifest, None),
            });
        }
        out
    }

    /// Every root, the default first.
    pub fn roots(&self) -> Vec<ModInfo> {
        self.root.iter().chain(&self.other_roots).cloned().collect()
    }

    /// Resolves `entries` (the saved ones by default) with `strategy`.
    pub fn run_with(&self, entries: &[ModEntry], strategy: Strategy) -> ResolvedPlan {
        let candidates = self.candidates();
        let roots = self.roots();
        resolve(
            &ResolveInput {
                roots: &roots,
                default_root: self.root.as_ref().map(|r| &r.id),
                candidates: &candidates,
                entries,
            },
            strategy,
        )
    }

    /// Resolves the saved entries with `strategy`.
    pub fn run(&self, strategy: Strategy) -> ResolvedPlan {
        self.run_with(&self.saved, strategy)
    }
}

fn ids(list: impl IntoIterator<Item = String>) -> String {
    list.into_iter().collect::<Vec<_>>().join(" ")
}

fn entry(e: &ModEntry) -> String {
    if e.enabled {
        e.id.to_string()
    } else {
        format!("~{}", e.id)
    }
}

fn edge(e: &kit_pack::resolver::Edge) -> String {
    let kind = match e.kind {
        kit_pack::resolver::EdgeKind::Requires => "requires",
        kit_pack::resolver::EdgeKind::LoadAfter => "load_after",
        kit_pack::resolver::EdgeKind::LoadBefore => "load_before",
        kit_pack::resolver::EdgeKind::PlayerOrder => "player_order",
    };
    format!("{}<{} {kind}", e.from, e.to)
}

/// One-line rendering of a plan, used both as the expectation and in the
/// table: status, order or suggestion, then adjustments and problems.
pub fn outcome(plan: &ResolvedPlan) -> String {
    let mut out = match plan.status {
        PlanStatus::Ready => format!(
            "ready: {}",
            ids(plan.load_order.iter().map(ToString::to_string))
        ),
        PlanStatus::NeedsReorder => {
            let s = plan.suggestion.as_ref().expect("suggestion");
            format!(
                "refuse; suggest {} (inv {}, moved {})",
                ids(s.entries.iter().map(entry)),
                s.displacement.inversions,
                s.displacement.moved
            )
        }
        PlanStatus::Blocked => "blocked".to_owned(),
    };
    let mut notes: Vec<String> = Vec::new();
    for a in &plan.adjustments {
        notes.push(match a {
            Adjustment::NewModEnabled { id } => format!("+{id}"),
            Adjustment::NewModDisabled { id } => format!("+~{id}"),
            Adjustment::NewModPlaced { id, index } => format!("placed {id}@{index}"),
            Adjustment::StaleEntryDropped { id } => format!("stale {id}"),
            Adjustment::UnverifiedEntryKept { id } => format!("unverified {id}"),
            Adjustment::DuplicateEntryDropped { id } => format!("dup-entry {id}"),
            Adjustment::RootReplaced { default, by } => format!("root {default}->{by}"),
            _ => "other".to_owned(),
        });
    }
    if plan.status == PlanStatus::NeedsReorder {
        for v in &plan.violations {
            notes.push(format!(
                "breaks [{}]",
                v.iter().map(edge).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    for m in &plan.missing {
        let why = match &m.problem {
            MissingProblem::Absent => "absent".to_owned(),
            MissingProblem::Disabled => "inactive".to_owned(),
            MissingProblem::Incompatible { found } => format!("found {found}"),
            MissingProblem::RootCannotRequire => "root".to_owned(),
            MissingProblem::Invalid => "invalid".to_owned(),
            _ => "other".to_owned(),
        };
        notes.push(format!(
            "missing {} for {} ({why})",
            m.dependency, m.dependent
        ));
    }
    for c in &plan.conflicts {
        notes.push(format!("conflict {} x {}", c.declared_by, c.other));
    }
    for e in &plan.errors {
        notes.push(match e {
            PlanError::DuplicateId { id, sources } => {
                format!("duplicate {id} in {}", sources.join(", "))
            }
            PlanError::RootInMods { id, .. } => format!("root kind in mods: {id}"),
            PlanError::NoRoot => "no root".to_owned(),
            PlanError::UnknownRoot { id } => format!("unknown root {id}"),
            PlanError::MultipleTotalConversions { ids: list } => {
                format!(
                    "total conversions {}",
                    ids(list.iter().map(ToString::to_string))
                )
            }
            PlanError::LoadBeforeRoot { id, root } => format!("{id} load_before root {root}"),
            PlanError::RuleCycle { edges } => {
                format!(
                    "cycle [{}]",
                    edges.iter().map(edge).collect::<Vec<_>>().join(", ")
                )
            }
            _ => "other".to_owned(),
        });
    }
    for p in &plan.invalid {
        notes.push(match &p.id {
            Some(id) => format!("invalid {} ({id})", p.source),
            None => format!("invalid {}", p.source),
        });
    }
    if !notes.is_empty() {
        out.push_str("; ");
        out.push_str(&notes.join("; "));
    }
    out
}

/// What a typical auto-sort does: a stable Kahn over every entry
/// (disabled ones included) keyed by draft index. `None` when the resolver
/// had nothing to reorder.
pub fn auto_sort(s: &Scenario) -> Option<String> {
    let plan = s.run(Strategy::MinimalDisplacement);
    if plan.status != PlanStatus::NeedsReorder
        && !plan
            .adjustments
            .iter()
            .any(|a| matches!(a, Adjustment::NewModPlaced { .. }))
    {
        return None;
    }
    let draft = s.run(Strategy::Lexicographic).entries;
    let index: BTreeMap<&PackId, usize> =
        draft.iter().enumerate().map(|(i, e)| (&e.id, i)).collect();
    let info: BTreeMap<&PackId, &ModInfo> = s.mods.iter().map(|m| (&m.id, m)).collect();
    let mut preds = vec![Vec::new(); draft.len()];
    for (v, e) in draft.iter().enumerate() {
        let r = &info[&e.id].relations;
        for u in r
            .requires
            .keys()
            .chain(&r.load_after)
            .filter_map(|t| index.get(t))
        {
            preds[v].push(*u);
        }
        for &w in r.load_before.iter().filter_map(|t| index.get(t)) {
            preds[w].push(v);
        }
    }
    let pos: Vec<usize> = (0..draft.len()).collect();
    let Some(order) = order::stable_kahn(&pos, &preds) else {
        return Some("cycle error (disabled packs' rules count)".to_owned());
    };
    let active: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| draft[i].enabled)
        .collect();
    let active_pos: Vec<usize> = (0..draft.len()).collect();
    Some(format!(
        "{} (inv {})",
        ids(order.iter().map(|&i| entry(&draft[i]))),
        order::inversions(&active, &active_pos)
    ))
}

/// The scenarios (at least 15).
#[allow(clippy::too_many_lines, reason = "one literal table of scenarios")]
pub fn scenarios() -> Vec<Scenario> {
    let base = || Some(M::base().0);
    vec![
        Scenario {
            name: "empty",
            about: "base only, nothing in mods/",
            root: base(),
            other_roots: vec![],
            mods: vec![],
            invalid: vec![],
            saved: saved(""),
            expect_a: "ready: base",
            expect_b: "ready: base",
        },
        Scenario {
            name: "valid-order-kept",
            about: "no rules; saved c a b",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").0, M::overlay("b").0, M::overlay("c").0],
            invalid: vec![],
            saved: saved("c a b"),
            expect_a: "ready: base c a b",
            expect_b: "ready: base c a b",
        },
        Scenario {
            name: "new-mods-enabled",
            about: "saved b; a and c newly dropped in",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").0, M::overlay("b").0, M::overlay("c").0],
            invalid: vec![],
            saved: saved("b"),
            expect_a: "ready: base b a c; +a; +c",
            expect_b: "ready: base b a c; +a; +c",
        },
        Scenario {
            name: "requires-reversed",
            about: "ui requires lib; saved ui lib",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("ui").requires("lib", "^1").0,
                M::overlay("lib").0,
            ],
            invalid: vec![],
            saved: saved("ui lib"),
            expect_a: "refuse; suggest lib ui (inv 1, moved 1); breaks [lib<ui requires, ui<lib player_order]",
            expect_b: "refuse; suggest lib ui (inv 1, moved 1); breaks [lib<ui requires, ui<lib player_order]",
        },
        Scenario {
            name: "bystanders",
            about: "x load_after y; saved zeta x alpha y",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("zeta").0,
                M::overlay("x").after("y").0,
                M::overlay("alpha").0,
                M::overlay("y").0,
            ],
            invalid: vec![],
            saved: saved("zeta x alpha y"),
            expect_a: "refuse; suggest alpha y x zeta (inv 5, moved 2); breaks [y<x load_after, x<y player_order]",
            expect_b: "refuse; suggest zeta alpha y x (inv 2, moved 1); breaks [y<x load_after, x<y player_order]",
        },
        Scenario {
            name: "greedy-trap",
            about: "x1, x2 load_after y; saved x1 x2 a y",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("x1").after("y").0,
                M::overlay("x2").after("y").0,
                M::overlay("a").0,
                M::overlay("y").0,
            ],
            invalid: vec![],
            saved: saved("x1 x2 a y"),
            expect_a: "refuse; suggest a y x1 x2 (inv 4, moved 2); breaks [y<x1 load_after, x1<y player_order]; breaks [y<x2 load_after, x2<y player_order]",
            expect_b: "refuse; suggest y x1 x2 a (inv 3, moved 1); breaks [y<x1 load_after, x1<y player_order]; breaks [y<x2 load_after, x2<y player_order]",
        },
        Scenario {
            name: "load-before-broken",
            about: "a load_before b; saved b a",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").before("b").0, M::overlay("b").0],
            invalid: vec![],
            saved: saved("b a"),
            expect_a: "refuse; suggest a b (inv 1, moved 1); breaks [a<b load_before, b<a player_order]",
            expect_b: "refuse; suggest a b (inv 1, moved 1); breaks [a<b load_before, b<a player_order]",
        },
        Scenario {
            name: "new-dep-placed",
            about: "saved ui; lib (required by ui) newly dropped in",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("ui").requires("lib", "^1").0,
                M::overlay("lib").0,
            ],
            invalid: vec![],
            saved: saved("ui"),
            expect_a: "refuse; suggest lib ui (inv 1, moved 1); +lib; breaks [lib<ui requires, ui<lib player_order]",
            expect_b: "ready: base lib ui; +lib; placed lib@0",
        },
        Scenario {
            name: "new-early-patch",
            about: "saved m n; new early load_before m",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("m").0,
                M::overlay("n").0,
                M::overlay("early").before("m").0,
            ],
            invalid: vec![],
            saved: saved("m n"),
            expect_a: "refuse; suggest early m n (inv 2, moved 1); +early; breaks [early<m load_before, m<early player_order]",
            expect_b: "ready: base early m n; +early; placed early@0",
        },
        Scenario {
            name: "new-mod-splits-player-pair",
            about: "saved p q; new n load_after q, load_before p",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("p").0,
                M::overlay("q").0,
                M::overlay("n").after("q").before("p").0,
            ],
            invalid: vec![],
            saved: saved("p q"),
            expect_a: "refuse; suggest q n p (inv 2, moved 1); +n; breaks [n<p load_before, p<n player_order]",
            expect_b: "refuse; suggest q n p (inv 2, moved 1); +n; breaks [n<p load_before, p<n player_order]",
        },
        Scenario {
            name: "disabled-keeps-slot",
            about: "c load_before a; saved a ~d b c",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("a").0,
                M::overlay("b").0,
                M::overlay("c").before("a").0,
                M::overlay("d").0,
            ],
            invalid: vec![],
            saved: saved("a ~d b c"),
            expect_a: "refuse; suggest b c a ~d (inv 2, moved 1); breaks [c<a load_before, a<c player_order]",
            expect_b: "refuse; suggest b ~d c a (inv 2, moved 1); breaks [c<a load_before, a<c player_order]",
        },
        Scenario {
            name: "missing-absent",
            about: "ui requires lib, not installed",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("ui").requires("lib", "^1").0],
            invalid: vec![],
            saved: saved("ui"),
            expect_a: "blocked; missing lib for ui (absent)",
            expect_b: "blocked; missing lib for ui (absent)",
        },
        Scenario {
            name: "missing-disabled",
            about: "ui requires lib, lib disabled",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("ui").requires("lib", "^1").0,
                M::overlay("lib").0,
            ],
            invalid: vec![],
            saved: saved("~lib ui"),
            expect_a: "blocked; missing lib for ui (inactive)",
            expect_b: "blocked; missing lib for ui (inactive)",
        },
        Scenario {
            name: "incompatible-version",
            about: "ui requires lib ^2; lib is 1.4.0",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("ui").requires("lib", "^2").0,
                M::overlay("lib").v("1.4.0").0,
            ],
            invalid: vec![],
            saved: saved("lib ui"),
            expect_a: "blocked; missing lib for ui (found 1.4.0)",
            expect_b: "blocked; missing lib for ui (found 1.4.0)",
        },
        Scenario {
            name: "conflict",
            about: "a conflicts b (any version)",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").conflicts("b", "*").0, M::overlay("b").0],
            invalid: vec![],
            saved: saved("a b"),
            expect_a: "blocked; conflict a x b",
            expect_b: "blocked; conflict a x b",
        },
        Scenario {
            name: "rule-cycle",
            about: "a requires b, b load_after c, c load_after a",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("a").requires("b", "*").0,
                M::overlay("b").after("c").0,
                M::overlay("c").after("a").0,
            ],
            invalid: vec![],
            saved: saved("a b c"),
            expect_a: "blocked; cycle [a<c load_after, c<b load_after, b<a requires]",
            expect_b: "blocked; cycle [a<c load_after, c<b load_after, b<a requires]",
        },
        Scenario {
            name: "total-conversion",
            about: "tc (total conversion) enabled with overlay o",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("tc").kind(PackKind::TotalConversion).0,
                M::overlay("o").0,
            ],
            invalid: vec![],
            saved: saved("tc o"),
            expect_a: "ready: tc o; root base->tc",
            expect_b: "ready: tc o; root base->tc",
        },
        Scenario {
            name: "new-total-conversion",
            about: "saved o; tc (total conversion) newly dropped in",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("tc").kind(PackKind::TotalConversion).0,
                M::overlay("o").0,
            ],
            invalid: vec![],
            saved: saved("o"),
            expect_a: "ready: base o; +~tc",
            expect_b: "ready: base o; +~tc",
        },
        Scenario {
            name: "new-total-conversion-no-root",
            about: "no default root; tc newly dropped in",
            root: None,
            other_roots: vec![],
            mods: vec![M::overlay("tc").kind(PackKind::TotalConversion).0],
            invalid: vec![],
            saved: saved(""),
            expect_a: "blocked; +~tc; no root",
            expect_b: "blocked; +~tc; no root",
        },
        Scenario {
            name: "two-total-conversions",
            about: "tc1 and tc2 both enabled",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("tc1").kind(PackKind::TotalConversion).0,
                M::overlay("tc2").kind(PackKind::TotalConversion).0,
            ],
            invalid: vec![],
            saved: saved("tc1 tc2"),
            expect_a: "blocked; total conversions tc1 tc2",
            expect_b: "blocked; total conversions tc1 tc2",
        },
        Scenario {
            name: "replaced-root-dependency",
            about: "tc enabled; o requires base",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("tc").kind(PackKind::TotalConversion).0,
                M::overlay("o").requires("base", "*").0,
            ],
            invalid: vec![],
            saved: saved("tc o"),
            expect_a: "blocked; root base->tc; missing base for o (inactive)",
            expect_b: "blocked; root base->tc; missing base for o (inactive)",
        },
        Scenario {
            name: "stale-and-repeated",
            about: "saved gone a a b; gone was removed",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").0, M::overlay("b").0],
            invalid: vec![],
            saved: saved("gone a a b"),
            expect_a: "ready: base a b; stale gone; dup-entry a",
            expect_b: "ready: base a b; stale gone; dup-entry a",
        },
        Scenario {
            name: "duplicate-id",
            about: "two folders declare id a",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("a").src("mods/a-v1").0,
                M::overlay("a").src("mods/a-v2").0,
            ],
            invalid: vec![],
            saved: saved("a"),
            expect_a: "blocked; duplicate a in mods/a-v1, mods/a-v2",
            expect_b: "blocked; duplicate a in mods/a-v1, mods/a-v2",
        },
        Scenario {
            name: "invalid-manifest",
            about: "a valid, mods/broken has no mod.json",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").0],
            invalid: vec![("mods/broken", None)],
            saved: saved("a"),
            expect_a: "ready: base a; invalid mods/broken",
            expect_b: "ready: base a; invalid mods/broken",
        },
        Scenario {
            name: "invalid-entry-kept",
            about: "saved a b c; mods/b's mod.json fails but claims id b",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").0, M::overlay("c").0],
            invalid: vec![("mods/b", Some("b"))],
            saved: saved("a b c"),
            expect_a: "ready: base a c; invalid mods/b (b)",
            expect_b: "ready: base a c; invalid mods/b (b)",
        },
        Scenario {
            name: "invalid-dependency",
            about: "ui requires lib; mods/lib's mod.json fails but claims id lib",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("ui").requires("lib", "^1").0],
            invalid: vec![("mods/lib", Some("lib"))],
            saved: saved("lib ui"),
            expect_a: "blocked; missing lib for ui (invalid); invalid mods/lib (lib)",
            expect_b: "blocked; missing lib for ui (invalid); invalid mods/lib (lib)",
        },
        Scenario {
            name: "invalid-copy-of-valid",
            about: "a valid; a broken copy also claims id a",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("a").0],
            invalid: vec![("mods/a-old", Some("a"))],
            saved: saved("a"),
            expect_a: "ready: base a; invalid mods/a-old (a)",
            expect_b: "ready: base a; invalid mods/a-old (a)",
        },
        Scenario {
            name: "mod-reuses-root-id",
            about: "an overlay in mods/ declares the id of the game's sandbox root",
            root: base(),
            other_roots: vec![M::sandbox().0],
            mods: vec![M::overlay("sandbox").0],
            invalid: vec![],
            saved: saved(""),
            expect_a: "blocked; duplicate sandbox in data/sandbox, mods/sandbox",
            expect_b: "blocked; duplicate sandbox in data/sandbox, mods/sandbox",
        },
        Scenario {
            name: "load-before-root",
            about: "o load_before base",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("o").before("base").0],
            invalid: vec![],
            saved: saved("o"),
            expect_a: "blocked; o load_before root base",
            expect_b: "blocked; o load_before root base",
        },
        Scenario {
            name: "base-in-mods",
            about: "a second base-kind pack dropped into mods/",
            root: base(),
            other_roots: vec![],
            mods: vec![M::overlay("other-base").kind(PackKind::Base).0],
            invalid: vec![],
            saved: saved(""),
            expect_a: "blocked; +other-base; root kind in mods: other-base",
            expect_b: "blocked; +other-base; root kind in mods: other-base",
        },
        Scenario {
            name: "disabled-rules-ignored",
            about: "a load_after b and d; d load_after a; d disabled; saved a b ~d",
            root: base(),
            other_roots: vec![],
            mods: vec![
                M::overlay("a").after("b").after("d").0,
                M::overlay("b").0,
                M::overlay("d").after("a").0,
            ],
            invalid: vec![],
            saved: saved("a b ~d"),
            expect_a: "refuse; suggest b a ~d (inv 1, moved 1); breaks [b<a load_after, a<b player_order]",
            expect_b: "refuse; suggest b a ~d (inv 1, moved 1); breaks [b<a load_after, a<b player_order]",
        },
        large(),
    ]
}

/// Eighteen packs (above the exact limit), saved in reverse id order, with
/// three `load_after` rules broken.
fn large() -> Scenario {
    let names: Vec<String> = (1..=18).map(|i| format!("m{i:02}")).collect();
    let mut mods: Vec<ModInfo> = names.iter().map(|n| M::overlay(n).0).collect();
    for (who, after) in [(17, 2), (9, 4), (12, 0)] {
        mods[who].relations.load_after.insert(id(&names[after]));
    }
    let order: Vec<&str> = names.iter().rev().map(String::as_str).collect();
    Scenario {
        name: "large-heuristic",
        about: "18 packs saved m18..m01; m18>m03, m10>m05, m13>m01 (load_after)",
        root: Some(M::base().0),
        other_roots: vec![],
        mods,
        invalid: vec![],
        saved: saved(&order.join(" ")),
        expect_a: "refuse; suggest m01 m02 m03 m04 m05 m06 m07 m08 m09 m10 m11 m12 m13 m14 m15 m16 m17 m18 (inv 153, moved 17); breaks [m05<m10 load_after, m10<m05 player_order]; breaks [m03<m18 load_after, m18<m03 player_order]; breaks [m01<m13 load_after, m13<m01 player_order]",
        expect_b: "refuse; suggest m17 m16 m15 m14 m12 m11 m09 m08 m07 m06 m05 m10 m04 m03 m18 m02 m01 m13 (inv 31, moved 3); breaks [m05<m10 load_after, m10<m05 player_order]; breaks [m03<m18 load_after, m18<m03 player_order]; breaks [m01<m13 load_after, m13<m01 player_order]",
    }
}

/// Renders the matrix as a markdown table.
pub fn table() -> String {
    let mut out = String::from(
        "| # | Scenario | Setup | A: lexicographic Kahn | B: minimal displacement | stable-Kahn auto-sort |\n|---|---|---|---|---|---|\n",
    );
    for (i, s) in scenarios().iter().enumerate() {
        let a = outcome(&s.run(Strategy::Lexicographic));
        let b = outcome(&s.run(Strategy::MinimalDisplacement));
        let today = auto_sort(s).unwrap_or_else(|| "n/a".to_owned());
        writeln!(
            out,
            "| {} | `{}` | {} | {a} | {b} | {today} |",
            i + 1,
            s.name,
            s.about
        )
        .expect("string write");
    }
    out
}
