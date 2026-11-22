//! What Claude Code says during a turn, turned into engine steps.
use super::usage::{
    merge_request, merge_stream_delta, request_tokens, request_usage, session_total, turn_tokens,
    usage_total,
};
use super::{is_ours, ClaudeEngine, DELEGATE_ID, NOT_LOGGED_IN};
use crate::Mode;
use escape_core::engine::{DeltaKind, EngineError, EngineStep, TokenUsage};
use serde_json::{json, Value};

/// Bytes kept for a continuation. Keep the most recent reasoning within this bound.
const REASONING_BYTES: usize = 160_000;

pub(super) fn foreground_progress(message: &Value) -> bool {
    match message["type"].as_str() {
        Some("assistant") => {
            message["parent_tool_use_id"].is_null()
                && message["error"].is_null()
                && message["isApiErrorMessage"] != true
                && message["message"]["model"] != "<synthetic>"
        }
        Some("stream_event") => {
            message["parent_tool_use_id"].is_null()
                && matches!(
                    message["event"]["type"].as_str(),
                    Some(
                        "message_start"
                            | "content_block_start"
                            | "content_block_delta"
                            | "content_block_stop"
                            | "message_delta"
                            | "message_stop"
                    )
                )
        }
        _ => false,
    }
}

pub(super) fn was_interrupted(message: &Value) -> bool {
    matches!(
        message["terminal_reason"].as_str(),
        Some("aborted_streaming" | "aborted_tools")
    ) || (message["terminal_reason"].is_null()
        && message["subtype"] == "error_during_execution"
        && message["is_error"] == true
        && message["result"].is_null()
        && message["errors"].as_array().is_some_and(Vec::is_empty))
}

impl ClaudeEngine {
    fn observe_usage(&mut self, id: &str, tokens: TokenUsage) {
        self.request_usage
            .entry(id.to_owned())
            .and_modify(|known| merge_request(known, &tokens))
            .or_insert(tokens);
    }

