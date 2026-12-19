//! Pure-Rust synthesizer for a crisp 5x7 bitmap monospace TrueType pixel font.

use bevy::prelude::*;
use bevy::text::{FontSize, FontSmoothing, FontSource};

const UNITS_PER_EM: i16 = 512;
const PX_UNIT: i16 = 64;
const ADVANCE_WIDTH: u16 = 384;
const ASCENT: i16 = 448;
const DESCENT: i16 = -64;
const LINE_GAP: i16 = 64;

/// Metadata written into the synthesized TrueType `name` and `OS/2` tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFontMeta<'a> {
    /// Font family and full font name (`name` IDs 1 and 4).
    pub family_name: &'a str,
    /// Unique font identifier (`name` ID 3).
    pub unique_id: &'a str,
    /// PostScript name (`name` ID 6).
    pub postscript_name: &'a str,
    /// Four-byte `OS/2` `achVendID` vendor tag.
    pub vendor_tag: [u8; 4],
}

/// Active built-in bitmap pixel font asset loaded for a Bevy desktop shell.
#[derive(Resource, Debug, Clone)]
pub struct PixelFont {
    handle: Handle<Font>,
}

impl PixelFont {
    /// Synthesizes and registers the crisp 5x7 pixel font in `fonts`.
    #[must_use]
    pub fn load(fonts: &mut Assets<Font>, meta: &PixelFontMeta<'_>) -> Self {
        let font = Font::from_bytes(build_pixel_ttf(meta));
        Self {
            handle: fonts.add(font),
        }
    }

    /// Returns the registered Bevy [`Font`] asset handle.
    #[must_use]
    pub fn handle(&self) -> Handle<Font> {
        self.handle.clone()
    }

    /// Returns a [`TextFont`] styled for crisp bitmap rendering at `size` pixels.
    #[must_use]
    pub fn text_font(&self, size: f32) -> TextFont {
        TextFont {
            font: FontSource::Handle(self.handle.clone()),
            font_size: FontSize::Px(size),
            font_smoothing: FontSmoothing::None,
            ..default()
        }
    }
}

/// Returns whether [`build_pixel_ttf`] defines an explicit glyph for `ch`.
#[must_use]
pub fn supports_char(ch: char) -> bool {
    let cp = u32::from(ch);
    GLYPH_SPECS.iter().any(|spec| spec.codepoint == cp)
}

struct GlyphSpec {
    codepoint: u32,
    rows: [u8; 7],
    descender: bool,
}

const fn g(codepoint: u32, rows: [u8; 7], descender: bool) -> GlyphSpec {
    GlyphSpec {
        codepoint,
        rows,
        descender,
    }
}

const NOTDEF_ROWS: [u8; 7] = [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F];

