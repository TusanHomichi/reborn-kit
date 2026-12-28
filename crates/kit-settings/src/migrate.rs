//! Typed settings migrations.
//!
//! A [`Chain`] is built one version at a time: `Chain::<V1>::start(1, ..)`
//! then `.then::<V2>(..)` then `.then::<Settings<G>>(..)`. Each step is a
//! plain function from one typed layout to the next, so a gap or a step
//! with the wrong input type does not compile, and versions are contiguous
//! by construction.

use kit_diag::{DecodeError, DecodeMode, JsonNode, JsonPointer, decode, decode_lenient};
use kit_pack::catalog::PackCatalog;
use kit_pack::manifest::{GameExt, PackId, PackKind};
use serde::de::DeserializeOwned;
use std::any::Any;
use std::marker::PhantomData;
use std::path::PathBuf;

/// A pack known at migration time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPack {
    /// Pack id.
    pub id: PackId,
    /// Kind.
    pub kind: PackKind,
    /// Folder or archive it was found at.
    pub path: PathBuf,
    /// Whether a legacy descriptor asked for the pack to start enabled
    /// (for a current `mod.json`, what the resolver does with a new pack:
    /// `true`, except for a total conversion).
    pub enabled_by_default: bool,
}

/// What a migration may consult: the packs discovered on this machine
/// (legacy files sometimes name packs by path, and a migration must list
/// every discovered pack explicitly so "new packs start enabled" does not
/// switch on packs the player had left out).
#[derive(Debug, Clone, Default)]
pub struct MigrationContext {
    /// Discovered packs, the default root included.
    pub packs: Vec<KnownPack>,
}

/// Pack discovery supplied to [`crate::load`] or [`crate::Store::open`].
/// Pass a `&MigrationContext` for a complete scan, or use
/// [`MigrationContext::incomplete`] when discovery failed partway through.
#[derive(Debug)]
pub struct MigrationInput<'a> {
    pub(crate) context: &'a MigrationContext,
    pub(crate) incomplete: Option<String>,
}

impl<'a> From<&'a MigrationContext> for MigrationInput<'a> {
    fn from(context: &'a MigrationContext) -> Self {
        Self {
            context,
            incomplete: None,
        }
    }
}

impl MigrationContext {
    /// Use the available packs for this session, but keep the original file
    /// untouched if a migration step runs. Pack-dependent defaults are also
    /// session-only. The player sees `reason` in the
    /// lock notice. A complete scan that found no packs needs no lock.
    #[must_use]
    pub fn incomplete(&self, reason: impl Into<String>) -> MigrationInput<'_> {
        MigrationInput {
            context: self,
            incomplete: Some(reason.into()),
        }
    }

    /// The pack whose id is `raw`, or whose path ends with `raw`. A blank
    /// `raw` names no pack.
    #[must_use]
    pub fn find(&self, raw: &str) -> Option<&KnownPack> {
        if raw.trim().is_empty() {
            return None;
        }
        self.packs
            .iter()
            .find(|p| p.id.as_str() == raw)
            .or_else(|| {
                let wanted = std::path::Path::new(raw);
                self.packs
                    .iter()
                    .find(|p| p.path == wanted || p.path.ends_with(wanted))
            })
    }
}

/// Discovered pack context paired with any incomplete-scan reason, ready to
/// pass to [`crate::Store::open`] or [`crate::load`].
#[derive(Debug, Clone, Default)]
pub struct MigrationScan {
    context: MigrationContext,
    gap: Option<String>,
}

impl MigrationScan {
    /// Builds a scan from a [`PackCatalog`], preserving any unreadable-source
    /// gap reported by [`PackCatalog::incomplete`] so incomplete discovery can
    /// never accidentally produce a writable migration context.
    #[must_use]
    pub fn from_catalog<Ext: GameExt>(catalog: &PackCatalog<Ext>) -> Self {
        let packs = catalog
            .found()
            .iter()
            .map(|found| KnownPack {
                id: found.pack.manifest.id.clone(),
                kind: found.pack.manifest.kind,
                path: found
                    .path
                    .clone()
                    .unwrap_or_else(|| PathBuf::from(&found.label)),
                enabled_by_default: found.pack.manifest.kind != PackKind::TotalConversion,
            })
            .collect();
        Self {
            context: MigrationContext { packs },
            gap: catalog.incomplete(),
        }
    }

    /// Marks the entire scan as unavailable for `reason` (for example when the
    /// game's root pack could not be opened).
    #[must_use]
    pub fn unscanned(reason: impl Into<String>) -> Self {
        Self {
            context: MigrationContext::default(),
            gap: Some(reason.into()),
        }
    }

    /// Discovered packs (read-only inspection; pass `&scan` or `scan.input()`
    /// to [`crate::Store::open`] or [`crate::load`] so incomplete-scan locks
    /// are always preserved).
    #[must_use]
    pub fn packs(&self) -> &[KnownPack] {
        &self.context.packs
    }

    /// Reason the scan is incomplete, if any.
    #[must_use]
    pub fn gap(&self) -> Option<&str> {
        self.gap.as_deref()
    }

