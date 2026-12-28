//! A sports-roster game: a slot-keyed roster whose row type depends on the
//! slot, squads keyed by `(team, slot)` merged from one file per team, a
//! byte budget shared by every player name, ratings on a closed ladder,
//! honors referencing squads (checked after every pack applies), a
//! read-only code-backed field, nested play tables that merge deeply, and
//! packs shipped as single-file `.playbook` containers. Names keep to the
//! league's letters, a play runs a bounded number of routes, and the
//! game's own rule ([`SquadSlots`]) keeps every squad on a roster slot.

use kit_pack::content::ContentSpec;
use kit_pack::error::Seg;
use kit_pack::key::{Atom, AtomTy, Key, KeyTy};
use kit_pack::loader::{Finding, LoadOptions, Rule, RuleCx};
use kit_pack::manifest::GameExt;
use kit_pack::node::Node;
use kit_pack::num::FloatPolicy;
use kit_pack::source::SourceErrorKind;
use kit_pack::source::{ContainerFormat, MemorySource, PackSource, RelPath, SourceError};
use kit_pack::ty::{
    Budget, BudgetPart, Charset, DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec,
    Rows, SlotClass, StructTy, TableSpec, Ty,
};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

/// The game's `mod.json` block (`"roster": { ... }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RosterExt {
    /// Season the pack's roster describes (informational).
    #[serde(default)]
    pub season: Option<u16>,
}

impl GameExt for RosterExt {
    const NAMESPACE: &'static str = "roster";
}

/// The rating ladder: 3, 9, 15, ... 93.
#[must_use]
pub fn ladder() -> Vec<i64> {
    (0..16).map(|i| 3 + i * 6).collect()
}

/// Squad key grammar: `team:slot`.
#[must_use]
pub fn squad_key() -> KeyTy {
    KeyTy(vec![AtomTy::Str { max_len: 8 }, AtomTy::Int { digits: 2 }])
}

/// Bytes every player name shares (one terminator per name).
pub const NAME_BUDGET: u64 = 64;

/// Routes one play runs at most.
pub const MAX_ROUTES: u32 = 4;

/// The characters a player name may use: letters, spaces, `.`, `'`, `-`.
#[must_use]
pub fn name_charset() -> Charset {
    Charset::ranges(['A'..='Z', 'a'..='z']).with_chars(" .'-")
}

fn table_spec(
    name: Option<&str>,
    key: KeyTy,
    encoding: Encoding,
    rows: Rows,
    add: bool,
) -> TableSpec {
    TableSpec {
        name: name.map(str::to_owned),
        key,
        encoding,
        rows,
        add,
        delete: add,
        min_rows: 0,
        max_rows: None,
    }
}

fn table(name: Option<&str>, key: KeyTy, encoding: Encoding, rows: Rows, add: bool) -> Ty {
    Ty::Table(Box::new(table_spec(name, key, encoding, rows, add)))
}

fn dense() -> Encoding {
    Encoding::KeyedArray {
        key_fields: Vec::new(),
        order: Order::Dense,
    }
}

fn closed(values: &[&str]) -> Ty {
    Ty::Enum(values.iter().map(|v| (*v).to_owned()).collect())
}

fn rated(fields: &[&str]) -> Ty {
    Ty::Struct(StructTy::of(
        fields
            .iter()
            .map(|f| (*f, FieldDef::req(Ty::Ladder(ladder()))))
            .collect(),
    ))
}

