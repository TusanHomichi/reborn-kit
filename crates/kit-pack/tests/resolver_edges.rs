//! Resolver edges the scenario matrix does not reach: rules naming their own
//! pack, no root at all, conflicts both packs declare, rows of a plan that
//! is not ready, a rule graph whose depth-first walk meets a finished
//! component, the place an invalid pack's entry keeps, roots that are not
//! the default, and the messages plan errors print.

mod matrix;
mod support;

use kit_pack::manifest::PackKind;
use kit_pack::report::{KitPackError, KitPackErrorKind};
use kit_pack::resolver::{
    Adjustment, Candidate, Edge, EdgeKind, ModInfo, PlanError, PlanStatus, ResolveInput,
    ResolvedPlan, RowState, Strategy, resolve,
};
use matrix::{M, id, saved};

const BOTH: [Strategy; 2] = [Strategy::Lexicographic, Strategy::MinimalDisplacement];

fn run(root: Option<&ModInfo>, mods: Vec<M>, entries: &str, strategy: Strategy) -> ResolvedPlan {
    let candidates: Vec<Candidate> = mods.into_iter().map(|m| Candidate::Valid(m.0)).collect();
    let roots: Vec<ModInfo> = root.into_iter().cloned().collect();
    resolve(
        &ResolveInput {
            roots: &roots,
            default_root: root.map(|r| &r.id),
            candidates: &candidates,
            entries: &saved(entries),
        },
        strategy,
    )
}

fn cycles(plan: &ResolvedPlan) -> Vec<&Vec<Edge>> {
    plan.errors
        .iter()
        .filter_map(|e| match e {
            PlanError::RuleCycle { edges } => Some(edges),
            _ => None,
        })
        .collect()
}

#[test]
fn a_rule_naming_its_own_pack_is_a_cycle_under_both_strategies() {
    let base = M::base().0;
    let selfish = [
        (M::overlay("a").after("a"), EdgeKind::LoadAfter),
        (M::overlay("a").before("a"), EdgeKind::LoadBefore),
        (M::overlay("a").requires("a", "*"), EdgeKind::Requires),
    ];
    for strategy in BOTH {
        for (m, kind) in &selfish {
            let plan = run(
                Some(&base),
                vec![M(m.0.clone()), M::overlay("b")],
                "a b",
                strategy,
            );
            assert_eq!(plan.status, PlanStatus::Blocked, "{strategy:?} {kind:?}");
            assert_eq!(
                cycles(&plan),
                [&vec![Edge {
                    from: id("a"),
                    to: id("a"),
                    kind: *kind,
                }]],
                "{strategy:?}"
            );
            assert!(plan.load_order.is_empty());
        }
    }
}

#[test]
fn no_root_blocks_the_plan() {
    for strategy in BOTH {
        let plan = run(None, vec![M::overlay("a")], "a", strategy);
        assert_eq!(plan.status, PlanStatus::Blocked);
        assert!(plan.root.is_none());
        assert!(
            plan.errors.iter().any(|e| matches!(e, PlanError::NoRoot)),
            "{:?}",
            plan.errors
        );
    }
}

#[test]
fn a_conflict_both_packs_declare_is_reported_once() {
    let base = M::base().0;
    let plan = run(
        Some(&base),
        vec![
            M::overlay("a").conflicts("b", "*"),
            M::overlay("b").conflicts("a", "*"),
        ],
        "a b",
        Strategy::MinimalDisplacement,
    );
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert_eq!(plan.conflicts.len(), 1, "{:?}", plan.conflicts);
    assert_eq!(plan.conflicts[0].declared_by, id("a"));
    assert_eq!(plan.conflicts[0].other, id("b"));
}

