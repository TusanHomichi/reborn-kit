//! `mod.json`: the pack descriptor every pack kind shares.
//!
//! [`PackManifest<Ext>`] holds the kit-owned fields plus one namespaced game
//! extension block, `"game": { "<namespace>": { ... } }`. The core is decoded
//! with `deny_unknown_fields`; the extension is decoded by the same strict
//! deserializer, so an unknown field anywhere fails with its pointer. No
//! macro and no god-trait: a game supplies one [`GameExt`] type.

use crate::report::{KitPackError, KitPackErrorKind};
use kit_diag::{FileId, JsonKind, JsonNode, JsonPointer, Location};
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::RangeInclusive;

/// The descriptor file every pack carries.
pub const MANIFEST_FILE: &str = "mod.json";

/// Descriptor names older tools used; finding one is an actionable error.
pub const LEGACY_MANIFEST_FILES: &[&str] = &["pack.json"];

/// `mod.json` schema versions this build reads.
pub const SUPPORTED_SCHEMA_VERSIONS: RangeInclusive<u32> = 1..=1;

/// A pack id: 1..=64 of `[a-z0-9._-]`, starting with a letter or digit, and
/// not a reserved Windows device name. `+` and `~` are excluded so save
/// profile slugs built from ids cannot collide.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct PackId(String);

/// Longest id, in bytes (ids are ASCII).
pub(crate) const ID_MAX_LEN: usize = 64;

/// What an id may hold besides lowercase letters and digits, never first.
pub(crate) const ID_PUNCTUATION: &[u8] = b"._-";

