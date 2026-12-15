//! Every registered file, addressable by [`FileId`], with parse
//! counting so tests can prove each file is parsed exactly once.

use crate::json::{FileId, JsonNode, Span};
use crate::parse::{SyntaxError, SyntaxErrorKind, parse};
use std::collections::BTreeMap;

/// One registered file.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Label of the source it came from (a directory, an archive, a fixture).
    pub source_label: String,
    /// Path inside that source.
    pub path: String,
    /// File text, or the valid prefix up to the first encoding error.
    /// Empty for path-only entries and after releasing the text.
    pub text: String,
}

/// The UTF-8 byte-order mark some editors write at the start of a file.
pub const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// `bytes` without one leading [`UTF8_BOM`]: the one place every reader of
/// a JSON file drops it.
#[must_use]
pub fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes)
}

/// Registered files and how often each was parsed.
#[derive(Debug, Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
    parse_counts: BTreeMap<(String, String), usize>,
}

impl SourceMap {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Identify a file by name alone. An error in the layout can point
    /// to the offending path without reading it or counting a JSON parse.
    #[must_use]
    pub fn register_path(&mut self, source_label: &str, path: &str) -> FileId {
        self.register(source_label, path, String::new())
    }

    fn register(&mut self, source_label: &str, path: &str, text: String) -> FileId {
        let file = FileId(u32::try_from(self.files.len()).unwrap_or(u32::MAX - 1));
        self.files.push(SourceFile {
            source_label: source_label.to_owned(),
            path: path.to_owned(),
            text,
        });
        file
    }

    /// Registers `bytes` as `source_label`/`path` and parses them as JSON.
    ///
    /// One leading byte-order mark is dropped before the text is kept, so
    /// spans, lines and columns count from the first character an editor
    /// shows. The file is registered even when it fails, so the error's span
    /// can still be rendered against its text.
    ///
    /// # Errors
    ///
    /// [`SyntaxErrorKind::NotUtf8`] for bytes that are not UTF-8, otherwise
    /// the parser's [`SyntaxError`]. An encoding error has a zero-width span
    /// at the first invalid byte, immediately after the retained prefix.
    pub fn parse(
        &mut self,
        source_label: &str,
        path: &str,
        mut bytes: Vec<u8>,
    ) -> Result<(FileId, JsonNode), (FileId, SyntaxError)> {
        let mark = bytes.len() - strip_bom(&bytes).len();
        bytes.drain(..mark);
        *self
            .parse_counts
            .entry((source_label.to_owned(), path.to_owned()))
            .or_default() += 1;
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => {
                let end = error.utf8_error().valid_up_to();
                let prefix = std::str::from_utf8(&error.as_bytes()[..end])
                    .expect("valid_up_to delimits a complete UTF-8 prefix");
                let file = self.register(source_label, path, prefix.to_owned());
                return Err((
                    file,
                    SyntaxError {
                        kind: SyntaxErrorKind::NotUtf8,
                        span: Span::new(end, end),
                    },
                ));
            }
        };
        let file = self.register(source_label, path, text);
        let index = file.0 as usize;
        parse(file, &self.files[index].text)
            .map(|node| (file, node))
            .map_err(|e| (file, e))
    }

    /// Drops the text of `file` (its label and path stay, so locations
    /// still name it). For large files whose spans are no longer needed.
    pub fn release_text(&mut self, file: FileId) {
        if let Some(f) = self.files.get_mut(file.0 as usize) {
            f.text = String::new();
        }
    }

    /// The file behind `id`.
    #[must_use]
    pub fn file(&self, id: FileId) -> Option<&SourceFile> {
        self.files.get(id.0 as usize)
    }

    /// How many times each `(source label, path)` was parsed.
    #[must_use]
    pub fn parse_counts(&self) -> &BTreeMap<(String, String), usize> {
        &self.parse_counts
    }

    /// Number of registered files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether no file was registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_only_registration_preserves_file_identity_without_a_parse() {
        let mut map = SourceMap::new();
        let path = map.register_path("first", "item");
        let (parsed, _) = map.parse("second", "item", b"42".to_vec()).unwrap();
        assert_ne!(path, parsed);
        let file = map.file(path).unwrap();
        assert_eq!(file.path, "item");
        assert_eq!(file.source_label, "first");
        assert!(file.text.is_empty());
        assert_eq!(map.file(parsed).unwrap().text, "42");
        assert_eq!(map.parse_counts().len(), 1);
        assert_eq!(map.parse_counts()[&("second".into(), "item".into())], 1);
    }

    #[test]
    fn counts_parses_and_keeps_failed_files() {
        let mut map = SourceMap::new();
        assert!(map.parse("mem", "a.json", b"{}".to_vec()).is_ok());
        let (file, err) = map
            .parse("mem", "b.json", b"[".to_vec())
            .expect_err("syntax");
        assert_eq!(err.kind, SyntaxErrorKind::UnexpectedEnd);
        assert_eq!(map.file(file).map(|f| f.text.as_str()), Some("["));
        let (_, err) = map
            .parse("mem", "c.json", vec![0xff, 0xfe])
            .expect_err("utf-8");
        assert_eq!(err.kind, SyntaxErrorKind::NotUtf8);
        assert!(map.parse_counts().values().all(|&n| n == 1));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn one_byte_order_mark_is_dropped_and_positions_count_without_it() {
        let mut map = SourceMap::new();
        let (file, node) = map
            .parse("mem", "a.json", b"\xEF\xBB\xBF{\"a\": 1}".to_vec())
            .expect("parses");
        assert_eq!(map.file(file).map(|f| f.text.as_str()), Some("{\"a\": 1}"));
        assert_eq!(node.origin.span.start, 0);

        let (file, err) = map
            .parse("mem", "b.json", b"\xEF\xBB\xBF{\"a\": @}".to_vec())
            .expect_err("syntax");
        let text = &map.file(file).expect("registered").text;
        assert_eq!(crate::line_col(text, err.span.start), (1, 7));

        let (_, err) = map
            .parse("mem", "c.json", b"\xEF\xBB\xBF\xEF\xBB\xBF{}".to_vec())
            .expect_err("only one mark is dropped");
        assert_eq!(err.span.start, 0);
    }
}
