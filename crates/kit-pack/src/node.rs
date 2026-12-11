//! The logical value model every wire encoding decodes into.

use crate::key::{Atom, Key};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A decoded, canonical value.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// `null`, bool, canonical number, or string.
    Prim(Value),
    /// Struct or tagged-union fields (a union keeps its tag as a field).
    Struct(BTreeMap<String, Node>),
    /// Ordered list.
    List(Vec<Node>),
    /// Primitive set.
    Set(BTreeSet<Atom>),
    /// Grid rows of primitive cells.
    Grid(Vec<Vec<Value>>),
    /// Keyed records.
    Table(Table),
    /// Opaque JSON.
    Any(Value),
}

/// Keyed records in one logical form, whatever the wire encoding.
///
/// Order is derived: for stable keyed arrays the base order of surviving
/// base records, then added records by key; otherwise key order. Equality
/// compares records, derived order, and merged-directory homes.
#[derive(Debug, Clone, Default)]
pub struct Table {
    /// Records by key.
    pub rows: BTreeMap<Key, Node>,
    ordered: bool,
    pinned: Vec<Key>,
    added: BTreeSet<Key>,
    homes: BTreeMap<Key, String>,
    files: BTreeSet<String>,
}

impl PartialEq for Table {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
            && self.homes == other.homes
            && self.files == other.files
            && (!self.ordered || self.order().eq(other.order()))
    }
}

impl Table {
    /// An empty table; `ordered` keeps base order (stable keyed arrays).
    #[must_use]
    pub fn new(ordered: bool) -> Self {
        Self {
            ordered,
            ..Self::default()
        }
    }

    /// Inserts a base record at the end of the pinned order.
    pub fn push_base(&mut self, key: Key, row: Node, home: Option<&str>) {
        if self.ordered {
            self.pinned.push(key.clone());
        }
        if let Some(h) = home {
            self.homes.insert(key.clone(), h.to_owned());
            self.files.insert(h.to_owned());
        }
        self.rows.insert(key, row);
    }

    /// Inserts a record added by a patch.
    pub fn insert_added(&mut self, key: Key, row: Node, home: Option<&str>) {
        if self.ordered {
            self.added.insert(key.clone());
        }
        if let Some(h) = home {
            self.homes.insert(key.clone(), h.to_owned());
            self.files.insert(h.to_owned());
        }
        self.rows.insert(key, row);
    }

    /// Removes a record in `O(log n)`: a removed base key stays in the
    /// pinned order and [`Table::order`] skips it.
    pub fn remove(&mut self, key: &Key) -> Option<Node> {
        let row = self.rows.remove(key)?;
        self.added.remove(key);
        self.homes.remove(key);
        Some(row)
    }

    /// Registers a merged-directory file, even if it ends up holding nothing.
    pub fn add_file(&mut self, file: &str) {
        self.files.insert(file.to_owned());
    }

    /// Keys in wire order.
    pub fn order(&self) -> Box<dyn Iterator<Item = &Key> + '_> {
        if self.ordered {
            // A pinned key that was removed, or removed and added back,
            // is not in its base position any more.
            let live = |k: &&Key| self.rows.contains_key(*k) && !self.added.contains(*k);
            Box::new(self.pinned.iter().filter(live).chain(self.added.iter()))
        } else {
            Box::new(self.rows.keys())
        }
    }

    /// The merged-directory file holding `key`.
    #[must_use]
    pub fn home(&self, key: &Key) -> Option<&str> {
        self.homes.get(key).map(String::as_str)
    }

    /// Every merged-directory file.
    #[must_use]
    pub fn files(&self) -> &BTreeSet<String> {
        &self.files
    }

    /// Whether this table keeps a base order.
    #[must_use]
    pub fn is_ordered(&self) -> bool {
        self.ordered
    }
}
