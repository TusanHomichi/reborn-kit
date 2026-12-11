//! Some editors start a file with a UTF-8 byte-order mark. Pack files with
//! one load as if it were absent, and errors in them are located at the
//! line and column an editor shows.

mod support;

use kit_diag::SourceMap;
use kit_pack::loader::{Content, LoadOptions, load};
use kit_pack::report::Report;
use kit_pack::source::MemorySource;
use serde_json::json;
use support::*;

const BOM: &str = "\u{feff}";

fn loaded(root: MemorySource, overlays: Vec<MemorySource>) -> (Result<Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root, &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(
        &content_spec(),
        &refs,
        &LoadOptions::default(),
        &mut sources,
    );
    (result, sources)
}

#[test]
fn files_with_a_byte_order_mark_load() {
    let mut manifest_bytes = BOM.as_bytes().to_vec();
    manifest_bytes.extend(manifest("base", "base", json!({})));
    let root = root_source().with("mod.json", manifest_bytes).with(
        "data/dialogue/town.json",
        format!(r#"{BOM}{{"hello": {{"speaker": "guard", "text": ["Halt."]}}}}"#),
    );
    let edit = overlay(
        "edit",
        json!({}),
        &[(
            "patches/data/dialogue/town.json",
            &format!(r#"{BOM}{{"hello": {{"speaker": "keeper"}}}}"#),
        )],
    );
    let (result, _) = loaded(root, vec![edit]);
    let content = result.expect("loads");
    let town = content.value("dialogue").expect("composed");
    assert!(format!("{town:?}").contains("keeper"), "{town:?}");
}

#[test]
fn an_error_on_the_first_line_is_located_after_the_mark() {
    for (prefix, label) in [(BOM, "with a mark"), ("", "without one")] {
        let edit = overlay(
            "edit",
            json!({}),
            &[(
                "patches/data/dialogue/town.json",
                &format!(r#"{prefix}{{"hello": {{"speaker": 5}}}}"#),
            )],
        );
        let (result, sources) = loaded(root_source(), vec![edit]);
        let rendered = result.expect_err("wrong type").render(&sources);
        assert!(
            rendered.contains("--> edit/patches/data/dialogue/town.json:1:23"),
            "{label}: {rendered}"
        );
    }
}

#[test]
fn a_syntax_error_on_the_first_line_is_located_after_the_mark() {
    let edit = overlay(
        "edit",
        json!({}),
        &[(
            "patches/data/dialogue/town.json",
            &format!(r#"{BOM}{{"hello": @}}"#),
        )],
    );
    let (result, sources) = loaded(root_source(), vec![edit]);
    let rendered = result.expect_err("not JSON").render(&sources);
    assert!(
        rendered.contains("--> edit/patches/data/dialogue/town.json:1:11"),
        "{rendered}"
    );
}