const GLYPH_SPECS: &[GlyphSpec] = &[
    g(0x20, [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], false), // ' '
    g(0x21, [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04], false), // '!'
    g(0x22, [0x0A, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00], false), // '"'
    g(0x23, [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00], false), // '#'
    g(0x24, [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04], false), // '$'
    g(0x25, [0x19, 0x1A, 0x02, 0x04, 0x08, 0x0B, 0x13], false), // '%'
    g(0x26, [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D], false), // '&'
    g(0x27, [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00], false), // '\''
    g(0x28, [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02], false), // '('
    g(0x29, [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08], false), // ')'
    g(0x2A, [0x04, 0x15, 0x0E, 0x1F, 0x0E, 0x15, 0x04], false), // '*'
    g(0x2B, [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00], false), // '+'
    g(0x2C, [0x00, 0x00, 0x00, 0x00, 0x06, 0x04, 0x08], true),  // ','
    g(0x2D, [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00], false), // '-'
    g(0x2E, [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06], false), // '.'
    g(0x2F, [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10], false), // '/'
    g(0x30, [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E], false), // '0'
    g(0x31, [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E], false), // '1'
    g(0x32, [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F], false), // '2'
    g(0x33, [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E], false), // '3'
    g(0x34, [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02], false), // '4'
    g(0x35, [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E], false), // '5'
    g(0x36, [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E], false), // '6'
    g(0x37, [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08], false), // '7'
    g(0x38, [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E], false), // '8'
    g(0x39, [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C], false), // '9'
    g(0x3A, [0x00, 0x06, 0x06, 0x00, 0x06, 0x06, 0x00], false), // ':'
    g(0x3B, [0x00, 0x06, 0x06, 0x00, 0x06, 0x04, 0x08], true),  // ';'
    g(0x3C, [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02], false), // '<'
    g(0x3D, [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00], false), // '='
    g(0x3E, [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08], false), // '>'
    g(0x3F, [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04], false), // '?'
    g(0x40, [0x0E, 0x11, 0x17, 0x15, 0x16, 0x10, 0x0E], false), // '@'
    g(0x41, [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11], false), // 'A'
    g(0x42, [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E], false), // 'B'
    g(0x43, [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E], false), // 'C'
    g(0x44, [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C], false), // 'D'
    g(0x45, [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F], false), // 'E'
    g(0x46, [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10], false), // 'F'
    g(0x47, [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F], false), // 'G'
    g(0x48, [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11], false), // 'H'
    g(0x49, [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E], false), // 'I'
    g(0x4A, [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C], false), // 'J'
    g(0x4B, [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11], false), // 'K'
    g(0x4C, [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F], false), // 'L'
    g(0x4D, [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11], false), // 'M'
    g(0x4E, [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11], false), // 'N'
    g(0x4F, [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E], false), // 'O'
    g(0x50, [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10], false), // 'P'
    g(0x51, [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D], false), // 'Q'
    g(0x52, [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11], false), // 'R'
    g(0x53, [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E], false), // 'S'
    g(0x54, [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04], false), // 'T'
    g(0x55, [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E], false), // 'U'
    g(0x56, [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04], false), // 'V'
    g(0x57, [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11], false), // 'W'
    g(0x58, [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11], false), // 'X'
    g(0x59, [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04], false), // 'Y'
    g(0x5A, [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F], false), // 'Z'
    g(0x5B, [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E], false), // '['
    g(0x5C, [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01], false), // '\\'
    g(0x5D, [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E], false), // ']'
    g(0x5E, [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00], false), // '^'
    g(0x5F, [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F], false), // '_'
    g(0x60, [0x08, 0x04, 0x02, 0x00, 0x00, 0x00, 0x00], false), // '`'
    g(0x61, [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F], false), // 'a'
    g(0x62, [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E], false), // 'b'
    g(0x63, [0x00, 0x00, 0x0E, 0x11, 0x10, 0x11, 0x0E], false), // 'c'
    g(0x64, [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F], false), // 'd'
    g(0x65, [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E], false), // 'e'
    g(0x66, [0x06, 0x09, 0x08, 0x1E, 0x08, 0x08, 0x08], false), // 'f'
    g(0x67, [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x0E], true),  // 'g'
    g(0x68, [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11], false), // 'h'
    g(0x69, [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E], false), // 'i'
    g(0x6A, [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C], true),  // 'j'
    g(0x6B, [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12], false), // 'k'
    g(0x6C, [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E], false), // 'l'
    g(0x6D, [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11], false), // 'm'
    g(0x6E, [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11], false), // 'n'
    g(0x6F, [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E], false), // 'o'
    g(0x70, [0x00, 0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10], true),  // 'p'
    g(0x71, [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x01], true),  // 'q'
    g(0x72, [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10], false), // 'r'
    g(0x73, [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E], false), // 's'
    g(0x74, [0x08, 0x08, 0x1E, 0x08, 0x08, 0x09, 0x06], false), // 't'
    g(0x75, [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D], false), // 'u'
    g(0x76, [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04], false), // 'v'
    g(0x77, [0x00, 0x00, 0x11, 0x11, 0x15, 0x1B, 0x11], false), // 'w'
    g(0x78, [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11], false), // 'x'
    g(0x79, [0x00, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C], true),  // 'y'
    g(0x7A, [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F], false), // 'z'
    g(0x7B, [0x06, 0x08, 0x08, 0x10, 0x08, 0x08, 0x06], false), // '{'
    g(0x7C, [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04], false), // '|'
    g(0x7D, [0x0C, 0x02, 0x02, 0x01, 0x02, 0x02, 0x0C], false), // '}'
    g(0x7E, [0x00, 0x09, 0x16, 0x00, 0x00, 0x00, 0x00], false), // '~'
    // Extended UI glyphs
    g(0x00B7, [0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00], false), // middle dot
    g(0x00D7, [0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x00], false), // multiply
    g(0x2013, [0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00], false), // en dash
    g(0x2014, [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00], false), // em dash
    g(0x2018, [0x04, 0x08, 0x0C, 0x00, 0x00, 0x00, 0x00], false), // left single quote
    g(0x2019, [0x0C, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00], false), // right single quote
    g(0x201C, [0x0A, 0x14, 0x14, 0x00, 0x00, 0x00, 0x00], false), // left double quote
    g(0x201D, [0x0A, 0x0A, 0x14, 0x00, 0x00, 0x00, 0x00], false), // right double quote
    g(0x2022, [0x00, 0x0E, 0x1F, 0x1F, 0x0E, 0x00, 0x00], false), // bullet
    g(0x2026, [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x15], false), // ellipsis
    g(0x2190, [0x00, 0x04, 0x08, 0x1F, 0x08, 0x04, 0x00], false), // left arrow
    g(0x2191, [0x00, 0x04, 0x0E, 0x15, 0x04, 0x04, 0x00], false), // up arrow
    g(0x2192, [0x00, 0x04, 0x02, 0x1F, 0x02, 0x04, 0x00], false), // right arrow
    g(0x2193, [0x00, 0x04, 0x04, 0x15, 0x0E, 0x04, 0x00], false), // down arrow
];

