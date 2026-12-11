//! The cartridge game's two authoring shorthands.
//!
//! - [`DialogueCodec`] (`replace`, `lines`, `keep_face`) rewrites a
//!   line's control-coded `parts`, its `screens` and its plain `text`
//!   together, so an author never edits three views of one string.
//! - [`PaletteCodec`] (`palette: {"maps/x.png": "live" | "baked"}`) adds or
//!   removes a map's image redirect to its palette-index image, refusing a
//!   redirect to an index image older than the art it indexes.

use kit_pack::codec::{CodecCx, CodecError, ShorthandCodec};
use kit_pack::source::RelPath;
use serde_json::{Map, Value, json};
use std::fmt;

/// Why a dialogue shorthand cannot apply.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DialogueError {
    /// `replace` and `lines` together.
    BothShorthands,
    /// `replace` is not a list of `[old, new]` string pairs.
    ReplaceShape {
        /// The offending pair, if one.
        index: Option<usize>,
    },
    /// A `replace` pair with an empty `old`.
    EmptyOld {
        /// Pair index.
        index: usize,
    },
    /// A `replace` pair whose `old` occurs in no part.
    NoMatch {
        /// Pair index.
        index: usize,
        /// The missing text.
        old: String,
    },
    /// `lines` is not a non-empty list of strings or of non-empty screens.
    LinesShape,
    /// `keep_face` without `lines`, or not a boolean.
    KeepFace,
}

impl fmt::Display for DialogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for DialogueError {}

/// `replace` / `lines` / `keep_face` over dialogue rows.
#[derive(Debug, Clone, Copy)]
pub struct DialogueCodec;

fn part_texts(entry: &Value) -> Vec<Option<&str>> {
    entry["parts"].as_array().map_or_else(Vec::new, |s| {
        s.iter().map(|seg| seg["text"].as_str()).collect()
    })
}

