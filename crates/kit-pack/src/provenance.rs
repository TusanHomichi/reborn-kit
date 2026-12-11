//! Conflict provenance: who wrote what, and how two mods' writes relate.
//!
//! Base values carry no metadata. Only paths a mod writes get a ledger
//! entry, so an untouched base field costs nothing. With [`Off`] the
//! recorder is a zero-sized type whose calls compile away, and the engine
//! does not even keep a path for it.

use crate::error::{Seg, SegRef, owned_path};
use crate::node::Node;
use std::collections::BTreeMap;
use std::ops::Bound;

/// What a write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Whole primitive or list write.
    Set,
    /// Whole composite replacement.
    Replace,
    /// Optional field removal.
    Unset,
    /// Record addition.
    Add,
    /// Record deletion.
    Delete,
    /// Set element addition.
    ElemAdd,
    /// Set element removal.
    ElemRemove,
    /// Grid cell write.
    Cell,
}

/// Receives every write the engine performs.
pub trait Recorder {
    /// Whether the engine should build paths and call [`Recorder::write`].
    const ENABLED: bool;
    /// One write by the mod at load position `mod_ix`.
    fn write(&mut self, mod_ix: u32, path: &[SegRef<'_>], op: Op, value: Option<&Node>);
}

/// Provenance off.
#[derive(Debug, Clone, Copy, Default)]
pub struct Off;

impl Recorder for Off {
    const ENABLED: bool = false;
    #[inline(always)]
    fn write(&mut self, _: u32, _: &[SegRef<'_>], _: Op, _: Option<&Node>) {}
}

/// How two mods' writes to overlapping paths relate.
///
/// New kinds may come in a minor release, so a match outside this crate
/// needs a wildcard arm; one naming every kind does not compile:
#[doc = concat!("```compile_fail,E0004\n", include_str!("non_exhaustive/conflict_kind.rs"), "```")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum ConflictKind {
    /// Different writes, and neither mod depends on the other: the result
    /// depends on load order alone.
    UnorderedFieldConflict,
    /// The later mod depends on the earlier one, so its write wins on purpose.
    IntentionalOverride,
    /// Both mods wrote the same value (or added the same set element).
    RedundantIdenticalWrite,
    /// A delete of a key an earlier mod already deleted.
    RedundantDelete,
    /// One mod deletes a record another, unrelated mod edits.
    DeleteVsEditHazard,
}

/// One classified overlap.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Conflict {
    /// Classification.
    pub kind: ConflictKind,
    /// Path of the later write.
    pub path: Vec<Seg>,
    /// Load position of the earlier writer; `None` means base data.
    pub earlier: Option<u32>,
    /// Load position of the later writer.
    pub later: u32,
}

/// How seriously a host treats a conflict kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Report only.
    Info,
    /// Report and warn.
    Warn,
    /// Refuse the mod set.
    Error,
}

/// Severity per conflict kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// [`ConflictKind::UnorderedFieldConflict`].
    pub unordered: Severity,
    /// [`ConflictKind::IntentionalOverride`].
    pub intentional: Severity,
    /// [`ConflictKind::RedundantIdenticalWrite`].
    pub redundant_write: Severity,
    /// [`ConflictKind::RedundantDelete`].
    pub redundant_delete: Severity,
    /// [`ConflictKind::DeleteVsEditHazard`].
    pub delete_vs_edit: Severity,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            unordered: Severity::Error,
            intentional: Severity::Info,
            redundant_write: Severity::Info,
            redundant_delete: Severity::Warn,
            delete_vs_edit: Severity::Error,
        }
    }
}

impl Policy {
    /// Severity of `kind`.
    #[must_use]
    pub fn severity(&self, kind: ConflictKind) -> Severity {
        match kind {
            ConflictKind::UnorderedFieldConflict => self.unordered,
            ConflictKind::IntentionalOverride => self.intentional,
            ConflictKind::RedundantIdenticalWrite => self.redundant_write,
            ConflictKind::RedundantDelete => self.redundant_delete,
            ConflictKind::DeleteVsEditHazard => self.delete_vs_edit,
        }
    }
}

/// One recorded write.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteRec {
    /// Load position of the writer.
    pub mod_ix: u32,
    /// What it did.
    pub op: Op,
    /// The value written, for identical-write detection.
    pub value: Option<Node>,
    /// Global write sequence number.
    pub seq: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rel {
    Same,
    Ancestor,
    Descendant,
}

