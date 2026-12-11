//! The two tie-breakers for orders the rules leave free.
//!
//! Both produce a topological order of `n` items under `preds` (bitmask or
//! list of items that must come first). They differ only in what they keep:
//!
//! - **A, lexicographic Kahn**: among ready items take the smallest id. The
//!   result is canonical and ignores the player's arrangement.
//! - **B, minimal displacement**: the order with the fewest pairwise
//!   inversions against the reference (player) order, ties broken by the
//!   reference position of the earliest differing item. Exact by dynamic
//!   programming over subsets up to [`EXACT_LIMIT`] items; above that a
//!   stable Kahn (ready item with the smallest reference position) followed
//!   by insertion local search, which is not guaranteed optimal.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Largest item count solved exactly by strategy B.
pub const EXACT_LIMIT: usize = 16;

/// Order by lexicographic Kahn: `keys[i]` is item `i`'s sort key (its id).
/// Returns `None` when `preds` has a cycle.
#[must_use]
pub fn lexicographic<K: Ord>(keys: &[K], preds: &[Vec<usize>]) -> Option<Vec<usize>> {
    kahn(preds, |i| (Reverse(&keys[i]), Reverse(i)))
}

/// Stable Kahn: among ready items take the smallest reference position.
/// This is the common "auto-sort" behaviour (a heap keyed by the draft
/// index), and it is strategy B's starting point above [`EXACT_LIMIT`].
#[must_use]
pub fn stable_kahn(pos: &[usize], preds: &[Vec<usize>]) -> Option<Vec<usize>> {
    kahn(preds, |i| (Reverse(pos[i]), Reverse(i)))
}

fn kahn<P: Ord>(preds: &[Vec<usize>], priority: impl Fn(usize) -> P) -> Option<Vec<usize>> {
    let n = preds.len();
    let mut indegree: Vec<usize> = preds.iter().map(Vec::len).collect();
    let mut succs = vec![Vec::new(); n];
    for (v, ps) in preds.iter().enumerate() {
        for &u in ps {
            succs[u].push(v);
        }
    }
    let mut ready: BinaryHeap<(P, usize)> = (0..n)
        .filter(|&i| indegree[i] == 0)
        .map(|i| (priority(i), i))
        .collect();
    let mut out = Vec::with_capacity(n);
    while let Some((_, u)) = ready.pop() {
        out.push(u);
        for &v in &succs[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                ready.push((priority(v), v));
            }
        }
    }
    (out.len() == n).then_some(out)
}

/// Pairwise inversions of `order` against reference positions `pos`.
#[must_use]
pub fn inversions(order: &[usize], pos: &[usize]) -> usize {
    let mut count = 0;
    for (i, &a) in order.iter().enumerate() {
        for &b in &order[i + 1..] {
            if pos[b] < pos[a] {
                count += 1;
            }
        }
    }
    count
}

/// Strategy B: exact below [`EXACT_LIMIT`], heuristic above.
#[must_use]
pub fn minimal_displacement(pos: &[usize], preds: &[Vec<usize>]) -> Option<Vec<usize>> {
    if preds.len() <= EXACT_LIMIT {
        minimal_displacement_exact(pos, preds)
    } else {
        minimal_displacement_heuristic(pos, preds)
    }
}

/// Exact minimum-inversion linear extension by DP over subsets
/// (`O(2^n * n)`); panics above [`EXACT_LIMIT`] items.
#[must_use]
pub fn minimal_displacement_exact(pos: &[usize], preds: &[Vec<usize>]) -> Option<Vec<usize>> {
    assert!(
        preds.len() <= EXACT_LIMIT,
        "exact solver is limited to {EXACT_LIMIT} items"
    );
    subset_dp(pos, preds)
}