/// Reserved Windows device names an id's stem (before its first `.`) may
/// not be.
pub(crate) const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Why a string is not a [`PackId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PackIdError {
    /// Empty or longer than 64 bytes.
    Length,
    /// A character outside `[a-z0-9._-]`, or a non-alphanumeric first character.
    Character,
    /// A reserved Windows device name (`con`, `lpt1`, ...).
    Reserved,
}

impl fmt::Display for PackIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "pack id must be 1..=64 bytes",
            Self::Character => "pack id must be [a-z0-9._-] and start with a letter or digit",
            Self::Reserved => "pack id is a reserved Windows device name",
        })
    }
}

impl std::error::Error for PackIdError {}

impl PackId {
    /// Validates `raw`.
    ///
    /// # Errors
    ///
    /// The first rule `raw` breaks.
    pub fn new(raw: &str) -> Result<Self, PackIdError> {
        if raw.is_empty() || raw.len() > ID_MAX_LEN {
            return Err(PackIdError::Length);
        }
        let ok_char =
            |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || ID_PUNCTUATION.contains(&b);
        let first_ok = !ID_PUNCTUATION.contains(&raw.as_bytes()[0]);
        if !first_ok || !raw.bytes().all(ok_char) {
            return Err(PackIdError::Character);
        }
        let stem = raw.split('.').next().unwrap_or(raw);
        if WINDOWS_RESERVED.contains(&stem) {
            return Err(PackIdError::Reserved);
        }
        Ok(Self(raw.to_owned()))
    }

    /// The id text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PackId {
    type Error = PackIdError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl fmt::Display for PackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl serde::Serialize for PackId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

/// What role a pack plays. Replaces `replaces_base: bool` and the separate
/// total-conversion code path: every *root* kind supplies complete tables at
/// their pack paths, every overlay supplies `patches/` and `assets/`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PackKind {
    /// The game's own data, usually built locally from the original release.
    /// Never shareable; its saves stay in the vanilla `saves/` folder.
    Base,
    /// A zero-original-data starter root that ships with the app.
    Sandbox,
    /// A third-party root that replaces the base entirely.
    TotalConversion,
    /// A mod layered over the active root.
    Overlay,
}

impl PackKind {
    /// Whether this kind is a root (supplies complete tables).
    #[must_use]
    pub const fn is_root(self) -> bool {
        !matches!(self, Self::Overlay)
    }

    /// The kind as written in `mod.json`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Sandbox => "sandbox",
            Self::TotalConversion => "total_conversion",
            Self::Overlay => "overlay",
        }
    }
}

impl fmt::Display for PackKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The four manifest relations the resolver understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelationKind {
    /// Hard dependency with a semver range; loads earlier.
    Requires,
    /// Soft: load after this pack when it is active.
    LoadAfter,
    /// Soft: load before this pack when it is active.
    LoadBefore,
    /// Must not be active together (semver range).
    Conflicts,
}

/// Why a relation entry is invalid on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelationProblem {
    /// The pack names itself.
    SelfReference,
    /// The same id in both `load_after` and `load_before`.
    Contradictory,
    /// The same id in both `requires` and `conflicts`.
    RequiresAndConflicts,
    /// A root pack declared ordering relations (roots always load first).
    RootCannotOrder,
    /// A root pack declared `requires`: nothing loads before a root, so no
    /// requirement of one could be met.
    RootCannotRequire,
}

/// Validated relations of one pack.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Relations {
    /// Hard dependencies: id -> accepted versions.
    pub requires: BTreeMap<PackId, VersionReq>,
    /// Load after these packs when they are active.
    pub load_after: BTreeSet<PackId>,
    /// Load before these packs when they are active.
    pub load_before: BTreeSet<PackId>,
    /// Packs (and versions) that must not be active alongside.
    pub conflicts: BTreeMap<PackId, VersionReq>,
}

/// A game's namespaced manifest extension, decoded from
/// `"game": { "<NAMESPACE>": { ... } }`.
pub trait GameExt: DeserializeOwned + Default {
    /// The key naming this game inside the `game` block.
    const NAMESPACE: &'static str;

    /// Whether this extension, on a pack of `kind`, changes what a save
    /// means (for example a new game entry point), which isolates saves
    /// even for art-only packs. The kind lets one field mean different
    /// things on a root and on an overlay.
    fn affects_saves(&self, kind: PackKind) -> bool {
        let _ = kind;
        false
    }

    /// The Draft 2020-12 schema of the extension block, embedded by
    /// [`crate::schema::manifest_schema`] under `game.<NAMESPACE>`. The
    /// default accepts any value; the decoder is the authority either way.
    #[must_use]
    fn schema() -> serde_json::Value {
        serde_json::json!({})
    }
}

/// The kit-owned fields as written. Ids and versions stay text here and are
/// validated afterwards, so each failure gets a typed kind and its pointer.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoreManifest {
    schema_version: u32,
    id: String,
    name: String,
    version: String,
    kind: PackKind,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    capabilities: BTreeSet<String>,
    #[serde(default)]
    requires: BTreeMap<String, String>,
    #[serde(default)]
    load_after: BTreeSet<String>,
    #[serde(default)]
    load_before: BTreeSet<String>,
    #[serde(default)]
    conflicts: BTreeMap<String, String>,
}

/// A decoded, validated `mod.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackManifest<Ext> {
    /// `mod.json` schema version.
    pub schema_version: u32,
    /// Stable id.
    pub id: PackId,
    /// Display name.
    pub name: String,
    /// Pack version.
    pub version: Version,
    /// Role of the pack.
    pub kind: PackKind,
    /// Author credits.
    pub authors: Vec<String>,
    /// Short description.
    pub description: Option<String>,
    /// Engine capabilities the pack needs the host to provide (for example
    /// patching a code-backed field).
    pub capabilities: BTreeSet<String>,
    /// Ordering and compatibility relations.
    pub relations: Relations,
    /// The game's extension block (default when absent).
    pub game: Ext,
}

/// The wire shape [`PackManifest::from_node`] reads: relations as top-level
/// members, versions as text, the extension under `game.<NAMESPACE>`, and
/// empty optional members left out.
impl<Ext: GameExt + serde::Serialize> serde::Serialize for PackManifest<Ext> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let reqs = |m: &BTreeMap<PackId, VersionReq>| -> BTreeMap<String, String> {
            m.iter()
                .map(|(id, r)| (id.as_str().to_owned(), r.to_string()))
                .collect()
        };
        let r = &self.relations;
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("schema_version", &self.schema_version)?;
        m.serialize_entry("id", &self.id)?;
        m.serialize_entry("name", &self.name)?;
        m.serialize_entry("version", &self.version.to_string())?;
        m.serialize_entry("kind", &self.kind)?;
        if !self.authors.is_empty() {
            m.serialize_entry("authors", &self.authors)?;
        }
        if let Some(d) = &self.description {
            m.serialize_entry("description", d)?;
        }
        if !self.capabilities.is_empty() {
            m.serialize_entry("capabilities", &self.capabilities)?;
        }
        if !r.requires.is_empty() {
            m.serialize_entry("requires", &reqs(&r.requires))?;
        }
        if !r.load_after.is_empty() {
            m.serialize_entry("load_after", &r.load_after)?;
        }
        if !r.load_before.is_empty() {
            m.serialize_entry("load_before", &r.load_before)?;
        }
        if !r.conflicts.is_empty() {
            m.serialize_entry("conflicts", &reqs(&r.conflicts))?;
        }
        m.serialize_entry("game", &BTreeMap::from([(Ext::NAMESPACE, &self.game)]))?;
        m.end()
    }
}