#[test]
fn rows_of_a_plan_that_is_not_ready_keep_the_saved_order_and_wait() {
    let base = M::base().0;
    // `a` must follow `b`, so the saved order needs a reorder.
    for strategy in BOTH {
        let plan = run(
            Some(&base),
            vec![M::overlay("a").after("b"), M::overlay("b"), M::overlay("c")],
            "a ~c b",
            strategy,
        );
        assert_eq!(plan.status, PlanStatus::NeedsReorder);
        let rows: Vec<(String, RowState)> = plan
            .rows
            .iter()
            .map(|r| (r.id.as_ref().expect("id").to_string(), r.state))
            .collect();
        assert_eq!(
            rows,
            [
                ("base".to_owned(), RowState::Root),
                ("a".to_owned(), RowState::Waiting),
                ("c".to_owned(), RowState::Disabled),
                ("b".to_owned(), RowState::Waiting),
            ],
            "{strategy:?}"
        );
    }
}

#[test]
fn a_rule_into_a_finished_component_is_not_a_cycle() {
    // The walk from `p` finishes `a` first, then meets it again from `b`
    // (`a` loads after `b`): a cross edge, not a back edge.
    let base = M::base().0;
    for strategy in BOTH {
        let plan = run(
            Some(&base),
            vec![
                M::overlay("p"),
                M::overlay("a").after("p").after("b"),
                M::overlay("b").after("p"),
            ],
            "p a b",
            strategy,
        );
        assert!(cycles(&plan).is_empty(), "{:?}", plan.errors);
        assert_eq!(plan.status, PlanStatus::NeedsReorder, "{strategy:?}");
        let fixed = plan.suggestion.expect("suggestion").entries;
        let order: Vec<String> = fixed.iter().map(|e| e.id.to_string()).collect();
        assert_eq!(order, ["p", "b", "a"]);
    }
}

fn broken(source: &str, claims: &str) -> Candidate {
    Candidate::Invalid {
        source: source.to_owned(),
        id: Some(id(claims)),
        error: KitPackError::new(KitPackErrorKind::MissingManifest, None),
    }
}

#[test]
fn an_invalid_pack_keeps_its_entry_flag_and_place_and_one_row() {
    let base = M::base().0;
    for strategy in BOTH {
        for (saved_list, b_enabled) in [("a b c", true), ("a ~b c", false)] {
            let mut candidates = vec![broken("mods/b", "b")];
            candidates.extend(
                [M::overlay("c"), M::overlay("a")]
                    .into_iter()
                    .map(|m| Candidate::Valid(m.0)),
            );
            let plan = resolve(
                &ResolveInput {
                    roots: std::slice::from_ref(&base),
                    default_root: Some(&base.id),
                    candidates: &candidates,
                    entries: &saved(saved_list),
                },
                strategy,
            );
            assert_eq!(plan.status, PlanStatus::Ready, "{strategy:?}");
            assert_eq!(plan.entries, saved(saved_list), "{strategy:?}");
            assert!(plan.adjustments.is_empty(), "{:?}", plan.adjustments);
            let rows: Vec<(Option<String>, &str, bool, RowState)> = plan
                .rows
                .iter()
                .map(|r| {
                    (
                        r.id.as_ref().map(ToString::to_string),
                        r.source.as_str(),
                        r.enabled,
                        r.state,
                    )
                })
                .collect();
            assert_eq!(
                rows,
                [
                    (Some("base".into()), "data/base", true, RowState::Root),
                    (
                        Some("a".into()),
                        "mods/a",
                        true,
                        RowState::Active { position: 1 }
                    ),
                    (Some("b".into()), "mods/b", b_enabled, RowState::Invalid),
                    (
                        Some("c".into()),
                        "mods/c",
                        true,
                        RowState::Active { position: 2 }
                    ),
                ],
                "{strategy:?}"
            );
        }
    }
}

