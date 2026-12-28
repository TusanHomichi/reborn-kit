//! Deterministic content fingerprints for mounted pack stacks.
//!
//! Saves, hot-reload caches, and oracle/replay receipts need a stable digest
//! identifying the exact mounted pack stack (ordered pack ids, versions, kinds,
//! full manifest bytes including relations/capabilities/game extensions, and
//! accepted file contents) without re-implementing hashing in every game.

use super::{Content, FileRole};
use crate::manifest::{PackId, PackKind};
use crate::source::SourceError;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Identity of one mounted pack inside a [`StackFingerprint`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackFingerprint {
    /// Pack identifier.
    pub id: PackId,
    /// Pack semantic version.
    pub version: Version,
    /// Pack kind (`base`, `sandbox`, `total_conversion`, `overlay`).
    pub kind: PackKind,
    /// SHA-256 digest of this pack's manifest (`mod.json`) and contributed files.
    pub sha256: String,
}

/// Deterministic SHA-256 fingerprint of a complete mounted pack stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackFingerprint {
    /// Mounted packs in load order (index `0` is the root).
    pub packs: Vec<PackFingerprint>,
    /// Combined SHA-256 hex digest over all packs in load order.
    pub sha256: String,
}

pub(crate) fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

const fn role_tag(role: FileRole) -> &'static [u8] {
    match role {
        FileRole::Doc => b"doc",
        FileRole::Patch => b"patch",
        FileRole::Added => b"added",
        FileRole::Asset => b"asset",
        FileRole::Extra => b"extra",
    }
}

fn feed_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

impl Content {
    /// Computes a deterministic SHA-256 fingerprint of the mounted pack stack.
    ///
    /// Covers every layer's load-order position, id, version, kind, raw
    /// `mod.json` digest (capturing relations, capabilities, and game
    /// extensions), and every contributed file:
    ///
    /// - For mounted document and patch files whose bytes were accepted at
    ///   mount, lazy composition, or a successful [`Content::reload`], uses
    ///   the retained accepted digest — so an invalid edit on disk that
    ///   `reload` rejected never alters the fingerprint.
    /// - For unread lazy base documents, assets, and extra files not yet
    ///   cached in `accepted_digests`, reads and hashes the current source
    ///   bytes.
    ///
    /// # Errors
    ///
    /// Any pack source read failure while hashing uncached files.
    pub fn stack_fingerprint(&self) -> Result<StackFingerprint, SourceError> {
        let mut stack_hasher = Sha256::new();
        stack_hasher.update(b"reborn-kit:stack-fingerprint:v2\0");
        let mut packs = Vec::with_capacity(self.layers.len());

        for (layer_idx, (layer, pack_files)) in
            self.layers.iter().zip(self.packs.iter()).enumerate()
        {
            let mut pack_hasher = Sha256::new();
            pack_hasher.update(b"reborn-kit:pack-fingerprint:v2\0");
            pack_hasher.update((layer_idx as u64).to_le_bytes());
            feed_len_prefixed(&mut pack_hasher, layer.id.as_str().as_bytes());
            let version_str = layer.version.to_string();
            feed_len_prefixed(&mut pack_hasher, version_str.as_bytes());
            feed_len_prefixed(&mut pack_hasher, pack_files.kind.as_str().as_bytes());
            pack_hasher.update([u8::from(pack_files.ext_affects_saves)]);
            pack_hasher.update(layer.manifest_sha256);

            let mut sorted_files: Vec<_> = pack_files.files.iter().collect();
            sorted_files.sort_by(|a, b| a.path.cmp(&b.path));

            for file in sorted_files {
                feed_len_prefixed(&mut pack_hasher, role_tag(file.role));
                feed_len_prefixed(&mut pack_hasher, file.path.as_str().as_bytes());
                feed_len_prefixed(&mut pack_hasher, file.target.as_str().as_bytes());
                let file_digest = if let Some(&cached) =
                    self.accepted_digests.get(&(layer_idx, file.path.clone()))
                {
                    cached
                } else {
                    let bytes = layer.source.read(&file.path)?;
                    sha256_bytes(&bytes)
                };
                pack_hasher.update(file_digest);
            }

            let pack_digest = pack_hasher.finalize();
            let pack_hex = hex_lower(&pack_digest);
            stack_hasher.update(pack_digest);

            packs.push(PackFingerprint {
                id: layer.id.clone(),
                version: layer.version.clone(),
                kind: pack_files.kind,
                sha256: pack_hex,
            });
        }

        let stack_digest = stack_hasher.finalize();
        Ok(StackFingerprint {
            packs,
            sha256: hex_lower(&stack_digest),
        })
    }
}
