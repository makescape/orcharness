//! orcharness-kernel-core: the harness (blocks 2, 3 and 5 of the schema). It drives the
//! turns, holds the `Engine` trait and evaluates every request against the
//! policy before the sandboxed kernel runs anything.
//!
//! - [`harness`]: one turn from consigne to journal (steps 1–9 of the schema)
//! - [`engine`]: engine trait, instructions shared by every provider, scripted engine
//! - [`engine_exit`]: how an engine's process ended, and the restarts allowed for it
//! - [`engine_env`]: the variables of orcharness's environment an engine process never gets
//! - [`engine_tools`]: the tools beside `run_code`: `delegate` and the worker tools
//! - [`engine_program`]: which version of an engine's program orcharness runs
//! - [`conversation`]: a conversation of a provider's own CLI, read for a task to go on in it
//! - [`semver`]: stable versions and the version ranges of the compatibility manifest
//! - [`permissions`]: policy, cards, approver
//! - [`taint`]: a task that may hold a secret, and the requests that leave the machine
//! - [`secret_values`]: the values of the task's secret files, masked in every form
//! - [`image`]: images shown to the model, checked from their bytes
//! - [`flags`]: feature flags, recorded with every task
//! - [`usage`]: the tokens an engine reports, which the budget of a task counts
//! - [`mcp`]: how a stdio MCP server starts (a plain process, no sandbox)
//! - [`analysis`]: health check of the journal (`orcharness-kernel journal check`)
//!
//! Concrete engines live in `orcharness-engine-*` and depend on this crate, never
//! the other way round. The crate depends on no user interface.
#![deny(missing_docs)]
pub mod analysis;
pub mod compat;
/// The conversations of a provider's own CLI that a task may go on in, as every engine that can
/// reads them.
#[path = "../../../shared/native_import.rs"]
pub mod conversation;
pub mod engine;
pub mod engine_env;
pub mod engine_exit;
pub mod engine_program;
pub mod engine_tools;
pub mod flags;
pub mod harness;
pub mod image;
pub mod jsonc;
pub mod mcp;
pub mod mcp_permissions;
pub mod output_schema;
pub mod permissions;
pub mod questions;
pub mod refusal;
pub mod secret_values;
pub mod semver;
pub mod sound;
pub mod taint;
pub mod usage;

/// The log the organization of this machine may ask for.
#[cfg_attr(not(unix), allow(dead_code))] // Nothing is written on Windows yet.
#[path = "../../../shared/audit.rs"]
#[allow(missing_docs)]
pub mod audit;
/// One file of the user's folder, looked at or replaced beneath it.
#[cfg(unix)]
#[path = "../../../shared/folder_file.rs"]
pub(crate) mod folder_file;
/// Replacing a file beneath a folder, never through a link, is only written for Unix.
#[cfg(not(unix))]
#[path = "harness/checkpoints/in_place/unsupported.rs"]
pub(crate) mod folder_file;
#[path = "../../../shared/folder_watch.rs"]
pub(crate) mod folder_watch;
/// What the organization of this machine imposes.
#[cfg_attr(not(unix), allow(dead_code))] // No file is read on Windows yet.
#[path = "../../../shared/org_policy.rs"]
#[allow(missing_docs)]
pub mod org_policy;
#[path = "../../../shared/root_ledger.rs"]
pub(crate) mod root_ledger;
#[path = "../../../shared/secret_names.rs"]
pub(crate) mod secret_names;
#[path = "../../../shared/skill_arguments.rs"]
pub(crate) mod skill_arguments;
#[path = "../../../shared/write_preview.rs"]
pub(crate) mod write_preview;

#[cfg(all(test, unix, feature = "orchestration"))]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

/// Version of orcharness, one for the harness and `orcharness-kernel-server` (`[workspace.package]`
/// of `Cargo.toml`).
/// Every task journals it in `task.created` (`orcharnessVersion`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use harness::{
    EventSink, Harness, HarnessConfig, HarnessError, HarnessStatus, NullSink, Task, TurnSummary,
};