#[test]
fn an_invalid_entry_keeps_its_place_in_a_suggestion() {
    let base = M::base().0;
    for strategy in BOTH {
        let candidates = vec![
            Candidate::Valid(M::overlay("a").after("c").0),
            broken("mods/b", "b"),
            Candidate::Valid(M::overlay("c").0),
        ];
        let plan = resolve(
            &ResolveInput {
                roots: std::slice::from_ref(&base),
                default_root: Some(&base.id),
                candidates: &candidates,
                entries: &saved("a b c"),
            },
            strategy,
        );
        assert_eq!(plan.status, PlanStatus::NeedsReorder, "{strategy:?}");
        let suggested = plan.suggestion.expect("suggestion").entries;
        assert!(
            suggested.contains(&saved("b")[0]),
            "{strategy:?}: {suggested:?}"
        );
        assert_eq!(suggested.len(), 3, "{strategy:?}: {suggested:?}");
    }
}

#[test]
fn a_default_root_outside_the_roots_is_an_error_and_other_roots_never_load() {
    let base = M::base().0;
    let sandbox = M::sandbox().0;
    let roots = [base.clone(), sandbox.clone()];
    let candidates = vec![Candidate::Valid(M::overlay("a").requires("sandbox", "*").0)];
    let run_with = |default: &str| {
        resolve(
            &ResolveInput {
                roots: &roots,
                default_root: Some(&id(default)),
                candidates: &candidates,
                entries: &saved("a sandbox"),
            },
            Strategy::MinimalDisplacement,
        )
    };
    let plan = run_with("nowhere");
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert!(
        matches!(&plan.errors[..], [PlanError::UnknownRoot { id: x }] if *x == id("nowhere")),
        "named and missing is one error, not also no root: {:?}",
        plan.errors
    );
    // The sandbox is installed but not the active root: a pack requiring
    // it misses it as inactive, and an entry naming a root is stale.
    let plan = run_with("base");
    assert!(
        plan.adjustments
            .contains(&Adjustment::StaleEntryDropped { id: id("sandbox") }),
        "{:?}",
        plan.adjustments
    );
    assert_eq!(plan.missing.len(), 1, "{:?}", plan.missing);
    assert_eq!(
        plan.missing[0].problem,
        kit_pack::resolver::MissingProblem::Disabled
    );
    let plan = run_with("sandbox");
    assert_eq!(plan.status, PlanStatus::Ready, "{:?}", plan.errors);
    assert_eq!(plan.load_order, [id("sandbox"), id("a")]);
    assert_eq!(plan.rows[0].id, Some(id("sandbox")));
    assert!(plan.rows.iter().all(|r| r.id != Some(id("base"))));
}

#[test]
fn two_roots_sharing_an_id_are_duplicates() {
    let base = M::base().0;
    let twin = M::base().src("data/base-copy").0;
    let plan = resolve(
        &ResolveInput {
            roots: &[base.clone(), twin],
            default_root: Some(&base.id),
            candidates: &[],
            entries: &[],
        },
        Strategy::MinimalDisplacement,
    );
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert!(
        plan.errors.iter().any(|e| matches!(
            e,
            PlanError::DuplicateId { id: x, sources } if *x == id("base") && sources.len() == 2
        )),
        "{:?}",
        plan.errors
    );
}