/// Error returned by [`PackManifest::try_new`] when an id or version string
/// fails validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestBuildError {
    /// Invalid pack id.
    Id(PackIdError),
    /// Invalid SemVer 2.0 version string.
    Version(String),
}

impl fmt::Display for ManifestBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(e) => write!(f, "invalid pack id: {e}"),
            Self::Version(e) => write!(f, "invalid pack version: {e}"),
        }
    }
}

impl std::error::Error for ManifestBuildError {}

impl From<PackIdError> for ManifestBuildError {
    fn from(e: PackIdError) -> Self {
        Self::Id(e)
    }
}

impl<Ext: GameExt> PackManifest<Ext> {
    /// Constructs a manifest with the current supported `schema_version`,
    /// empty relations/metadata, and `Ext::default()`.
    #[must_use]
    pub fn new(id: PackId, name: impl Into<String>, version: Version, kind: PackKind) -> Self {
        Self {
            schema_version: *SUPPORTED_SCHEMA_VERSIONS.start(),
            id,
            name: name.into(),
            version,
            kind,
            authors: Vec::new(),
            description: None,
            capabilities: BTreeSet::new(),
            relations: Relations::default(),
            game: Ext::default(),
        }
    }

    /// Parses `id` and `version` and builds a manifest with the current
    /// supported `schema_version` and `Ext::default()`.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestBuildError`] if `id` is not a valid [`PackId`] or
    /// `version` is not a valid SemVer 2.0 version.
    pub fn try_new(
        id: &str,
        name: impl Into<String>,
        version: &str,
        kind: PackKind,
    ) -> Result<Self, ManifestBuildError> {
        let id = PackId::new(id)?;
        let version =
            Version::parse(version).map_err(|e| ManifestBuildError::Version(e.to_string()))?;
        Ok(Self::new(id, name, version, kind))
    }

    /// Sets [`Self::authors`].
    #[must_use]
    pub fn with_authors(mut self, authors: Vec<String>) -> Self {
        self.authors = authors;
        self
    }

    /// Sets [`Self::description`].
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets [`Self::description`] from an optional string.
    #[must_use]
    pub fn with_optional_description(mut self, description: Option<String>) -> Self {
        self.description = description;
        self
    }

    /// Sets [`Self::capabilities`].
    #[must_use]
    pub fn with_capabilities(mut self, capabilities: BTreeSet<String>) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Sets the namespaced game extension block [`Self::game`].
    #[must_use]
    pub fn with_game(mut self, game: Ext) -> Self {
        self.game = game;
        self
    }

    /// Replaces [`Self::relations`].
    #[must_use]
    pub fn with_relations(mut self, relations: Relations) -> Self {
        self.relations = relations;
        self
    }

    /// Adds a `requires` entry to [`Self::relations`].
    #[must_use]
    pub fn with_requires(mut self, id: PackId, range: VersionReq) -> Self {
        self.relations.requires.insert(id, range);
        self
    }

    /// Adds a `load_after` entry to [`Self::relations`].
    #[must_use]
    pub fn with_load_after(mut self, id: PackId) -> Self {
        self.relations.load_after.insert(id);
        self
    }

    /// Adds a `load_before` entry to [`Self::relations`].
    #[must_use]
    pub fn with_load_before(mut self, id: PackId) -> Self {
        self.relations.load_before.insert(id);
        self
    }

    /// Adds a `conflicts` entry to [`Self::relations`].
    #[must_use]
    pub fn with_conflict(mut self, id: PackId, range: VersionReq) -> Self {
        self.relations.conflicts.insert(id, range);
        self
    }

    /// Serializes the manifest to a JSON value matching [`Self::from_node`].
    ///
    /// # Errors
    ///
    /// Returns any `serde_json` serialization error from `Ext`.
    pub fn to_value(&self) -> Result<serde_json::Value, serde_json::Error>
    where
        Ext: serde::Serialize,
    {
        serde_json::to_value(self)
    }

    /// Serializes the manifest to a JSON value, omitting the `"game"` member
    /// when `self.game == Ext::default()`.
    ///
    /// # Errors
    ///
    /// Returns any `serde_json` serialization error from `Ext`.
    pub fn to_value_compact_game(&self) -> Result<serde_json::Value, serde_json::Error>
    where
        Ext: serde::Serialize + PartialEq,
    {
        let mut value = serde_json::to_value(self)?;
        if self.game == Ext::default()
            && let Some(obj) = value.as_object_mut()
        {
            obj.remove("game");
        }
        Ok(value)
    }