fn replace_pairs(value: &Value) -> Result<Vec<(String, String)>, DialogueError> {
    let pairs = value
        .as_array()
        .ok_or(DialogueError::ReplaceShape { index: None })?;
    pairs
        .iter()
        .enumerate()
        .map(|(index, pair)| match pair.as_array().map(Vec::as_slice) {
            Some([Value::String(old), Value::String(_)]) if old.is_empty() => {
                Err(DialogueError::EmptyOld { index })
            }
            Some([Value::String(old), Value::String(new)]) => Ok((old.clone(), new.clone())),
            _ => Err(DialogueError::ReplaceShape { index: Some(index) }),
        })
        .collect()
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()
        .filter(|a| !a.is_empty())?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn screens(value: &Value) -> Result<Vec<Vec<String>>, DialogueError> {
    if let Some(one) = strings(value) {
        return Ok(vec![one]);
    }
    value
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or(DialogueError::LinesShape)?
        .iter()
        .map(|page| strings(page).ok_or(DialogueError::LinesShape))
        .collect()
}

fn apply_replace(entry: &mut Value, pairs: &[(String, String)]) -> Result<(), DialogueError> {
    for (index, (old, new)) in pairs.iter().enumerate() {
        let mut matched = false;
        for seg in entry["parts"].as_array_mut().into_iter().flatten() {
            if let Some(text) = seg["text"].as_str().filter(|t| t.contains(old.as_str())) {
                seg["text"] = Value::String(text.replace(old.as_str(), new));
                matched = true;
            }
        }
        if !matched {
            return Err(DialogueError::NoMatch {
                index,
                old: old.clone(),
            });
        }
        for page in entry["screens"].as_array_mut().into_iter().flatten() {
            for line in page["lines"].as_array_mut().into_iter().flatten() {
                if let Some(s) = line.as_str().filter(|s| s.contains(old.as_str())) {
                    *line = Value::String(s.replace(old.as_str(), new));
                }
            }
        }
        if let Some(text) = entry["text"].as_str() {
            entry["text"] = Value::String(text.replace(old.as_str(), new));
        }
    }
    Ok(())
}

fn apply_lines(entry: &mut Value, page_lines: &[Vec<String>], keep_face: bool) {
    let face = entry["parts"]
        .as_array()
        .and_then(|s| s.first())
        .filter(|seg| keep_face && seg["op"] == "face")
        .cloned();
    let mut parts: Vec<Value> = face.into_iter().collect();
    let mut out_pages = Vec::new();
    let mut flat = Vec::new();
    for (p, page) in page_lines.iter().enumerate() {
        if p > 0 {
            parts.push(json!({"op": "pause"}));
        }
        for (l, line) in page.iter().enumerate() {
            if l > 0 {
                parts.push(json!({"op": "break"}));
            }
            parts.push(json!({ "text": line }));
            flat.push(line.as_str());
        }
        let end = if p + 1 < page_lines.len() {
            "wait"
        } else {
            "end"
        };
        out_pages.push(json!({ "lines": page, "end": end }));
    }
    entry["parts"] = Value::Array(parts);
    entry["screens"] = Value::Array(out_pages);
    entry["text"] = Value::String(flat.join("\n"));
}

/// The shortest differing middle of `old` -> `new`, if it is non-empty.
fn narrowest(old: &str, new: &str) -> Option<(String, String)> {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let o = &old[prefix..old.len() - suffix];
    (!o.is_empty()).then(|| (o.to_owned(), new[prefix..new.len() - suffix].to_owned()))
}

impl ShorthandCodec for DialogueCodec {
    fn name(&self) -> &'static str {
        "dialogue"
    }

    fn keys(&self) -> &'static [&'static str] {
        &["replace", "lines", "keep_face"]
    }

    fn writes(&self) -> &'static [&'static str] {
        &["text", "parts", "screens"]
    }

    fn expand(
        &self,
        _cx: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let mut entry = base.clone();
        match (shorthand.get("replace"), shorthand.get("lines")) {
            (Some(_), Some(_)) => return Err(Box::new(DialogueError::BothShorthands)),
            (Some(r), None) => {
                if shorthand.contains_key("keep_face") {
                    return Err(Box::new(DialogueError::KeepFace));
                }
                apply_replace(&mut entry, &replace_pairs(r)?)?;
            }
            (None, Some(l)) => {
                let keep = match shorthand.get("keep_face") {
                    None => true,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(Box::new(DialogueError::KeepFace)),
                };
                apply_lines(&mut entry, &screens(l)?, keep);
            }
            (None, None) => return Err(Box::new(DialogueError::KeepFace)),
        }
        Ok(entry)
    }

    fn encode(&self, cx: &CodecCx<'_>, base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        let (b, e) = (base.as_object()?, edited.as_object()?);
        let same_outside = b
            .keys()
            .chain(e.keys())
            .all(|k| self.writes().contains(&k.as_str()) || b.get(k) == e.get(k));
        if !same_outside || base == edited {
            return None;
        }
        let mut candidates = Vec::new();
        let (bt, et) = (part_texts(base), part_texts(edited));
        let changed: Vec<usize> = (0..bt.len().max(et.len()))
            .filter(|&i| bt.get(i) != et.get(i))
            .collect();
        if bt.len() == et.len()
            && let [i] = changed.as_slice()
            && let (Some(Some(old)), Some(Some(new))) = (bt.get(*i), et.get(*i))
        {
            if let Some((o, n)) = narrowest(old, new) {
                candidates.push(json!({ "replace": [[o, n]] }));
            }
            candidates.push(json!({ "replace": [[old, new]] }));
        }
        if let Some(edited_pages) = edited["screens"].as_array() {
            let page_lines: Vec<Value> = edited_pages.iter().map(|p| p["lines"].clone()).collect();
            let lines = match page_lines.as_slice() {
                [one] => one.clone(),
                _ => Value::Array(page_lines),
            };
            candidates.push(json!({ "lines": lines }));
            candidates.push(json!({ "lines": lines, "keep_face": false }));
        }
        candidates
            .into_iter()
            .filter_map(|c| c.as_object().cloned())
            .find(|c| self.expand(cx, base, c).is_ok_and(|v| v == *edited))
    }
}

