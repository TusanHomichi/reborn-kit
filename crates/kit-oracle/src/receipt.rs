use std::io::{self, Read};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Rgb24, byte_len};

/// Identity of one complete, unscaled RGB24 frame. The containing recording
/// must separately identify the source, format, clock and input stream.
/// The digest detects changes. It cannot authenticate the source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "Fields")]
pub struct FrameReceipt(Fields);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "FrameReceipt")]
struct Fields {
    #[schemars(range(min = 1))]
    frame: u64,
    #[schemars(range(min = 1))]
    width: usize,
    #[schemars(range(min = 1))]
    height: usize,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    sha256: String,
}

impl TryFrom<Fields> for FrameReceipt {
    type Error = Error;

    fn try_from(raw: Fields) -> Result<Self, Self::Error> {
        Self::from_digest(raw.frame, raw.width, raw.height, raw.sha256)
    }
}

/// Lowercase SHA-256 for the exact bytes of an artifact, including encoded
/// images and manifests. For an RGB24 receipt, use [`FrameReceipt::capture`].
#[must_use]
pub fn sha256(bytes: &[u8]) -> String {
    hex_digest(Sha256::digest(bytes))
}

/// Hash an artifact from the reader's current position to EOF with bounded
/// memory. This gives the same lowercase digest as [`sha256`] over the bytes
/// read. Interrupted reads retry. Any other read error discards the digest.
pub fn sha256_reader(mut reader: impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(hex_digest(hash.finalize())),
            Ok(n) => hash.update(&buffer[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Encodes arbitrary bytes as lowercase hexadecimal using a lookup table.
#[must_use]
pub fn hex_lower(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(LUT[usize::from(b >> 4)]));
        out.push(char::from(LUT[usize::from(b & 0x0f)]));
    }
    out
}

/// Encodes a validated [`Rgb24`] frame as a binary P6 Portable Pixmap (`PPM`).
#[must_use]
pub fn encode_ppm(image: Rgb24<'_>) -> Vec<u8> {
    let header = format!("P6\n{} {}\n255\n", image.width, image.height);
    let mut out = Vec::with_capacity(header.len() + image.pixels.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(image.pixels);
    out
}

fn hex_digest(digest: sha2::digest::Output<Sha256>) -> String {
    hex_lower(&digest)
}

impl FrameReceipt {
    /// Pin the bytes of a complete image, numbered from one.
    pub fn capture(frame: u64, image: Rgb24<'_>) -> Result<Self, Error> {
        Self::from_digest(frame, image.width, image.height, sha256(image.pixels))
    }

    /// Read a pin from a manifest. This checks only the fields. Call
    /// [`Self::verify`] when consuming the pixels.
    pub fn from_digest(
        frame: u64,
        width: usize,
        height: usize,
        sha256: String,
    ) -> Result<Self, Error> {
        if frame == 0 {
            return Err(Error::FrameNumber);
        }
        byte_len(width, height)?;
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(Error::Digest);
        }
        Ok(Self(Fields {
            frame,
            width,
            height,
            sha256,
        }))
    }

    /// Check the requested sample number, image dimensions and full hash.
    pub fn verify(&self, frame: u64, image: Rgb24<'_>) -> Result<(), Error> {
        if self.0.frame != frame {
            return Err(Error::FrameNumber);
        }
        if (self.0.width, self.0.height) != (image.width, image.height) {
            return Err(Error::Shape);
        }
        if self.0.sha256 != sha256(image.pixels) {
            return Err(Error::HashMismatch);
        }
        Ok(())
    }

    /// One-based sample number on the recording's clock.
    #[must_use]
    pub fn frame(&self) -> u64 {
        self.0.frame
    }

    /// Width and height in pixels.
    #[must_use]
    pub fn dimensions(&self) -> (usize, usize) {
        (self.0.width, self.0.height)
    }

    /// Lowercase hexadecimal SHA-256 of the row-major RGB24 bytes.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.0.sha256
    }
}
