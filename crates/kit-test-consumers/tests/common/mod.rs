//! Fixture helpers shared by the consumer tests.
#![allow(dead_code)]

use kit_diag::SourceMap;
use kit_pack::compose::DocWire;
use kit_pack::discovery::{OpenPack, open_pack};
use kit_pack::manifest::GameExt;
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::source::MemorySource;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

/// A `mod.json` with the required fields plus `extra`.
pub fn manifest(id: &str, kind: &str, extra: &Value) -> Vec<u8> {
    let mut m = json!({
        "schema_version": 1, "id": id, "name": id, "version": "1.0.0", "kind": kind
    });
    if let (Value::Object(m), Value::Object(e)) = (&mut m, extra) {
        m.extend(e.clone());
    }
    serde_json::to_vec_pretty(&m).expect("manifest")
}

/// An overlay with `files` (path, text).
pub fn overlay(id: &str, extra: &Value, files: &[(&str, &str)]) -> MemorySource {
    let mut src = MemorySource::new(id).with("mod.json", manifest(id, "overlay", extra));
    for (path, body) in files {
        src.insert(path, body.as_bytes().to_vec());
    }
    src
}

/// Opens a fixture pack.
pub fn open<Ext: GameExt>(src: MemorySource, sources: &mut SourceMap) -> OpenPack<Ext> {
    open_pack(Arc::new(src), sources).expect("pack opens")
}

/// The one-file wire value of a document.
pub fn file_value(w: Option<DocWire>) -> Value {
    match w {
        Some(DocWire::File(v)) => v,
        other => panic!("one-file document expected, got {other:?}"),
    }
}

/// How many times `label/path` was parsed.
pub fn parses(sources: &SourceMap, label: &str, path: &str) -> usize {
    sources
        .parse_counts()
        .get(&(label.to_owned(), path.to_owned()))
        .copied()
        .unwrap_or(0)
}

/// The single error kind of a report.
pub fn only(report: &Report) -> &KitPackErrorKind {
    match report.errors.as_slice() {
        [one] => &one.kind,
        _ => panic!("one error expected, got {}", report.errors.len()),
    }
}

/// Writes `files` under `dir`.
pub fn write_dir(dir: &Path, files: &[(&str, &[u8])]) {
    for (path, bytes) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    }
}
