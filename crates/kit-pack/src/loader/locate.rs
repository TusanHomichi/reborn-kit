//! Spelling a composed-document path in one of the files it came from.
//!
//! Post-merge findings (a dangling reference), conflicts and engine
//! errors name a path in the composed document, but an author fixes a
//! file. The same record is spelled differently in each: by position in a
//! dense base array, by key fields in an id-keyed base array, by name (or
//! under `$add`, or inside a `$replace`, or as an element of `$delete`) in
//! a patch. The walk follows the document's types so each step uses the
//! encoding of the table it is in.

use crate::error::{PatchError, Seg};
use crate::key::Key;
use crate::num::{FloatPolicy, FloatWidth};
use crate::report::{KitPackError, KitPackErrorKind, locate, pointer_of};
use crate::ty::{Encoding, TableSpec, Ty};
use kit_diag::{FileId, JsonPointer, SourceMap};
use serde_json::Value;

/// Where `file` (a base file, or a patch, of a document whose root type is
/// `root`) spells all of `path`; `None` when the file does not hold it.
pub(crate) fn spell(root: &Ty, path: &[Seg], file: &Value) -> Option<JsonPointer> {
    let mut ty = root;
    let mut value = file;
    let mut pointer = JsonPointer::root();
    // The directive the previous step entered, which spells the next key.
    let mut within = None;
    for seg in path {
        match seg {
            Seg::Doc(_) | Seg::File(_) => continue,
            Seg::Directive(d) => {
                value = value.get(*d)?;
                pointer = pointer.child(*d);
                within = Some(*d);
                continue;
            }
            _ => {}
        }
        if let (None, Some(inner)) = (within, value.get("$replace")) {
            pointer = pointer.child("$replace");
            value = inner;
        }
        while let Ty::Nullable(inner) = ty {
            ty = inner;
        }
        let (next_ty, tokens) = match (seg, ty) {
            (Seg::Field(f), Ty::Struct(s)) => (&s.fields.get(f)?.ty, vec![f.clone()]),
            (Seg::Field(f), Ty::Union(u)) => (&u.field(f)?.ty, vec![f.clone()]),
            (Seg::Key(k), Ty::Table(t)) => (t.row_ty(k)?, record(t, k, value, within.take())?),
            (Seg::Index(i), Ty::List { item, .. }) => (&**item, vec![i.to_string()]),
            _ => return None,
        };
        for token in tokens {
            value = match value {
                Value::Object(map) => map.get(&token)?,
                Value::Array(items) => items.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
            pointer = pointer.child(token);
        }
        ty = next_ty;
    }
    Some(pointer)
}

/// Where a patch or base file spells an engine error at `path`: the
/// type-aware spelling when the file holds all of it, else the plain
/// pointer (which [`crate::report::locate`] resolves to the nearest token
/// the file does write).
pub(crate) fn pointer_in(root: &Ty, path: &[Seg], file: &Value) -> JsonPointer {
    spell(root, path, file).unwrap_or_else(|| pointer_of(path))
}

/// An engine error found in patch `file` (parsed as `value`) of a document
/// whose root type is `root`, located where the file spells it.
pub(crate) fn patch_error(
    sources: &SourceMap,
    root: &Ty,
    file: FileId,
    value: &Value,
    error: &PatchError,
) -> KitPackError {
    let pointer = pointer_in(root, &error.path, value);
    KitPackError::new(
        KitPackErrorKind::Patch(error.kind.clone()),
        Some(locate(sources, file, pointer)),
    )
}

/// The position of `key` among the elements of a `$delete` list, each
/// read with the table's key grammar.
fn deleted_at(table: &TableSpec, key: &Key, list: &Value) -> Option<usize> {
    let lenient = FloatPolicy::Allow {
        width: FloatWidth::F64,
    };
    list.as_array()?
        .iter()
        .position(|v| table.key.parse_value(v, lenient).ok().as_ref() == Some(key))
}

/// The tokens leading from a table value to record `key`; `within` is a
/// directive the path already entered (`value` is then its content).
fn record(
    table: &TableSpec,
    key: &Key,
    value: &Value,
    within: Option<&str>,
) -> Option<Vec<String>> {
    match within {
        Some("$delete") => return Some(vec![deleted_at(table, key, value)?.to_string()]),
        Some(_) => {
            let name = key.name();
            value.get(&name)?;
            return Some(vec![name]);
        }
        None => {}
    }
    match value {
        Value::Object(map) => {
            let name = key.name();
            if map.contains_key(&name) {
                Some(vec![name])
            } else if map.get("$add").and_then(|a| a.get(&name)).is_some() {
                Some(vec!["$add".to_owned(), name])
            } else {
                let at = deleted_at(table, key, map.get("$delete")?)?;
                Some(vec!["$delete".to_owned(), at.to_string()])
            }
        }
        Value::Array(rows) => {
            let Encoding::KeyedArray { key_fields, .. } = &table.encoding else {
                return None;
            };
            let at = if key_fields.is_empty() {
                usize::try_from(key.as_int()?).ok()?
            } else {
                rows.iter().position(|row| {
                    key_fields
                        .iter()
                        .zip(&key.0)
                        .all(|(field, atom)| row.get(field) == Some(&atom.to_json()))
                })?
            };
            rows.get(at)?;
            Some(vec![at.to_string()])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::KeyTy;
    use crate::ty::{FieldDef, StructTy, UnionTy};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn item() -> Ty {
        Ty::Ref {
            table: "items".into(),
            key: KeyTy::int(3),
        }
    }

    /// `{reward: gift{item} | gold{amount}, gifts: [item]}`.
    fn quest() -> Ty {
        let variant = |field, ty| StructTy::of(vec![(field, FieldDef::req(ty))]);
        let reward = UnionTy {
            kind_field: "kind".into(),
            variants: BTreeMap::from([
                ("gift".into(), variant("item", item())),
                ("gold".into(), variant("amount", Ty::Bool)),
            ]),
        };
        Ty::Struct(StructTy::of(vec![
            ("reward", FieldDef::req(Ty::Union(reward))),
            (
                "gifts",
                FieldDef::req(Ty::List {
                    item: Box::new(item()),
                    max_items: 4,
                }),
            ),
        ]))
    }

    fn spelled(path: &[Seg], file: &Value) -> Option<String> {
        spell(&quest(), path, file).map(|p| p.to_string())
    }

    #[test]
    fn union_fields_and_list_items_are_spelled_through_their_types() {
        let doc = Seg::Doc("quest".into());
        let field = |f: &str| Seg::Field(f.into());
        let reward = [doc.clone(), field("reward"), field("item")];
        let file = json!({"reward": {"kind": "gift", "item": 7}});
        assert_eq!(spelled(&reward, &file).as_deref(), Some("/reward/item"));
        let patch = json!({"reward": {"$replace": {"kind": "gift", "item": 7}}});
        assert_eq!(
            spelled(&reward, &patch).as_deref(),
            Some("/reward/$replace/item")
        );
        let gift = [doc, field("gifts"), Seg::Index(1)];
        assert_eq!(
            spelled(&gift, &json!({"gifts": [1, 9]})).as_deref(),
            Some("/gifts/1")
        );
        assert_eq!(spelled(&gift, &json!({"gifts": [1]})), None);
        assert_eq!(spelled(&gift, &json!({"reward": {}})), None);
    }
}
