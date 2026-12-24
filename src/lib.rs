#![warn(clippy::unwrap_used)]

/// What a query may spend refreshing the index, and then again answering, except
/// that `grep` reads logs for up to [`GREP_BUDGET`] (`docs/cli.md`).
pub const BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// What a page of `grep` may spend reading logs once the index is refreshed.
pub const GREP_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

pub mod adapters;
pub mod archive;
pub mod clone;
mod code_mode;
pub mod counting;
pub mod discovery;
pub mod join_views;
pub mod memory;
pub mod model;
pub mod normalize;
pub mod outcomes;
pub mod output;
pub mod query;
pub mod reads;
pub mod redaction;
pub mod shell;
pub mod source;
pub mod sources;
pub mod sql_timeout;
pub mod store;
