//! Which overlay first put a still-exceeded byte budget over its limit.
//!
//! Documents compose separately, while a budget can span many documents.
//! Save the net change at each patch and the largest growth in that document.
//! No second pass through codecs or retained copies of decoded documents.

use super::Content;
use crate::constraints::charges;
use crate::error::Seg;
use crate::node::Node;
use crate::ty::{PackSpec, named_tables};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct Change {
    budget: usize,
    layer: usize,
    net: i128,
    growth: Option<Growth>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Growth {
    bytes: u64,
    // Preserve the contributor list's ascending path tie break.
    at: std::cmp::Reverse<Vec<Seg>>,
}

/// Observe only an eager document with both a budget and patches. Retain
/// the previous lengths only until the document finishes composing.
pub(super) fn observe<'a>(
    spec: &'a PackSpec,
    doc: &str,
    enabled: bool,
    changes: &'a mut Vec<Change>,
) -> impl FnMut(usize, &Node) + 'a {
    let mut parts = BTreeMap::<usize, Vec<_>>::new();
    if enabled && !spec.budgets.is_empty() && spec.docs.contains_key(doc) {
        let named = named_tables(spec);
        for (index, budget) in spec.budgets.iter().enumerate() {
            for part in &budget.parts {
                if let Some(loc) = named.get(part.table.as_str())
                    && loc.doc == doc
                {
                    parts.entry(index).or_default().push((loc.clone(), part));
                }
            }
        }
    }
    let mut previous = BTreeMap::new();
    move |layer, node| {
        for (&budget, parts) in &parts {
            let mut now = BTreeMap::new();
            for (loc, part) in parts {
                for (at, bytes) in charges(node, loc, part) {
                    *now.entry(at).or_insert(0_u64) += bytes;
                }
            }
            let old = previous.insert(budget, now).unwrap_or_default();
            if layer == 0 {
                continue;
            }
            let now = &previous[&budget];
            let net = i128::from(now.values().sum::<u64>()) - i128::from(old.values().sum::<u64>());
            if net == 0 {
                continue;
            }
            let growth = if net > 0 {
                now.iter()
                    .filter(|(at, bytes)| old.get(*at).is_none_or(|was| *was < **bytes))
                    .max_by_key(|(at, bytes)| (**bytes, std::cmp::Reverse(*at)))
                    .map(|(at, &bytes)| Growth {
                        bytes,
                        at: std::cmp::Reverse(at.clone()),
                    })
            } else {
                None
            };
            changes.push(Change {
                budget,
                layer,
                net,
                growth,
            });
        }
    }
}

impl Content {
    /// Walk back from the final total. The first step back into budget
    /// identifies the overrun even if a later author trimmed the very
    /// same value. When there is no crossing, the root already exceeded it.
    pub(super) fn budget_origin(
        &self,
        index: usize,
        total: u64,
        max: u64,
    ) -> Option<(u32, &[Seg])> {
        let mut layers = BTreeMap::new();
        for change in self.docs.values().flat_map(|doc| &doc.budget_changes) {
            if change.budget == index {
                let (net, best) = layers.entry(change.layer).or_insert((0_i128, None));
                *net += change.net;
                *best = (*best).max(change.growth.as_ref());
            }
        }
        let mut bytes = i128::from(total);
        for (layer, (delta, best)) in layers.into_iter().rev() {
            bytes -= delta;
            if bytes <= i128::from(max) {
                let Growth {
                    at: std::cmp::Reverse(at),
                    ..
                } = best?;
                return Some(((layer - 1) as u32, at));
            }
        }
        None
    }
}