struct EncodedGlyph {
    bytes: Vec<u8>,
    contours: u16,
    points: u16,
    x_min: i16,
    y_min: i16,
    x_max: i16,
    y_max: i16,
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn table_checksum(data: &[u8]) -> u32 {
    let mut padded = data.to_vec();
    pad4(&mut padded);
    padded
        .as_chunks::<4>()
        .0
        .iter()
        .fold(0u32, |acc, c| acc.wrapping_add(u32::from_be_bytes(*c)))
}

fn encode_bitmap_glyph(rows: [u8; 7], descender: bool) -> EncodedGlyph {
    let mut rects = Vec::new();
    for (row_idx, bits) in rows.iter().enumerate() {
        let base_row = if descender {
            5 - row_idx as i16
        } else {
            6 - row_idx as i16
        };
        let y0 = base_row * PX_UNIT;
        let y1 = y0 + PX_UNIT;
        let mut col = 0i16;
        while col < 5 {
            let mask = 1u8 << (4 - col);
            if bits & mask == 0 {
                col += 1;
                continue;
            }
            let start = col;
            while col < 5 && (bits & (1u8 << (4 - col))) != 0 {
                col += 1;
            }
            rects.push((start * PX_UNIT, y0, col * PX_UNIT, y1));
        }
    }

    if rects.is_empty() {
        return EncodedGlyph {
            bytes: Vec::new(),
            contours: 0,
            points: 0,
            x_min: 0,
            y_min: 0,
            x_max: 0,
            y_max: 0,
        };
    }

    let x_min = rects.iter().map(|r| r.0).min().unwrap_or(0);
    let y_min = rects.iter().map(|r| r.1).min().unwrap_or(0);
    let x_max = rects.iter().map(|r| r.2).max().unwrap_or(0);
    let y_max = rects.iter().map(|r| r.3).max().unwrap_or(0);
    let contours = rects.len() as u16;
    let points = contours * 4;

    let mut out = Vec::new();
    push_i16(&mut out, contours as i16);
    push_i16(&mut out, x_min);
    push_i16(&mut out, y_min);
    push_i16(&mut out, x_max);
    push_i16(&mut out, y_max);
    for idx in 0..contours {
        push_u16(&mut out, idx * 4 + 3);
    }
    push_u16(&mut out, 0);
    out.resize(out.len() + usize::from(points), 0x01);

    let mut prev_x = 0i16;
    let mut xs = Vec::with_capacity(usize::from(points) * 2);
    let mut prev_y = 0i16;
    let mut ys = Vec::with_capacity(usize::from(points) * 2);
    for (rx0, ry0, rx1, ry1) in rects {
        // Clockwise contour in TrueType Y-up space: BL -> TL -> TR -> BR.
        for (px, py) in [(rx0, ry0), (rx0, ry1), (rx1, ry1), (rx1, ry0)] {
            push_i16(&mut xs, px - prev_x);
            prev_x = px;
            push_i16(&mut ys, py - prev_y);
            prev_y = py;
        }
    }
    out.extend_from_slice(&xs);
    out.extend_from_slice(&ys);
    pad4(&mut out);

    EncodedGlyph {
        bytes: out,
        contours,
        points,
        x_min,
        y_min,
        x_max,
        y_max,
    }
}

fn build_cmap_table(mappings: &[(u16, u16)]) -> Vec<u8> {
    let mut segments: Vec<(u16, u16, i16)> = Vec::new();
    for &(code, gid) in mappings {
        if let Some(last) = segments.last_mut()
            && code == last.1 + 1
            && (gid as i32 - code as i32) as i16 == last.2
        {
            last.1 = code;
        } else {
            segments.push((code, code, (gid as i32 - code as i32) as i16));
        }
    }
    segments.push((0xFFFF, 0xFFFF, 1));

    let seg_count = segments.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let log2_seg = 15u16 - seg_count.leading_zeros() as u16;
    let search_range = (1u16 << log2_seg) * 2;
    let entry_selector = log2_seg;
    let range_shift = seg_count_x2.saturating_sub(search_range);

    let subtable_len = 16u16 + seg_count * 8;
    let mut sub = Vec::with_capacity(usize::from(subtable_len));
    push_u16(&mut sub, 4);
    push_u16(&mut sub, subtable_len);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, seg_count_x2);
    push_u16(&mut sub, search_range);
    push_u16(&mut sub, entry_selector);
    push_u16(&mut sub, range_shift);
    for &(_, end, _) in &segments {
        push_u16(&mut sub, end);
    }
    push_u16(&mut sub, 0);
    for &(start, _, _) in &segments {
        push_u16(&mut sub, start);
    }
    for &(_, _, delta) in &segments {
        push_i16(&mut sub, delta);
    }
    for _ in &segments {
        push_u16(&mut sub, 0);
    }

