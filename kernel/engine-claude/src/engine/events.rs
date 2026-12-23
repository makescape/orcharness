//! What Claude Code says during a turn, turned into engine steps.
use super::plan_preview::PlanPreview;
use super::usage::{
    ended_request, merge_request, merge_stream_delta, request_tokens, request_usage, session_total,
    turn_tokens, usage_total,
};
use super::{is_ours, ClaudeEngine, DELEGATE_ID, PROPOSE_PLAN_ID};
use crate::Mode;
use orcharness_kernel_core::engine::{DeltaKind, EngineError, EngineStep, ModelChoice, TokenUsage};
use serde_json::{json, Value};

/// Cuts of one turn left to Claude Code's own thinking resumption (`resumable: true`),
/// including across follow-up prompts; past them orcharness interrupts, as for a cut without
/// the signal. Set with commit d66e0cb (24/11/2026) without a measurement: the server flag
/// behind the signal was off on both of the owner's accounts, so no real resumption was seen.
const MAX_THINKING_RESUMPTIONS: u8 = 3;

/// What the stall watchdog counts as progress: the model producing on the main thread, and
/// Claude Code's own retries of a failing API (`api_retry`), which are not a stalled stream.
pub(super) fn foreground_progress(message: &Value) -> bool {
    match message["type"].as_str() {
        Some("system") => message["subtype"] == "api_retry",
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

/// The closed list of what extends the turn timeout ([`orcharness_kernel_core::engine::turn_deadline`]):
/// new content of the model for the current request, a main-thread `stream_event` delta of text
/// (`text_delta`) or reasoning (`thinking_delta`) that is not empty. Nothing else: no block or
/// message start or stop, no complete `assistant` frame, no tool call's arguments, no ping,
/// `keep_alive`, status, MCP ping, sub-agent's frame or background task. Stricter than
/// [`foreground_progress`], which the stall watchdog keeps.
pub(super) fn fresh_output(message: &Value) -> bool {
    let delta = &message["event"]["delta"];
    message["type"] == "stream_event"
        && message["parent_tool_use_id"].is_null()
        && message["event"]["type"] == "content_block_delta"
        && match delta["type"].as_str() {
            Some("text_delta") => delta["text"].as_str().is_some_and(|t| !t.is_empty()),
            Some("thinking_delta") => delta["thinking"].as_str().is_some_and(|t| !t.is_empty()),
            _ => false,
        }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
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

/// A thinking block read and not told yet.
#[derive(Debug)]
pub(super) struct LastThinking {
    /// The response it belongs to.
    response: String,
    parent: Option<String>,
    text: String,
    /// It directly follows another thinking block of its response, by a model that writes there
    /// what it says to the user before a tool call.
    update: bool,
}

/// Claude 5.1 and later: what the model says before a tool call comes as a second thinking
/// block, not as text (T3 Code's `claudeWritesUpdatesAsThinking`).
fn updates_as_thinking(model: &str) -> bool {
    let mut parts = model
        .split_once("claude-")
        .map_or("", |(_, name)| name)
        .split('-')
        .skip(1)
        .map_while(|part| part.parse::<u32>().ok());
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    // `claude-opus-5-20260101`: a date is no minor version.
    major > 5 || (major == 5 && (1..100).contains(&minor))
}

impl ClaudeEngine {
    /// Take the pending block for one response, leaving interleaved responses alone.
    fn take_thinking(&mut self, response: &str, parent: Option<&str>) -> Option<LastThinking> {
        let index = self
            .pending_thinking
            .iter()
            .position(|last| last.response == response && last.parent.as_deref() == parent)?;
        Some(self.pending_thinking.remove(index))
    }

    fn settle_thinking(&mut self, last: LastThinking, before_tool: bool) {
        if last.text.trim().is_empty() {
            return;
        }
        self.steps.push_back(match before_tool && last.update {
            true => EngineStep::Say { text: last.text },
            false => EngineStep::Event {
                kind: "claude.reasoning".into(),
                payload: json!({ "text": last.text }),
            },
        });
    }

    fn record_model_ran(&mut self, result: &Value) {
        let reported = self.foreground_model.take().map(|model| (model, "message"));
        let Some((model, source)) = reported.or_else(|| {
            // The result's per-model totals are cumulative. A result with new output
            // only identifies its model this way if exactly one model is reported.
            if result["usage"]["output_tokens"].as_u64().unwrap_or(0) == 0 {
                return None;
            }
            let models = result["modelUsage"].as_object()?;
            if models.len() != 1 {
                return None;
            }
            models.keys().next().cloned().map(|model| (model, "usage"))
        }) else {
            return;
        };
        self.result_model = Some(model.clone());
        let requested = self.config.model.as_deref();
        let advertised = self
            .catalog_models
            .get(requested.unwrap_or(super::catalog::DEFAULT_MODEL));
        let mismatch = advertised
            .filter(|advertised| advertised.as_str() != model)
            .map(|advertised| (advertised.clone(), model.clone()));
        let notice = mismatch.is_some() && self.last_model_mismatch != mismatch;
        self.last_model_mismatch = mismatch;
        self.steps.push_back(EngineStep::Event {
            kind: "claude.model_ran".into(),
            payload: json!({
                "engine": "claude", "model": model, "requested": requested,
                "advertised": advertised, "source": source, "notice": notice
            }),
        });
    }

    fn tracks_cell_refusals(&self) -> bool {
        self.config.mode == Mode::Orcharness
            && self.permission_mode == super::ClaudePermissionMode::Auto
    }

    fn cell_refused(&mut self, id: &str, reason: &str) {
        if !id.is_empty() && self.handled_permissions.insert(id.to_owned()) {
            self.steps.push_back(EngineStep::ToolRefused {
                id: id.to_owned(),
                name: super::TOOL_ID.to_owned(),
                reason: reason.to_owned(),
            });
        }
    }

    fn observe_usage(&mut self, id: &str, tokens: TokenUsage) {
        self.request_usage
            .entry(id.to_owned())
            .and_modify(|known| merge_request(known, &tokens))
            .or_insert(tokens);
    }

    /// The streamed request whose stream ended (or was cut): journaled now, with its
    /// output, and its usage announced, so that a `budget.usage` never adds one request's
    /// output to the next one's cache.
    fn end_streamed_request(&mut self) {
        self.plan_preview = None;
        let Some(id) = self.streaming_request.take() else {
            return;
        };
        if let Some(last) = self.take_thinking(&id, None) {
            self.settle_thinking(last, false);
        }
        let (Some((started_ms, model)), Some(usage)) =
            (self.streamed_requests.get(&id), self.request_usage.get(&id))
        else {
            return;
        };
        if usage.total() == 0 || !self.requests.insert(id.clone()) {
            return;
        }
        let payload = ended_request(&id, model, *started_ms, usage);
        self.steps.push_back(EngineStep::Event {
            kind: "claude.request".into(),
            payload,
        });
        self.steps
            .push_back(EngineStep::Usage(self.announced_usage()));
    }

    pub(super) fn handle(&mut self, message: Value, interrupting: bool) -> Result<(), EngineError> {
        match message["type"].as_str() {
            Some("control_request") => self.handle_request(&message)?,
            Some("system") if message["subtype"] == "init" => {
                self.check_init(&message)?;
                let reported = message["session_id"].as_str().filter(|id| !id.is_empty());
                if reported.is_none()
                    || self
                        .session_id
                        .as_deref()
                        .is_some_and(|id| Some(id) != reported)
                {
                    eprintln!(
                        "[orcharness] Claude ignored an init frame missing the active session id"
                    );
                    return Ok(());
                }
                // This session runs another mode than the one applied: until it is sent again,
                // no call counts as judged by its classifier (`judges_cells`). A frame of
                // another session, ignored above, changes nothing.
                let applied = self.applied_permission_mode.map(|mode| mode.wire());
                if message["permissionMode"]
                    .as_str()
                    .is_some_and(|mode| Some(mode) != applied)
                {
                    self.applied_permission_mode = None;
                }
                if self.session_id.is_none() {
                    self.session_id = reported.map(str::to_owned);
                }
                self.init_choice = Some(ModelChoice {
                    model_context: Default::default(),
                    model: message["model"]
                        .as_str()
                        .filter(|model| !model.is_empty() && *model != "<synthetic>")
                        .map(str::to_owned),
                    effort: message["effort"].as_str().map(str::to_owned),
                    fast: (message["fast_mode_state"] == "on")
                        .then(|| super::catalog::FAST_MODE.to_owned()),
                });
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
            }
            // Claude Code's own compaction (`SDKCompactBoundaryMessage`): orcharness neither
            // starts nor prevents it here, it only records each one with what the SDK says of it.
            Some("system") if message["subtype"] == "compact_boundary" => {
                let meta = &message["compact_metadata"];
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.compacted".into(),
                    payload: json!({
                        "trigger": meta["trigger"], "preTokens": meta["pre_tokens"],
                        "postTokens": meta["post_tokens"], "durationMs": meta["duration_ms"],
                    }),
                });
            }
            // Claude Code retries a failing API request itself (`SDKAPIRetryMessage`): said, so a
            // long wait on an overloaded API is not silence.
            Some("system") if message["subtype"] == "api_retry" => {
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.api_retry".into(),
                    payload: json!({
                        "attempt": message["attempt"], "maxRetries": message["max_retries"],
                        "retryDelayMs": message["retry_delay_ms"],
                        "errorStatus": message["error_status"], "error": message["error"],
                    }),
                });
            }
            Some("system") if message["subtype"] == "status" => {
                // A compaction that failed leaves no boundary: only this status says so.
                if message["compact_result"] == "failed" {
                    self.steps.push_back(EngineStep::Event {
                        kind: "claude.compaction_failed".into(),
                        payload: json!({ "error": message["compact_error"] }),
                    });
                }
                if message["permissionMode"].is_string()
                    && message["permissionMode"] != self.permission_mode.wire()
                {
                    // Not the mode asked for: sent again with the next prompt, and until then
                    // no call counts as judged by its classifier (`judges_cells`).
                    self.applied_permission_mode = None;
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
                if let Some(error) = message["error"].as_str() {
                    self.assistant_error = Some(error.to_owned());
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
                if !model.is_empty() && foreground_progress(&message) {
                    self.foreground_model = Some(model.to_owned());
                }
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
                    // A streamed request is journaled when its stream ends.
                    let streamed = self.streaming_request.as_deref() == Some(id.as_str());
                    if !streamed && self.requests.insert(id) {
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
                if message["resumed_from_incomplete_thinking"] == true {
                    self.steps.push_back(EngineStep::Event {
                        kind: "claude.thinking_resumed".into(),
                        payload: json!({ "id": message["message"]["id"].as_str(), "parent": parent.as_str() }),
                    });
                }
                let response = message["message"]["id"].as_str().unwrap_or_default();
                let mut text = String::new();
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let previous = self.take_thinking(response, parent.as_str());
                    let follows = !response.is_empty() && previous.is_some();
                    if let Some(last) = previous {
                        self.settle_thinking(last, block["type"] == "tool_use");
                    }
                    match block["type"].as_str() {
                        Some("text") => text += block["text"].as_str().unwrap_or_default(),
                        Some("thinking") => {
                            self.pending_thinking.push(LastThinking {
                                response: response.to_owned(),
                                parent: parent.as_str().map(str::to_owned),
                                text: block["thinking"].as_str().unwrap_or_default().to_owned(),
                                update: follows && parent.is_null() && updates_as_thinking(model),
                            });
                        }
                        Some("tool_use" | "server_tool_use") if self.web_search.is_some() => {
                            if block["name"] != "WebSearch" && block["name"] != "web_search" {
                                return Err(EngineError("tool forbidden during the Claude search".into()));
                            }
                        }
                        Some("web_search_tool_result") if self.web_search.is_some() && block["content"].is_array() => {
                            self.steps.push_back(EngineStep::Event {
                                kind: "web.search_performed".into(),
                                payload: Value::Null,
                            });
                        }
                        Some("tool_use")
                            if block["name"]
                                .as_str()
                                .is_some_and(|name| is_ours(&self.config.capabilities, name) || self.question_tool(name) || name == PROPOSE_PLAN_ID) => {}
                        // A sub-agent's own search: what it asked.
                        Some("tool_use")
                            if block["name"] == crate::WEB_SEARCH && self.config.native_search() =>
                        {
                            self.steps.push_back(EngineStep::Event {
                                kind: "web.search_performed".into(),
                                payload: json!({ "query": block["input"]["query"] }),
                            });
                        }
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
                        self.end_streamed_request();
                        self.awaiting_answer = self.config.mode == Mode::Orcharness;
                        self.streaming_request = event["message"]["id"].as_str().map(str::to_owned);
                        if let Some(model) = event["message"]["model"]
                            .as_str()
                            .filter(|model| !model.is_empty() && *model != "<synthetic>")
                        {
                            self.foreground_model = Some(model.to_owned());
                        }
                        if let Some((id, tokens)) = request_tokens(event) {
                            let model = event["message"]["model"].clone();
                            self.streamed_requests
                                .entry(id.to_owned())
                                .or_insert((now_ms(), model));
                            self.observe_usage(id, tokens);
                        }
                    }
                    Some("content_block_start")
                        if matches!(
                            event["content_block"]["type"].as_str(),
                            Some("text" | "tool_use")
                        ) =>
                    {
                        self.awaiting_answer = false;
                        let block = &event["content_block"];
                        if self.sdk_kernel_plan()
                            && block["type"] == "tool_use"
                            && block["name"] == PROPOSE_PLAN_ID
                        {
                            self.plan_preview = event["index"]
                                .as_u64()
                                .map(|index| (index, PlanPreview::Opening(String::new())));
                        }
                    }
                    Some("content_block_stop")
                        if self
                            .plan_preview
                            .as_ref()
                            .is_some_and(|(index, _)| event["index"].as_u64() == Some(*index)) =>
                    {
                        self.plan_preview = None;
                    }
                    Some("message_delta") => {
                        if let Some(known) = self
                            .streaming_request
                            .as_ref()
                            .and_then(|id| self.request_usage.get_mut(id))
                        {
                            merge_stream_delta(known, &event["usage"]);
                        }
                        if !interrupting
                            && self.awaiting_answer
                            && event["delta"]["stop_reason"] == "max_tokens"
                        {
                            self.awaiting_answer = false;
                            let resumable =
                                event["resumable"] == true || event["delta"]["resumable"] == true;
                            if resumable && self.thinking_resumptions < MAX_THINKING_RESUMPTIONS {
                                self.thinking_resumptions += 1;
                                self.steps.push_back(EngineStep::Event {
                                    kind: "claude.thinking_resumable".into(),
                                    payload: json!({ "id": self.streaming_request, "attempt": self.thinking_resumptions }),
                                });
                            } else {
                                self.reasoning_cut = true;
                            }
                        }
                    }
                    Some("message_stop") => {
                        self.end_streamed_request();
                        self.awaiting_answer = false;
                    }
                    _ => {}
                }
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
                        text: "Writing the sub-agents' instructions…".into(),
                    });
                }
                let delta = &message["event"]["delta"];
                if !interrupting
                    && event["type"] == "content_block_delta"
                    && delta["type"] == "input_json_delta"
                {
                    let active = self
                        .plan_preview
                        .as_mut()
                        .filter(|(index, _)| event["index"].as_u64() == Some(*index));
                    if let (Some((_, preview)), Some(chunk)) =
                        (active, delta["partial_json"].as_str())
                    {
                        let text = preview.push(chunk);
                        if !text.is_empty() {
                            self.steps.push_back(EngineStep::Delta {
                                kind: DeltaKind::Text,
                                text,
                            });
                        }
                    }
                }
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
                    if self.web_search.is_some()
                        && block["type"] == "tool_result"
                        && block["is_error"] != true
                        && block["tool_use_id"].is_string()
                    {
                        self.steps.push_back(EngineStep::Event {
                            kind: "web.search_performed".into(),
                            payload: Value::Null,
                        });
                    }
                    if block["type"] == "tool_result" && self.config.mode != Mode::Orcharness {
                        self.steps.push_back(EngineStep::Event {
                            kind: "claude.tool_result".into(),
                            payload: json!({
                                "toolUseId": block["tool_use_id"], "isError": block["is_error"],
                                "content": block["content"], "parent": message["parent_tool_use_id"],
                            }),
                        });
                    }
                    if self.tracks_cell_refusals()
                        && message["parent_tool_use_id"].is_null()
                        && block["type"] == "tool_result"
                        && block["is_error"] == true
                    {
                        if let (Some(id), Some(reason)) =
                            (block["tool_use_id"].as_str(), block["content"].as_str())
                        {
                            if !self.handled_permissions.contains(id) {
                                self.tool_errors.insert(id.to_owned(), reason.to_owned());
                            }
                        }
                    }
                }
            }
            Some("system")
                if self.tracks_cell_refusals()
                    && message["subtype"] == "permission_denied"
                    && message["tool_name"] == super::TOOL_ID
                    && message["agent_id"].is_null() =>
            {
                if let (Some(id), Some(reason)) =
                    (message["tool_use_id"].as_str(), message["message"].as_str())
                {
                    self.cell_refused(id, reason);
                }
            }
            Some("result") => {
                self.deadline = None;
                self.record_model_ran(&message);
                // A stream the turn's end cut: its request is still journaled.
                self.end_streamed_request();
                for last in std::mem::take(&mut self.pending_thinking) {
                    self.settle_thinking(last, false);
                }
                let permission_denials = message["permission_denials"].as_array();
                // The advisory frame includes the classifier's message. The result
                // also books denials whose advisory frame can be lost.
                if self.tracks_cell_refusals() && !was_interrupted(&message) {
                    for denial in permission_denials.into_iter().flatten() {
                        if let Some(id) = denial["tool_use_id"]
                            .as_str()
                            .filter(|_| denial["tool_name"] == super::TOOL_ID)
                        {
                            let reason = self.tool_errors.remove(id);
                            self.cell_refused(
                                id,
                                reason.as_deref().unwrap_or(
                                    "Claude Code refused the cell without reporting a reason.",
                                ),
                            );
                        }
                    }
                }
                self.tool_errors.clear();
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
                        // The SDK includes the refused tool's input in this list.
                        "permissionDenials": permission_denials.map(|denials| denials.iter().map(|denial| {
                            json!({"tool_name": denial["tool_name"], "tool_use_id": denial["tool_use_id"]})
                        }).collect::<Vec<_>>()),
                    }),
                });
                // Before a failure too: what a failed turn used counts.
                let usage = self.cumulative_usage(turn_tokens(
                    &self.provider_usage(),
                    &message["usage"],
                    self.model.as_deref(),
                ));
                self.request_usage.clear();
                self.steps.push_back(EngineStep::Usage(usage.clone()));
                self.turn_tokens = Some(usage);
                if message["is_error"] == true {
                    let detail = message["result"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| message["errors"].to_string());
                    let text = if self.auth_failed {
                        self.auth_failure(&detail)
                    } else {
                        format!("Claude turn failed: {detail}")
                    };
                    self.continuable = !self.auth_failed && continuable(&detail);
                    if !self.auth_failed {
                        self.refusal = super::refusal::classify(&super::refusal::Failed {
                            detail: &detail,
                            status: message["api_error_status"].as_i64(),
                            assistant_error: self.assistant_error.as_deref(),
                            rejected: self.rejected_window.as_ref(),
                        });
                    }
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
                // Only after a fallback asked for: without it, the model under test refused alone.
                self.refused_by_every_model |= self.config.refusal_fallback
                    && message["subtype"] == "model_refusal_no_fallback";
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
                if message["rate_limit_info"]["status"] == "rejected" {
                    self.rejected_window = Some(message["rate_limit_info"].clone());
                }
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
