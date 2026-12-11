//! Rule edges between active overlays, rule cycles, and player-order
//! violations, each reported with every edge and its kind.

use super::{Edge, EdgeKind};
use crate::manifest::PackId;
use std::collections::{BTreeMap, BTreeSet};

/// Ordering rules among `n` active overlays (indices into `ids`).
pub(super) struct RuleGraph<'a> {
    pub(super) ids: &'a [PackId],
    /// `(before, after) -> kinds` for every rule edge.
    pub(super) edges: BTreeMap<(usize, usize), BTreeSet<EdgeKind>>,
}

impl RuleGraph<'_> {
    pub(super) fn preds(&self) -> Vec<Vec<usize>> {
        let mut preds = vec![Vec::new(); self.ids.len()];
        for &(u, v) in self.edges.keys() {
            preds[v].push(u);
        }
        preds
    }

    fn edges_between(&self, u: usize, v: usize) -> impl Iterator<Item = Edge> + '_ {
        self.edges
            .get(&(u, v))
            .into_iter()
            .flatten()
            .map(move |kind| Edge {
                from: self.ids[u].clone(),
                to: self.ids[v].clone(),
                kind: *kind,
            })
    }

    /// One cycle per strongly connected component that holds a cycle (more
    /// than one item, or one item with a rule naming itself), listing every
    /// rule edge (and kind) along it.
    pub(super) fn rule_cycles(&self) -> Vec<Vec<Edge>> {
        let n = self.ids.len();
        let mut succs = vec![Vec::new(); n];
        for &(u, v) in self.edges.keys() {
            succs[u].push(v);
        }
        let comps = tarjan(&succs);
        let mut out = Vec::new();
        let cyclic = |c: &Vec<usize>| c.len() > 1 || self.edges.contains_key(&(c[0], c[0]));
        for comp in comps.into_iter().filter(cyclic) {
            let members: BTreeSet<usize> = comp.iter().copied().collect();
            let start = *comp
                .iter()
                .min_by_key(|&&i| &self.ids[i])
                .expect("non-empty");
            let path = cycle_through(start, &succs, &members, self.ids);
            let mut edges = Vec::new();
            for pair in path.windows(2) {
                edges.extend(self.edges_between(pair[0], pair[1]));
            }
            out.push(edges);
        }
        out
    }

    /// Rule edges the reference order breaks, each as a minimal cycle: the
    /// rule edge(s) plus one direct `PlayerOrder` edge between the pair.
    pub(super) fn violations(&self, pos: &[Option<usize>]) -> Vec<Vec<Edge>> {
        let mut out = Vec::new();
        for &(u, v) in self.edges.keys() {
            let (Some(pu), Some(pv)) = (pos[u], pos[v]) else {
                continue;
            };
            if pv < pu {
                let mut cycle: Vec<Edge> = self.edges_between(u, v).collect();
                cycle.push(Edge {
                    from: self.ids[v].clone(),
                    to: self.ids[u].clone(),
                    kind: EdgeKind::PlayerOrder,
                });
                out.push(cycle);
            }
        }
        out
    }
}

/// Shortest cycle from `start` back to itself inside `members` (BFS, with
/// neighbours visited in id order for determinism).
fn cycle_through(
    start: usize,
    succs: &[Vec<usize>],
    members: &BTreeSet<usize>,
    ids: &[PackId],
) -> Vec<usize> {
    let mut parent: BTreeMap<usize, usize> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([start]);
    while let Some(u) = queue.pop_front() {
        let mut next: Vec<usize> = succs[u]
            .iter()
            .copied()
            .filter(|v| members.contains(v))
            .collect();
        next.sort_by_key(|&v| &ids[v]);
        for v in next {
            if v == start {
                let mut chain = vec![u];
                let mut cur = u;
                while cur != start {
                    cur = parent[&cur];
                    chain.push(cur);
                }
                chain.reverse();
                chain.push(start);
                return chain;
            }
            if let std::collections::btree_map::Entry::Vacant(e) = parent.entry(v) {
                e.insert(u);
                queue.push_back(v);
            }
        }
    }
    vec![start]
}

fn tarjan(succs: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct St<'a> {
        succs: &'a [Vec<usize>],
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        out: Vec<Vec<usize>>,
    }
    fn visit(st: &mut St<'_>, v: usize) {
        st.index[v] = Some(st.next);
        st.low[v] = st.next;
        st.next += 1;
        st.stack.push(v);
        st.on_stack[v] = true;
        let succs = st.succs;
        for &w in &succs[v] {
            match st.index[w] {
                None => {
                    visit(st, w);
                    st.low[v] = st.low[v].min(st.low[w]);
                }
                Some(iw) if st.on_stack[w] => st.low[v] = st.low[v].min(iw),
                Some(_) => {}
            }
        }
        if Some(st.low[v]) == st.index[v] {
            let mut comp = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack[w] = false;
                comp.push(w);
                if w == v {
                    break;
                }
            }
            st.out.push(comp);
        }
    }
    let n = succs.len();
    let mut st = St {
        succs,
        index: vec![None; n],
        low: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        next: 0,
        out: Vec::new(),
    };
    for v in 0..n {
        if st.index[v].is_none() {
            visit(&mut st, v);
        }
    }
    st.out
}
