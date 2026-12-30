//! The contract between a client of the harness (the window, an SSH link, the `orcharness-kerneld`
//! daemon) and `orcharness-kernel-host`: the envelope of a call on the wire, the table of its
//! methods, and the requests and answers that are plain data.
//!
//! Only `serde` and `serde_json` here. A type of the wire that holds a type of
//! `orcharness-kernel-core`, `orcharness-kernel-store` or an engine stays in `orcharness-kernel-host`, as does every input
//! check and anything with behaviour. `orcharness-kernel-host` re-exports each type from its former
//! path, so callers keep their imports.
//!
//! - [`envelope`]: `Request`, `Response` and the event frame
//! - [`methods`]: each method and whether it starts work
//! - [`admission`]: a start admitted once under the client's key, a message bound to a turn
//! - [`worktree_release`]: a worktree released against a preview of it
//! - [`kept_copies`]: the worktrees a deleted session leaves (Bash)
//! - [`memory`]: the notes the user approved, given to the next sessions
//! - [`extensions`]: packages of skills, commands and MCP servers the user installs
//! - [`policy`]: the rules of an organization, and the audit log they may ask for
//! - [`roots`]: a session in several folders, with rights folder by folder
//! - the DTOs by domain: [`session`], [`files`], [`changes`], [`accounts`], [`programs`],
//!   [`providers`], [`models`], [`activity`], [`usage`], [`modules`], [`mcp`], [`turn_history`],
//!   [`variant_fork`], [`native_import`]

#![deny(missing_docs)]

pub mod accounts;
pub mod activity;
pub mod admission;
pub mod changes;
pub mod conversation_fork;
pub mod conversation_history;
pub mod envelope;
pub mod extensions;
pub mod files;
pub mod kept_copies;
pub mod mcp;
pub mod memory;
pub mod methods;
pub mod models;
pub mod modules;
pub mod native_import;
pub mod policy;
pub mod programs;
pub mod providers;
pub mod reset;
pub mod roots;
pub mod session;
pub mod systems;
pub mod turn_history;
#[cfg(test)]
mod typescript;
pub mod usage;
pub mod variant_fork;
pub mod worktree_release;

pub use envelope::{Event, Request, Response};
pub use methods::{Method, METHODS, STARTS_WORK};

/// The version of the wire this build speaks, read in `harness_status` (`rpcProtocol`).
///
/// Raise it only for an incompatible change of the wire: a method or a field removed or
/// renamed, a field whose meaning or type changes, a new required parameter, a change of
/// the envelope or of the event frame. A new method, or a new field an older peer may
/// ignore, keeps it. orcli refuses a package, and a daemon, of another version.
///
/// 2, 01/12/2026: the native OpenCode driver's four `harness_opencode_*` methods and their
/// types were removed (OpenCode runs through ACP), the engine descriptor gained
/// `terminalLogin`, and `harness_start`, `harness_resume` and `harness_send` an optional
/// `images`. The removals alone are incompatible; a client built on protocol 2 ships with it.
/// The same day, the deletion of the orchestration experiments (`harness_review_remark`,
/// `harness_budget_*`, `harness_worker_project*`, `harness_plan_assembly`,
/// `harness_schedules*`, `harness_quota_fallbacks*`, the engine-named account aliases and
/// the `legacy` key of `server_methods`) went in without a bump of its own: no client
/// called them.
/// 3 (10/12/2026): the harness is renamed termorch-kernel (formerly termorcharness). Values on the
/// wire change with it: kernel session engines are `<engine>@termorch` (was `@termorcharness`),
/// `Afterwards::TermorchCopy` is `termorch_copy`, and package names, binaries and environment
/// variables follow. A client must be updated together with the harness.
/// 4 (10/12/2026): Orcharness replaces the product names on the wire, including
/// `<engine>@orcharness`, the `orcharness` program source and `orcharness_copy`.
pub const PROTOCOL_VERSION: u32 = 4;
