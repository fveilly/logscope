//! Investigation services shared by the CLI and MCP adapters: opening an indexed snapshot,
//! queries, statistics, evidence and display items. No adapter re-implements this logic.

pub mod activity;
pub mod compare;
pub mod correlate;
pub mod display;
pub mod evidence;
pub mod merge;
pub mod open;
pub mod overview;
pub mod patterns;
pub mod query;
pub mod rank;
pub mod raw;
pub mod relevance;
pub mod timeline;
pub mod views;

pub use open::{OpenOptions, OpenedIndex, open_index};
pub use query::{QuerySpec, SearchOutcome, search};