#[test]
fn plan_errors_print_what_is_wrong_and_kinds_print_as_written() {
    let cases: Vec<(PlanError, &str)> = vec![
        (
            PlanError::DuplicateId {
                id: id("a"),
                sources: vec!["mods/a1".into(), "mods/a2".into()],
            },
            "2 packs declare the id `a` (mods/a1, mods/a2); none of them loads",
        ),
        (
            PlanError::RootInMods {
                id: id("b"),
                kind: PackKind::Sandbox,
            },
            "`b` is a sandbox pack, which ships with the game and cannot be installed as a mod",
        ),
        (
            PlanError::NoRoot,
            "no root pack is available: the game's data is missing and no total conversion is enabled",
        ),
        (
            PlanError::UnknownRoot { id: id("x") },
            "the default root `x` is not one of the game's roots",
        ),
        (
            PlanError::MultipleTotalConversions {
                ids: vec![id("t1"), id("t2")],
            },
            "2 total conversions are enabled (t1, t2); enable at most one",
        ),
        (
            PlanError::LoadBeforeRoot {
                id: id("o"),
                root: id("base"),
            },
            "`o` declares load_before `base`, but the root always loads first",
        ),
        (
            PlanError::RuleCycle {
                edges: vec![
                    Edge {
                        from: id("a"),
                        to: id("b"),
                        kind: EdgeKind::Requires,
                    },
                    Edge {
                        from: id("b"),
                        to: id("a"),
                        kind: EdgeKind::LoadAfter,
                    },
                ],
            },
            "the load rules form a cycle: a before b (requires), b before a (load_after)",
        ),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
    for kind in [
        PackKind::Base,
        PackKind::Sandbox,
        PackKind::TotalConversion,
        PackKind::Overlay,
    ] {
        // Exhaustive: a new kind fails to compile here until it is listed.
        match kind {
            PackKind::Base | PackKind::Sandbox | PackKind::TotalConversion | PackKind::Overlay => {}
        }
        let wire = serde_json::to_value(kind).expect("serializes");
        assert_eq!(wire.as_str(), Some(kind.as_str()));
        assert_eq!(kind.to_string(), kind.as_str());
    }
}

#[test]
fn broken_copies_reflect_the_players_setting_for_that_id() {
    let base = M::base().0;
    for strategy in BOTH {
        for (settings, expected) in [("", false), ("~b", false), ("b", true)] {
            let candidates = [
                broken("mods/b1", "b"),
                broken("mods/b2", "b"),
                broken("mods/other", "other"),
                Candidate::Invalid {
                    source: "mods/anonymous".into(),
                    id: None,
                    error: KitPackError::new(KitPackErrorKind::MissingManifest, None),
                },
            ];
            let entries = saved(settings);
            let plan = resolve(
                &ResolveInput {
                    roots: std::slice::from_ref(&base),
                    default_root: Some(&base.id),
                    candidates: &candidates,
                    entries: &entries,
                },
                strategy,
            );
            assert_eq!(plan.entries, entries);
            assert_eq!(plan.load_order, std::slice::from_ref(&base.id));
            let actual: Vec<_> = plan
                .rows
                .iter()
                .filter(|row| row.state == RowState::Invalid)
                .map(|row| (row.source.as_str(), row.enabled))
                .collect();
            assert_eq!(
                actual,
                [
                    ("mods/b1", expected),
                    ("mods/b2", expected),
                    ("mods/other", false),
                    ("mods/anonymous", false)
                ],
                "{strategy:?} {settings}"
            );
        }
    }
}

#[test]
fn broken_copies_share_the_valid_candidates_flag_without_displacing_it() {
    let base = M::base().0;
    for strategy in BOTH {
        for (settings, expected) in [("", true), ("~b", false), ("b", true)] {
            let candidates = [broken("bad", "b"), Candidate::Valid(M::overlay("b").0)];
            let entries = saved(settings);
            let plan = resolve(
                &ResolveInput {
                    roots: std::slice::from_ref(&base),
                    default_root: Some(&base.id),
                    candidates: &candidates,
                    entries: &entries,
                },
                strategy,
            );
            assert_eq!(plan.status, PlanStatus::Ready);
            assert_eq!(plan.entries, saved(if expected { "b" } else { "~b" }));
            assert_eq!(plan.load_order.contains(&id("b")), expected);
            let broken = plan.rows.iter().find(|r| r.source == "bad").unwrap();
            assert_eq!(
                (broken.state, broken.enabled),
                (RowState::Invalid, expected)
            );
        }
    }
}

// A scan can report the failed source but have no id to associate with it.
// Until discovery succeeds, no client can distinguish an absent saved mod
// from one hidden behind that failure.
fn source_failure(claims: Option<&str>, kind: kit_pack::source::SourceErrorKind) -> Candidate {
    let source = "mods/unavailable".to_owned();
    Candidate::Invalid {
        source: source.clone(),
        id: claims.map(id),
        error: KitPackErrorKind::Source(kit_pack::source::SourceError {
            source_label: source,
            path: None,
            kind,
        })
        .into(),
    }
}

fn partial_scan(candidates: &[Candidate], entries: &str, strategy: Strategy) -> ResolvedPlan {
    let root = M::base().0;
    resolve(
        &ResolveInput {
            roots: std::slice::from_ref(&root),
            default_root: Some(&root.id),
            candidates,
            entries: &saved(entries),
        },
        strategy,
    )
}

#[test]
fn incomplete_scan_distinguishes_a_vanished_manifest_from_an_absent_one() {
    use kit_diag::SourceMap;
    use kit_pack::discovery::open_pack;
    use kit_pack::source::{MemorySource, PackSource, RelPath, SourceError};
    use std::sync::Arc;

    struct VanishingManifest;
    impl PackSource for VanishingManifest {
        fn label(&self) -> &str {
            "offline"
        }
        fn list(&self) -> Result<Vec<RelPath>, SourceError> {
            Ok(vec![RelPath::parse("mod.json").unwrap()])
        }
        fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
            MemorySource::new(self.label()).read(path)
        }
    }

    let failed = |source: Arc<dyn PackSource>| Candidate::Invalid {
        source: source.label().to_owned(),
        id: None,
        error: open_pack::<support::TestExt>(source, &mut SourceMap::new()).unwrap_err(),
    };
    let vanished = failed(Arc::new(VanishingManifest));
    let absent = failed(Arc::new(MemorySource::new("empty")));
    for strategy in BOTH {
        let retry = partial_scan(std::slice::from_ref(&vanished), "~offline", strategy);
        assert!(retry.invalid[0].is_unreadable());
        assert_eq!(retry.entries, saved("~offline"));
        let complete = partial_scan(std::slice::from_ref(&absent), "~offline", strategy);
        assert!(!complete.invalid[0].is_unreadable());
        assert!(complete.entries.is_empty());
    }
}

