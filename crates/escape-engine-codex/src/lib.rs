//! ChatGPT subscription through the official `codex app-server`.
//!
//! The OAuth flow (PKCE + local callback, or device code) and the refresh token
//! stay inside Codex. By default Codex runs with its own
//! `CODEX_HOME` under the escape data dir and keeps credentials in the macOS
//! keychain. Every built-in Codex tool is disabled: the model only gets the
//! harness `run_code` tool, so every effect goes through escape's policy,
//! sandbox and journal.

mod catalog;
mod config;
mod release;

pub use catalog::MODEL_CATALOG_FILE;
pub use config::{
    CodexConfig, Gateway, Mode, API_KEY_ENV, DISABLED_FEATURES, OPENROUTER_BASE_URL,
    OPENROUTER_KEY_ENV,
};
pub use escape_core::engine_program::ProgramChoice;
pub use release::{
    choose_program, default_program, embedded_status, installed_program, machine_programs, release,
    standalone_program, version_from_user_agent, Release, CODEX_VERSION,
};

use escape_core::compat::validation::Contract;
use escape_core::contract_source;

/// The model-free suite that validates an installed Codex (`tests/contract.rs`), and the
/// sources a local result of it holds for: escape-host records and reads such results, the
/// CLI reads them (`escape_core::compat::validation`), with this one digest.
pub static CONTRACT: Contract = Contract::new(
    "escape-engine-codex",
    "contract",
    "ESCAPE_CODEX_CONTRACT_VERSION",
    &[
        contract_source!("src/lib.rs"),
        contract_source!("src/config.rs"),
        contract_source!("src/client.rs"),
        contract_source!("src/engine.rs"),
        contract_source!("src/tools.rs"),
        contract_source!("src/catalog.rs"),
        contract_source!("src/auth.rs"),
        contract_source!("src/accounts.rs"),
        contract_source!("src/release.rs"),
        contract_source!("tests/contract.rs"),
        contract_source!("Cargo.toml"),
    ],
);

pub use client::{AppServer, ClientError, Message};
pub use escape_sandbox::EngineSandbox;

pub mod accounts;
pub mod auth;
pub mod client;
pub mod engine;
pub mod tools;
