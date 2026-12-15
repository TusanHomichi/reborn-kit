//! Boundary cases for typo hints in diagnostics.
use kit_diag::suggest::{closest, distance_within};

#[test]
fn closer_spelling_beats_a_lexicographically_earlier_one_then_ties_sort() {
    // All three spellings are in range. The first differs twice.
    for candidates in [
        ["alanex", "planer", "planed"],
        ["planed", "planer", "alanex"],
        ["planer", "alanex", "planed"],
    ] {
        assert_eq!(closest("planet", candidates), Some("planed"));
    }
    assert_eq!(closest("planet", ["alanex", "planer"]), Some("planer"));
}

#[test]
fn the_longer_spelling_sets_the_allowance_in_characters_up_to_three_edits() {
    assert_eq!(closest("abcde", ["xycde"]), None);
    assert_eq!(closest("abcdef", ["xycdef"]), Some("xycdef"));
    assert_eq!(closest("abcd", ["ab12cd"]), Some("ab12cd"));
    assert_eq!(closest("abcdé", ["xycdé"]), None);
    assert_eq!(
        closest("abcdefghijkl", ["123defghijkl"]),
        Some("123defghijkl")
    );
    assert_eq!(closest("abcdefghijkl", ["1234efghijkl"]), None);
}

#[test]
fn deleting_and_inserting_at_the_edges_or_in_the_middle_costs_one_per_character() {
    for (short, long, edits) in [
        ("", "abc", 3),
        ("ab", "先ab", 1),
        ("ab", "a先b", 1),
        ("ab", "ab先", 1),
        ("ab", "xaybz", 3),
    ] {
        for (from, to) in [(short, long), (long, short)] {
            assert_eq!(distance_within(from, to, edits), Some(edits));
            assert_eq!(distance_within(from, to, edits - 1), None);
        }
    }
}
