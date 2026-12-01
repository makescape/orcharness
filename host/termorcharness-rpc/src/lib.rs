//! The contract between a client of the harness (the window, an SSH link, the `termorcharnessd`
//! daemon) and `termorcharness-host`: the envelope of a call on the wire, the table of its
//! methods, and the requests and answers that are plain data.
//!
//! Only `serde` and `serde_json` here. A type of the wire that holds a type of
//! `termorcharness-core`, `termorcharness-store` or an engine stays in `termorcharness-host`, as does every input
//! check and anything with behaviour. `termorcharness-host` re-exports each type from its former
//! path, so callers keep their imports.
//!
//! - [`envelope`]: `Request`, `Response` and the event frame
//! - [`methods`]: each method, whether it starts work, its legacy alias
//! - the DTOs by domain: [`session`], [`files`], [`changes`], [`accounts`], [`programs`],
//!   [`providers`], [`models`], [`activity`], [`usage`], [`opencode`], [`modules`]

pub mod accounts;
pub mod activity;
pub mod budget;
pub mod changes;
pub mod envelope;
pub mod files;
pub mod methods;
pub mod models;
pub mod modules;
pub mod opencode;
pub mod orchestration_review;
pub mod programs;
pub mod providers;
pub mod reset;
pub mod session;
pub mod systems;
#[cfg(test)]
mod typescript;
pub mod usage;

pub use envelope::{Event, Request, Response};
pub use methods::{Legacy, Method, METHODS, STARTS_WORK};

/// The version of the wire this build speaks, read in `harness_status` (`rpcProtocol`).
///
/// Raise it only for an incompatible change of the wire: a method or a field removed or
/// renamed, a field whose meaning or type changes, a new required parameter, a change of
/// the envelope or of the event frame. A new method, or a new field an older peer may
/// ignore, keeps it. Nothing refuses a peer of another version yet: it is announced only.
pub const PROTOCOL_VERSION: u32 = 1;
