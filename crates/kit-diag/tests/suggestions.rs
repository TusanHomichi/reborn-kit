//! Boundary cases for typo hints in diagnostics.
use kit_diag::suggest::{closest, closest_case_insensitive, distance_within, levenshtein};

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

#[test]
fn levenshtein_counts_unicode_scalars_without_transposition_shortcut() {
    assert_eq!(levenshtein("", ""), 0);
    assert_eq!(levenshtein("", "abc"), 3);
    assert_eq!(levenshtein("kitten", "sitting"), 3);
    assert_eq!(levenshtein("ab", "ba"), 2); // plain Levenshtein, not Damerau
    assert_eq!(levenshtein("café", "cafe"), 1);
}

#[test]
fn case_insensitive_suggestions_match_thresholds_and_break_ties_deterministically() {
    let cmds = ["say", "choice", "set_flag", "give_item", "start_battle"];
    assert_eq!(closest_case_insensitive("SAY", cmds), Some("say"));
    assert_eq!(closest_case_insensitive("say", cmds), None);
    assert_eq!(closest_case_insensitive("", cmds), None);
    assert_eq!(closest_case_insensitive("chocie", cmds), Some("choice"));
    assert_eq!(closest_case_insensitive("set_flga", cmds), Some("set_flag"));
    assert_eq!(
        closest_case_insensitive("start_batle", cmds),
        Some("start_battle")
    );
    assert_eq!(closest_case_insensitive("completely_unrelated", cmds), None);

    // Deterministic lexicographical tie break regardless of candidate order.
    for order in [["beta", "bata", "bita"], ["bita", "beta", "bata"]] {
        assert_eq!(closest_case_insensitive("bota", order), Some("bata"));
    }

    // Length thresholds: 1..=2 => 1, 3..=6 => 2, >= 7 => clamp(len/3, 2, 4).
    assert_eq!(closest_case_insensitive("ab", ["ax"]), Some("ax"));
    assert_eq!(closest_case_insensitive("ab", ["xy"]), None);
    assert_eq!(closest_case_insensitive("abc", ["axy"]), Some("axy"));
    assert_eq!(closest_case_insensitive("abc", ["xyz"]), None);
    assert_eq!(
        closest_case_insensitive("abcdefghijkl", ["1234efghijkl"]),
        Some("1234efghijkl")
    );
    assert_eq!(
        closest_case_insensitive("abcdefghijklmno", ["12345fghijklmno"]),
        None
    );
}
