//! What Claude Code says during a turn, turned into engine steps.
use super::usage::{request_tokens, request_usage, session_total, turn_tokens, usage_total};
use super::{is_ours, ClaudeEngine, DELEGATE_ID, NOT_LOGGED_IN};
use crate::Mode;
use escape_core::engine::{DeltaKind, EngineError, EngineStep};
use escape_core::usage;
use serde_json::{json, Value};

impl ClaudeEngine {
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
            Some("assistant") => {
                if message["error"] == "authentication_failed" {
                    self.auth_failed = true;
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
                if let Some(payload) = request_usage(&message) {
                    let id = payload["id"].as_str().unwrap_or_default().to_owned();
                    if self.requests.insert(id) {
                        self.steps.push_back(EngineStep::Event {
                            kind: "claude.request".into(),
                            payload,
                        });
                        if let Some(tokens) = request_tokens(&message) {
                            usage::add_to(&mut self.turn_tokens, &tokens);
                            self.steps
                                .push_back(EngineStep::Usage(self.turn_tokens.clone()));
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
                if !text.trim().is_empty() && parent.is_null() {
                    self.steps.push_back(EngineStep::Say { text });
                }
            }
            // `--include-partial-messages`: the `assistant` message that follows is the real one.
            Some("stream_event") if message["parent_tool_use_id"].is_null() => {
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
                self.turn_tokens =
                    turn_tokens(&self.turn_tokens, &message["usage"], self.model.as_deref());
                self.steps
                    .push_back(EngineStep::Usage(self.turn_tokens.clone()));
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
                    self.failed = Some(text);
                    return Ok(());
                }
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