    /// Borrows this scan as a [`MigrationInput`] for [`crate::Store::open`] or
    /// [`crate::load`], always preserving any incomplete-scan gap.
    #[must_use]
    pub fn input(&self) -> MigrationInput<'_> {
        match &self.gap {
            Some(reason) => self.context.incomplete(reason.clone()),
            None => (&self.context).into(),
        }
    }
}

impl<'a> From<&'a MigrationScan> for MigrationInput<'a> {
    fn from(scan: &'a MigrationScan) -> Self {
        scan.input()
    }
}

/// Why a decoded legacy file cannot be migrated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MigrationError {
    /// The file names a pack that the migration must identify before it
    /// can select a root. Keep the legacy file in place for another scan.
    UnresolvedPack {
        /// Where the legacy file names the pack.
        pointer: JsonPointer,
    },
    /// A value is valid JSON of the right type but meaningless.
    Invalid {
        /// Where.
        pointer: JsonPointer,
        /// What is wrong.
        reason: &'static str,
    },
}

type Decoder = fn(&JsonNode) -> Result<(Box<dyn Any>, Vec<JsonPointer>), DecodeError>;
type Step = Box<
    dyn Fn(Box<dyn Any>, &MigrationContext) -> Result<Box<dyn Any>, MigrationError> + Send + Sync,
>;

fn decoder<T: DeserializeOwned + 'static>(mode: DecodeMode) -> Decoder {
    match mode {
        DecodeMode::Strict => {
            |node| decode::<T>(node).map(|v| (Box::new(v) as Box<dyn Any>, Vec::new()))
        }
        DecodeMode::Lenient => {
            |node| decode_lenient::<T>(node).map(|(v, d)| (Box::new(v) as Box<dyn Any>, d))
        }
    }
}

/// Migrations from version `first` up to a final layout `T`.
pub struct Chain<T> {
    first: u32,
    decoders: Vec<Decoder>,
    steps: Vec<Step>,
    out: PhantomData<fn() -> T>,
}

/// Why [`Chain::run`] failed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RunError {
    /// The file does not match its version's layout.
    Decode(DecodeError),
    /// The layout decoded but cannot be migrated.
    Migration(MigrationError),
    /// Older than the oldest version the chain reads.
    TooOld {
        /// Version asked for.
        found: u32,
        /// Oldest version in the chain.
        oldest: u32,
    },
    /// Newer than the chain's final version.
    TooNew {
        /// Version asked for.
        found: u32,
        /// Newest version in the chain.
        newest: u32,
    },
}

impl<T: DeserializeOwned + 'static> Chain<T> {
    /// A chain whose oldest supported layout is `T` at `version`. `mode` is
    /// how files of that version decode: `Lenient` only for layouts whose
    /// writers were not strict (the dropped keys are reported).
    #[must_use]
    pub fn start(version: u32, mode: DecodeMode) -> Self {
        Self {
            first: version,
            decoders: vec![decoder::<T>(mode)],
            steps: Vec::new(),
            out: PhantomData,
        }
    }
}

impl<T: 'static> Chain<T> {
    /// Adds the next version, `N`, reached from `T` by `step`.
    #[must_use]
    pub fn then<N: DeserializeOwned + 'static>(
        mut self,
        mode: DecodeMode,
        step: fn(T, &MigrationContext) -> Result<N, MigrationError>,
    ) -> Chain<N> {
        self.decoders.push(decoder::<N>(mode));
        self.steps.push(Box::new(move |prev, cx| {
            let prev = *prev
                .downcast::<T>()
                .expect("chain types line up by construction");
            step(prev, cx).map(|n| Box::new(n) as Box<dyn Any>)
        }));
        Chain {
            first: self.first,
            decoders: self.decoders,
            steps: self.steps,
            out: PhantomData,
        }
    }

    /// Oldest supported version.
    #[must_use]
    pub const fn first(&self) -> u32 {
        self.first
    }

    /// Version of `T` (the newest).
    #[must_use]
    pub fn current(&self) -> u32 {
        self.first + u32::try_from(self.steps.len()).expect("few steps")
    }

    /// Decodes `node` as `version` and migrates it to `T`, returning the
    /// keys a lenient decode dropped.
    ///
    /// # Errors
    ///
    /// `version` is outside the chain, the file does not match its
    /// version's layout, or a step refused it.
    pub fn run(
        &self,
        version: u32,
        node: &JsonNode,
        cx: &MigrationContext,
    ) -> Result<(T, Vec<JsonPointer>), RunError> {
        if version < self.first {
            return Err(RunError::TooOld {
                found: version,
                oldest: self.first,
            });
        }
        if version > self.current() {
            return Err(RunError::TooNew {
                found: version,
                newest: self.current(),
            });
        }
        let index = usize::try_from(version - self.first).expect("index fits");
        let (mut value, dropped) = (self.decoders[index])(node).map_err(RunError::Decode)?;
        for step in &self.steps[index..] {
            value = step(value, cx).map_err(RunError::Migration)?;
        }
        Ok((*value.downcast::<T>().expect("chain ends at T"), dropped))
    }
}
