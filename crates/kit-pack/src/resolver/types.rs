//! The resolver's inputs and its plan: plain data a mod-manager UI reads.

use crate::discovery::OpenPack;
use crate::manifest::{PackId, PackKind, Relations};
use crate::report::KitPackError;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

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
