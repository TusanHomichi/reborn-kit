//! Bounded closest-match hints ("did you mean `price`?").
//!
//! A hint is offered only when it is plausibly a typo: the edit distance
//! (adjacent transpositions count as one edit) is
//! at most a third of the longer word (and at least one edit), and the
//! search stops early once a candidate is out of reach, so a hint costs
//! `O(candidates × len)` at worst and never suggests an unrelated name.

/// Most edits ever accepted, whatever the word length.
pub const MAX_EDITS: usize = 3;

/// The candidate closest to `wanted`, if one is close enough to be a typo.
/// Ties go to the candidate that sorts first, so hints are deterministic.
#[must_use]
pub fn closest<'a, I>(wanted: &str, candidates: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut best: Option<(usize, &'a str)> = None;
    for candidate in candidates {
        if candidate == wanted {
            continue;
        }
        let limit = (wanted.chars().count().max(candidate.chars().count()) / 3).clamp(1, MAX_EDITS);
        let bound = best.map_or(limit, |(d, _)| d.min(limit));
        if let Some(d) = distance_within(wanted, candidate, bound) {
            let better = match best {
                None => true,
                Some((bd, bc)) => d < bd || (d == bd && candidate < bc),
            };
            if better {
                best = Some((d, candidate));
            }
        }
    }
    best.map(|(_, c)| c)
}

/// Edit distance between `a` and `b` (insertions, deletions,
/// substitutions and adjacent transpositions each cost one) if it is at most
/// `bound`.
///
/// Uses a banded DP window of width `2 * bound + 1`, so runtime is
/// `O(len * bound)` and auxiliary DP storage is `O(bound)`.
#[must_use]
pub fn distance_within(a: &str, b: &str, bound: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > bound {
        return None;
    }
    let eff_bound = bound.min(a.len().max(b.len()));
    let inf = eff_bound.saturating_add(1);
    let band_len = eff_bound.saturating_mul(2).saturating_add(1);
    let get = |band: &[usize], r: usize, c: usize| -> usize {
        if c + eff_bound < r {
            return inf;
        }
        let idx = c + eff_bound - r;
        band.get(idx).copied().unwrap_or(inf)
    };

    let mut before = vec![inf; band_len];
    let mut prev = vec![inf; band_len];
    for c in 0..=eff_bound.min(b.len()) {
        prev[eff_bound + c] = c;
    }
    let mut row = vec![inf; band_len];

    for i in 0..a.len() {
        let r = i + 1;
        row.fill(inf);
        let c_min = r.saturating_sub(eff_bound);
        let c_max = r.saturating_add(eff_bound).min(b.len());
        let mut row_min = inf;
        for c in c_min..=c_max {
            let d = if c == 0 {
                r
            } else {
                let cost = usize::from(a[i] != b[c - 1]);
                let mut d = get(&prev, i, c - 1)
                    .saturating_add(cost)
                    .min(get(&prev, i, c).saturating_add(1))
                    .min(get(&row, r, c - 1).saturating_add(1));
                if i > 0 && c >= 2 && a[i] == b[c - 2] && a[i - 1] == b[c - 1] {
                    d = d.min(get(&before, i - 1, c - 2).saturating_add(1));
                }
                d
            };
            row[c + eff_bound - r] = d;
            row_min = row_min.min(d);
        }
        if row_min > eff_bound {
            return None;
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut prev, &mut row);
    }
    let d = get(&prev, a.len(), b.len());
    (d <= bound).then_some(d)
}

/// Pure-integer Levenshtein edit distance between two strings (in Unicode
/// scalar values; insertions, deletions, and substitutions each cost one).
#[must_use]
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev = Vec::new();
    let mut curr = Vec::new();
    levenshtein_chars(&a_chars, &b_chars, &mut prev, &mut curr)
}

fn levenshtein_chars(
    a: &[char],
    b: &[char],
    prev: &mut Vec<usize>,
    curr: &mut Vec<usize>,
) -> usize {
    prev.clear();
    prev.extend(0..=b.len());
    curr.resize(b.len() + 1, 0);

    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(prev, curr);
    }

    prev[b.len()]
}

/// Returns the closest candidate identifier within a pure-integer,
/// case-insensitive Levenshtein threshold (`1` for length `1..=2`, `2` for
/// `3..=6`, else `(len / 3).clamp(2, 4)`).
///
/// Empty strings and exact matches (`cand == needle`) are ignored; a
/// case-only difference (`"SAY"` vs `"say"`) has distance `0` and is
/// suggested. Ties break deterministically by lexicographical order.
#[must_use]
pub fn closest_case_insensitive<'a, I>(needle: &str, candidates: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    if needle.is_empty() {
        return None;
    }
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    let needle_len = needle_chars.len();
    let max_dist = match needle_len {
        0 => return None,
        1..=2 => 1,
        3..=6 => 2,
        _ => (needle_len / 3).clamp(2, 4),
    };

    let mut best: Option<(usize, &'a str)> = None;
    let mut prev = Vec::new();
    let mut curr = Vec::new();

    for cand in candidates {
        if cand.is_empty() || cand == needle {
            continue;
        }
        let cand_chars: Vec<char> = cand.chars().flat_map(char::to_lowercase).collect();
        if cand_chars.len().abs_diff(needle_len) > max_dist {
            continue;
        }
        let dist = levenshtein_chars(&needle_chars, &cand_chars, &mut prev, &mut curr);
        if dist <= max_dist
            && best.is_none_or(|(best_dist, best_str)| (dist, cand) < (best_dist, best_str))
        {
            best = Some((dist, cand));
        }
    }

    best.map(|(_, s)| s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_only_plausible_typos() {
        let fields = ["price", "name", "tags", "stats"];
        assert_eq!(closest("prise", fields), Some("price"));
        assert_eq!(closest("nmae", fields), Some("name"));
        assert_eq!(closest("colour", fields), None);
        assert_eq!(closest("price", fields), None);
        assert_eq!(closest("x", ["y"]), Some("y"));
        assert_eq!(closest("ab", ["xyz"]), None);
    }

    #[test]
    fn ties_are_deterministic_and_distance_is_bounded() {
        assert_eq!(closest("cat", ["bat", "cab", "car"]), Some("bat"));
        assert_eq!(distance_within("kitten", "sitting", 3), Some(3));
        assert_eq!(distance_within("kitten", "sitting", 2), None);
        assert_eq!(distance_within("", "abc", 3), Some(3));
        assert_eq!(distance_within("fats", "fast", 1), Some(1));
        assert_eq!(distance_within("abcdef", "abcdfe", 1), Some(1));
        assert_eq!(distance_within("abc", "abc", 0), Some(0));
        assert_eq!(distance_within("abc", "abd", 0), None);
        assert_eq!(distance_within("a", "b", usize::MAX), Some(1));
        assert_eq!(distance_within("", "", usize::MAX), Some(0));
        // Long near-identical identifiers stay O(len * bound) and complete immediately.
        let long_a = format!("{}a", "x".repeat(8188));
        let long_b = format!("{}b", "x".repeat(8188));
        assert_eq!(distance_within(&long_a, &long_b, MAX_EDITS), Some(1));
    }
}
