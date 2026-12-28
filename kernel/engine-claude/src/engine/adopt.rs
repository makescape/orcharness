//! Going on in a conversation of the machine's own Claude Code
//! ([`Engine::adopt_conversation`], `nativeImport` of `harness_start`).
//!
//! `--resume <id>` would write in the original as soon as Claude Code loads it, before any
//! message (measured with 2.1.358). It is given the harness's copy instead, as a file, with
//! `--fork-session`: a new session of its own, that Claude Code itself records as derived
//! from the original (`derived-from`), and the only file it writes. Checked like any
//! session: its tools are those `system/init` lists.
//!
//! [`Engine::adopt_conversation`]: orcharness_kernel_core::engine::Engine::adopt_conversation
use super::{err, launch, signed_in, ClaudeEngine, LaunchFailure};
use crate::stream::ClaudeProcess;
use crate::{accounts, auth, ClaudeConfig};
use orcharness_kernel_core::conversation::{claude_account, Owner};
use orcharness_kernel_core::engine::{AdoptedConversation, Engine, EngineError, StopProbe};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// The conversation's account is not the one Claude Code is signed in with now.
pub const OTHER_ACCOUNT: &str = "this conversation belongs to another Claude account than the \
    one signed in: sign that one in again. Nothing was sent";

/// The account `config` runs on, as a conversation names its own; the default account
/// without a login of its own runs on the CLI's. `None`: it cannot be told, as with an API key.
pub fn conversation_account(mut config: ClaudeConfig) -> Result<Option<Owner>, EngineError> {
    let status = signed_in(&mut config)?;
    Ok(account_of(&config, &status))
}

fn account_of(config: &ClaudeConfig, status: &auth::Status) -> Option<Owner> {
    if !config.secret_env.is_empty() || config.gateway.is_some() {
        return None;
    }
    let file = match config.account.is_cli() {
        true => accounts::cli_config_file(),
        false => config.config_dir.join(".claude.json"),
    };
    let owner = claude_account(&file)?;
    // That file outlives a sign-out: the login must name the same account.
    let same = |known: &Option<String>, id: &str| known.as_deref() == Some(id);
    let signed_in = status.logged_in
        && same(&status.organization_id, &owner.group)
        && (status.account_id.is_none() || same(&status.account_id, &owner.account));
    signed_in.then_some(owner)
}

impl ClaudeEngine {
    pub(super) fn adopt_with(
        &mut self,
        adopted: AdoptedConversation<'_>,
        start: impl FnMut(
            &ClaudeConfig,
            &Path,
            Duration,
            &StopProbe,
        ) -> Result<(ClaudeProcess, Value), LaunchFailure>,
    ) -> Result<(), EngineError> {
        let account = account_of(&self.config, &self.account);
        if account.is_none_or(|owner| owner.binding("claude") != adopted.account) {
            return Err(err(OTHER_ACCOUNT));
        }
        self.config.adopted = true;
        if !self.loads_sessions() {
            return Err(err("this Claude session is not kept: it adopts none"));
        }
        if let Some(session) = adopted.session {
            return self.restore_with(session, start);
        }
        let mut config = self.config.clone();
        config.resume_session = None;
        config.fork_from = Some(adopted.copy.to_path_buf());
        if let Some(sandbox) = &mut config.sandbox {
            sandbox.readable.push(adopted.copy.to_path_buf());
        }
        // Always a new one: an id reserved at the connection may have been used since.
        let session = super::client_uuid();
        config.requested_session = Some(session.clone());
        self.load_with(config, &session, start)?;
        // Opened: started again, it would be loaded by its id, the copy read no more.
        self.config.fork_from = None;
        self.config.requested_session = None;
        self.config.resume_session = Some(session);
        self.native.pending_note = false;
        self.native.adopted_note = true;
        Ok(())
    }

    pub(super) fn adopt(&mut self, adopted: AdoptedConversation<'_>) -> Result<(), EngineError> {
        self.adopt_with(adopted, |config, cwd, timeout, stop| {
            launch(config, cwd, None, timeout, stop)
        })
    }
}