/// The type model.
#[must_use]
pub fn pack_spec() -> PackSpec {
    let slots = Rows::BySlot(vec![
        SlotClass {
            first: 0,
            last: 1,
            row: rated(&["arm", "accuracy"]),
        },
        SlotClass {
            first: 2,
            last: 4,
            row: rated(&["speed", "hands"]),
        },
        SlotClass {
            first: 5,
            last: 5,
            row: rated(&["kick_power"]),
        },
    ]);
    let squad = StructTy::of(vec![
        (
            "player_name",
            FieldDef::req(Ty::Str {
                max_chars: 16,
                charset: Some(name_charset()),
            }),
        ),
        ("face", FieldDef::opt(Ty::Int { min: 0, max: 199 })),
        (
            "jersey",
            FieldDef::opt(Ty::Int { min: 0, max: 99 }).read_only(),
        ),
    ]);
    let honor = StructTy::of(vec![(
        "pick",
        FieldDef::req(Ty::Ref {
            table: "squads".into(),
            key: squad_key(),
        }),
    )]);
    let route = StructTy::of(vec![
        ("depth", FieldDef::req(Ty::Int { min: 0, max: 60 })),
        ("cut", FieldDef::req(closed(&["in", "out", "none"]))),
    ]);
    let play = StructTy::of(vec![
        (
            "formation",
            FieldDef::req(closed(&["shotgun", "pistol", "under"])),
        ),
        (
            "routes",
            FieldDef::req(Ty::Table(Box::new(TableSpec {
                max_rows: Some(MAX_ROUTES),
                ..table_spec(
                    None,
                    KeyTy::str(8),
                    Encoding::MapObject,
                    Rows::Uniform(Ty::Struct(route)),
                    true,
                )
            }))),
        ),
    ]);
    let doc = |root, layout| DocSpec {
        root,
        floats: FloatPolicy::Disallow,
        layout,
        extras: Extras::Refuse,
    };
    let uniform = |s: StructTy| Rows::Uniform(Ty::Struct(s));
    PackSpec {
        docs: BTreeMap::from([
            (
                "roster".into(),
                doc(
                    table(Some("roster"), KeyTy::int(2), dense(), slots, false),
                    Layout::File,
                ),
            ),
            (
                "squads".into(),
                doc(
                    table(
                        Some("squads"),
                        squad_key(),
                        Encoding::MapObject,
                        uniform(squad),
                        true,
                    ),
                    Layout::Dir,
                ),
            ),
            (
                "honors".into(),
                doc(
                    table(
                        Some("honors"),
                        KeyTy::int(2),
                        dense(),
                        uniform(honor),
                        false,
                    ),
                    Layout::File,
                ),
            ),
            (
                "plays".into(),
                doc(
                    table(
                        Some("plays"),
                        KeyTy::str(16),
                        Encoding::MapObject,
                        uniform(play),
                        true,
                    ),
                    Layout::File,
                ),
            ),
        ]),
        budgets: vec![Budget {
            name: "player names".into(),
            parts: vec![BudgetPart::field("squads", "player_name", 1)],
            max_bytes: NAME_BUDGET,
        }],
    }
}

/// Where each document lives.
///
/// # Panics
///
/// Never: the spec is fixed and covered by tests.
#[must_use]
pub fn content_spec() -> ContentSpec {
    ContentSpec::builder(pack_spec())
        .file("roster", "league/roster.json")
        .merged_dir("squads", "league/squads", "json")
        .file("honors", "league/honors.json")
        .file("plays", "league/plays.json")
        .build()
        .expect("the roster spec is valid")
}

/// The game's own rule: a squad's slot (the second part of its key) is a
/// slot the roster has. The roster's table cannot gain slots, so a squad
/// keyed past it would field a player no position exists for.
#[derive(Debug, Clone, Copy)]
pub struct SquadSlots;

impl Rule for SquadSlots {
    fn check(&self, cx: &RuleCx<'_>) -> Vec<Finding> {
        let (Some(Node::Table(roster)), "squads", Node::Table(squads)) =
            (cx.eager("roster"), cx.spec, cx.node)
        else {
            return Vec::new();
        };
        squads
            .rows
            .keys()
            .filter_map(|key| match key.0.as_slice() {
                [_, Atom::Int(slot)] if !roster.rows.contains_key(&Key(vec![Atom::Int(*slot)])) => {
                    Some(Finding {
                        at: vec![Seg::Key(key.clone())],
                        message: format!("the roster has no slot {slot}"),
                    })
                }
                _ => None,
            })
            .collect()
    }
}