    /// Renders the manifest as pretty-printed JSON with a trailing newline.
    ///
    /// # Errors
    ///
    /// Returns any `serde_json` serialization error from `Ext`.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error>
    where
        Ext: serde::Serialize,
    {
        let mut out = serde_json::to_string_pretty(self)?;
        out.push('\n');
        Ok(out)
    }

    /// Renders the manifest as pretty-printed JSON with a trailing newline,
    /// omitting `"game"` when `self.game == Ext::default()`.
    ///
    /// # Errors
    ///
    /// Returns any `serde_json` serialization error from `Ext`.
    pub fn to_json_pretty_compact_game(&self) -> Result<String, serde_json::Error>
    where
        Ext: serde::Serialize + PartialEq,
    {
        let value = self.to_value_compact_game()?;
        let mut out = serde_json::to_string_pretty(&value)?;
        out.push('\n');
        Ok(out)
    }

    /// Decodes a parsed `mod.json` (`file` is its id in the source map).
    ///
    /// # Errors
    ///
    /// The first problem, located: shape, unknown fields, schema version,
    /// ids, versions, relations or the game block.
    pub fn from_node(file: FileId, root: &JsonNode) -> Result<Self, KitPackError> {
        let at = |pointer: JsonPointer, node: &JsonNode| Location {
            file,
            span: node.origin.span,
            pointer,
        };
        let Some(members) = root.as_object() else {
            return Err(KitPackError::new(
                KitPackErrorKind::ManifestNotObject,
                Some(at(JsonPointer::root(), root)),
            ));
        };
        // Probe the schema version first, so a newer manifest reports its
        // version instead of the fields this build does not know.
        if let Some(member) = root.member("schema_version") {
            let found = match &member.value.kind {
                JsonKind::Number(n) => n.as_u64(),
                _ => None,
            };
            let supported = found.is_some_and(|v| {
                u32::try_from(v).is_ok_and(|v| SUPPORTED_SCHEMA_VERSIONS.contains(&v))
            });
            if !supported {
                return Err(KitPackError::new(
                    KitPackErrorKind::UnsupportedSchemaVersion {
                        found,
                        supported: SUPPORTED_SCHEMA_VERSIONS,
                    },
                    Some(at(
                        JsonPointer::root().child("schema_version"),
                        &member.value,
                    )),
                ));
            }
        }
        let game_member = members.iter().find(|m| m.key == "game");
        let core_node = JsonNode::new(
            root.origin,
            JsonKind::Object(
                members
                    .iter()
                    .filter(|m| m.key != "game")
                    .cloned()
                    .collect(),
            ),
        );
        let core: CoreManifest =
            kit_diag::decode(&core_node).map_err(|e| KitPackError::decode(file, e))?;
        let game = match game_member {
            None => Ext::default(),
            Some(member) => decode_game_block::<Ext>(file, &member.value)?,
        };
        let typed = Typed { file, root };
        let pointer = |key: &str| JsonPointer::root().child(key);
        let requires = typed.reqs(&core.requires, "requires")?;
        let conflicts = typed.reqs(&core.conflicts, "conflicts")?;
        let manifest = Self {
            schema_version: core.schema_version,
            id: typed.id(&core.id, &pointer("id"))?,
            name: core.name,
            version: typed.version(&core.version, &pointer("version"))?,
            kind: core.kind,
            authors: core.authors,
            description: core.description,
            capabilities: core.capabilities,
            relations: Relations {
                requires,
                load_after: typed.ids(&core.load_after, "load_after")?,
                load_before: typed.ids(&core.load_before, "load_before")?,
                conflicts,
            },
            game,
        };
        manifest.check_relations(file, root)?;
        Ok(manifest)
    }

