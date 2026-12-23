//! Human-readable plan/adjustment summaries, unreadable-scan save guards, and
//! an editable [`ModDraft`] model for mod-manager UIs.

use super::{Adjustment, InvalidPack, ModEntry, PlanStatus, ResolvedPlan, move_entry, set_enabled};
use crate::manifest::PackId;
use crate::report::KitPackErrorKind;
use std::fmt::Write as _;

impl ResolvedPlan {
    /// First candidate whose `mod.json` could not be read due to an I/O error
    /// before its id could be determined, leaving saved entries unverified.
    #[must_use]
    pub fn first_unreadable(&self) -> Option<&InvalidPack> {
        self.invalid.iter().find(|pack| pack.is_unreadable())
    }

    /// Whether discovery failed before it could identify every candidate.
    #[must_use]
    pub fn has_unreadable(&self) -> bool {
        self.first_unreadable().is_some()
    }

    /// The entries a mod-manager UI should start from: the resolver's
    /// normalized entries when discovery was complete, or `saved` unchanged
    /// while any pack is unreadable so no flag or position is lost.
    #[must_use]
    pub fn effective_entries(&self, saved: &[ModEntry]) -> Vec<ModEntry> {
        if self.has_unreadable() {
            saved.to_vec()
        } else {
            self.entries.clone()
        }
    }