/// How the game loads its packs: the default options with its own rule.
#[must_use]
pub fn load_options() -> LoadOptions {
    LoadOptions {
        rules: vec![Arc::new(SquadSlots)],
        ..LoadOptions::default()
    }
}

/// Why a `.playbook` container cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlaybookError {
    /// The first line is not `playbook 1`.
    Header,
    /// An entry header is not `<length> <path>`.
    Entry {
        /// Entry index.
        index: usize,
    },
    /// An entry runs past the end of the file.
    Truncated {
        /// Entry index.
        index: usize,
    },
    /// An entry path is not a valid pack path.
    Path {
        /// Entry index.
        index: usize,
    },
}

impl fmt::Display for PlaybookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PlaybookError {}

/// The `.playbook` container: `playbook 1\n`, then per file
/// `<length> <path>\n` followed by exactly `length` bytes.
#[derive(Debug, Clone, Copy)]
pub struct Playbook;

/// Encodes `files` as a `.playbook` container.
#[must_use]
pub fn write_playbook(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"playbook 1\n".to_vec();
    for (path, bytes) in files {
        out.extend_from_slice(format!("{} {path}\n", bytes.len()).as_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

/// Decodes a `.playbook` container into a source labelled `label`.
///
/// # Errors
///
/// See [`PlaybookError`].
pub fn read_playbook(label: &str, bytes: &[u8]) -> Result<MemorySource, PlaybookError> {
    let rest = bytes
        .strip_prefix(b"playbook 1\n")
        .ok_or(PlaybookError::Header)?;
    let mut source = MemorySource::new(label);
    let mut at = 0;
    let mut index = 0;
    while at < rest.len() {
        let line_end = rest[at..]
            .iter()
            .position(|b| *b == b'\n')
            .ok_or(PlaybookError::Entry { index })?;
        let header = std::str::from_utf8(&rest[at..at + line_end])
            .map_err(|_| PlaybookError::Entry { index })?;
        let (len, path) = header
            .split_once(' ')
            .and_then(|(n, p)| Some((n.parse::<usize>().ok()?, p)))
            .ok_or(PlaybookError::Entry { index })?;
        RelPath::parse(path).map_err(|_| PlaybookError::Path { index })?;
        let start = at + line_end + 1;
        let end = start
            .checked_add(len)
            .filter(|end| *end <= rest.len())
            .ok_or(PlaybookError::Truncated { index })?;
        source.insert(path, rest[start..end].to_vec());
        at = end;
        index += 1;
    }
    Ok(source)
}

impl ContainerFormat for Playbook {
    fn claims(&self, file_name: &str) -> bool {
        file_name.ends_with(".playbook")
    }

    fn open(&self, path: &Path) -> Result<Box<dyn PackSource>, SourceError> {
        let label = path.display().to_string();
        let file = kit_io::open_regular_nonblocking(path).map_err(|err| {
            let kind = match err {
                kit_io::RegularOpenError::NotFound => SourceErrorKind::NotFound,
                kit_io::RegularOpenError::Symlink => SourceErrorKind::Symlink,
                kit_io::RegularOpenError::NotRegularFile => SourceErrorKind::NotRegularFile,
                kit_io::RegularOpenError::Io(e) => SourceErrorKind::Io(e.kind()),
            };
            SourceError {
                source_label: label.clone(),
                path: None,
                kind,
            }
        })?;
        self.open_file(path, file)
    }

    fn open_file(
        &self,
        path: &Path,
        mut file: std::fs::File,
    ) -> Result<Box<dyn PackSource>, SourceError> {
        use std::io::Read;

        let label = path.display().to_string();
        let error = |kind| SourceError {
            source_label: label.clone(),
            path: None,
            kind,
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| error(SourceErrorKind::Io(e.kind())))?;
        read_playbook(&label, &bytes)
            .map(|s| Box::new(s) as Box<dyn PackSource>)
            .map_err(|e| error(SourceErrorKind::Container(Arc::new(e))))
    }
}