    let mut out = Vec::with_capacity(20 + sub.len());
    push_u16(&mut out, 0);
    push_u16(&mut out, 2);
    push_u16(&mut out, 0);
    push_u16(&mut out, 3);
    push_u32(&mut out, 20);
    push_u16(&mut out, 3);
    push_u16(&mut out, 1);
    push_u32(&mut out, 20);
    out.extend_from_slice(&sub);
    out
}

fn build_name_table(meta: &PixelFontMeta<'_>) -> Vec<u8> {
    let entries: &[(u16, &str)] = &[
        (1, meta.family_name),
        (2, "Regular"),
        (3, meta.unique_id),
        (4, meta.family_name),
        (5, "Version 1.0"),
        (6, meta.postscript_name),
        (13, "MIT"),
    ];

    let mut string_storage = Vec::new();
    let mut records: Vec<(u16, u16, u16, u16, u16, u16)> = Vec::new();

    for &(name_id, text) in entries {
        let off = string_storage.len() as u16;
        let bytes = text.as_bytes();
        string_storage.extend_from_slice(bytes);
        records.push((1, 0, 0, name_id, bytes.len() as u16, off));
    }
    for &(name_id, text) in entries {
        let off = string_storage.len() as u16;
        let start = string_storage.len();
        for unit in text.encode_utf16() {
            push_u16(&mut string_storage, unit);
        }
        let len = (string_storage.len() - start) as u16;
        records.push((3, 1, 0x0409, name_id, len, off));
    }
    records.sort_by_key(|r| (r.0, r.1, r.2, r.3));

    let storage_offset = (6 + records.len() * 12) as u16;
    let mut out = Vec::with_capacity(usize::from(storage_offset) + string_storage.len());
    push_u16(&mut out, 0);
    push_u16(&mut out, records.len() as u16);
    push_u16(&mut out, storage_offset);
    for (plat, enc, lang, name_id, len, off) in records {
        push_u16(&mut out, plat);
        push_u16(&mut out, enc);
        push_u16(&mut out, lang);
        push_u16(&mut out, name_id);
        push_u16(&mut out, len);
        push_u16(&mut out, off);
    }
    out.extend_from_slice(&string_storage);
    out
}