/// The DP behind [`minimal_displacement_exact`], without the size policy, so
/// tests can measure the heuristic just above [`EXACT_LIMIT`].
fn subset_dp(pos: &[usize], preds: &[Vec<usize>]) -> Option<Vec<usize>> {
    let n = preds.len();
    assert!(n < 32, "subset masks are u32");
    if n == 0 {
        return Some(Vec::new());
    }
    let full: u32 = (1u32 << n) - 1;
    let pred_mask: Vec<u32> = preds
        .iter()
        .map(|ps| ps.iter().fold(0, |m, &u| m | (1 << u)))
        .collect();
    let before: Vec<u32> = (0..n)
        .map(|v| {
            (0..n)
                .filter(|&u| pos[u] < pos[v])
                .fold(0, |m, u| m | (1 << u))
        })
        .collect();
    let step = |set: u32, v: usize| (before[v] & !set & !(1 << v)).count_ones();
    let mut best = vec![u32::MAX; 1 << n];
    best[full as usize] = 0;
    for set in (0..full).rev() {
        let mut value = u32::MAX;
        for (v, &needs) in pred_mask.iter().enumerate() {
            let bit = 1 << v;
            if set & bit == 0 && needs & !set == 0 {
                let rest = best[(set | bit) as usize];
                if rest != u32::MAX {
                    value = value.min(step(set, v) + rest);
                }
            }
        }
        best[set as usize] = value;
    }
    if best[0] == u32::MAX {
        return None;
    }
    let mut order = Vec::with_capacity(n);
    let mut set = 0u32;
    while set != full {
        let v = (0..n)
            .filter(|&v| set & (1 << v) == 0 && pred_mask[v] & !set == 0)
            .filter(|&v| best[(set | (1 << v)) as usize] != u32::MAX)
            .min_by_key(|&v| (step(set, v) + best[(set | (1 << v)) as usize], pos[v]))
            .expect("a feasible completion exists");
        order.push(v);
        set |= 1 << v;
    }
    Some(order)
}

/// Stable Kahn followed by insertion local search: repeatedly move one item
/// to the feasible slot that most reduces inversions, until none does.
#[must_use]
pub fn minimal_displacement_heuristic(pos: &[usize], preds: &[Vec<usize>]) -> Option<Vec<usize>> {
    let mut order = stable_kahn(pos, preds)?;
    let n = order.len();
    let mut succs = vec![Vec::new(); n];
    for (v, ps) in preds.iter().enumerate() {
        for &u in ps {
            succs[u].push(v);
        }
    }
    let mut current = inversions(&order, pos);
    loop {
        let mut improved = false;
        for item in 0..n {
            let from = order.iter().position(|&x| x == item).expect("item present");
            let mut rest = order.clone();
            rest.remove(from);
            let lo = preds[item]
                .iter()
                .map(|p| rest.iter().position(|x| x == p).expect("present") + 1)
                .max()
                .unwrap_or(0);
            let hi = succs[item]
                .iter()
                .map(|s| rest.iter().position(|x| x == s).expect("present"))
                .min()
                .unwrap_or(rest.len());
            for slot in lo..=hi {
                let mut trial = rest.clone();
                trial.insert(slot, item);
                let cost = inversions(&trial, pos);
                if cost < current {
                    order = trial;
                    current = cost;
                    improved = true;
                    break;
                }
            }
        }
        if !improved {
            return Some(order);
        }
    }
}

