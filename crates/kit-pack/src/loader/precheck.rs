//! What mount checks of a document it does not compose (a lazy document,
//! or one changed before its first request), reading no base file: every
//! layer's shape, a mod-added member as a whole document, and the
//! conflicts its packs' writes make whatever the base holds.

use super::Content;
use super::doc::{self, DocState};
use crate::compose::DocPatch;
use crate::error::SegRef;
use crate::footprint::record_doc;
use crate::node::Node;
use crate::provenance::{ConflictKind, Op, Recorder};
use crate::report::KitPackError;
use kit_diag::SourceMap;

/// One layer, checked.
enum Checked {
    /// A whole new document.
    Added(Node),
    /// A patch, as parsed without its shorthand.
    Patch(DocPatch),
}

impl Content {
    /// Every layer's shape error, or else the conflicts the policy refuses
    /// among the writes the layers make regardless of the base (see
    /// [`crate::footprint`]). Identical writes are left to composition,
    /// which sees the values whole; so are shorthand expansions and
    /// everything else that needs the base.
    pub(super) fn precheck(
        &self,
        name: &str,
        state: &DocState,
        sources: &SourceMap,
    ) -> Vec<KitPackError> {
        let Some(spec) = self.spec.pack.docs.get(&state.spec) else {
            return Vec::new();
        };
        let bindings: Vec<_> = self.spec.bindings(&state.spec).collect();
        let mut errors = Vec::new();
        let mut checked = Vec::new();
        for layer in &state.patches {
            let caps = &self.layers[layer.layer].caps;
            let result = if layer.adds {
                doc::added(spec, &bindings, layer, caps, sources).map(Checked::Added)
            } else {
                doc::shape_check(spec, &bindings, layer, caps, sources).map(Checked::Patch)
            };
            match result {
                Ok(c) => checked.push((layer.layer, c)),
                Err(e) => errors.push(e.in_pack(&self.layers[layer.layer].id)),
            }
        }
        let Some(global) = self.ledger.as_ref().filter(|_| errors.is_empty()) else {
            return errors;
        };
        let mut ledger = global.branch();
        for (layer, c) in &checked {
            let mod_ix = u32::try_from(layer - 1).unwrap_or(u32::MAX);
            match c {
                Checked::Added(node) => {
                    ledger.write(mod_ix, &[SegRef::Doc(name)], Op::Add, Some(node));
                }
                Checked::Patch(patch) => record_doc(spec, name, patch, mod_ix, &mut ledger),
            }
        }
        let conflicts: Vec<_> = ledger
            .conflicts
            .into_iter()
            .filter(|c| c.kind != ConflictKind::RedundantIdenticalWrite)
            .collect();
        self.refused(state, &conflicts, sources)
    }
}
