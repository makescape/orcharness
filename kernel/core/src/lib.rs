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
pub mod taint;
pub mod usage;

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