/// Provenance on: a sparse ledger of written paths that classifies each new
/// write against earlier overlapping writes by other mods.
#[derive(Debug, Clone, Default)]
pub struct Ledger {
    reach: Vec<Vec<bool>>,
    entries: BTreeMap<Vec<Seg>, Vec<WriteRec>>,
    /// Conflicts found so far.
    pub conflicts: Vec<Conflict>,
    seq: u64,
}

impl Ledger {
    /// A ledger for mods whose transitive dependencies are `reach[later][earlier]`.
    #[must_use]
    pub fn new(reach: Vec<Vec<bool>>) -> Self {
        Self {
            reach,
            ..Self::default()
        }
    }

    /// Whether `later` depends, transitively, on `earlier`.
    #[must_use]
    pub fn depends(&self, later: u32, earlier: u32) -> bool {
        self.reach
            .get(later as usize)
            .and_then(|r| r.get(earlier as usize))
            .copied()
            .unwrap_or(false)
    }

    /// An empty ledger with the same dependency reach. Writes in different
    /// documents never overlap, so a document can be composed into a branch
    /// and [`Ledger::absorb`]ed once it succeeds.
    #[must_use]
    pub fn branch(&self) -> Self {
        Self::new(self.reach.clone())
    }

    /// Takes over every write and conflict of `other` (a branch).
    pub fn absorb(&mut self, other: Self) {
        for (path, recs) in other.entries {
            self.entries.entry(path).or_default().extend(recs);
        }
        self.conflicts.extend(other.conflicts);
        self.seq = self.seq.max(other.seq);
    }

    /// Drops every write and conflict recorded in document `doc`, so a hot
    /// reload can recompose that document alone.
    pub fn forget_doc(&mut self, doc: &str) {
        let in_doc = |path: &[Seg]| matches!(path.first(), Some(Seg::Doc(d)) if d == doc);
        self.entries.retain(|path, _| !in_doc(path));
        self.conflicts.retain(|c| !in_doc(&c.path));
    }

    /// Number of distinct written paths.
    #[must_use]
    pub fn paths(&self) -> usize {
        self.entries.len()
    }

    /// Writes recorded at exactly `path`.
    #[must_use]
    pub fn writes_at(&self, path: &[Seg]) -> &[WriteRec] {
        self.entries.get(path).map_or(&[], Vec::as_slice)
    }

    /// The mod whose write last determined `path` (at it or at an ancestor).
    #[must_use]
    pub fn last_writer(&self, path: &[Seg]) -> Option<u32> {
        (0..=path.len())
            .filter_map(|n| self.entries.get(&path[..n]))
            .flatten()
            .max_by_key(|r| r.seq)
            .map(|r| r.mod_ix)
    }

    /// The mod whose write last decided anything at `path`, above it or
    /// below it: who to blame for a finding about a whole row or table.
    #[must_use]
    pub fn last_writer_within(&self, path: &[Seg]) -> Option<u32> {
        let above = (0..path.len()).filter_map(|n| self.entries.get(&path[..n]));
        // Paths extending `path` sort right after it.
        let at_or_below = self
            .entries
            .range(path.to_vec()..)
            .take_while(|(k, _)| k.starts_with(path))
            .map(|(_, recs)| recs);
        above
            .chain(at_or_below)
            .flatten()
            .max_by_key(|r| r.seq)
            .map(|r| r.mod_ix)
    }

