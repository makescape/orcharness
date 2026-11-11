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
pub use release::{
    default_program, installed_program, release, standalone_program, version_from_user_agent,
    Release, CODEX_VERSION,
};

pub use client::{AppServer, ClientError, Message};
pub use escape_sandbox::EngineSandbox;

pub mod accounts;
pub mod auth;
pub mod client;
pub mod engine;
pub mod tools;
