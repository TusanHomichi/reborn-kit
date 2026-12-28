//! Lexer for `kit-expr` source strings.

use crate::error::{CompileError, CompileErrorKind};
use kit_diag::Span;

/// Magnitude of `i64::MIN` (`2^63`), valid only when immediately preceded by
/// unary `-` in the parser.
pub(crate) const I64_MIN_MAG: u64 = (i64::MAX as u64) + 1;

/// Maximum byte length of a single identifier token, parameter name, or host
/// function name.
pub(crate) const MAX_IDENT_BYTES: usize = 128;

/// Reserved expression keywords that cannot be used as parameter or host names.
pub(crate) const KEYWORDS: &[&str] = &["true", "false", "if", "else", "let"];

/// Returns `true` iff `name` is a valid non-keyword expression identifier
/// matching `[a-zA-Z_][a-zA-Z0-9_]*` within [`MAX_IDENT_BYTES`].
pub(crate) fn is_valid_ident(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_IDENT_BYTES {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    !KEYWORDS.contains(&name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokKind {
    Int(u64),
    Str(String),
    Ident(String),
    True,
    False,
    If,
    Else,
    Let,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Tilde,
    Pipe,
    Caret,
    Amp,
    Shl,
    Shr,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) span: Span,
    pub(crate) kind: TokKind,
}

pub(crate) fn lex(src: &str) -> Result<Vec<Token>, CompileError> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comments: `// ...`
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        let start = i;
        let span1 = Span {
            start,
            end: start + 1,
        };
        let span2 = Span {
            start,
            end: (start + 2).min(bytes.len()),
        };

        let next = bytes.get(i + 1).copied();
        match (b, next) {
            (b'(', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::LParen,
                });
                i += 1;
            }
            (b')', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::RParen,
                });
                i += 1;
            }
            (b'{', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::LBrace,
                });
                i += 1;
            }
            (b'}', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::RBrace,
                });
                i += 1;
            }
            (b',', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Comma,
                });
                i += 1;
            }
            (b';', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Semi,
                });
                i += 1;
            }
            (b'+', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Plus,
                });
                i += 1;
            }
            (b'-', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Minus,
                });
                i += 1;
            }
            (b'*', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Star,
                });
                i += 1;
            }
            (b'/', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Slash,
                });
                i += 1;
            }
            (b'%', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Percent,
                });
                i += 1;
            }
            (b'~', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Tilde,
                });
                i += 1;
            }
            (b'^', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Caret,
                });
                i += 1;
            }
            (b'=', Some(b'=')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::EqEq,
                });
                i += 2;
            }
            (b'=', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Eq,
                });
                i += 1;
            }
            (b'!', Some(b'=')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::NotEq,
                });
                i += 2;
            }
            (b'!', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Bang,
                });
                i += 1;
            }
            (b'<', Some(b'=')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::Le,
                });
                i += 2;
            }
            (b'<', Some(b'<')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::Shl,
                });
                i += 2;
            }
            (b'<', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Lt,
                });
                i += 1;
            }
            (b'>', Some(b'=')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::Ge,
                });
                i += 2;
            }
            (b'>', Some(b'>')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::Shr,
                });
                i += 2;
            }
            (b'>', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Gt,
                });
                i += 1;
            }
            (b'&', Some(b'&')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::AndAnd,
                });
                i += 2;
            }
            (b'&', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Amp,
                });
                i += 1;
            }
            (b'|', Some(b'|')) => {
                out.push(Token {
                    span: span2,
                    kind: TokKind::OrOr,
                });
                i += 2;
            }
            (b'|', _) => {
                out.push(Token {
                    span: span1,
                    kind: TokKind::Pipe,
                });
                i += 1;
            }
            (b'"', _) => {
                let (text, end) = lex_string(src, i)?;
                out.push(Token {
                    span: Span { start, end },
                    kind: TokKind::Str(text),
                });
                i = end;
            }
            (b'0'..=b'9', _) => {
                let (val, end) = lex_int(src, i)?;
                out.push(Token {
                    span: Span { start, end },
                    kind: TokKind::Int(val),
                });
                i = end;
            }
            (b'a'..=b'z' | b'A'..=b'Z' | b'_', _) => {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &src[start..i];
                if word.len() > MAX_IDENT_BYTES {
                    return Err(CompileError::new(
                        Span { start, end: i },
                        CompileErrorKind::LimitExceeded {
                            limit: "identifier byte length",
                            found: word.len(),
                            max: MAX_IDENT_BYTES,
                        },
                    ));
                }
                let kind = match word {
                    "true" => TokKind::True,
                    "false" => TokKind::False,
                    "if" => TokKind::If,
                    "else" => TokKind::Else,
                    "let" => TokKind::Let,
                    _ => TokKind::Ident(word.to_owned()),
                };
                out.push(Token {
                    span: Span { start, end: i },
                    kind,
                });
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('?');
                return Err(CompileError::new(
                    Span {
                        start,
                        end: start + ch.len_utf8(),
                    },
                    CompileErrorKind::Lex(format!("unexpected character `{ch}`")),
                ));
            }
        }
    }

    out.push(Token {
        span: Span {
            start: bytes.len(),
            end: bytes.len(),
        },
        kind: TokKind::Eof,
    });
    Ok(out)
}

