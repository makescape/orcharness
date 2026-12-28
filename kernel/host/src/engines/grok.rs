//! Grok: its official program over ACP (`orcharness_kernel_engine_acp::grok`), on the login that
//! program keeps for the account.
use super::{acp, Connection, Driver, EngineIdentity, Entry, InstanceSpec, TokenReport};
use crate::accounts::grok as accounts;
use crate::engines::AccountId;
use crate::programs::{Choice, Machine, Managed, ProgramSpec};
use orcharness_kernel_core::engine::{Engine, ModelInfo};
use orcharness_kernel_engine_acp::{catalog, grok};
use std::path::Path;

pub(super) fn entry() -> Entry {
    Entry {
        id: grok::GROK.id,
        name: grok::GROK.name,
        logo: grok::GROK.logo,
        provider: "grok",
        provider_name: "Grok",
        accounts: Some(accounts::book()),
        instances: InstanceSpec {
            home: "grok-home/default",
            borrowed_login: true,
            auth: &[crate::providers::AuthMethod::Subscription],
            env: &[],
            endpoints: &[],
        },
        mode_names: &[],
        usage: TokenReport::PerTurn {
            kind: "engine.grok.usage",
            tokens: "/usage/totalTokens",
        },
        native: false,
        trial: false,
        driver: Driver::Native {
            connect,
            models,
            // Grok installs by its own command, as Claude Code does.
            install: None,
        },
        // Any version runs: what it does by itself reaches nothing of the project, and a tool
        // that is not orcharness's ends the session.
        program: Some(ProgramSpec {
            env: grok::PROGRAM_ENV,
            machine: Machine::OnPath("grok"),
            managed: Managed::None,
            validated: grok::GROK_VERSION,
            contract: Some(&crate::compat::contracts::GROK),
        }),
    }
}

/// The account bound once: a named one never switches to the CLI's login when its own is gone,
/// and what is wrong with the default one is said.
fn select(identity: &EngineIdentity, data: &Path) -> Result<AccountId, String> {
    if identity.home.is_some() || !identity.secret_env.is_empty() || identity.endpoint.is_some() {
        return Err("Grok requires a subscription account without an API key or endpoint".into());
    }
    let mut account = identity.account.clone();
    let mut view = accounts::account(data, &account);
    if identity.cli_fallback && account.is_default() && !view.connected && view.error.is_none() {
        account = AccountId::cli();
        view = accounts::account(data, &account);
    }
    if let Some(error) = view.error {
        return Err(error);
    }
    if !view.connected {
        return Err("Sign in to Grok with a device code or reconnect the official CLI".into());
    }
    Ok(account)
}

fn models(identity: &EngineIdentity, data: &Path) -> Result<Vec<ModelInfo>, String> {
    let account = select(identity, data)?;
    let program = accounts::program(data);
    catalog::models(&accounts::config(data, &account, program.as_ref())?)
}

fn connect(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let account = select(at.identity, at.data_dir)?;
    let program: Option<Choice> = at
        .program
        .clone()
        .or_else(|| accounts::program(at.data_dir));
    let config = accounts::config(at.data_dir, &account, program.as_ref())?;
    acp::connect_with(config, at)
}