    /// Returns `draft` ready to persist, or refuses with the first unreadable
    /// candidate so an incomplete scan never overwrites the player's saved
    /// list.
    ///
    /// # Errors
    ///
    /// Returns the first unreadable [`InvalidPack`] when discovery was
    /// incomplete.
    pub fn entries_to_save<'a>(
        &'a self,
        draft: &[ModEntry],
    ) -> Result<Vec<ModEntry>, &'a InvalidPack> {
        if let Some(pack) = self.first_unreadable() {
            return Err(pack);
        }
        Ok(draft.to_vec())
    }

    /// A complete one-line summary of why `self` cannot load (including the
    /// one-click suggested order when available), or `"load order ready"` when
    /// [`PlanStatus::Ready`].
    #[must_use]
    pub fn describe_plan(&self) -> String {
        if self.status == PlanStatus::Ready {
            return "load order ready".to_owned();
        }
        let mut parts: Vec<String> = Vec::new();
        for error in &self.errors {
            parts.push(error.to_string());
        }
        for missing in &self.missing {
            parts.push(missing.to_string());
        }
        for conflict in &self.conflicts {
            parts.push(conflict.to_string());
        }
        for cycle in &self.violations {
            let edges: Vec<String> = cycle.iter().map(ToString::to_string).collect();
            parts.push(format!("the order breaks a rule ({})", edges.join(", ")));
        }
        let mut out = format!("load order refused: {}", parts.join("; "));
        if let Some(suggestion) = &self.suggestion {
            let order: Vec<&str> = suggestion
                .entries
                .iter()
                .filter(|e| e.enabled)
                .map(|e| e.id.as_str())
                .collect();
            let _ = write!(out, "; suggested order: {}", order.join(", "));
        }
        out
    }

    /// Human-readable notice describing what the resolver changed in the
    /// player's saved list (kept unverified entries, dropped stale entries,
    /// newly discovered enabled/disabled mods, and skipped invalid packs), or
    /// `None` when nothing changed and every candidate was valid.
    #[must_use]
    pub fn describe_adjustments(&self) -> Option<String> {
        let mut kept: Vec<&str> = Vec::new();
        let mut dropped: Vec<&str> = Vec::new();
        let mut duplicates: Vec<&str> = Vec::new();
        let mut added: Vec<&str> = Vec::new();
        let mut added_disabled: Vec<&str> = Vec::new();
        let mut placed: Vec<String> = Vec::new();
        let mut root_replaced: Vec<String> = Vec::new();
        for adjustment in &self.adjustments {
            match adjustment {
                Adjustment::UnverifiedEntryKept { id } => kept.push(id.as_str()),
                Adjustment::StaleEntryDropped { id } => dropped.push(id.as_str()),
                Adjustment::DuplicateEntryDropped { id } => duplicates.push(id.as_str()),
                Adjustment::NewModEnabled { id } => added.push(id.as_str()),
                Adjustment::NewModDisabled { id } => added_disabled.push(id.as_str()),
                Adjustment::NewModPlaced { id, index } => {
                    placed.push(format!("{id} at position {}", index + 1));
                }
                Adjustment::RootReplaced { default, by } => {
                    root_replaced.push(format!("`{by}` replaces default root `{default}`"));
                }
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if !kept.is_empty() {
            parts.push(format!(
                "saved mod list entries ({}) were kept until unreadable packs can be read",
                kept.join(", ")
            ));
        }
        if !dropped.is_empty() {
            parts.push(format!(
                "mod list entries with no pack were dropped: {}",
                dropped.join(", ")
            ));
        }
        if !duplicates.is_empty() {
            parts.push(format!(
                "duplicate mod list entries were dropped: {}",
                duplicates.join(", ")
            ));
        }
        if !added.is_empty() {
            parts.push(format!(
                "new packs were found and enabled: {}",
                added.join(", ")
            ));
        }
        if !added_disabled.is_empty() {
            parts.push(format!(
                "new total conversions were found and left disabled (enabling one replaces the root): {}",
                added_disabled.join(", ")
            ));
        }
        if !placed.is_empty() {
            parts.push(format!(
                "new packs were placed to satisfy load rules: {}",
                placed.join(", ")
            ));
        }
        if !root_replaced.is_empty() {
            parts.push(root_replaced.join(", "));
        }
        parts.extend(self.invalid.iter().map(describe_invalid));
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

fn describe_invalid(pack: &InvalidPack) -> String {
    let source = &pack.source;
    if matches!(*pack.error.kind, KitPackErrorKind::LegacyManifest { .. }) {
        format!(
            "{source} uses a legacy manifest layout and was skipped ({})",
            pack.error
        )
    } else if pack.is_unreadable() {
        format!(
            "{source} could not be read and was skipped ({})",
            pack.error
        )
    } else {
        format!(
            "{source} is not a valid pack and was skipped ({})",
            pack.error
        )
    }
}

/// Editable draft of a player's mod selection for a mod-manager UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModDraft {
    /// Selected default root pack, if overridden by the player.
    pub root: Option<PackId>,
    /// Ordered list of mod entries.
    pub entries: Vec<ModEntry>,
}

impl ModDraft {
    /// Builds a draft from the player's saved entries and a [`ResolvedPlan`],
    /// preserving `saved` verbatim if any candidate was unreadable.
    #[must_use]
    pub fn from_plan(root: Option<PackId>, saved: &[ModEntry], plan: &ResolvedPlan) -> Self {
        Self {
            root,
            entries: plan.effective_entries(saved),
        }
    }

    /// Sets the enabled flag of `id`. Returns `true` if `id` exists and its
    /// flag changed.
    pub fn toggle(&mut self, id: &PackId, enabled: bool) -> bool {
        let Some(current) = self.entries.iter().find(|e| e.id == *id).map(|e| e.enabled) else {
            return false;
        };
        if current == enabled {
            return false;
        }
        set_enabled(&mut self.entries, id, enabled)
    }

    /// Moves `id` to `index` (clamped to `0..entries.len()`). Returns `true`
    /// if `id` exists and its position changed.
    pub fn move_to(&mut self, id: &PackId, index: usize) -> bool {
        let Some(from) = self.entries.iter().position(|e| e.id == *id) else {
            return false;
        };
        let target = index.min(self.entries.len().saturating_sub(1));
        if from == target {
            return false;
        }
        move_entry(&mut self.entries, id, target)
    }

    /// Moves `id` by signed `delta` steps (clamped to the ends of the list).
    /// Returns `true` if `id` exists and its position changed.
    pub fn move_by(&mut self, id: &PackId, delta: isize) -> bool {
        let Some(from) = self.entries.iter().position(|e| e.id == *id) else {
            return false;
        };
        let max_idx = self.entries.len().saturating_sub(1);
        let target = if delta < 0 {
            from.saturating_sub(delta.unsigned_abs())
        } else {
            from.saturating_add(delta.unsigned_abs()).min(max_idx)
        };
        if from == target {
            return false;
        }
        move_entry(&mut self.entries, id, target)
    }

    /// Replaces [`Self::entries`] with `plan.suggestion` when one is present
    /// and differs from the current draft. Returns whether the draft changed.
    pub fn apply_suggestion(&mut self, plan: &ResolvedPlan) -> bool {
        let Some(suggestion) = &plan.suggestion else {
            return false;
        };
        if self.entries == suggestion.entries {
            return false;
        }
        self.entries = suggestion.entries.clone();
        true
    }
}