/// Items whose relative order changed: `n` minus the longest subsequence of
/// `order` that is increasing in reference position.
#[must_use]
pub fn moved(order: &[usize], pos: &[usize]) -> usize {
    let mut tails: Vec<usize> = Vec::new();
    for &item in order {
        let p = pos[item];
        match tails.binary_search(&p) {
            Ok(_) => {}
            Err(i) if i == tails.len() => tails.push(p),
            Err(i) => tails[i] = p,
        }
    }
    order.len() - tails.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic xorshift for randomized cross-checks.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % (n as u64)).expect("fits")
        }
    }

    fn brute_force_best(pos: &[usize], preds: &[Vec<usize>]) -> usize {
        fn permute(
            items: &mut Vec<usize>,
            k: usize,
            pos: &[usize],
            preds: &[Vec<usize>],
            best: &mut usize,
        ) {
            if k == items.len() {
                let ok = items
                    .iter()
                    .enumerate()
                    .all(|(i, v)| preds[*v].iter().all(|p| items[..i].contains(p)));
                if ok {
                    *best = (*best).min(inversions(items, pos));
                }
                return;
            }
            for i in k..items.len() {
                items.swap(k, i);
                permute(items, k + 1, pos, preds, best);
                items.swap(k, i);
            }
        }
        let mut items: Vec<usize> = (0..preds.len()).collect();
        let mut best = usize::MAX;
        permute(&mut items, 0, pos, preds, &mut best);
        best
    }

    /// A random DAG where each ordered pair is an edge with chance
    /// `1 / sparsity`, plus a random saved order.
    fn random_dag(rng: &mut Rng, n: usize, sparsity: usize) -> (Vec<usize>, Vec<Vec<usize>>) {
        // A hidden topological order guarantees acyclicity.
        let mut hidden: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            hidden.swap(i, rng.below(i + 1));
        }
        let mut preds = vec![Vec::new(); n];
        for i in 0..n {
            for j in i + 1..n {
                if rng.below(sparsity) == 0 {
                    preds[hidden[j]].push(hidden[i]);
                }
            }
        }
        let mut pos: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            pos.swap(i, rng.below(i + 1));
        }
        (pos, preds)
    }

    #[test]
    fn exact_matches_brute_force_on_random_dags() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..300 {
            let n = 1 + rng.below(7);
            let (pos, preds) = random_dag(&mut rng, n, 4);
            let order = minimal_displacement_exact(&pos, &preds).expect("acyclic");
            assert_eq!(inversions(&order, &pos), brute_force_best(&pos, &preds));
        }
    }

    #[test]
    fn heuristic_is_never_better_than_exact_and_usually_equal() {
        let mut rng = Rng(42);
        let (mut equal, mut total) = (0, 0);
        for _ in 0..400 {
            let n = 2 + rng.below(9);
            let (pos, preds) = random_dag(&mut rng, n, 4);
            let exact = inversions(
                &minimal_displacement_exact(&pos, &preds).expect("dag"),
                &pos,
            );
            let heur = inversions(
                &minimal_displacement_heuristic(&pos, &preds).expect("dag"),
                &pos,
            );
            assert!(heur >= exact);
            total += 1;
            equal += usize::from(heur == exact);
        }
        // Recorded in DESIGN.md; the bound only guards against regressions.
        eprintln!("heuristic matched exact on {equal}/{total}");
        assert!(
            equal * 10 >= total * 9,
            "heuristic matched exact on {equal}/{total}"
        );
    }

    /// The sizes the heuristic actually serves: 17 to 20 packs, dense and
    /// sparse rule sets (12 DAGs per size), against the unrestricted DP.
    #[test]
    fn heuristic_just_above_the_exact_limit() {
        let mut rng = Rng(0x5EED);
        let (mut equal, mut total, mut worst) = (0, 0, 0);
        for n in EXACT_LIMIT + 1..=20 {
            for sparsity in [4, 12, 40].repeat(4) {
                let (pos, preds) = random_dag(&mut rng, n, sparsity);
                let exact = inversions(&subset_dp(&pos, &preds).expect("dag"), &pos);
                let heur = inversions(
                    &minimal_displacement_heuristic(&pos, &preds).expect("dag"),
                    &pos,
                );
                assert!(heur >= exact);
                total += 1;
                equal += usize::from(heur == exact);
                worst = worst.max(heur - exact);
            }
        }
        // Recorded in DESIGN.md; the bound only guards against regressions.
        eprintln!("n=17..20: heuristic matched exact on {equal}/{total}, worst gap {worst}");
        assert!(
            equal * 10 >= total * 8,
            "heuristic matched exact on {equal}/{total}"
        );
    }

    #[test]
    fn position_greedy_is_not_minimal_but_b_is() {
        // Reference [x1, x2, a, y]; x1 and x2 load after y.
        let pos = [0, 1, 2, 3];
        let preds = vec![vec![3], vec![3], vec![], vec![]];
        let greedy = stable_kahn(&pos, &preds).expect("dag");
        assert_eq!(greedy, [2, 3, 0, 1]);
        assert_eq!(inversions(&greedy, &pos), 4);
        let exact = minimal_displacement_exact(&pos, &preds).expect("dag");
        assert_eq!(exact, [3, 0, 1, 2]);
        assert_eq!(inversions(&exact, &pos), 3);
        assert_eq!(
            minimal_displacement_heuristic(&pos, &preds).expect("dag"),
            exact
        );
    }

    #[test]
    fn cycles_have_no_order() {
        let preds = vec![vec![1], vec![0]];
        assert!(lexicographic(&["a", "b"], &preds).is_none());
        assert!(minimal_displacement_exact(&[0, 1], &preds).is_none());
        assert!(minimal_displacement_heuristic(&[0, 1], &preds).is_none());
    }

    #[test]
    fn moved_counts_items_outside_the_longest_kept_run() {
        assert_eq!(moved(&[0, 1, 2, 3], &[0, 1, 2, 3]), 0);
        assert_eq!(moved(&[3, 0, 1, 2], &[0, 1, 2, 3]), 1);
        assert_eq!(moved(&[3, 2, 1, 0], &[0, 1, 2, 3]), 3);
    }
}
