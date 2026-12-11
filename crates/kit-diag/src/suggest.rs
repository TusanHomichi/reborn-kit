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
#[must_use]
pub fn distance_within(a: &str, b: &str, bound: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > bound {
        return None;
    }
    let width = b.len() + 1;
    let mut before: Vec<usize> = vec![0; width];
    let mut prev: Vec<usize> = (0..width).collect();
    let mut row = vec![0; width];
    for i in 0..a.len() {
        row[0] = i + 1;
        let mut row_min = row[0];
        for j in 0..b.len() {
            let cost = usize::from(a[i] != b[j]);
            let mut d = (prev[j] + cost).min(prev[j + 1] + 1).min(row[j] + 1);
            if i > 0 && j > 0 && a[i] == b[j - 1] && a[i - 1] == b[j] {
                d = d.min(before[j - 1] + 1);
            }
            row[j + 1] = d;
            row_min = row_min.min(d);
        }
        if row_min > bound {
            return None;
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut prev, &mut row);
    }
    let d = prev[b.len()];
    (d <= bound).then_some(d)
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
    }
}
