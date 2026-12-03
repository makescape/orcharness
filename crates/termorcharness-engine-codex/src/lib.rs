//! ChatGPT subscription through the official `codex app-server`.
//!
//! The OAuth flow (PKCE + local callback, or device code) and the refresh token
//! stay inside Codex. By default Codex runs with its own
//! `CODEX_HOME` under the termorcharness data dir and keeps credentials in the macOS
//! keychain. Every built-in Codex tool is disabled: the model only gets the
//! harness `run_code` tool, so every effect goes through termorcharness's policy,
//! sandbox and journal.

mod catalog;
mod config;
mod refusal;
mod release;

#[cfg(all(test, unix))]
#[path = "../../../tests/support/executable.rs"]
mod executable_fixture;

pub use catalog::MODEL_CATALOG_FILE;
pub use config::{
    CodexConfig, Gateway, Mode, API_KEY_ENV, DISABLED_FEATURES, OPENROUTER_BASE_URL,
    OPENROUTER_KEY_ENV,
};
pub use release::{
    choose_program, default_program, embedded_status, installed_program, machine_programs, release,
    standalone_program, version_from_user_agent, Release, CODEX_VERSION,
};
pub use termorcharness_core::engine_program::ProgramChoice;

use termorcharness_core::compat::validation::Contract;
use termorcharness_core::contract_source;

/// The model-free suite that validates an installed Codex (`tests/contract.rs`), and the
/// sources a local result of it holds for: termorcharness-host records and reads such results, the
/// CLI reads them (`termorcharness_core::compat::validation`), with this one digest.
pub static CONTRACT: Contract = Contract::new(
    "termorcharness-engine-codex",
    "contract",
    "TERMORCHARNESS_CODEX_CONTRACT_VERSION",
    &[
        contract_source!("src/lib.rs"),
        contract_source!("src/config.rs"),
        contract_source!("src/client.rs"),
        contract_source!("src/engine.rs"),
        contract_source!("src/tools.rs"),
        contract_source!("src/catalog.rs"),
        contract_source!("src/auth.rs"),
        contract_source!("src/accounts.rs"),
        contract_source!("src/refusal.rs"),
        contract_source!("src/release.rs"),
        contract_source!("tests/contract.rs"),
        contract_source!("Cargo.toml"),
    ],
);

pub use client::{AppServer, ClientError, Message};
pub use termorcharness_sandbox::EngineSandbox;

pub mod accounts;
pub mod auth;
pub mod client;
pub mod engine;
pub mod tools;