    /// The mod whose write last moved the row count of the table at
    /// `table` the way a check found wrong: the latest write of the whole
    /// table (at it or above it), or the latest net `prefer` move on a
    /// row after that whole-table write whenever one direction outnumbers
    /// the other (an addition when there are too many rows, a deletion
    /// when too few; an addition followed by a deletion at the same row
    /// path cancels, as do equal additions and deletions on different
    /// rows). Edits inside a row never count; `None` when no net write
    /// moved the count that way, so the root pack holds it.
    #[must_use]
    pub fn last_row_writer(&self, table: &[Seg], prefer: Op) -> Option<u32> {
        let whole = (0..=table.len())
            .filter_map(|n| self.entries.get(&table[..n]))
            .flatten()
            .max_by_key(|r| r.seq);
        let after_whole = whole.map_or(0, |w| w.seq);
        let mut net_added: usize = 0;
        let mut net_deleted: usize = 0;
        let mut latest_add: Option<&WriteRec> = None;
        let mut latest_del: Option<&WriteRec> = None;
        let rows = self
            .entries
            .range(table.to_vec()..)
            .take_while(|(k, _)| k.starts_with(table))
            .filter(|(k, _)| k.len() == table.len() + 1);
        for (_, recs) in rows {
            let mut delta: isize = 0;
            let mut row_add: Option<&WriteRec> = None;
            let mut row_del: Option<&WriteRec> = None;
            for r in recs.iter().filter(|r| r.seq > after_whole) {
                match r.op {
                    Op::Add => {
                        delta += 1;
                        if row_add.is_none_or(|prev| r.seq > prev.seq) {
                            row_add = Some(r);
                        }
                    }
                    Op::Delete => {
                        delta -= 1;
                        if row_del.is_none_or(|prev| r.seq > prev.seq) {
                            row_del = Some(r);
                        }
                    }
                    _ => {}
                }
            }
            if delta > 0 {
                net_added += 1;
                if let Some(r) = row_add
                    && latest_add.is_none_or(|prev| r.seq > prev.seq)
                {
                    latest_add = Some(r);
                }
            } else if delta < 0 {
                net_deleted += 1;
                if let Some(r) = row_del
                    && latest_del.is_none_or(|prev| r.seq > prev.seq)
                {
                    latest_del = Some(r);
                }
            }
        }
        let row_writer = match prefer {
            Op::Add if net_added > net_deleted => latest_add,
            Op::Delete if net_deleted > net_added => latest_del,
            _ => None,
        };
        row_writer.or(whole).map(|r| r.mod_ix)
    }

    /// The latest write at `path` or at an ancestor of it, with whether it
    /// is at `path` itself: what decided the value there, if any write did.
    pub(crate) fn decided(&self, path: &[Seg]) -> Option<(bool, &WriteRec)> {
        (0..=path.len())
            .filter_map(|n| Some((n == path.len(), self.entries.get(&path[..n])?)))
            .flat_map(|(exact, recs)| recs.iter().map(move |r| (exact, r)))
            .max_by_key(|(_, r)| r.seq)
    }

    fn classify(
        &self,
        later: u32,
        op: Op,
        value: Option<&Node>,
        prior: &WriteRec,
        rel: Rel,
    ) -> Option<ConflictKind> {
        if prior.mod_ix == later {
            return None;
        }
        let dep = self.depends(later, prior.mod_ix);
        if op == Op::Delete {
            return Some(if dep {
                ConflictKind::IntentionalOverride
            } else {
                ConflictKind::DeleteVsEditHazard
            });
        }
        if rel == Rel::Same && prior.op == op && prior.value.as_ref() == value {
            return Some(ConflictKind::RedundantIdenticalWrite);
        }
        Some(if dep {
            ConflictKind::IntentionalOverride
        } else {
            ConflictKind::UnorderedFieldConflict
        })
    }
}

impl Recorder for Ledger {
    const ENABLED: bool = true;

    fn write(&mut self, mod_ix: u32, path: &[SegRef<'_>], op: Op, value: Option<&Node>) {
        let path = owned_path(path);
        let mut found: BTreeMap<(Option<u32>, ConflictKind), ()> = BTreeMap::new();
        let mut note = |ledger: &Self, recs: &[WriteRec], rel: Rel| {
            for prior in recs {
                if let Some(kind) = ledger.classify(mod_ix, op, value, prior, rel) {
                    found.insert((Some(prior.mod_ix), kind), ());
                }
            }
        };
        if let Some(recs) = self.entries.get(&path) {
            note(self, recs, Rel::Same);
        }
        for n in 0..path.len() {
            if let Some(recs) = self.entries.get(&path[..n]) {
                note(self, recs, Rel::Ancestor);
            }
        }
        let below = self
            .entries
            .range::<[Seg], _>((Bound::Excluded(path.as_slice()), Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(&path));
        for (_, recs) in below {
            note(self, recs, Rel::Descendant);
        }
        for (earlier, kind) in found.into_keys() {
            self.conflicts.push(Conflict {
                kind,
                path: path.clone(),
                earlier,
                later: mod_ix,
            });
        }
        self.seq += 1;
        self.entries.entry(path).or_default().push(WriteRec {
            mod_ix,
            op,
            value: value.cloned(),
            seq: self.seq,
        });
    }
}