/// Why a palette shorthand cannot apply.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PaletteError {
    /// `palette` is not an object.
    Shape,
    /// The key is not a map image (`maps/<name>.png`).
    NotMapArt {
        /// The key.
        image: String,
    },
    /// A mode other than `live` or `baked`.
    UnknownMode {
        /// The image.
        image: String,
    },
    /// `live` without any pack supplying the index image.
    MissingIndex {
        /// The index image path.
        index: String,
    },
    /// `live` where a later pack replaced the art than supplied its index.
    StaleIndex {
        /// The image.
        image: String,
        /// Its index image.
        index: String,
    },
}

impl fmt::Display for PaletteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PaletteError {}

/// `palette` over a map document's root.
#[derive(Debug, Clone, Copy)]
pub struct PaletteCodec;

/// The palette-index image for map art `maps/<name>.png`.
#[must_use]
pub fn index_image(image: &str) -> Option<String> {
    let stem = image.strip_prefix("maps/")?.strip_suffix(".png")?;
    (!stem.is_empty() && !stem.contains('/')).then(|| format!("maps/{stem}.index.png"))
}

impl ShorthandCodec for PaletteCodec {
    fn name(&self) -> &'static str {
        "palette"
    }

    fn keys(&self) -> &'static [&'static str] {
        &["palette"]
    }

    fn writes(&self) -> &'static [&'static str] {
        &["art_redirects"]
    }

    fn expand(
        &self,
        cx: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let modes = shorthand
            .get("palette")
            .and_then(Value::as_object)
            .ok_or(PaletteError::Shape)?;
        let mut record = base.clone();
        let mut redirects = record["art_redirects"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let layer = |p: &str| {
            RelPath::parse(p)
                .ok()
                .and_then(|p| cx.assets.get(&p).copied())
        };
        for (image, mode) in modes {
            let index = index_image(image).ok_or_else(|| PaletteError::NotMapArt {
                image: image.clone(),
            })?;
            match mode.as_str() {
                Some("baked") => {
                    redirects.remove(image);
                }
                Some("live") => {
                    let index_layer = layer(&index).ok_or_else(|| PaletteError::MissingIndex {
                        index: index.clone(),
                    })?;
                    if layer(image).is_some_and(|art| art > index_layer) {
                        return Err(Box::new(PaletteError::StaleIndex {
                            image: image.clone(),
                            index,
                        }));
                    }
                    redirects.insert(image.clone(), Value::String(index));
                }
                _ => {
                    return Err(Box::new(PaletteError::UnknownMode {
                        image: image.clone(),
                    }));
                }
            }
        }
        record["art_redirects"] = Value::Object(redirects);
        Ok(record)
    }

    fn encode(&self, cx: &CodecCx<'_>, base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        let (b, e) = (base.as_object()?, edited.as_object()?);
        if b.keys()
            .chain(e.keys())
            .any(|k| k != "art_redirects" && b.get(k) != e.get(k))
        {
            return None;
        }
        let empty = Map::new();
        let redirects = |m: &'_ Map<String, Value>| {
            m.get("art_redirects")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_else(|| empty.clone())
        };
        let (before, after) = (redirects(b), redirects(e));
        let mut palette = Map::new();
        for image in before.keys().chain(after.keys()) {
            match (before.get(image), after.get(image)) {
                (x, y) if x == y => {}
                (_, None) => {
                    palette.insert(image.clone(), json!("baked"));
                }
                (_, Some(Value::String(to)))
                    if index_image(image).as_deref() == Some(to.as_str()) =>
                {
                    palette.insert(image.clone(), json!("live"));
                }
                _ => return None,
            }
        }
        let shorthand = Map::from_iter([("palette".to_owned(), Value::Object(palette))]);
        self.expand(cx, base, &shorthand)
            .ok()
            .filter(|v| v == edited)
            .map(|_| shorthand)
    }
}