#[test]
fn incomplete_scan_keeps_a_mod_disabled_when_the_folder_returns() {
    use kit_diag::SourceMap;
    use kit_pack::discovery::{DiscoveryEntry, ScanPath, discover};
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("mods");
    // A non-directory makes read_dir fail even for privileged test runners.
    fs::write(&folder, b"").unwrap();
    let scan = || {
        discover::<support::TestExt>(
            &[ScanPath::Folder(folder.clone())],
            &[],
            &mut SourceMap::new(),
        )
        .into_iter()
        .map(|entry| match entry {
            DiscoveryEntry::Pack(pack) => Candidate::Valid(ModInfo::of(&pack)),
            DiscoveryEntry::Invalid { label, id, error } => Candidate::Invalid {
                source: label,
                id,
                error,
            },
            DiscoveryEntry::Ignored { .. } => panic!("unexpected ignored path"),
        })
        .collect::<Vec<_>>()
    };
    let failed = scan();
    fs::remove_file(&folder).unwrap();
    let hidden = folder.join("hidden");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(
        hidden.join("mod.json"),
        support::manifest("hidden", "overlay", serde_json::json!({})),
    )
    .unwrap();
    let restored = scan();
    let root = M::base().0;
    for strategy in BOTH {
        let initial = partial_scan(&failed, "~hidden gone", strategy);
        assert!(initial.invalid[0].is_unreadable());
        assert_eq!(initial.entries, saved("~hidden gone"));
        let plan = resolve(
            &ResolveInput {
                roots: std::slice::from_ref(&root),
                default_root: Some(&root.id),
                candidates: &restored,
                entries: &initial.entries,
            },
            strategy,
        );
        assert!(plan.invalid.is_empty());
        assert_eq!(plan.entries, saved("~hidden"));
        assert_eq!(plan.load_order, [id("base")]);
        assert_eq!(
            plan.adjustments,
            [Adjustment::StaleEntryDropped { id: id("gone") }]
        );
    }
}