fn lex_int(src: &str, start: usize) -> Result<(u64, usize), CompileError> {
    let bytes = src.as_bytes();
    if bytes[start] == b'0' && matches!(bytes.get(start + 1), Some(b'x' | b'X')) {
        let mut i = start + 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        let digits: String = src[start + 2..i].chars().filter(|&c| c != '_').collect();
        if digits.is_empty() {
            return Err(CompileError::new(
                Span { start, end: i },
                CompileErrorKind::Lex("empty hex integer literal".to_owned()),
            ));
        }
        let val = u64::from_str_radix(&digits, 16)
            .ok()
            .filter(|&v| v <= I64_MIN_MAG)
            .ok_or_else(|| {
                CompileError::new(
                    Span { start, end: i },
                    CompileErrorKind::Lex(format!(
                        "hex integer `{}` overflows i64",
                        &src[start..i]
                    )),
                )
            })?;
        return Ok((val, i));
    }

    let mut i = start;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        return Err(CompileError::new(
            Span {
                start,
                end: (i + 1).min(bytes.len()),
            },
            CompileErrorKind::Lex(
                "floating-point literals are forbidden; use integer or fixed-point scaling"
                    .to_owned(),
            ),
        ));
    }
    let digits: String = src[start..i].chars().filter(|&c| c != '_').collect();
    let val = digits
        .parse::<u64>()
        .ok()
        .filter(|&v| v <= I64_MIN_MAG)
        .ok_or_else(|| {
            CompileError::new(
                Span { start, end: i },
                CompileErrorKind::Lex(format!("integer `{}` overflows i64", &src[start..i])),
            )
        })?;
    Ok((val, i))
}

fn lex_string(src: &str, start: usize) -> Result<(String, usize), CompileError> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' => return Ok((out, i + 1)),
            b'\\' => {
                let esc_start = i;
                i += 1;
                let Some(ch) = src[i..].chars().next() else {
                    return Err(CompileError::new(
                        Span { start, end: i },
                        CompileErrorKind::Lex("unterminated string escape".to_owned()),
                    ));
                };
                match ch {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    _ => {
                        return Err(CompileError::new(
                            Span {
                                start: esc_start,
                                end: i + ch.len_utf8(),
                            },
                            CompileErrorKind::Lex(format!("unsupported string escape `\\{ch}`")),
                        ));
                    }
                }
                i += ch.len_utf8();
            }
            b'\n' | b'\r' => {
                return Err(CompileError::new(
                    Span { start, end: i },
                    CompileErrorKind::Lex("unterminated string literal".to_owned()),
                ));
            }
            _ => {
                let ch = src[i..].chars().next().expect("valid utf-8 char");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Err(CompileError::new(
        Span {
            start,
            end: bytes.len(),
        },
        CompileErrorKind::Lex("unterminated string literal".to_owned()),
    ))
}
