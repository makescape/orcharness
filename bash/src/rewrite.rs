//! `harness_rewrite_text`: one short text of the user rewritten by a model with no tool, away
//! from any session. Nothing of it is written down.

use crate::{claude, claude_title, native, os};
use orcharness_rpc::session::{
    REWRITE_CLAUDE_MODEL, REWRITE_SECONDS, RewriteTextAnswer, RewriteTextCall,
};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// One at a time: a second text waits for the first, never beside it on the account.
static REWRITING: Mutex<()> = Mutex::new(());
/// Room for the longest text taken, in a language that costs a token for every two bytes.
const MAX_TOKENS: u32 = 16 * 1024;

/// `home`: the folder of the account asked for; `None`, the login of the engine's own CLI.
pub fn text(
    call: &RewriteTextCall,
    home: Option<&Path>,
    ending: &AtomicBool,
) -> Result<RewriteTextAnswer, String> {
    call.check()?;
    let _alone = REWRITING.lock().unwrap_or_else(|held| held.into_inner());
    let named = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    let (model, effort) = (named(&call.model), named(&call.effort));
    let effort = effort.as_deref().unwrap_or("low");
    let limit = Duration::from_secs(REWRITE_SECONDS);
    let cancelled = || ending.load(Ordering::Acquire);
    let reply = match call.engine.as_str() {
        "claude" => {
            let answer = claude_title::ask(
                &claude_title::Ask {
                    what: "text request",
                    model: model.as_deref().unwrap_or(REWRITE_CLAUDE_MODEL),
                    effort,
                    instructions: &call.instructions,
                    prompt: &call.prompt(),
                    max_tokens: MAX_TOKENS,
                    timeout: limit,
                },
                &cancelled,
                |_| {
                    let mut command = claude::base_command(home)?;
                    // The user's own notes and memory are no part of a text to clean.
                    claude::explicit_rules(&mut command);
                    os::detach(&mut command);
                    Ok(command)
                },
                |child| os::kill_group(child.id()),
            );
            answer.text?
        }
        "codex" => native::codex_text(
            home,
            model.as_deref(),
            effort,
            &call.instructions,
            &call.prompt(),
            limit,
            &cancelled,
        )?,
        other => return Err(format!("{other} does not rewrite texts")),
    };
    RewriteTextCall::answer(&reply)
}