    /// The main thread's request in flight: its reasoning text, whether it began an answer, and
    /// whether it ended on the output limit before any (`reasoning_cut`).
    fn track_reasoning(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("message_start") => {
                self.reasoning.clear();
                self.answered = false;
            }
            Some("content_block_start") => {
                if matches!(
                    event["content_block"]["type"].as_str(),
                    Some("text" | "tool_use")
                ) {
                    self.answered = true;
                }
            }
            Some("content_block_delta") if event["delta"]["type"] == "thinking_delta" => {
                if let Some(text) = event["delta"]["thinking"].as_str() {
                    let text = &text
                        [text.ceil_char_boundary(text.len().saturating_sub(REASONING_BYTES))..];
                    let cut = self
                        .reasoning
                        .len()
                        .saturating_sub(REASONING_BYTES - text.len());
                    self.reasoning
                        .drain(..self.reasoning.ceil_char_boundary(cut));
                    self.reasoning.push_str(text);
                }
            }
            Some("message_delta")
                if event["delta"]["stop_reason"] == "max_tokens"
                    && !self.answered
                    && !self.reasoning.trim().is_empty() =>
            {
                self.reasoning_cut = true;
            }
            _ => {}
        }
    }

    pub(super) fn handle(&mut self, message: Value) -> Result<(), EngineError> {
        match message["type"].as_str() {
            Some("control_request") => self.handle_request(&message)?,
            Some("system") if message["subtype"] == "init" => {
                self.session_id = message["session_id"].as_str().map(str::to_owned);
                let payload = json!({
                    "tools": message["tools"], "model": message["model"],
                    "mcpServers": message["mcp_servers"], "permissionMode": message["permissionMode"],
                    "version": message["claude_code_version"], "sessionId": message["session_id"],
                    "plugins": message["plugins"].as_array().into_iter().flatten()
                        .filter_map(|p| p["source"].as_str()).collect::<Vec<_>>(),
                    "skills": message["skills"].as_array().map_or(0, Vec::len),
                });
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.init".into(),
                    payload,
                });
                self.check_init(&message)?;
            }
            Some("system")
                if message["subtype"] == "status" && message["permissionMode"].is_string() =>
            {
                if message["permissionMode"] != self.permission_mode.wire() {
                    // The requested mode still governs host prompts when Claude falls back.
                    self.steps.push_back(EngineStep::Event {
                        kind: "claude.permission_mode".into(),
                        payload: json!({
                            "requested": self.permission_mode.wire(),
                            "effective": message["permissionMode"],
                        }),
                    });
                }
            }
            Some("assistant") => {
                if message["error"] == "authentication_failed" {
                    self.auth_failed = true;
                }
                // Init, synthetic errors and a local transport write do not prove
                // that the provider accepted this prompt.
                if message["error"].is_null()
                    && message["isApiErrorMessage"] != true
                    && message["message"]["model"] != "<synthetic>"
                    && message["message"]["content"].as_array().is_some_and(|b| {
                        b.iter().any(|b| match b["type"].as_str() {
                            Some("text") => b["text"].is_string(),
                            Some("thinking") => b["thinking"].is_string(),
                            Some("tool_use") => b["name"].is_string() && b["id"].is_string(),
                            _ => false,
                        })
                    })
                {
                    self.prompt_accepted = true;
                }
                let model = message["message"]["model"].as_str().unwrap_or_default();
                if !model.is_empty()
                    && model != "<synthetic>"
                    && self.model.as_deref() != Some(model)
                {
                    self.steps.push_back(EngineStep::Event {
                        kind: "claude.model".into(),
                        payload: json!({ "model": model, "previous": self.model, "parent": message["parent_tool_use_id"] }),
                    });
                    self.model = Some(model.to_owned());
                }
                let tokens =
                    request_tokens(&message).map(|(id, tokens)| self.observe_usage(id, tokens));
                if let Some(payload) = request_usage(&message) {
                    let id = payload["id"].as_str().unwrap_or_default().to_owned();
                    if self.requests.insert(id) {
                        self.steps.push_back(EngineStep::Event {
                            kind: "claude.request".into(),
                            payload,
                        });
                        if tokens.is_some() {
                            self.steps
                                .push_back(EngineStep::Usage(self.announced_usage()));
                        }
                    }
                }
                // Subagent messages (Task tool in native mode) carry a parent id.
                let parent = message["parent_tool_use_id"].clone();
                let mut text = String::new();
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    match block["type"].as_str() {
                        Some("text") => text += block["text"].as_str().unwrap_or_default(),
                        Some("thinking") => {
                            let thinking = block["thinking"].as_str().unwrap_or_default();
                            if !thinking.trim().is_empty() {
                                self.steps.push_back(EngineStep::Event {
                                    kind: "claude.reasoning".into(),
                                    payload: json!({ "text": thinking }),
                                });
                            }
                        }
                        Some("tool_use")
                            if block["name"]
                                .as_str()
                                .is_some_and(|name| is_ours(self.config.capabilities, name)) => {}
                        Some("tool_use") => self.steps.push_back(EngineStep::Event {
                            kind: "claude.tool".into(),
                            payload: json!({ "id": block["id"], "name": block["name"], "input": block["input"], "parent": parent }),
                        }),
                        _ => {}
                    }
                }
                // Claude Code's own error text ("API Error: …") is not the model's answer: it
                // reaches the turn's failure, never the user's messages or a reviewer's candidates.
                let api_error = !message["error"].is_null()
                    || message["isApiErrorMessage"] == true
                    || message["message"]["model"] == "<synthetic>";
                if !text.trim().is_empty() && parent.is_null() && !api_error {
                    self.steps.push_back(EngineStep::Say { text });
                }
            }
            // `--include-partial-messages`: the `assistant` message that follows is the real one.
            Some("stream_event") if message["parent_tool_use_id"].is_null() => {
                let event = &message["event"];
                match event["type"].as_str() {
                    Some("message_start") => {
                        self.streaming_request = request_tokens(event).map(|(id, tokens)| {
                            self.observe_usage(id, tokens);
                            id.to_owned()
                        });
                    }
                    Some("message_delta") => {
                        if let Some(known) = self
                            .streaming_request
                            .as_ref()
                            .and_then(|id| self.request_usage.get_mut(id))
                        {
                            merge_stream_delta(known, &event["usage"]);
                        }
                    }
                    Some("message_stop") => self.streaming_request = None,
                    _ => {}
                }
                self.track_reasoning(event);
                let valid = match event["type"].as_str() {
                    Some("message_start") => event["message"]["model"]
                        .as_str()
                        .is_some_and(|model| model != "<synthetic>"),
                    Some("content_block_start") => matches!(
                        event["content_block"]["type"].as_str(),
                        Some("text" | "thinking" | "tool_use")
                    ),
                    Some("content_block_delta") => match event["delta"]["type"].as_str() {
                        Some("text_delta") => event["delta"]["text"].is_string(),
                        Some("thinking_delta") => event["delta"]["thinking"].is_string(),
                        Some("input_json_delta") => event["delta"]["partial_json"].is_string(),
                        _ => false,
                    },
                    Some("message_delta") => event["delta"].is_object(),
                    Some("message_stop") => true,
                    _ => false,
                };
                self.prompt_accepted |= valid;
                // Writing the call takes the model many seconds: the window says so.
                let block = &message["event"]["content_block"];
                if block["type"] == "tool_use" && block["name"] == DELEGATE_ID {
                    self.steps.push_back(EngineStep::Delta {
                        kind: DeltaKind::Reasoning,
                        text: "Rédaction des consignes des sous-agents…".into(),
                    });
                }
                let delta = &message["event"]["delta"];
                let piece = match delta["type"].as_str() {
                    Some("text_delta") => Some((DeltaKind::Text, &delta["text"])),
                    Some("thinking_delta") => Some((DeltaKind::Reasoning, &delta["thinking"])),
                    _ => None,
                };
                if let Some((kind, Some(text))) = piece.map(|(kind, text)| (kind, text.as_str())) {
                    if !text.is_empty() {
                        self.steps.push_back(EngineStep::Delta {
                            kind,
                            text: text.to_owned(),
                        });
                    }
                }
            }
            Some("user") => {
                // Results of Claude's own tools: what the model read (native mode).
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if block["type"] == "tool_result" && self.config.mode != Mode::Escape {
                        self.steps.push_back(EngineStep::Event {
                            kind: "claude.tool_result".into(),
                            payload: json!({
                                "toolUseId": block["tool_use_id"], "isError": block["is_error"],
                                "content": block["content"], "parent": message["parent_tool_use_id"],
                            }),
                        });
                    }
                }
            }
            Some("result") => {
                self.deadline = None;
                let session_cost = message["total_cost_usd"].as_f64();
                let turn_cost = session_cost.map(|total| match self.session_cost_usd {
                    Some(before) if total >= before => total - before,
                    // First turn, or a total that went down: a new Claude session.
                    _ => total,
                });
                if session_cost.is_some() {
                    self.session_cost_usd = session_cost;
                }
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.usage".into(),
                    payload: json!({
                        "total": usage_total(&message["usage"]), "usage": message["usage"],
                        "session": session_total(&message["modelUsage"]),
                        "safetyStops": message["safety_stops"], "terminalReason": message["terminal_reason"],
                        "modelUsage": message["modelUsage"], "costUsd": turn_cost,
                        "sessionCostUsd": session_cost,
                        "durationMs": message["duration_ms"], "numTurns": message["num_turns"],
                        "permissionDenials": message["permission_denials"],
                    }),
                });
                // Before a failure too: what a failed turn used counts.
                let usage = turn_tokens(
                    &self.announced_usage(),
                    &message["usage"],
                    self.model.as_deref(),
                );
                self.request_usage.clear();
                self.steps.push_back(EngineStep::Usage(usage.clone()));
                self.turn_tokens = Some(usage);
                if message["is_error"] == true {
                    let detail = message["result"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| message["errors"].to_string());
                    let text = if self.auth_failed {
                        format!("{NOT_LOGGED_IN} ({detail})")
                    } else {
                        format!("tour Claude en échec : {detail}")
                    };
                    self.continuable = !self.auth_failed && continuable(&detail);
                    self.failed = Some(text);
                    return Ok(());
                }
                self.prompt_accepted |= message["is_error"] == false;
                self.steps.push_back(EngineStep::Done);
            }
            Some("system")
                if matches!(
                    message["subtype"].as_str(),
                    Some("model_refusal_fallback" | "model_refusal_no_fallback")
                ) =>
            {
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.refusal".into(),
                    payload: json!({
                        "fallback": message["subtype"] == "model_refusal_fallback",
                        "category": message["api_refusal_category"],
                        "explanation": message["api_refusal_explanation"],
                        "originalModel": message["original_model"],
                        "fallbackModel": message["fallback_model"],
                        "scope": message["scope"],
                    }),
                });
            }
            // Signed with the account: the quotas of one must not be read as another's.
            Some("rate_limit_event") => {
                let mut payload = message;
                payload["account"] = json!(self.config.account.as_str());
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.rate_limit".into(),
                    payload,
                });
            }
            _ => {}
        }
        Ok(())
    }
}

/// A failed turn's `result` text after which the same session goes on: Claude Code ends
/// the turn but keeps the conversation, and the model can redo the cut step in smaller
/// pieces or once the API answers again. A refusal, a login or anything else stays fatal.
/// Seen on Terminal-Bench (18/11/2026): "API Error: Claude's response exceeded the 128000
/// output token maximum" ended a task that passed 12 of its 14 tests.
pub(super) fn continuable(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    (detail.contains("exceeded the") && detail.contains("output token maximum"))
        || detail.contains("overloaded")
}

#[cfg(test)]
mod continuable_tests {
    use super::continuable;

    #[test]
    fn only_a_cut_response_or_an_overloaded_api_lets_the_session_go_on() {
        assert!(continuable("API Error: Claude's response exceeded the 128000 output token maximum. To configure this behavior, set the CLAUDE_CODE_MAX_OUTPUT_TOKENS environment variable."));
        assert!(continuable(
            r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
        ));
        assert!(!continuable("API Error: Opus 5.5's safeguards flagged this session (https://www.anthropic.com/legal/aup)."));
        assert!(!continuable("Not logged in · Please run /login"));
        assert!(!continuable("Claude AI usage limit reached|1795041881"));
        assert!(!continuable("prompt rejected"));
    }
}
