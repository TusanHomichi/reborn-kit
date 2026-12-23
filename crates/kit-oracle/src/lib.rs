//! Emulator clocks and pixel checks for independent verification tools.
//!
//! The caller decodes the image, chooses the native resolution and aligns
//! the clocks. An [`Rgb24`] borrows a full, tightly packed frame with no
//! padding or alpha channel. Every comparison checks the full extents
//! before inspecting a region, even if the requested region would fit both.
//! A [`FrameReceipt`] always hashes the full unscaled image.
//!
//! This library contains no emulator or game dependencies.

#![forbid(unsafe_code)]

use std::fmt;

pub mod backend;
pub mod lockstep;
mod receipt;
pub mod verify;
pub use receipt::{FrameReceipt, encode_ppm, hex_lower, sha256, sha256_reader};

/// A nonempty rectangle in pixels, measured from the frame's top left.
/// Checked against the frame at use time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// First included column.
    pub x: usize,
    /// First included row.
    pub y: usize,
    /// Number of columns.
    pub width: usize,
    /// Number of rows.
    pub height: usize,
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{},{},{}", self.x, self.y, self.width, self.height)
    }
}

impl Region {
    /// Rejects empty, overflowing and out-of-frame rectangles.
    pub fn check(self, width: usize, height: usize) -> Result<(), Error> {
        let fits = |start: usize, len: usize, limit: usize| {
            len != 0 && start.checked_add(len).is_some_and(|end| end <= limit)
        };
        if fits(self.x, self.width, width) && fits(self.y, self.height, height) {
            Ok(())
        } else {
            Err(Error::OutsideFrame {
                region: self,
                width,
                height,
            })
        }
    }
}

/// A pixel difference. Positions are absolute even inside a region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch {
    /// Zero-based column in the full frame.
    pub x: usize,
    /// Zero-based row in the full frame.
    pub y: usize,
    /// RGB value in the first frame.
    pub left: [u8; 3],
    /// RGB value in the second frame.
    pub right: [u8; 3],
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [lr, lg, lb] = self.left;
        let [rr, rg, rb] = self.right;
        write!(
            f,
            "first mismatch at ({}, {}): #{lr:02x}{lg:02x}{lb:02x} against #{rr:02x}{rg:02x}{rb:02x}",
            self.x, self.y
        )
    }
}

/// Invalid input to a frame check. A valid comparison that finds a
/// different pixel reports [`Mismatch`] separately.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Zero or overflowing image dimensions.
    Dimensions,
    /// The buffer is not exactly one entire image.
    Length {
        /// Expected number of bytes.
        expected: usize,
        /// Actual number of bytes.
        actual: usize,
    },
    /// The two frame geometries disagree.
    Shape,
    /// The requested region leaves the frame or covers no pixels.
    OutsideFrame {
        /// Requested rectangle.
        region: Region,
        /// Full image width.
        width: usize,
        /// Full image height.
        height: usize,
    },
    /// A frame number is zero or does not match the requested sample.
    FrameNumber,
    /// A receipt does not hold a lowercase SHA-256 in hexadecimal.
    Digest,
    /// The full image bytes do not match the receipt.
    HashMismatch,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dimensions => f.write_str("invalid RGB24 dimensions"),
            Self::Length { expected, actual } => {
                write!(f, "expected {expected} pixel bytes, found {actual}")
            }
            Self::Shape => f.write_str("image dimensions differ"),
            Self::OutsideFrame {
                region,
                width,
                height,
            } => write!(
                f,
                "region {region} is not inside the {width}x{height} frame"
            ),
            Self::FrameNumber => f.write_str("invalid or unexpected frame number"),
            Self::Digest => f.write_str("invalid SHA-256 digest"),
            Self::HashMismatch => f.write_str("frame SHA-256 mismatch"),
        }
    }
}

impl std::error::Error for Error {}

fn byte_len(width: usize, height: usize) -> Result<usize, Error> {
    width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .filter(|&len| len != 0 && len <= isize::MAX as usize)
        .ok_or(Error::Dimensions)
}

/// A validated, row-major RGB24 image borrowed without copying.
#[derive(Clone, Copy)]
pub struct Rgb24<'a> {
    width: usize,
    height: usize,
    pixels: &'a [u8],
}

impl fmt::Debug for Rgb24<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rgb24")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl<'a> Rgb24<'a> {
    /// Requires exactly three bytes per pixel, in red, green, blue order.
    pub fn new(width: usize, height: usize, pixels: &'a [u8]) -> Result<Self, Error> {
        let expected = byte_len(width, height)?;
        if expected != pixels.len() {
            return Err(Error::Length {
                expected,
                actual: pixels.len(),
            });
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// The entire image.
    #[must_use]
    pub fn bounds(self) -> Region {
        Region {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    /// Each row of the region, in raster order and without any padding.
    pub fn rows(self, region: Region) -> Result<impl ExactSizeIterator<Item = &'a [u8]>, Error> {
        region.check(self.width, self.height)?;
        Ok((region.y..region.y + region.height).map(move |row| {
            let start = (row * self.width + region.x) * 3;
            &self.pixels[start..start + region.width * 3]
        }))
    }

    fn paired<'b>(
        self,
        other: Rgb24<'b>,
        region: Region,
    ) -> Result<impl Iterator<Item = (&'a [u8], &'b [u8])>, Error> {
        if self.bounds() != other.bounds() {
            return Err(Error::Shape);
        }
        Ok(self.rows(region)?.zip(other.rows(region)?))
    }

    /// First unequal pixel, left to right then top to bottom. Exact equality
    /// is decided on the bytes themselves, independent of any rounded score.
    pub fn first_mismatch(
        self,
        other: Rgb24<'_>,
        region: Region,
    ) -> Result<Option<Mismatch>, Error> {
        for (row, (a, b)) in self.paired(other, region)?.enumerate() {
            if a == b {
                continue;
            }
            let left = a.as_chunks::<3>().0;
            let right = b.as_chunks::<3>().0;
            if let Some(col) = left.iter().zip(right).position(|(a, b)| a != b) {
                return Ok(Some(Mismatch {
                    x: region.x + col,
                    y: region.y + row,
                    left: left[col],
                    right: right[col],
                }));
            }
        }
        Ok(None)
    }

    /// Root mean square error across the region's individual RGB channels.
    /// Accumulate integers exactly, even for the largest addressable slice.
    pub fn rmse(self, other: Rgb24<'_>, region: Region) -> Result<f64, Error> {
        let total: u128 = self
            .paired(other, region)?
            .flat_map(|(a, b)| a.iter().zip(b))
            .map(|(&a, &b)| u128::from(a.abs_diff(b)).pow(2))
            .sum();
        Ok((total as f64 / (region.width * region.height * 3) as f64).sqrt())
    }
}
