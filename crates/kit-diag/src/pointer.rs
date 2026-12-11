//! RFC 6901 JSON pointers, held as decoded reference tokens.

use std::fmt;

/// A JSON pointer such as `/items/0/name`, stored as decoded tokens.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct JsonPointer(Vec<String>);

impl JsonPointer {
    /// The empty pointer (the document root).
    #[must_use]
    pub const fn root() -> Self {
        Self(Vec::new())
    }

    /// Builds a pointer from already-decoded tokens.
    #[must_use]
    pub fn from_tokens<I, S>(tokens: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self(tokens.into_iter().map(Into::into).collect())
    }

    /// Parses RFC 6901 text (`""` or `/a/b~1c`). Returns `None` for text that
    /// is not a pointer (missing leading `/`, or a bad `~` escape).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.is_empty() {
            return Some(Self::root());
        }
        let rest = text.strip_prefix('/')?;
        let mut tokens = Vec::new();
        for raw in rest.split('/') {
            let mut token = String::with_capacity(raw.len());
            let mut chars = raw.chars();
            while let Some(c) = chars.next() {
                if c == '~' {
                    match chars.next() {
                        Some('0') => token.push('~'),
                        Some('1') => token.push('/'),
                        _ => return None,
                    }
                } else {
                    token.push(c);
                }
            }
            tokens.push(token);
        }
        Some(Self(tokens))
    }

    /// Decoded tokens from the root.
    #[must_use]
    pub fn tokens(&self) -> &[String] {
        &self.0
    }

    /// Whether this is the root pointer.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// This pointer extended by one token.
    #[must_use]
    pub fn child(&self, token: impl Into<String>) -> Self {
        let mut out = self.clone();
        out.0.push(token.into());
        out
    }

    /// This pointer extended by every token of `tail`.
    #[must_use]
    pub fn join(&self, tail: &Self) -> Self {
        let mut out = self.clone();
        out.0.extend(tail.0.iter().cloned());
        out
    }

    /// Whether `self` equals `other` or lies inside it.
    #[must_use]
    pub fn starts_with(&self, other: &Self) -> bool {
        self.0.len() >= other.0.len() && self.0.iter().zip(&other.0).all(|(a, b)| a == b)
    }

    /// Whether the two pointers overlap (one is a prefix of the other).
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.starts_with(other) || other.starts_with(self)
    }

    /// Whether `self` matches `pattern`, where a pattern token `*` matches any
    /// single token.
    #[must_use]
    pub fn matches_pattern(&self, pattern: &Self) -> bool {
        self.0.len() == pattern.0.len()
            && self
                .0
                .iter()
                .zip(&pattern.0)
                .all(|(token, pat)| pat == "*" || token == pat)
    }
}

impl fmt::Display for JsonPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for token in &self.0 {
            f.write_str("/")?;
            for c in token.chars() {
                match c {
                    '~' => f.write_str("~0")?,
                    '/' => f.write_str("~1")?,
                    other => write!(f, "{other}")?,
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::JsonPointer;

    #[test]
    fn parses_and_renders_escapes() {
        let p = JsonPointer::parse("/a~1b/c~0d/0").expect("valid");
        assert_eq!(p.tokens(), ["a/b", "c~d", "0"]);
        assert_eq!(p.to_string(), "/a~1b/c~0d/0");
        assert!(JsonPointer::parse("a").is_none());
        assert!(JsonPointer::parse("/bad~2").is_none());
        assert!(JsonPointer::parse("").expect("root").is_root());
    }

    #[test]
    fn prefix_and_pattern_matching() {
        let leaf = JsonPointer::parse("/plays/3/name").expect("valid");
        assert!(leaf.starts_with(&JsonPointer::parse("/plays").expect("valid")));
        assert!(leaf.matches_pattern(&JsonPointer::parse("/plays/*/name").expect("valid")));
        assert!(!leaf.matches_pattern(&JsonPointer::parse("/plays/*").expect("valid")));
    }
}
