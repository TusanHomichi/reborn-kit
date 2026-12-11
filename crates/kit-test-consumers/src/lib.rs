//! Three games of different shapes, written against the kit's public API
//! only, to prove the seams serve each without kit changes. Every table,
//! record, name and value here is invented.
//!
//! - [`cartridge`]: a port of a console game: dense integer tables, a
//!   control-coded dialogue shorthand, lazily loaded maps with a palette
//!   shorthand that checks asset layering, a read-only build manifest, and
//!   settings migrated from two legacy layouts.
//! - [`native`]: a game whose data was authored as JSON from the start:
//!   string ids, a merged dialogue directory, a lazy map family, and
//!   settings migrated from one lenient legacy layout.
//! - [`roster`]: a sports-roster game: slot-typed rows, composite keys,
//!   byte budgets, rating ladders, post-merge references, read-only fields,
//!   a name character set, a bounded nested table, its own load rule, and
//!   a single-file playbook container format.

pub mod cartridge;
pub mod native;
pub mod roster;