fn build_os2_table(first_char: u16, last_char: u16, vendor_tag: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    push_u16(&mut out, 4);
    push_i16(&mut out, ADVANCE_WIDTH as i16);
    push_u16(&mut out, 400);
    push_u16(&mut out, 5);
    push_u16(&mut out, 0);
    for v in [256i16, 256, 0, 64, 256, 256, 0, 256, 64, 192, 0] {
        push_i16(&mut out, v);
    }
    out.extend_from_slice(&[2, 11, 5, 9, 0, 0, 0, 0, 0, 0]);
    push_u32(&mut out, 0x0000_0003);
    push_u32(&mut out, 0x0000_0001);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    out.extend_from_slice(&vendor_tag);
    push_u16(&mut out, 0x00C0);
    push_u16(&mut out, first_char);
    push_u16(&mut out, last_char);
    push_i16(&mut out, ASCENT);
    push_i16(&mut out, DESCENT);
    push_i16(&mut out, LINE_GAP);
    push_u16(&mut out, ASCENT as u16);
    push_u16(&mut out, (-DESCENT) as u16);
    push_u32(&mut out, 1);
    push_u32(&mut out, 0);
    push_i16(&mut out, 320);
    push_i16(&mut out, ASCENT);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0x20);
    push_u16(&mut out, 0);
    out
}

fn build_post_table() -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    push_u32(&mut out, 0x0003_0000);
    push_u32(&mut out, 0);
    push_i16(&mut out, -64);
    push_i16(&mut out, 64);
    push_u32(&mut out, 1);
    for _ in 0..4 {
        push_u32(&mut out, 0);
    }
    out
}

fn build_head_table(x_min: i16, y_min: i16, x_max: i16, y_max: i16) -> Vec<u8> {
    let mut out = Vec::with_capacity(54);
    push_u16(&mut out, 1);
    push_u16(&mut out, 0);
    push_u32(&mut out, 0x0001_0000);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0x5F0F_3CF5);
    push_u16(&mut out, 0x000B);
    push_u16(&mut out, UNITS_PER_EM as u16);
    out.extend_from_slice(&[0u8; 16]);
    push_i16(&mut out, x_min);
    push_i16(&mut out, y_min);
    push_i16(&mut out, x_max);
    push_i16(&mut out, y_max);
    push_u16(&mut out, 0);
    push_u16(&mut out, 7);
    push_i16(&mut out, 2);
    push_i16(&mut out, 1);
    push_i16(&mut out, 0);
    out
}