#[test]
fn incomplete_scan_preserves_unknown_flags_and_slots_without_loading_them() {
    use kit_pack::source::SourceErrorKind::Io;
    for strategy in BOTH {
        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::NotADirectory,
        ] {
            let mods = [
                Candidate::Valid(M::overlay("a").0),
                Candidate::Valid(M::overlay("new").0),
                source_failure(None, Io(kind)),
            ];
            let plan = partial_scan(&mods, "hidden a ~offline hidden", strategy);
            assert_eq!(plan.status, PlanStatus::Ready);
            assert_eq!(plan.entries, saved("hidden a ~offline new"));
            assert_eq!(plan.load_order, [id("base"), id("a"), id("new")]);
            assert_eq!(plan.rows.len(), 4);
            assert_eq!(plan.rows.last().unwrap().state, RowState::Invalid);
            assert!(!plan.rows.last().unwrap().enabled);
            assert_eq!(
                plan.adjustments,
                [
                    Adjustment::UnverifiedEntryKept { id: id("hidden") },
                    Adjustment::UnverifiedEntryKept { id: id("offline") },
                    Adjustment::DuplicateEntryDropped { id: id("hidden") },
                    Adjustment::NewModEnabled { id: id("new") },
                ]
            );
            // Revalidate after the folder is readable. A restored pack
            // keeps its previous flag, while a genuine removal is now known.
            let restored = [
                Candidate::Valid(M::overlay("offline").0),
                Candidate::Valid(M::overlay("a").0),
                Candidate::Valid(M::overlay("new").0),
            ];
            let root = M::base().0;
            let next = resolve(
                &ResolveInput {
                    roots: std::slice::from_ref(&root),
                    default_root: Some(&root.id),
                    candidates: &restored,
                    entries: &plan.entries,
                },
                strategy,
            );
            assert_eq!(next.entries, saved("a ~offline new"));
            assert_eq!(next.load_order, plan.load_order);
            assert_eq!(
                next.adjustments,
                [Adjustment::StaleEntryDropped { id: id("hidden") }]
            );
        }
    }
}

#[test]
fn incomplete_scan_preserves_slots_in_suggestions_and_never_satisfies_a_dependency() {
    use kit_pack::source::SourceErrorKind::Io;
    let unreadable = source_failure(None, Io(std::io::ErrorKind::PermissionDenied));
    for strategy in BOTH {
        let plan = partial_scan(
            &[
                Candidate::Valid(M::overlay("a").after("b").0),
                Candidate::Valid(M::overlay("b").0),
                unreadable.clone(),
            ],
            "a ~z b",
            strategy,
        );
        assert_eq!(plan.status, PlanStatus::NeedsReorder);
        assert_eq!(plan.entries, saved("a ~z b"));
        assert_eq!(plan.suggestion.unwrap().entries, saved("b ~z a"));

        let blocked = partial_scan(
            &[
                Candidate::Valid(M::overlay("a").requires("hidden", "*").0),
                unreadable.clone(),
            ],
            "hidden a",
            strategy,
        );
        assert_eq!(blocked.status, PlanStatus::Blocked);
        assert_eq!(blocked.entries, saved("hidden a"));
        assert_eq!(
            blocked.missing[0].problem,
            kit_pack::resolver::MissingProblem::Absent
        );
    }
}

#[test]
fn identified_and_non_io_failures_still_allow_stale_entry_cleanup() {
    use kit_pack::source::SourceErrorKind::{Io, Symlink};
    for strategy in BOTH {
        let candidates = [
            source_failure(Some("known"), Io(std::io::ErrorKind::PermissionDenied)),
            source_failure(None, Symlink),
            Candidate::Invalid {
                source: "mods/malformed".to_owned(),
                id: None,
                error: KitPackErrorKind::MissingManifest.into(),
            },
        ];
        let plan = partial_scan(&candidates, "gone ~known", strategy);
        assert_eq!(plan.entries, saved("~known"));
        assert_eq!(
            plan.adjustments,
            [Adjustment::StaleEntryDropped { id: id("gone") }]
        );
    }
}
