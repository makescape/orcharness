//! `orcharness.grep`: search in a task's worktree, run by the harness on behalf of
//! the kernel (host call `search.grep`, read-only, journaled). Proposed beside
//! the reference schema and validated on 30/10/2026; modelled on Cursor's
//! local regex index (`REA-CURSOR.md`, « Recherche dans le code »).
//!
//! - [`request`], [`reply`]: what the model asks for and gets back, bounded
//! - [`matcher`], [`paths`]: the regex and the file filters, pure
//! - [`read`]: file reads that never leave the worktree
//! - [`scan`]: matching lines of an ordered list of files
//! - [`index`]: phase 2, trigram index of the base commit
//! - [`overlay`]: files changed since that commit (git, or FSEvents)
//! - [`search`]: the search of one worktree, by scan or by index
#![deny(missing_docs)]

pub mod index;
pub mod matcher;
pub mod overlay;
pub mod paths;
pub mod read;
pub mod reply;
pub mod request;
pub mod scan;
pub mod search;

pub use index::{IndexConfig, DEFAULT_MAX_TEXT_BYTES};
pub use reply::{Engine, FileHits, GrepReply, IndexState, Line};
pub use request::{GrepRequest, RequestError};
pub use search::{IndexOptions, SearchError, WorktreeSearch};