/// Synthesizes a crisp 5x7 bitmap monospace TrueType font in pure Rust.
#[must_use]
pub fn build_pixel_ttf(meta: &PixelFontMeta<'_>) -> Vec<u8> {
    let mut sorted_specs: Vec<&GlyphSpec> = GLYPH_SPECS.iter().collect();
    sorted_specs.sort_by_key(|g| g.codepoint);

    let mut glyphs = Vec::with_capacity(1 + sorted_specs.len());
    glyphs.push(encode_bitmap_glyph(NOTDEF_ROWS, false));
    let mut cmap_pairs = Vec::with_capacity(sorted_specs.len());
    for (idx, spec) in sorted_specs.iter().enumerate() {
        glyphs.push(encode_bitmap_glyph(spec.rows, spec.descender));
        cmap_pairs.push((spec.codepoint as u16, (idx + 1) as u16));
    }

    let mut glyf = Vec::new();
    let mut loca = Vec::with_capacity((glyphs.len() + 1) * 4);
    for g in &glyphs {
        push_u32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(&g.bytes);
    }
    push_u32(&mut loca, glyf.len() as u32);

    let mut hmtx = Vec::with_capacity(glyphs.len() * 4);
    for g in &glyphs {
        push_u16(&mut hmtx, ADVANCE_WIDTH);
        push_i16(&mut hmtx, g.x_min);
    }

    let x_min = glyphs.iter().map(|g| g.x_min).min().unwrap_or(0);
    let y_min = glyphs.iter().map(|g| g.y_min).min().unwrap_or(DESCENT);
    let x_max = glyphs.iter().map(|g| g.x_max).max().unwrap_or(320);
    let y_max = glyphs.iter().map(|g| g.y_max).max().unwrap_or(ASCENT);
    let min_rsb = glyphs
        .iter()
        .map(|g| ADVANCE_WIDTH as i16 - g.x_max)
        .min()
        .unwrap_or(0);
    let max_pts = glyphs.iter().map(|g| g.points).max().unwrap_or(1);
    let max_contours = glyphs.iter().map(|g| g.contours).max().unwrap_or(1);

    let mut hhea = Vec::with_capacity(36);
    push_u16(&mut hhea, 1);
    push_u16(&mut hhea, 0);
    push_i16(&mut hhea, ASCENT);
    push_i16(&mut hhea, DESCENT);
    push_i16(&mut hhea, LINE_GAP);
    push_u16(&mut hhea, ADVANCE_WIDTH);
    push_i16(&mut hhea, x_min);
    push_i16(&mut hhea, min_rsb);
    push_i16(&mut hhea, x_max);
    push_i16(&mut hhea, 1);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 0);
    for _ in 0..4 {
        push_i16(&mut hhea, 0);
    }
    push_i16(&mut hhea, 0);
    push_u16(&mut hhea, glyphs.len() as u16);

    let mut maxp = Vec::with_capacity(32);
    push_u32(&mut maxp, 0x0001_0000);
    push_u16(&mut maxp, glyphs.len() as u16);
    push_u16(&mut maxp, max_pts);
    push_u16(&mut maxp, max_contours);
    push_u16(&mut maxp, 0);
    push_u16(&mut maxp, 0);
    push_u16(&mut maxp, 1);
    for _ in 0..8 {
        push_u16(&mut maxp, 0);
    }

    let first_char = cmap_pairs.first().map_or(0x20, |p| p.0);
    let last_char = cmap_pairs.last().map_or(0x7E, |p| p.0);
    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (
            *b"OS/2",
            build_os2_table(first_char, last_char, meta.vendor_tag),
        ),
        (*b"cmap", build_cmap_table(&cmap_pairs)),
        (*b"glyf", glyf),
        (*b"head", build_head_table(x_min, y_min, x_max, y_max)),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", build_name_table(meta)),
        (*b"post", build_post_table()),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000);
    push_u16(&mut out, num_tables);
    push_u16(&mut out, 128);
    push_u16(&mut out, 3);
    push_u16(&mut out, num_tables * 16 - 128);

    let mut data_offset = 12usize + tables.len() * 16;
    let mut head_file_offset = 0usize;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_file_offset = data_offset;
        }
        out.extend_from_slice(tag);
        push_u32(&mut out, table_checksum(data));
        push_u32(&mut out, data_offset as u32);
        push_u32(&mut out, data.len() as u32);
        data_offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        pad4(&mut out);
    }

    let whole_sum = table_checksum(&out);
    let adj = 0xB1B0_AFBAu32.wrapping_sub(whole_sum);
    let adj_pos = head_file_offset + 8;
    out[adj_pos..adj_pos + 4].copy_from_slice(&adj.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use bevy::text::{FontCx, load_font_assets_into_font_collection};

    use super::*;

    const TEST_META: PixelFontMeta<'static> = PixelFontMeta {
        family_name: "Kit Pixel",
        unique_id: "KitPixel-1.0",
        postscript_name: "KitPixel-Regular",
        vendor_tag: *b"KITP",
    };

    fn find_table<'a>(ttf: &'a [u8], target: &[u8; 4]) -> (&'a [u8], u32) {
        let num_tables = u16::from_be_bytes([ttf[4], ttf[5]]) as usize;
        for i in 0..num_tables {
            let off = 12 + i * 16;
            if &ttf[off..off + 4] == target {
                let checksum =
                    u32::from_be_bytes([ttf[off + 4], ttf[off + 5], ttf[off + 6], ttf[off + 7]]);
                let offset =
                    u32::from_be_bytes([ttf[off + 8], ttf[off + 9], ttf[off + 10], ttf[off + 11]])
                        as usize;
                let len = u32::from_be_bytes([
                    ttf[off + 12],
                    ttf[off + 13],
                    ttf[off + 14],
                    ttf[off + 15],
                ]) as usize;
                return (&ttf[offset..offset + len], checksum);
            }
        }
        panic!("missing table {target:?}");
    }

    #[test]
    fn builds_spec_compliant_sfnt_with_sorted_tables_and_valid_checksums() {
        let ttf = build_pixel_ttf(&TEST_META);
        assert_eq!(&ttf[0..4], &[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(ttf.len() % 4, 0);
        let num_tables = u16::from_be_bytes([ttf[4], ttf[5]]) as usize;
        let tags: Vec<[u8; 4]> = (0..num_tables)
            .map(|i| {
                let off = 12 + i * 16;
                [ttf[off], ttf[off + 1], ttf[off + 2], ttf[off + 3]]
            })
            .collect();
        let mut sorted = tags.clone();
        sorted.sort();
        assert_eq!(tags, sorted);
        for tag in &tags {
            let (slice, expected_checksum) = find_table(&ttf, tag);
            if tag != b"head" {
                assert_eq!(
                    table_checksum(slice),
                    expected_checksum,
                    "checksum mismatch for {tag:?}"
                );
            }
        }
        assert_eq!(table_checksum(&ttf), 0xB1B0_AFBA);
    }

    #[test]
    fn applies_custom_metadata_to_name_and_os2_tables() {
        let meta = PixelFontMeta {
            family_name: "Sample Mono",
            unique_id: "SampleMono-2.0",
            postscript_name: "SampleMono-Regular",
            vendor_tag: *b"SMPL",
        };
        let ttf = build_pixel_ttf(&meta);

        let (os2, _) = find_table(&ttf, b"OS/2");
        assert_eq!(&os2[58..62], b"SMPL");

        let (name, _) = find_table(&ttf, b"name");
        let count = u16::from_be_bytes([name[2], name[3]]) as usize;
        let storage_off = u16::from_be_bytes([name[4], name[5]]) as usize;
        let read_mac = |target_id: u16| -> Option<&str> {
            for i in 0..count {
                let rec = 6 + i * 12;
                let plat = u16::from_be_bytes([name[rec], name[rec + 1]]);
                let name_id = u16::from_be_bytes([name[rec + 6], name[rec + 7]]);
                let len = u16::from_be_bytes([name[rec + 8], name[rec + 9]]) as usize;
                let off = u16::from_be_bytes([name[rec + 10], name[rec + 11]]) as usize;
                if plat == 1 && name_id == target_id {
                    return std::str::from_utf8(&name[storage_off + off..storage_off + off + len])
                        .ok();
                }
            }
            None
        };
        assert_eq!(read_mac(1), Some("Sample Mono"));
        assert_eq!(read_mac(3), Some("SampleMono-2.0"));
        assert_eq!(read_mac(4), Some("Sample Mono"));
        assert_eq!(read_mac(6), Some("SampleMono-Regular"));

        let mut cx = FontCx::default();
        let font = Font::from_bytes(ttf);
        assert!(
            !cx.collection
                .register_fonts(font.data.clone(), None)
                .is_empty()
        );
        assert!(cx.collection.family_id("Sample Mono").is_some());
    }

    #[test]
    fn supports_char_covers_ascii_and_extended_ui_glyphs() {
        for code in 0x20u8..=0x7E {
            assert!(
                supports_char(char::from(code)),
                "missing ASCII 0x{code:02X}"
            );
        }
        for ch in [
            '\u{00B7}', '\u{00D7}', '\u{2013}', '\u{2014}', '\u{2018}', '\u{2019}', '\u{201C}',
            '\u{201D}', '\u{2022}', '\u{2026}', '\u{2190}', '\u{2191}', '\u{2192}', '\u{2193}',
        ] {
            assert!(
                supports_char(ch),
                "missing UI glyph U+{:04X}",
                u32::from(ch)
            );
        }
        assert!(!supports_char('\n'));
        assert!(!supports_char('\u{1F600}'));
    }

    #[test]
    fn registers_cleanly_in_bevy_font_collection_and_asset_pipeline() {
        let font = Font::from_bytes(build_pixel_ttf(&TEST_META));
        let mut cx = FontCx::default();
        let registered = cx.collection.register_fonts(font.data.clone(), None);
        assert!(!registered.is_empty(), "font must register cleanly");
        assert!(cx.collection.family_id(TEST_META.family_name).is_some());

        let mut app = App::new();
        app.insert_resource(Assets::<Font>::default());
        app.insert_resource(FontCx::default());
        app.add_systems(Update, load_font_assets_into_font_collection);

        let pixel_font = PixelFont::load(
            &mut app.world_mut().resource_mut::<Assets<Font>>(),
            &TEST_META,
        );
        let text_font = pixel_font.text_font(14.0);
        assert_eq!(text_font.font_size, FontSize::Px(14.0));
        assert_eq!(text_font.font_smoothing, FontSmoothing::None);
        app.world_mut().spawn(text_font);
        app.update();

        let alias = app
            .world()
            .resource::<Assets<Font>>()
            .get(&pixel_font.handle())
            .expect("font asset present")
            .alias
            .clone();
        assert!(alias.starts_with("asset_id:"));
        assert!(
            app.world_mut()
                .resource_mut::<FontCx>()
                .collection
                .family_id(TEST_META.family_name)
                .is_some()
        );
    }
}
