//! Public navigation and ownership of parsed source locations.
use kit_diag::{FileId, JsonPointer, SourceMap, decode, parse};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

#[test]
fn released_sources_keep_their_identity_and_other_sources_keep_their_text() {
    let mut sources = SourceMap::new();
    assert!(sources.is_empty());
    let (id, value) = sources.parse("base", "a.json", b"42".to_vec()).unwrap();
    let (other, _) = sources.parse("patch", "a.json", b"24".to_vec()).unwrap();
    assert!(!sources.is_empty());
    assert!(FileId::SYNTHETIC.is_synthetic());
    assert!(!id.is_synthetic());
    assert_eq!(value.origin.file, id);
    assert_eq!(sources.file(id).unwrap().text, "42");

    sources.release_text(id);
    let released = sources.file(id).unwrap();
    assert_eq!(released.source_label, "base");
    assert_eq!(released.path, "a.json");
    assert!(released.text.is_empty());
    assert_eq!(sources.file(other).unwrap().text, "24");
    assert_eq!(sources.len(), 2);
}

#[test]
fn pointer_relationships_compare_escaped_tokens_and_distinguish_siblings() {
    let parent = JsonPointer::root().child("a/b");
    let child = parent.join(&JsonPointer::parse("/1/~0").unwrap());
    assert_eq!(child.to_string(), "/a~1b/1/~0");
    assert!(child.starts_with(&parent));
    assert!(!parent.starts_with(&child));
    assert!(parent.overlaps(&child));
    assert!(child.overlaps(&parent));
    assert!(child.overlaps(&child));
    let sibling = parent.child("10");
    assert!(!child.starts_with(&sibling));
    assert!(!sibling.overlaps(&child));
    assert!(!child.overlaps(&sibling));
}

#[test]
fn pointer_lookup_and_nearest_ancestor_agree_across_an_array_boundary() {
    let root = parse(
        FileId::SYNTHETIC,
        r#"{"other":null,"a/b":[false,{"~":"found"}]}"#,
    )
    .unwrap();
    assert!(root.as_array().is_none());
    let parent = root.get("a/b").unwrap();
    assert_eq!(parent.kind_name(), "array");
    let items = parent.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].kind_name(), "boolean");

    let path = JsonPointer::parse("/a~1b/1/~0").unwrap();
    let value = root.pointer(&path).unwrap();
    assert_eq!(value.as_str(), Some("found"));
    assert_eq!(root.locate(&path), (value, 3));
    for (suffix, ancestor, depth) in [
        ("1/missing", &items[1], 2),
        ("0/missing", &items[0], 2),
        ("2", parent, 1),
        ("not-an-index", parent, 1),
    ] {
        let missing = JsonPointer::parse(&format!("/a~1b/{suffix}")).unwrap();
        assert!(root.pointer(&missing).is_none());
        assert_eq!(root.locate(&missing), (ancestor, depth));
    }
}

// Inspect remaining lengths directly through serde. A Vec or map can
// deserialize the same values even when it receives a wrong size hint.
struct Hints(Vec<Option<usize>>);

impl<'de> Deserialize<'de> for Hints {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Measure;
        impl<'de> Visitor<'de> for Measure {
            type Value = Hints;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array or object of bytes")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Hints, A::Error> {
                let mut hints = vec![seq.size_hint()];
                while seq.next_element::<u8>()?.is_some() {
                    hints.push(seq.size_hint());
                }
                Ok(Hints(hints))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Hints, A::Error> {
                let mut hints = vec![map.size_hint()];
                while map.next_entry::<String, u8>()?.is_some() {
                    hints.push(map.size_hint());
                }
                Ok(Hints(hints))
            }
        }
        deserializer.deserialize_any(Measure)
    }
}

#[test]
fn serde_size_hints_count_remaining_items_in_each_container() {
    for input in ["[1,2]", r#"{"a":1,"b":2}"#] {
        let value = parse(FileId::SYNTHETIC, input).unwrap();
        assert_eq!(
            decode::<Hints>(&value).unwrap().0,
            [Some(2), Some(1), Some(0)]
        );
    }
}
