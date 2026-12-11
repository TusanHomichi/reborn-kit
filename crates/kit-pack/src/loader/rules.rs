//! A game's own checks over composed documents ([`LoadOptions::rules`]):
//! the rules a spec cannot state, run where the kit's own post-merge
//! checks run and reported like them, located in the file an author fixes
//! and blamed on the pack whose write decided the value.
//!
//! [`LoadOptions::rules`]: super::LoadOptions::rules

use crate::error::Seg;
use crate::node::Node;
use std::fmt::Debug;

/// One problem a [`Rule`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Where, below the document's root (no [`Seg::Doc`]): a row or a
    /// table is blamed on the pack that last wrote anything inside it.
    pub at: Vec<Seg>,
    /// What is wrong, for the author.
    pub message: String,
}

/// What a [`Rule`] reads: one composed document, and the eagerly loaded
/// documents it may check against.
pub struct RuleCx<'a> {
    /// The document's name (a family member's is its pack path).
    pub doc: &'a str,
    /// The spec document it is an instance of.
    pub spec: &'a str,
    /// The document, composed.
    pub node: &'a Node,
    pub(super) eager: &'a dyn Fn(&str) -> Option<&'a Node>,
}

impl RuleCx<'_> {
    /// Eagerly loaded document `name`, composed; `None` for an absent
    /// optional one or a name that is not eager.
    #[must_use]
    pub fn eager(&self, name: &str) -> Option<&Node> {
        (self.eager)(name)
    }
}

/// A game's own check. It runs on each eagerly loaded document once all of
/// them composed, and on every other document (lazy documents, family
/// members) each time it composes after that, so a load, a lazy compose,
/// a check and a reload all see the same findings.
pub trait Rule: Send + Sync + Debug {
    /// Problems in `cx.node`; a rule passes over documents it is not
    /// about (by [`RuleCx::spec`]).
    fn check(&self, cx: &RuleCx<'_>) -> Vec<Finding>;
}
