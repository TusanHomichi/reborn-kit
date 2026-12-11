//! Every file the kit has read, addressable by [`FileId`], with parse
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
    /// File text (empty when it was not UTF-8).
    pub text: String,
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

    /// Registers `bytes` as `source_label`/`path` and parses them as JSON.
    ///
    /// The file is registered even when it fails, so the error's span can
    /// still be rendered against its text.
    ///
    /// # Errors
    ///
    /// [`SyntaxErrorKind::NotUtf8`] for bytes that are not UTF-8, otherwise
    /// the parser's [`SyntaxError`].
    pub fn parse(
        &mut self,
        source_label: &str,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<(FileId, JsonNode), (FileId, SyntaxError)> {
        *self
            .parse_counts
            .entry((source_label.to_owned(), path.to_owned()))
            .or_default() += 1;
        let file = FileId(u32::try_from(self.files.len()).unwrap_or(u32::MAX - 1));
        let text = String::from_utf8(bytes);
        let utf8_ok = text.is_ok();
        self.files.push(SourceFile {
            source_label: source_label.to_owned(),
            path: path.to_owned(),
            text: text.unwrap_or_default(),
        });
        if !utf8_ok {
            return Err((
                file,
                SyntaxError {
                    kind: SyntaxErrorKind::NotUtf8,
                    span: Span::default(),
                },
            ));
        }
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
}
