//! The file tree engine behind Tern's Files pane, free of any UI.
//!
//! - [`sort`]: the one order of a folder's entries (folders first, then a
//!   case-folded natural compare), shared by Files and the pickers.
//! - [`kind`]: what an entry is for its icon ([`kind::FileKind::of`]).
//! - [`status`]: a path's git state and how folders aggregate it.
//! - [`listing`]: one folder's entries in a compact, sorted form, read without
//!   a `stat` per entry.
//! - [`model`]: the arena [`model::Tree`] listings merge into (entries keep
//!   their [`model::NodeIx`] across refreshes) and its incremental flattening
//!   into visible rows ([`model::Flat`]).
//! - [`matcher`] and [`index`]: the filter's path index and its fuzzy,
//!   path-aware matcher.
//! - [`search`]: project search, the lines of the files under a root that hold
//!   a piece of text.
//! - [`ops`]: file operations and the records that undo them.
//! - [`proto`]: the requests and events a front end and the engine exchange,
//!   locally or over a daemon's wire.
//! - [`worker`]: the engine's threads for one window or one daemon client:
//!   listings, the watcher, git status, the index and operations.
//! - [`watch`]: the platform's tree watch, and which changes in `.git` move
//!   `git status` (Tern's repository watches share both).
//!
//! On wasm32 (the web client, where every tree is remote) only the model,
//! the sort, the matcher, the protocol and search results build.

mod i18n;
#[cfg(native)]
pub mod index;
pub mod kind;
pub mod listing;
#[cfg(native)]
pub mod locate;
pub mod matcher;
pub mod model;
pub mod ops;
mod pb;
pub mod proto;
pub mod search;
pub mod sort;
pub mod status;
pub mod symbols;
#[cfg(native)]
pub mod watch;
#[cfg(native)]
pub mod worker;