    fn check_relations(&self, file: FileId, root: &JsonNode) -> Result<(), KitPackError> {
        let r = &self.relations;
        let fail =
            |relation: RelationKind, key: &str, target: &PackId, problem: RelationProblem| {
                let pointer = JsonPointer::root().child(key);
                let span = root
                    .pointer(&pointer)
                    .map_or(root.origin.span, |n| n.origin.span);
                KitPackError::new(
                    KitPackErrorKind::Relation {
                        relation,
                        target: target.clone(),
                        problem,
                    },
                    Some(Location {
                        file,
                        span,
                        pointer,
                    }),
                )
            };
        let lists: [(RelationKind, &str, Vec<&PackId>); 4] = [
            (
                RelationKind::Requires,
                "requires",
                r.requires.keys().collect(),
            ),
            (
                RelationKind::LoadAfter,
                "load_after",
                r.load_after.iter().collect(),
            ),
            (
                RelationKind::LoadBefore,
                "load_before",
                r.load_before.iter().collect(),
            ),
            (
                RelationKind::Conflicts,
                "conflicts",
                r.conflicts.keys().collect(),
            ),
        ];
        for (relation, key, ids) in &lists {
            for id in ids {
                if **id == self.id {
                    return Err(fail(*relation, key, id, RelationProblem::SelfReference));
                }
                if self.kind.is_root() {
                    let problem = match relation {
                        RelationKind::LoadAfter | RelationKind::LoadBefore => {
                            Some(RelationProblem::RootCannotOrder)
                        }
                        RelationKind::Requires => Some(RelationProblem::RootCannotRequire),
                        RelationKind::Conflicts => None,
                    };
                    if let Some(problem) = problem {
                        return Err(fail(*relation, key, id, problem));
                    }
                }
            }
        }
        if let Some(id) = r.load_after.intersection(&r.load_before).next() {
            return Err(fail(
                RelationKind::LoadBefore,
                "load_before",
                id,
                RelationProblem::Contradictory,
            ));
        }
        if let Some(id) = r.requires.keys().find(|id| r.conflicts.contains_key(*id)) {
            return Err(fail(
                RelationKind::Conflicts,
                "conflicts",
                id,
                RelationProblem::RequiresAndConflicts,
            ));
        }
        Ok(())
    }
}

/// Typed validation of the id and version text of one manifest.
struct Typed<'a> {
    file: FileId,
    root: &'a JsonNode,
}

impl Typed<'_> {
    fn fail(&self, kind: KitPackErrorKind, pointer: &JsonPointer) -> KitPackError {
        KitPackError::new(
            kind,
            Some(Location::resolve(self.file, self.root, pointer.clone())),
        )
    }

    fn id(&self, raw: &str, pointer: &JsonPointer) -> Result<PackId, KitPackError> {
        PackId::new(raw).map_err(|problem| {
            let kind = KitPackErrorKind::InvalidPackId {
                raw: raw.to_owned(),
                problem,
            };
            self.fail(kind, pointer)
        })
    }

    fn version(&self, raw: &str, pointer: &JsonPointer) -> Result<Version, KitPackError> {
        Version::parse(raw).map_err(|e| self.bad_version(raw, &e, pointer))
    }

    fn bad_version(&self, raw: &str, e: &semver::Error, pointer: &JsonPointer) -> KitPackError {
        let kind = KitPackErrorKind::InvalidVersion {
            raw: raw.to_owned(),
            reason: e.to_string(),
        };
        self.fail(kind, pointer)
    }

    fn ids(&self, raw: &BTreeSet<String>, key: &str) -> Result<BTreeSet<PackId>, KitPackError> {
        let list = JsonPointer::root().child(key);
        raw.iter().map(|id| self.id(id, &list)).collect()
    }

    fn reqs(
        &self,
        raw: &BTreeMap<String, String>,
        key: &str,
    ) -> Result<BTreeMap<PackId, VersionReq>, KitPackError> {
        let mut out = BTreeMap::new();
        for (id, req) in raw {
            let at = JsonPointer::root().child(key).child(id.clone());
            let parsed = VersionReq::parse(req).map_err(|e| self.bad_version(req, &e, &at))?;
            out.insert(self.id(id, &at)?, parsed);
        }
        Ok(out)
    }
}

fn decode_game_block<Ext: GameExt>(file: FileId, node: &JsonNode) -> Result<Ext, KitPackError> {
    let game_ptr = JsonPointer::root().child("game");
    let Some(members) = node.as_object() else {
        return Err(KitPackError::new(
            KitPackErrorKind::GameBlockNotObject,
            Some(Location {
                file,
                span: node.origin.span,
                pointer: game_ptr,
            }),
        ));
    };
    if let Some(foreign) = members.iter().find(|m| m.key != Ext::NAMESPACE) {
        return Err(KitPackError::new(
            KitPackErrorKind::WrongGame {
                expected: Ext::NAMESPACE,
                found: foreign.key.clone(),
            },
            Some(Location {
                file,
                span: foreign.key_origin.span,
                pointer: game_ptr.child(foreign.key.clone()),
            }),
        ));
    }
    match members.first() {
        None => Ok(Ext::default()),
        Some(member) => kit_diag::decode::<Ext>(&member.value).map_err(|mut e| {
            e.pointer = game_ptr.child(Ext::NAMESPACE).join(&e.pointer);
            KitPackError::decode(file, e)
        }),
    }
}
