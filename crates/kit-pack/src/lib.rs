//! Typed game packs and mods: one patch engine, one loader, one resolver.
//!
//! The engine (type model, wire codec, context-free patch parse,
//! base-dependent apply, diff, provenance, JSON Schema generation):
//!
//! - [`ty`]: the declarative type model ([`PackSpec`], [`TableSpec`]);
//! - [`wire`], [`patch`], [`apply`], [`diff`], [`compose`]: decode, parse,
//!   apply and diff, with the law `apply(base, diff(base, x)) == x`;
//! - [`provenance`]: who wrote what, and how overlapping writes relate;
//!   [`footprint`] finds the writes a patch makes before its base is read;
//! - [`constraints`]: post-merge references and budgets;
//! - [`schema`]: Draft 2020-12 schemas for documents and patches.
//!
//! The pack layer around it:
//!
//! - [`manifest`]: `mod.json` as [`PackManifest<Ext>`] with a namespaced
//!   game block, [`PackKind`] and resolver relations;
//! - [`source`]: [`PackSource`] (directory, memory, consumer containers);
//! - [`discovery`]: opening packs and scanning `mods/`;
//! - [`content`] and [`codec`]: where documents live, how they load, and
//!   round-trippable [`ShorthandCodec`]s;
//! - [`loader`]: the single loader ([`load`] / [`check`]) with lazy
//!   documents and hot reload;
//! - [`resolver`]: pure load-order resolution into a UI-ready plan;
//! - [`saves`] and [`share`]: save isolation and the shareability guard;
//! - [`report`]: typed, located [`KitPackError`]s.

pub mod apply;
pub mod catalog;
pub mod codec;
pub mod compose;
pub mod constraints;
pub mod content;
pub mod diff;
pub mod discovery;
pub mod error;
pub mod footprint;
pub mod fuzz;
pub mod key;
pub mod loader;
pub mod manifest;
pub mod node;
pub mod num;
pub mod patch;
pub mod provenance;
pub mod report;
pub mod resolver;
pub mod saves;
pub mod scaffold;
pub mod schema;
mod schema_set;
pub mod share;
pub mod source;
#[cfg(feature = "testkit")]
pub mod testkit;
pub mod ty;
pub mod wire;

pub use catalog::{FoundPack, IgnoredPack, PackCatalog};
pub use codec::{CodecCx, CodecError, RoundTrip, ShorthandCodec, round_trip};
pub use content::{ContentSpec, ContentSpecError, DocEntry, Load, Placement, Site, SiteStep};
pub use discovery::{
    DiscoveryEntry, IgnoredReason, OpenPack, ScanPath, discover, discover_mods, open_pack,
};
pub use loader::{
    AssetConflict, AssetFile, Content, FileRole, LoadOptions, PackFile, PackFiles, PackFingerprint,
    SemanticClaim, SemanticConflict, SemanticDuplicate, SemanticResolution, SemanticWinner,
    StackFingerprint, check, load, load_checked,
};
pub use manifest::{
    GameExt, ManifestBuildError, PackId, PackIdError, PackKind, PackManifest, Relations,
};
pub use report::{KitPackError, KitPackErrorKind, Report};
pub use resolver::{ModDraft, ModEntry, ModInfo, ResolveInput, ResolvedPlan, Strategy, resolve};
pub use source::{ContainerFormat, DirectorySource, MemorySource, PackSource, RelPath};
pub use ty::{Extras, PackSpec, TableSpec};

// The variant lists the `#[non_exhaustive]` doctests match: each must
// compile here, so a new variant has to join its list.
#[cfg(test)]
extern crate self as kit_pack;
#[cfg(test)]
#[allow(dead_code, reason = "compiled to prove each list is complete")]
mod non_exhaustive {
    include!("non_exhaustive/patch_error_kind.rs");
    include!("non_exhaustive/violation.rs");
    include!("non_exhaustive/conflict_kind.rs");
    include!("non_exhaustive/compose_error.rs");
}
