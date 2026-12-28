//! Going on in a conversation of the machine's own Codex
//! ([`Engine::adopt_conversation`], `nativeImport` of `harness_start`).
//!
//! `thread/resume` and `thread/fork` take neither `dynamicTools` nor `experimentalRawEvents`: a
//! thread they open would have none of the harness's tools, and nothing would say which ones it
//! was given. An ordinary thread is opened instead, checked as any other, and given what the
//! conversation holds with `thread/inject_items`: the model reads it word for word, after the
//! instructions and before the first message.
//!
//! The threads of this engine are ephemeral: Codex keeps nothing of them. Every one it opens for
//! the task starts from the same copy, then reads what the harness says of the task: its folder,
//! its permission mode, and the recap of its own turns after a restart or a reopening. All of it
//! came after the conversation, which was held under other rules.
//!
//! [`Engine::adopt_conversation`]: orcharness_kernel_core::engine::Engine::adopt_conversation
use super::{auth, err, CodexConfig, CodexEngine, Mode};
use orcharness_kernel_core::conversation::{codex_items, Owner, Unread};
use orcharness_kernel_core::engine::{AdoptedConversation, EngineError, ADOPTED_NOTE};
use serde_json::{json, Value};

/// The conversation's account is not the one Codex is signed in with now.
pub const OTHER_ACCOUNT: &str = "this conversation belongs to another ChatGPT account than the \
    one signed in: sign that one in again. Nothing was sent";

/// Ahead of what the harness says of the task: its recap says that an earlier conversation is
/// gone, which is not the one just above.
const SINCE: &str =
    "The conversation above is whole: this session goes on from a copy of it. What \
    follows is the harness's word on this session alone, which came after it.";

/// The account `config` runs on, as a conversation names its own. `None`: it cannot be told, as
/// with an API key.
pub fn conversation_account(config: &CodexConfig) -> Result<Option<Owner>, EngineError> {
    if !config.secret_env.is_empty() || config.gateway.is_some() {
        return Ok(None);
    }
    auth::owner(&mut config.connect().map_err(err)?).map_err(err)
}

/// What every thread of the engine starts with.
pub(super) struct History {
    items: Vec<Value>,
    /// What the harness says of the task (`CodexConfig::extra_instructions`): read after the
    /// conversation.
    since: Option<String>,
    /// The tokens its last request held, as the conversation says it.
    tokens: Option<u64>,
    /// The thread was given it, and no message yet.
    waiting: bool,
}

/// The tokens the last request of a conversation held, answer included; `None` when nothing says
/// it since it was last compacted.
fn last_tokens(conversation: &[u8]) -> Option<u64> {
    let mut tokens = None;
    for line in conversation.split(|byte| *byte == b'\n') {
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if row["type"] == "compacted" {
            tokens = None;
        } else if row["type"] == "event_msg" && row["payload"]["type"] == "token_count" {
            let usage = &row["payload"]["info"]["last_token_usage"];
            tokens = usage["total_tokens"].as_u64().or(tokens);
        }
    }
    tokens
}

impl CodexEngine {
    pub(super) fn adopt(&mut self, adopted: AdoptedConversation<'_>) -> Result<(), EngineError> {
        let ordinary = self.config.mode == Mode::Orcharness && self.web_search.is_none();
        if !ordinary || self.runtime || self.thread_id.is_some() || adopted.session.is_some() {
            return Err(EngineError(
                "this Codex thread cannot start from a conversation".into(),
            ));
        }
        let account = auth::owner(&mut self.server).map_err(err)?;
        if account.is_none_or(|owner| owner.binding("codex") != adopted.account) {
            return Err(EngineError(OTHER_ACCOUNT.into()));
        }
        let bytes = std::fs::read(adopted.copy).map_err(err)?;
        let items = codex_items(&bytes).map_err(|unread| {
            EngineError(match unread {
                Unread::Unreadable(why) => why.into(),
                _ => "its copy does not read".into(),
            })
        })?;
        self.adopted = Some(History {
            items,
            since: self.config.extra_instructions.take(),
            tokens: last_tokens(&bytes),
            waiting: false,
        });
        // Opened now: a conversation Codex does not take is refused before the message is.
        self.ensure_thread().map(drop)
    }

    /// Gives `thread`, just opened, what comes before its first message.
    pub(super) fn inject_history(&mut self, thread: &str) -> Result<(), EngineError> {
        let Some(history) = &mut self.adopted else {
            return Ok(());
        };
        let mut items = history.items.clone();
        if let Some(since) = history.since.as_deref().filter(|text| !text.is_empty()) {
            items.push(json!({ "type": "message", "role": "developer",
                "content": [{ "type": "input_text", "text": format!("{SINCE}\n\n{since}") }] }));
        }
        let params = json!({ "threadId": thread, "items": items });
        self.server
            .request("thread/inject_items", params, self.config.request_timeout)
            .map_err(err)?;
        history.waiting = true;
        Ok(())
    }

    /// The thread holds the conversation and nothing else: another one may replace it.
    pub(super) fn awaits_first_message(&self) -> bool {
        self.thread_id.is_some() && self.adopted.as_ref().is_some_and(|h| h.waiting)
    }

    /// Refused before anything is sent when the model of the turn cannot read it all: Codex
    /// would summarize it, or fail.
    pub(super) fn check_history_fits(&self) -> Result<(), EngineError> {
        let tokens = self.adopted.as_ref().filter(|history| history.waiting);
        let Some(tokens) = tokens.and_then(|history| history.tokens) else {
            return Ok(());
        };
        let choice = &self.turn_model;
        let model = choice.model.as_ref().or(self.thread_model.as_ref());
        let window =
            model.and_then(|id| self.config.usable_window(id, choice.model_context.window));
        match (model, window) {
            (Some(model), Some(window)) if tokens >= window => Err(EngineError(format!(
                "the imported conversation holds {tokens} tokens and {model} reads {window}: \
                 choose a model with a larger context. Nothing was sent"
            ))),
            _ => Ok(()),
        }
    }

    /// The first message of a thread that starts from the conversation says what changed since.
    pub(super) fn first_message(&self, consigne: &str) -> Option<String> {
        self.awaits_first_message()
            .then(|| format!("{ADOPTED_NOTE}\n\n{consigne}"))
    }

    pub(super) fn first_message_sent(&mut self) {
        if let Some(history) = &mut self.adopted {
            history.waiting = false;
        }
    }
}
