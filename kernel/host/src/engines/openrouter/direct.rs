//! The direct API engines (OpenRouter, an OpenAI-compatible endpoint): the chat loop the host
//! drives itself, without an engine CLI, with `run_code` and the session's capability tools.
use super::{
    openrouter::Model,
    response::Response,
    transport::{Authorization, Request, Target, Wire},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use orcharness_kernel_core::engine::{
    compose_instructions, render_result_with_note, tool_input_schema, Capabilities, DeltaKind,
    Engine, EngineError, EngineExit, EngineStep, ModelChoice, TokenUsage, ToolResult,
    TOOL_DESCRIPTION,
};
#[cfg(test)]
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::image::ToolImage;
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

/// The provider a [`Direct`] engine speaks to: where, under which engine id (its events
/// are `<id>.usage`, `<id>.reasoning`), and how its catalog names models.
#[derive(Debug, Clone)]
pub struct Service {
    pub target: Target,
    pub id: &'static str,
    pub engine: &'static str,
    /// Put before a model's own id in the catalog the window reads (`openrouter/`).
    pub prefix: &'static str,
    /// Leave `max_tokens` out for a model that declares no output limit (declarative
    /// instances). OpenRouter always sends it, `0` included, as it always did.
    pub omit_unknown_output: bool,
    /// Send OpenRouter's prompt cache hints: a `session_id` per conversation, so every
    /// request of it reaches the same provider cache, and the top-level `cache_control`
    /// Anthropic models need to cache at all. Off for a declarative endpoint, which
    /// may refuse fields it does not know.
    pub cache_hints: bool,
}

impl Service {
    pub fn openrouter() -> Self {
        Self {
            target: Target::openrouter(),
            id: "openrouter",
            engine: "orcharness-openrouter",
            prefix: "openrouter/",
            omit_unknown_output: false,
            cache_hints: true,
        }
    }

    fn name(&self) -> &str {
        &self.target.name
    }
}

pub struct Direct {
    service: Service,
    key: Authorization,
    models: Vec<Model>,
    selected: usize,
    grok_options: BTreeMap<String, crate::accounts::grok::ModelOptions>,
    choice: ModelChoice,
    capabilities: Capabilities,
    history: Vec<Value>,
    /// Length of the shared prefix with the preceding request trace.
    traced_messages: Option<usize>,
    /// The current user message begins here. Earlier turns may be discarded.
    turn_start: usize,
    recovered_overflow: bool,
    tools: Vec<Value>,
    request: Option<Request>,
    response: Response,
    ready: VecDeque<EngineStep>,
    calls: VecDeque<EngineStep>,
    awaiting: Option<String>,
    images: Vec<ToolImage>,
    usage: TokenUsage,
    active: bool,
    empty_replies: u8,
    response_index: u64,
    prompt_accepted: bool,
    reported_model: Option<String>,
    failed: Option<EngineExit>,
    request_usage: TokenUsage,
    mode: PermissionMode,
    /// This conversation's sticky routing key: random, it names nothing of the user.
    session: String,
}

/// 128 random bits in hex: OpenRouter accepts up to 256 characters.
fn session_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("session identifier unavailable: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl Direct {
    pub fn new(
        service: Service,
        key: impl Into<Authorization>,
        models: Vec<Model>,
        capabilities: Capabilities,
        rules: Option<&str>,
        notes: Option<&str>,
    ) -> Result<Self, String> {
        if models.is_empty() {
            return Err(format!("{} catalog empty", service.name()));
        }
        let run_code_description = if capabilities.host_command {
            capabilities.tool_description()
        } else {
            TOOL_DESCRIPTION.to_owned()
        };
        let mut tools = vec![
            json!({"type":"function","function":{"name":"run_code","description":run_code_description,"parameters":tool_input_schema()}}),
        ];
        tools.extend(capabilities.tools().into_iter().map(|t| json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.input_schema}})));
        let instructions = compose_instructions(&capabilities.instructions(), rules, notes);
        let response = Response::new(
            service.name(),
            service.id == crate::providers::declarative::DRIVER,
        );
        Ok(Self {
            service,
            key: key.into(),
            models,
            selected: 0,
            grok_options: BTreeMap::new(),
            choice: ModelChoice::default(),
            capabilities,
            traced_messages: None,
            turn_start: 1,
            recovered_overflow: false,
            history: vec![json!({"role":"system","content":instructions})],
            tools,
            request: None,
            response,
            ready: VecDeque::new(),
            calls: VecDeque::new(),
            awaiting: None,
            images: Vec::new(),
            usage: TokenUsage::default(),
            active: false,
            empty_replies: 0,
            response_index: 0,
            prompt_accepted: false,
            reported_model: None,
            failed: None,
            request_usage: TokenUsage::default(),
            mode: PermissionMode::Auto,
            session: session_id()?,
        })
    }

    pub(super) fn with_grok_options(
        mut self,
        options: BTreeMap<String, crate::accounts::grok::ModelOptions>,
    ) -> Self {
        self.grok_options = options;
        self
    }

    fn window(&self) -> u64 {
        self.choice
            .model_context
            .window
            .unwrap_or(self.models[self.selected].context)
    }

    fn begin_request(
        &mut self,
        recovery: bool,
        before_send: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let model = &self.models[self.selected];
        if !self.images.is_empty() {
            if !model.images {
                return Err(EngineError(format!(
                    "this {} model does not support images; choose a compatible model",
                    self.service.name()
                )));
            }
            let images:Vec<Value>=self.images.drain(..).map(|img| json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{}",img.mime_type,STANDARD.encode(img.data.as_ref()))}})).collect();
            self.history.push(json!({"role":"user","content":images}));
        }
        self.request_usage = TokenUsage::default();
        let body = self.request_body();
        let trace = self.traced_messages.map(|previous| {
            let frame: serde_json::Map<String, Value> = body
                .as_object()
                .expect("request body")
                .iter()
                .filter(|(k, _)| k.as_str() != "messages")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            EngineStep::Event {
                kind: format!("{}.request_trace", self.service.id),
                payload: json!({"session":self.session,"frame":frame,"keep":previous,"append":self.history[previous..]}),
            }
        });
        // A missing login or a rejected refresh must leave a durable
        // admission unsent. Resolve the token before marking dispatch.
        let authorization = self.key.resolve(&self.service.target, &self.session)?;
        before_send()?;
        self.request = Some(
            Request::start(&self.service.target, authorization, body, recovery)
                .map_err(EngineError)?,
        );
        if let Some(trace) = trace {
            self.ready.push_back(trace);
            self.traced_messages = Some(self.history.len());
        }
        Ok(())
    }

    /// Between turns only. Keep the system prefix, the user requests and the
    /// final answers in their own roles. Omit whole tool exchanges, never one
    /// side of a call. The journal and the accounting totals remain intact.
    fn compact_completed(&mut self, reason: &str) -> Option<Value> {
        const EXCERPT: usize = 4096;
        const MAX_MESSAGES: usize = 32;
        let before = self.history.len();
        let mut shortened = 0;
        let mut kept = VecDeque::new();
        for message in self.history.iter().skip(1).rev() {
            if !matches!(message["role"].as_str(), Some("assistant" | "user"))
                || !message["tool_calls"].is_null()
            {
                continue;
            }
            let Some(text) = message["content"].as_str() else {
                continue;
            };
            let mut item = message.clone();
            if text.len() > EXCERPT + 64 {
                let head = text.floor_char_boundary(EXCERPT / 2);
                let tail = text.ceil_char_boundary(text.len() - EXCERPT / 2);
                item["content"] = json!(format!(
                    "{}\n[... earlier content omitted ...]\n{}",
                    &text[..head],
                    &text[tail..]
                ));
                shortened += 1;
            }
            kept.push_front(item);
            if kept.len() >= MAX_MESSAGES && message["role"] == "user" {
                break;
            }
        }
        let dropped = before - 1 - kept.len();
        if kept.is_empty() || (dropped == 0 && shortened == 0) {
            return None;
        }
        self.history.truncate(1);
        self.history.extend(kept);
        self.turn_start = self.history.len();
        self.traced_messages = self.traced_messages.map(|n| n.min(1));
        self.request_usage = TokenUsage::default();
        Some(json!({"reason":reason, "droppedMessages":dropped,"shortenedMessages":shortened}))
    }

    fn recover_context(&mut self, error: &str) -> Result<EngineStep, EngineError> {
        const TOOL_RESULT_LIMIT: usize = 4096;
        const EDGE_BYTES: usize = 2000;
        const OMISSION: &str = "\n[... tool output omitted to fit the context window ...]\n";

        if self.recovered_overflow {
            return Err(EngineError(format!("{error} after context compaction")));
        }
        if self.response.has_visible_output() {
            return Err(EngineError(format!("{error} after generation started")));
        }

        // Keep instructions and the complete current turn structure. A tool call
        // and its result stay paired, as do the prompt and any attached content.
        let dropped = self.turn_start - 1;
        self.history.drain(1..self.turn_start);
        self.turn_start = 1;
        let mut shortened = 0;
        for message in &mut self.history[self.turn_start..] {
            if message["role"] != "tool" {
                continue;
            }
            let Some(text) = message["content"].as_str() else {
                continue;
            };
            if text.len() <= TOOL_RESULT_LIMIT {
                continue;
            }
            let head = text.floor_char_boundary(EDGE_BYTES);
            let tail = text.ceil_char_boundary(text.len() - EDGE_BYTES);
            message["content"] = json!(format!("{}{OMISSION}{}", &text[..head], &text[tail..]));
            shortened += 1;
        }
        if dropped == 0 && shortened == 0 {
            return Err(EngineError(format!(
                "{error}: no context could be compacted"
            )));
        }
        if let Some(keep) = &mut self.traced_messages {
            *keep = (*keep).min(self.turn_start);
        }
        self.recovered_overflow = true;
        self.request.take();
        // A failed SSE request may have buffered incomplete tool arguments.
        self.response = Response::new(
            self.service.name(),
            self.service.id == crate::providers::declarative::DRIVER,
        );
        self.begin_request(true, &mut || Ok(()))?;
        Ok(EngineStep::Event {
            kind: format!("{}.context_compacted", self.service.id),
            payload: json!({"droppedMessages":dropped,"shortenedToolResults":shortened}),
        })
    }

    fn request_body(&self) -> Value {
        let model = &self.models[self.selected];
        let mut body = json!({"model":model.id,"messages":self.history,"tools":self.tools,"tool_choice":"auto","parallel_tool_calls":false,
            "stream":true,"stream_options":{"include_usage":true}});
        if let Some(effort) = &self.choice.effort {
            body["reasoning_effort"] = json!(effort);
        }
        // A declarative model without an output limit leaves it to its endpoint;
        // OpenRouter's body stays the one it always sent.
        if model.output > 0 || !self.service.omit_unknown_output {
            body["max_tokens"] = json!(model.output.min(32768));
        }
        if self.service.cache_hints {
            body["session_id"] = json!(self.session);
            // Anthropic caches nothing without a breakpoint; the top-level one moves
            // with the conversation. Other providers cache on their own.
            if model.id.starts_with("anthropic/") {
                body["cache_control"] = json!({"type":"ephemeral"});
            }
        }
        body
    }

    fn report_usage(&mut self, usage: TokenUsage, cache_measured: bool) {
        let delta = usage.since(&self.request_usage);
        self.request_usage = usage;
        if delta.total() == 0 {
            return;
        }
        self.usage.model = delta.model.clone();
        self.usage.add(&delta);
        self.ready
            .push_back(EngineStep::Usage(vec![self.usage.clone()]));
        // One event per request: the bench follows the prompt cache request by request.
        let prompt = delta.input + delta.cache_read + delta.cache_write + delta.cache_write_long;
        let model = &self.models[self.selected];
        let mut report = json!({
            "model": format!("{}{}", self.service.prefix, model.id),
            "totalTokens": delta.total(),
            "inputTokens": prompt,
            "cacheWriteTokens": delta.cache_write + delta.cache_write_long,
        });
        // The accounting total includes every input token even if the provider
        // omits its cache breakdown. Only a measured zero means no cache read.
        if cache_measured {
            report["cachedInputTokens"] = json!(delta.cache_read);
        }
        if self.window() > 0 {
            report["contextWindow"] = json!(self.window());
        }
        // A provider can update the same request several times. Preserve the accounting
        // delta above, but show the entire latest request in the context meter.
        if self.request_usage.total() != delta.total() {
            report["requestTokens"] = json!(self.request_usage.total());
        }
        self.ready.push_back(EngineStep::Event {
            kind: format!("{}.usage", self.service.id),
            payload: json!({"usage":report}),
        });
    }

    fn advance(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            let id = match &result {
                ToolResult::Denied { id, .. } | ToolResult::Completed { id, .. } => id,
            };
            if self.awaiting.as_deref() != Some(id) {
                return Err(EngineError(format!(
                    "unexpected {} tool result",
                    self.service.name()
                )));
            }
            // One text per tool message: the turn-limit note stays text, after the output.
            let (_, text) = render_result_with_note(&result);
            self.history
                .push(json!({"role":"tool","tool_call_id":id,"content":text}));
            self.images.extend(result.images().iter().cloned());
            self.awaiting = None;
        } else if self.awaiting.is_some() {
            return Err(EngineError(format!(
                "missing {} tool result",
                self.service.name()
            )));
        }
        if let Some(step) = self.ready.pop_front() {
            return Ok(step);
        }
        if let Some(step) = self.calls.pop_front() {
            if let EngineStep::UseTool { id, .. } = &step {
                self.awaiting = Some(id.clone());
            }
            return Ok(step);
        }
        if !self.active {
            return Ok(EngineStep::Done);
        }
        if self.request.is_none() {
            self.begin_request(false, &mut || Ok(()))?;
            if let Some(event) = self.ready.pop_front() {
                return Ok(event);
            }
        }
        loop {
            let wire = self
                .request
                .as_ref()
                .expect("request started")
                .receiver
                .recv_timeout(Duration::from_millis(200));
            match wire {
                Ok(Wire::Chunk(value)) => {
                    let reported = if self.reported_model.is_none() {
                        value["model"]
                            .as_str()
                            .filter(|model| !model.is_empty())
                            .map(|model| format!("{}{model}", self.service.prefix))
                    } else {
                        None
                    };
                    self.ready.extend(self.response.chunk(value)?);
                    self.prompt_accepted = true;
                    if let Some(model) = reported {
                        self.reported_model = Some(model);
                    }
                    if let Some(usage) = self.response.usage(&self.models[self.selected].id) {
                        self.report_usage(usage, self.response.measured_cache_read().is_some());
                    }
                    if let Some(step) = self.ready.pop_front() {
                        return Ok(step);
                    }
                }
                Ok(Wire::Done) => {
                    let recovery = self.request.take().expect("request completed").recovery;
                    let fresh = Response::new(
                        self.service.name(),
                        self.service.id == crate::providers::declarative::DRIVER,
                    );
                    let response = std::mem::replace(&mut self.response, fresh);
                    let cached_input = response.measured_cache_read();
                    let response =
                        response.finish(&self.capabilities, &self.models[self.selected].id)?;

                    self.response_index += 1;
                    let mut measurement = json!({"responseIndex": self.response_index});
                    if self.capabilities.meter {
                        let input = response.usage.as_ref().map(|u| u.total() - u.output);
                        measurement["inputTokens"] = json!(input);
                        measurement["cachedInputTokens"] = json!(cached_input);
                        measurement["outputTokens"] =
                            json!(response.usage.as_ref().map(|u| u.output));
                    }
                    self.ready.push_back(EngineStep::Event {
                        kind: format!("{}.response_usage", self.service.id),
                        payload: measurement,
                    });
                    if let Some(usage) = response.usage {
                        self.report_usage(usage, cached_input.is_some());
                    }
                    if response.text.trim().is_empty() && response.pending.is_empty() {
                        if recovery {
                            return Err(EngineError(
                                "provider returned an empty answer after context compaction".into(),
                            ));
                        }
                        self.empty_replies += 1;
                        if self.empty_replies >= 3 {
                            return Err(EngineError(
                                "three empty answers in a row from the provider".into(),
                            ));
                        }
                        return Ok(EngineStep::Event {
                            kind: format!("{}.empty_response", self.service.id),
                            payload: json!({"attempt": self.empty_replies}),
                        });
                    }
                    self.empty_replies = 0;
                    self.history.push(response.message);
                    if !response.reasoning.is_empty() {
                        self.ready.push_back(EngineStep::Event {
                            kind: format!("{}.reasoning", self.service.id),
                            payload: json!({"text":response.reasoning}),
                        });
                    }
                    if !response.text.is_empty() {
                        self.ready.push_back(EngineStep::Say {
                            text: response.text,
                        });
                    }
                    self.active = !response.pending.is_empty();
                    self.calls = response.pending;
                    return self.advance(None);
                }
                Ok(Wire::Retry {
                    attempt,
                    delay,
                    detail,
                }) => {
                    return Ok(EngineStep::Event {
                        kind: format!("{}.retry", self.service.id),
                        payload: json!({"attempt":attempt,"waitSeconds":delay,"reason":detail}),
                    })
                }
                Ok(Wire::ContextOverflow(error)) => return self.recover_context(&error),
                Ok(Wire::Error(error)) => return Err(EngineError(error)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Ok(EngineStep::Delta {
                        kind: DeltaKind::Text,
                        text: String::new(),
                    })
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(EngineError(format!(
                        "{} connection interrupted without an end of answer",
                        self.service.name()
                    )))
                }
            }
        }
    }
}

impl Engine for Direct {
    fn set_request_trace(&mut self, enabled: bool) {
        if enabled {
            self.traced_messages.get_or_insert(0);
        } else {
            self.traced_messages = None;
        }
    }

    fn name(&self) -> &str {
        self.service.engine
    }
    fn id(&self) -> &str {
        self.service.id
    }
    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        if self.active {
            return Err(EngineError("the model cannot change during a turn".into()));
        }
        let grok = self.service.id == "grok";
        if choice.fast.is_some() || (!grok && choice.effort.is_some()) {
            return Err(EngineError(
                "effort and fast mode not offered by this provider".into(),
            ));
        }
        let selected = match choice.model.as_deref().filter(|id| *id != "default") {
            Some(id) => self
                .models
                .iter()
                .position(|m| {
                    id.strip_prefix(self.service.prefix)
                        .is_some_and(|own| own == m.id)
                })
                .ok_or_else(|| {
                    EngineError(format!(
                        "model missing from the {} catalog with tools",
                        self.service.name()
                    ))
                })?,
            None => 0,
        };
        let model = &self.models[selected];
        let options = self.grok_options.get(&model.id);
        if choice
            .effort
            .as_ref()
            .is_some_and(|effort| !options.is_some_and(|o| o.efforts.contains(effort)))
        {
            return Err(EngineError(
                "reasoning effort unavailable for this Grok model".into(),
            ));
        }
        let context = choice.model_context;
        context.validate()?;
        if !context.is_default()
            && (!grok
                || options.is_none()
                || context
                    .window
                    .is_some_and(|window| !options.is_some_and(|o| o.windows.contains(&window)))
                || matches!(context.auto_compact, orcharness_kernel_core::engine::AutoCompact::Tokens(n)
                if n > context.window.unwrap_or(model.context)))
        {
            return Err(EngineError(
                "context setting unavailable for this model".into(),
            ));
        }
        self.selected = selected;
        self.choice = choice.clone();
        Ok(())
    }
    fn compact_history(&mut self) -> Result<Option<Value>, EngineError> {
        if self.service.id != "grok" {
            return Ok(None);
        }
        if self.active || self.failed.is_some() {
            return Err(EngineError(
                "compaction needs an idle Grok conversation".into(),
            ));
        }
        self.compact_completed("manual")
            .map(Some)
            .ok_or_else(|| EngineError("no completed Grok history to reduce".into()))
    }
    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.mode = mode;
        Ok(())
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        if self.failed.is_some() || self.active {
            return Err(EngineError(
                "API session interrupted: reopen the session to resume from its journal".into(),
            ));
        }
        if self.service.id == "grok"
            && self
                .choice
                .model_context
                .auto_compact
                .threshold(self.window(), 70)
                .is_some_and(|limit| self.request_usage.total() >= limit)
        {
            if let Some(payload) = self.compact_completed("threshold") {
                self.ready.push_back(EngineStep::Event {
                    kind: "grok.context_compacted".into(),
                    payload,
                });
            }
        }
        self.usage = TokenUsage::default();
        self.prompt_accepted = false;
        self.reported_model = None;
        self.turn_start = self.history.len();
        self.recovered_overflow = false;
        self.history.push(
            json!({"role":"user","content":format!("{}\n\n{}",self.mode.engine_note(),prompt)}),
        );
        self.active = true;
        Ok(())
    }
    fn dispatch_turn(
        &mut self,
        prompt: &str,
        before_send: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        self.start_turn(prompt)?;
        if let Err(error) = self.begin_request(false, before_send) {
            self.history.truncate(self.turn_start);
            self.active = false;
            return Err(error);
        }
        Ok(())
    }
    fn prompt_accepted(&self) -> bool {
        self.prompt_accepted
    }
    fn confirms_model_in_turn(&self) -> bool {
        true
    }
    fn confirmed_model_for_turn(&self) -> Option<ModelChoice> {
        self.reported_model.clone().map(|model| ModelChoice {
            model: Some(model),
            ..self.choice.clone()
        })
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        let result = self.advance(last);
        if result.is_err() {
            self.abandon_turn("API error");
            self.failed = Some(EngineExit::stopped("API conversation interrupted", false));
        }
        result
    }
    fn exited(&mut self) -> Option<EngineExit> {
        self.failed.clone()
    }
    fn abandon_turn(&mut self, reason: &str) {
        self.request.take();
        self.ready.clear();
        self.calls.clear();
        self.awaiting = None;
        self.images.clear();
        self.active = false;
        self.failed = Some(EngineExit::stopped(reason, true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_stream_confirms_only_the_model_the_provider_reports() {
        let mut engine = engine();
        engine.start_turn("First").unwrap();
        engine.request = Some(Request::scripted(vec![
            json!({"model":"provider/confirmed", "choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}),
        ]));
        assert!(matches!(
            engine.next(None).unwrap(),
            EngineStep::Delta { .. }
        ));
        assert_eq!(
            engine
                .confirmed_model_for_turn()
                .and_then(|choice| choice.model),
            Some("openrouter/provider/confirmed".into()),
        );
        while !matches!(engine.next(None).unwrap(), EngineStep::Done) {}

        engine.start_turn("Second").unwrap();
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}),
        ]));
        assert!(matches!(
            engine.next(None).unwrap(),
            EngineStep::Delta { .. }
        ));
        assert_eq!(engine.confirmed_model_for_turn(), None);
    }

    #[test]
    fn mail_prompt_acceptance_waits_for_a_valid_provider_event_and_survives_stream_failure() {
        for (events, accepted) in [
            (vec![Wire::Error("connection refused".into())], false),
            (vec![Wire::Error("HTTP 401".into())], false),
            (vec![Wire::Chunk(json!({"error":{"code":403}}))], false),
            (
                vec![
                    Wire::Chunk(json!({"choices":[]})),
                    Wire::Error("stream disconnected".into()),
                ],
                true,
            ),
        ] {
            let mut engine = engine();
            engine.start_turn("Read this mail").unwrap();
            assert!(
                !engine.prompt_accepted(),
                "local preparation is not acceptance"
            );
            engine.request = Some(Request::scripted_wire(events));
            assert!(engine.next(None).is_err());
            assert_eq!(engine.prompt_accepted(), accepted);
        }
        let mut engine = engine();
        engine.start_turn("First").unwrap();
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}),
        ]));
        assert!(matches!(
            engine.next(None).unwrap(),
            EngineStep::Delta { .. }
        ));
        assert!(engine.prompt_accepted());
        while !matches!(engine.next(None).unwrap(), EngineStep::Done) {}
        engine.start_turn("Second").unwrap();
        assert!(
            !engine.prompt_accepted(),
            "acceptance resets for each prompt"
        );
    }
    fn engine() -> Direct {
        Direct::new(
            Service::openrouter(),
            SecretValue::new("test-only".into()),
            vec![Model {
                id: "maker/model".into(),
                name: "Model".into(),
                context: 131072,
                output: 8192,
                images: false,
            }],
            Capabilities::from_flags(&Default::default()),
            Some("Project rules"),
            None,
        )
        .unwrap()
    }

    /// After a turn is taken back (`turnHistoryProtocol`) the session goes on in a new engine:
    /// its recap is all a direct engine (OpenRouter, Grok) sends of the turns before.
    #[test]
    fn a_new_conversation_sends_the_remaining_turns_and_not_the_one_taken_back() {
        use orcharness_kernel_store::journal::Event;
        let event = |seq, turn, kind: &str, payload| Event {
            seq,
            turn,
            ts_ms: seq,
            task_id: "desk-history".into(),
            kind: kind.into(),
            payload,
        };
        let said = |seq, turn, prompt: &str, answer: &str| {
            [
                event(seq, Some(turn), "turn.started", json!({"consigne":prompt})),
                event(
                    seq + 1,
                    Some(turn),
                    "engine.message",
                    json!({"text":answer}),
                ),
                event(seq + 2, Some(turn), "turn.finished", json!({})),
            ]
        };
        let mut events = vec![event(1, None, "task.created", json!({"base":"b0"}))];
        events.extend(said(2, 1, "First request", "First answer"));
        events.extend(said(5, 2, "Second request", "Second answer"));
        events.push(event(
            8,
            None,
            "checkpoint.restored",
            json!({"backup":"b1","turnEdit":{"turn":2,"reverted":true,"files":"kept"}}),
        ));
        let recap = orcharness_kernel_core::harness::renewed_recap(&events);
        let former = engine();
        let mut engine = Direct::new(
            Service::openrouter(),
            SecretValue::new("test-only".into()),
            former.models,
            Capabilities::from_flags(&Default::default()),
            None,
            Some(&recap),
        )
        .unwrap();
        engine.start_turn("Third request").unwrap();
        let body = engine.request_body().to_string();
        for kept in ["First request", "First answer", "Third request"] {
            assert!(body.contains(kept), "{kept}: {body}");
        }
        assert!(!body.contains("Second"), "{body}");
    }

    #[test]
    fn overflow_after_tool_output_retries_only_the_failed_inference() {
        let mut engine = engine();
        engine.models[0].images = true;
        let image_url = crate::attachments::tests::png_url(1, 1);
        let (target, fixture) = Target::fixture(
            "OpenRouter fixture",
            vec![
                sse(
                    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"one","function":{"name":"run_code","arguments":"{\"code\":\"1+1\"}"}}]},"finish_reason":"tool_calls"}]}),
                ),
                format!(
                    "data: {}\n\n{}",
                    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"incomplete","function":{"name":"run_code","arguments":"{"}}]}}]}),
                    overflow()
                ),
                sse(json!({"choices":[{"delta":{"content":"finished"},"finish_reason":"stop"}]})),
            ],
        );
        engine.service.target = target;
        engine.set_request_trace(true);
        let prompt = "Inspect the attachment at .orcharness-attachments/notes.txt";
        engine.start_turn(prompt).unwrap();
        let mut last = None;
        let mut calls = 0;
        let mut spoken = String::new();
        let mut retry_trace = None;
        loop {
            match engine.next(last.take()).unwrap() {
                EngineStep::UseTool { id, .. } => {
                    calls += 1;
                    last = Some(ToolResult::Completed {
                        id,
                        output: json!({"stdout":format!("first{}last", "été".repeat(3000))}),
                        images: vec![ToolImage::from_data_url(&image_url, "pixel.png").unwrap()],
                    });
                }
                EngineStep::Event { kind, payload } if kind == "openrouter.request_trace" => {
                    retry_trace = Some(payload);
                }
                EngineStep::Say { text } => spoken.push_str(&text),
                EngineStep::Done => break,
                _ => {}
            }
        }
        assert_eq!(calls, 1);
        assert_eq!(spoken, "finished");
        let fixture = fixture.lock().unwrap();
        let [first, rejected, retry] = fixture.requests.as_slice() else {
            panic!("expected one tool request, one overflow, and one recovery");
        };
        assert!(retry.len() + 10 * 1024 < rejected.len());
        let [first, rejected, retry] =
            [first, rejected, retry].map(|body| serde_json::from_slice::<Value>(body).unwrap());
        assert_eq!(retry["session_id"], first["session_id"]);
        assert_eq!(retry["messages"][0], first["messages"][0]);
        assert_eq!(retry["messages"][1], first["messages"][1]);
        assert!(retry["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with(prompt));
        assert_eq!(retry["messages"][2], rejected["messages"][2]);
        assert_eq!(retry["messages"][2]["tool_calls"][0]["id"], "one");
        assert_eq!(retry["messages"][3]["role"], "tool");
        assert_eq!(retry["messages"][3]["tool_call_id"], "one");
        assert_eq!(retry["messages"][4], rejected["messages"][4]);
        assert_eq!(
            retry["messages"][4]["content"][0]["image_url"]["url"],
            image_url
        );
        assert_eq!(retry["messages"].as_array().unwrap().len(), 5);
        let result = retry["messages"][3]["content"].as_str().unwrap();
        assert!(result.len() <= 4096);
        assert!(result.contains("first") && result.contains("last"));
        assert!(result.contains("tool output omitted to fit the context window"));
        let trace = retry_trace.unwrap();
        assert_eq!(trace["keep"], 1);
        let mut reconstructed = trace["frame"].clone();
        let mut messages = vec![rejected["messages"][0].clone()];
        messages.extend_from_slice(trace["append"].as_array().unwrap());
        reconstructed["messages"] = json!(messages);
        assert_eq!(retry, reconstructed);
    }

    fn sse(chunk: Value) -> String {
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    }

    fn overflow() -> String {
        sse(
            json!({"error":{"code":400,"metadata":{"error_type":"context_length_exceeded"}},"choices":[{"delta":{},"finish_reason":"error"}]}),
        )
    }

    #[test]
    fn overflow_recovery_stops_without_a_third_inference() {
        for (replies, expected_requests, reason) in [
            (
                vec![overflow(), overflow()],
                2,
                "context length exceeded after context compaction",
            ),
            (
                vec![
                    overflow(),
                    sse(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
                ],
                2,
                "empty answer after context compaction",
            ),
            (
                vec![sse(
                    json!({"error":{"code":"invalid_request_error","message":"context_length_exceeded"}}),
                )],
                1,
                "interrupted the generation (provider error)",
            ),
            (
                vec![format!(
                    "data: {}\n\n{}",
                    json!({"choices":[{"delta":{"content":"partial"}}]}),
                    overflow()
                )],
                1,
                "context length exceeded after generation started",
            ),
        ] {
            let mut replies = replies;
            replies.insert(0, sse(json!({"choices":[{"delta":{"content":"Earlier answer"},"finish_reason":"stop"}]})));
            let (target, fixture) = Target::fixture("OpenRouter fixture", replies);
            let mut engine = engine();
            engine.service.target = target;
            engine.start_turn("Earlier prompt").unwrap();
            while !matches!(engine.next(None).unwrap(), EngineStep::Done) {}
            engine.start_turn("Current prompt").unwrap();
            let error = loop {
                match engine.next(None) {
                    Err(error) => break error,
                    Ok(EngineStep::Done) => panic!("expected terminal error: {reason}"),
                    Ok(_) => {}
                }
            };
            assert!(error.0.contains(reason), "{error}");
            assert!(engine.exited().is_some());
            assert_eq!(
                fixture.lock().unwrap().requests.len(),
                1 + expected_requests
            );
        }
    }

    #[test]
    fn overflow_with_only_protected_context_is_terminal() {
        let (target, fixture) = Target::fixture("OpenRouter fixture", vec![overflow()]);
        let mut engine = engine();
        engine.service.target = target;
        engine.start_turn("Original prompt").unwrap();
        let error = engine.next(None).unwrap_err();
        assert!(error.0.contains("no context could be compacted"), "{error}");
        assert!(engine.exited().is_some());
        assert_eq!(fixture.lock().unwrap().requests.len(), 1);
    }

    #[test]
    fn overflow_recovery_preserves_the_task_journal_and_tool_side_effect() {
        use crate::attachments::{self, AttachmentInput, Turn};
        use orcharness_kernel_core::flags::Flags;
        use orcharness_kernel_core::harness::{Harness, HarnessConfig, NullSink};
        use orcharness_kernel_core::permissions::{Decision, StaticApprover};
        use std::{fs, sync::Arc};

        let Some(_) = orcharness_kernel_sandbox::testing::backend_or_skip() else {
            return;
        };
        let dir =
            tempfile::tempdir_in(orcharness_kernel_sandbox::testing::sandbox_temp_root()).unwrap();
        let project = dir.path().join("project");
        fs::create_dir(&project).unwrap();
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.flags = Flags::load(&config.data_dir, Some("runtime.trace=on"), &[]).unwrap();
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness
            .create_task_in_folder(&project, "overflow-fixture")
            .unwrap();
        let task_id = task.id.clone();

        let code = "with open('invocations.txt', 'a') as f:\n    f.write('ran\\n')\nprint('start' + 'x' * 8192 + 'end')";
        let (target, fixture) = Target::fixture(
            "OpenRouter fixture",
            vec![
                sse(
                    json!({"choices":[{"delta":{"content":"Earlier answer"},"finish_reason":"stop"}]}),
                ),
                sse(
                    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"once","function":{"name":"run_code","arguments":json!({"code":code}).to_string()}}]},"finish_reason":"tool_calls"}]}),
                ),
                overflow(),
                sse(
                    json!({"choices":[{"delta":{"content":"Finished after recovery"},"finish_reason":"stop"}]}),
                ),
            ],
        );
        let mut engine = engine();
        engine.service.target = target;
        harness
            .run_turn(&mut task, "Earlier prompt", &mut engine)
            .unwrap();
        let earlier = harness.journal().task_events(&task_id).unwrap();

        let prompt = "Use the attached notes";
        let mut turn = Turn::mail();
        turn.consigne = prompt.into();
        turn.attachments = attachments::decode(vec![AttachmentInput {
            name: "notes.txt".into(),
            content: "data:text/plain;base64,YXR0YWNobWVudA==".into(),
        }])
        .unwrap();
        crate::session::run_with_images(&harness, &mut task, &mut engine, turn, None, false)
            .unwrap();

        assert_eq!(task.id, task_id);
        assert_eq!(task.turn(), 2);
        assert_eq!(
            fs::read_to_string(project.join("invocations.txt")).unwrap(),
            "ran\n"
        );
        let events = harness.journal().task_events(&task_id).unwrap();
        assert!(events.len() > earlier.len());
        for (old, current) in earlier.iter().zip(&events) {
            assert_eq!(
                (old.seq, &old.kind, &old.payload),
                (current.seq, &current.kind, &current.payload)
            );
        }
        let current = &events[earlier.len()..];
        assert!(current.iter().all(|event| event.task_id == task_id));
        let one = |kind| {
            let mut matching = current.iter().filter(|event| event.kind == kind);
            let event = matching.next().unwrap();
            assert!(matching.next().is_none(), "duplicate {kind}");
            assert_eq!(event.turn, Some(2));
            &event.payload
        };
        let started = one("turn.started");
        assert_eq!(started["editorPrompt"], prompt);
        let joined = started["consigne"].as_str().unwrap();
        let path = joined.lines().last().unwrap().strip_prefix("- ").unwrap();
        assert_eq!(fs::read(project.join(path)).unwrap(), b"attachment");
        assert_eq!(one("tool.requested")["toolId"], "once");
        assert_eq!(one("kernel.exec")["toolId"], "once");
        let handoff = one("runtime.tool_result_handoff");
        assert_eq!(handoff["toolId"], "once");
        assert!(handoff["output"]["stdout"]
            .as_str()
            .unwrap()
            .contains(&"x".repeat(8192)));
        assert_eq!(
            one("engine.openrouter.context_compacted"),
            &json!({"droppedMessages":2,"shortenedToolResults":1})
        );
        assert_eq!(one("turn.finished")["executed"], 1);

        let fixture = fixture.lock().unwrap();
        let [_, _, rejected, retry] = fixture.requests.as_slice() else {
            panic!("expected one previous turn and three requests for the current turn");
        };
        assert!(retry.len() < rejected.len());
        let [rejected, retry] =
            [rejected, retry].map(|body| serde_json::from_slice::<Value>(body).unwrap());
        assert_eq!(retry["messages"][1], rejected["messages"][3]);
        assert!(retry["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with(joined));
        assert_eq!(retry["messages"][2], rejected["messages"][4]);
        assert_eq!(retry["messages"][3]["tool_call_id"], "once");
    }
    #[test]
    fn a_coordinator_gets_the_worker_tools_and_no_removed_one() {
        let engine = engine();
        let caps = Capabilities {
            workers: true,
            ..Default::default()
        };
        // Rebuilt with the same provider and models, only changing capabilities.
        let engine = Direct::new(
            engine.service.clone(),
            engine.key.clone(),
            engine.models.clone(),
            caps,
            None,
            None,
        )
        .unwrap();
        let body = engine.request_body();
        let names: Vec<_> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(names.iter().any(|name| name == "spawn_task"));
        for removed in ["send_task", "answer", "ask_coordinator"] {
            assert!(!names.iter().any(|name| name == removed), "{removed}");
            assert!(!engine.capabilities.offers(removed), "{removed}");
        }
    }

    #[test]
    fn empty_replies_keep_the_request_and_stop_after_three_attempts() {
        let mut engine = engine();
        engine.start_turn("inspect").unwrap();
        let body = engine.request_body();
        for attempt in 1..=3 {
            engine.request_usage = TokenUsage::default();
            engine.request = Some(Request::scripted(vec![json!({
                "choices":[{"delta":{}, "finish_reason":"stop"}],
                "usage":{"prompt_tokens":4,"completion_tokens":1}
            })]));
            loop {
                match engine.next(None) {
                    Ok(EngineStep::Event { kind, .. }) if kind.ends_with(".empty_response") => {
                        assert!(attempt < 3);
                        break;
                    }
                    Ok(EngineStep::Usage(_) | EngineStep::Event { .. }) => {}
                    Err(error) => {
                        assert_eq!(attempt, 3);
                        assert!(error.to_string().contains("three empty answers"));
                        break;
                    }
                    _ => panic!("empty result completed the turn"),
                }
            }
            assert_eq!(engine.usage.total(), attempt * 5);
            assert_eq!(engine.request_body(), body);
        }
    }

    #[test]
    fn trace_reconstructs_requests_across_a_tool_and_empty_reply() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut engine = engine();
        engine.service.target = Target::loopback(
            format!("http://{}", listener.local_addr().unwrap()),
            "fixture",
        );
        engine.capabilities.meter = true;
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for choice in [
                json!({"delta":{"tool_calls":[{"index":0,"id":"one","function":{"name":"run_code","arguments":"{}"}}]},"finish_reason":"tool_calls"}),
                json!({"delta":{},"finish_reason":"stop"}),
                json!({"delta":{"content":"finished"},"finish_reason":"stop"}),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            len = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                requests.push(serde_json::from_slice::<Value>(&body).unwrap());
                let chunk =
                    json!({"choices":[choice],"usage":{"prompt_tokens":15,"completion_tokens":2}});
                let wire = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wire}",
                    wire.len()
                )
                .unwrap();
            }
            requests
        });
        engine.set_request_trace(true);
        engine.start_turn("inspect").unwrap();
        let mut next = None;
        let mut restored = Vec::new();
        let mut previous = Vec::new();
        let mut tools = 0;
        let mut measurements = Vec::new();
        loop {
            match engine.next(next.take()).unwrap() {
                EngineStep::Event { kind, payload } if kind.ends_with(".request_trace") => {
                    previous.truncate(payload["keep"].as_u64().unwrap() as usize);
                    previous.extend_from_slice(payload["append"].as_array().unwrap());
                    let mut body = payload["frame"].clone();
                    body["messages"] = json!(previous);
                    restored.push(body);
                }
                EngineStep::Event { kind, payload } if kind.ends_with(".response_usage") => {
                    measurements.push((
                        payload["responseIndex"].as_u64(),
                        payload["inputTokens"].as_u64(),
                    ));
                }
                EngineStep::UseTool { id, .. } => {
                    tools += 1;
                    next = Some(ToolResult::Completed {
                        id,
                        output: json!({"stdout":"ok"}),
                        images: vec![],
                    });
                }
                EngineStep::Done => break,
                _ => {}
            }
        }
        let sent = server.join().unwrap();
        assert_eq!(sent, restored);
        assert_eq!(sent[1], sent[2]);
        assert_eq!(tools, 1);
        assert_eq!(
            measurements,
            [
                (Some(1), Some(15)),
                (Some(2), Some(15)),
                (Some(3), Some(15))
            ]
        );
        assert_eq!(engine.usage.total(), 51);
    }

    #[test]
    fn direct_tool_round_trip_keeps_history_and_reports_cumulative_usage() {
        let mut engine = engine();
        engine.set_mode(PermissionMode::Plan).unwrap();
        engine
            .set_model(&ModelChoice {
                model: Some("openrouter/maker/model".into()),
                ..Default::default()
            })
            .unwrap();
        engine.start_turn("inspect").unwrap();
        let body = engine.request_body();
        assert_eq!(body["model"], "maker/model");
        assert_eq!(body["tools"][0]["function"]["name"], "run_code");
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Project rules"));
        assert!(body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("inspect"));
        engine.request_usage = TokenUsage::default();
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call1","function":{"name":"run_code","arguments":"{\"code\":\"1+1\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":2}}),
        ]));
        let mut usage = Vec::new();
        loop {
            match engine.next(None).unwrap() {
                EngineStep::UseTool { id, name, .. } => {
                    assert_eq!((id.as_str(), name.as_str()), ("call1", "run_code"));
                    break;
                }
                EngineStep::Usage(values) => usage.push(values[0].total()),
                _ => {}
            }
        }
        engine.request_usage = TokenUsage::default();
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":3}}),
        ]));
        engine
            .next(Some(ToolResult::Denied {
                id: "call1".into(),
                reason: "read only".into(),
            }))
            .unwrap();
        assert_eq!(
            engine.request_body()["messages"][3]["tool_call_id"],
            "call1"
        );
        loop {
            match engine.next(None).unwrap() {
                EngineStep::Usage(values) => usage.push(values[0].total()),
                EngineStep::Done => break,
                _ => {}
            }
        }
        assert_eq!(usage, vec![12, 35]);
        engine.start_turn("continue").unwrap();
        assert_eq!(engine.usage.total(), 0);
        engine.abandon_turn("cancel");
        assert!(engine.exited().is_some());
        assert!(engine.start_turn("retry without recap").is_err());
    }

    #[test]
    fn a_direct_reply_with_two_tools_gets_one_elapsed_note_with_the_meter_off() {
        use orcharness_kernel_core::engine::Engine;
        use orcharness_kernel_core::harness::NullSink;
        use orcharness_kernel_core::permissions::{Decision, StaticApprover};
        use orcharness_kernel_core::{Harness, HarnessConfig};
        use std::sync::Arc;

        struct ReplyFixture {
            direct: Direct,
            results: Vec<Value>,
        }
        impl Engine for ReplyFixture {
            fn name(&self) -> &str {
                "direct-reply-fixture"
            }
            fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
                self.direct.start_turn(prompt)?;
                self.direct.request = Some(Request::scripted(vec![json!({"choices":[{"delta":{
                    "tool_calls":[
                        {"index":0,"id":"one","function":{"name":"run_code","arguments":"{\"code\":\"1 + 1\"}"}},
                        {"index":1,"id":"two","function":{"name":"run_code","arguments":"{\"code\":\"2 + 2\"}"}}
                    ]},"finish_reason":"tool_calls"}]})]));
                Ok(())
            }
            fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
                if let Some(ToolResult::Completed { id, output, .. }) = &last {
                    self.results.push(output.clone());
                    if id == "two" {
                        self.direct.request = Some(Request::scripted(vec![
                            json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}),
                        ]));
                    }
                }
                self.direct.next(last)
            }
        }

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let config = HarnessConfig::new(dir.path().join("data"));
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness
            .create_task_in_folder(&project, "direct-elapsed")
            .unwrap();
        let mut driver = ReplyFixture {
            direct: engine(),
            results: Vec::new(),
        };
        assert!(!driver.direct.capabilities.meter);
        let summary = harness
            .run_turn(&mut task, "Run both cells", &mut driver)
            .unwrap();
        assert_eq!(summary.executed, 2);
        assert_eq!(driver.results.len(), 2);
        assert!(driver.results[0]["turnLimit"]
            .as_str()
            .unwrap_or_default()
            .contains("Turn elapsed:"));
        assert!(!driver.results[1]["turnLimit"]
            .as_str()
            .unwrap_or_default()
            .contains("Turn elapsed:"));
    }
    /// The request body exactly as 319c157 built it (`max_tokens` always present, `0`
    /// included), plus the prompt cache hints: the golden OpenRouter must keep producing
    /// byte for byte.
    fn pinned_body(engine: &Direct) -> Value {
        let model = &engine.models[engine.selected];
        json!({"model":model.id,"messages":engine.history,"tools":engine.tools,"tool_choice":"auto","parallel_tool_calls":false,
            "stream":true,"stream_options":{"include_usage":true},"max_tokens":model.output.min(32768),
            "session_id":engine.session})
    }
    #[test]
    fn openrouter_request_bodies_are_byte_identical_to_the_pinned_ones() {
        let with_tools = Capabilities {
            agents: true,
            workers: true,
            agent_engines: &["codex", "claude"],
            ..Capabilities::from_flags(&Default::default())
        };
        let mut checked = 0;
        for (output, expected) in [(8192, 8192), (0, 0), (100_000, 32768)] {
            for capabilities in [
                Capabilities::from_flags(&Default::default()),
                with_tools.clone(),
            ] {
                let mut engine = Direct::new(
                    Service::openrouter(),
                    SecretValue::new("test-only".into()),
                    vec![Model {
                        id: "maker/model".into(),
                        name: "Model".into(),
                        context: 131072,
                        output,
                        images: false,
                    }],
                    capabilities.clone(),
                    Some("Project rules"),
                    None,
                )
                .unwrap();
                // A turn's history without starting a network request.
                engine
                    .history
                    .push(json!({"role":"user","content":"inspect"}));
                let body = engine.request_body();
                assert_eq!(
                    serde_json::to_vec(&body).unwrap(),
                    serde_json::to_vec(&pinned_body(&engine)).unwrap()
                );
                assert_eq!(body["max_tokens"], expected);
                let tools = body["tools"].as_array().unwrap().len();
                assert_eq!(tools > 1, capabilities.agents);
                checked += 1;
            }
        }
        assert_eq!(checked, 6);
        // The declarative driver alone omits an unknown limit.
        let mut service = Service::openrouter();
        service.omit_unknown_output = true;
        let mut engine = engine();
        engine.models[0].output = 0;
        engine.service = service;
        assert!(engine.request_body().get("max_tokens").is_none());
        engine.models[0].output = 4096;
        assert_eq!(engine.request_body()["max_tokens"], 4096);
    }
    #[test]
    fn compatible_tool_continuation_preserves_reasoning_and_gemini_signatures() {
        let mut engine = engine();
        engine.service.id = crate::providers::declarative::DRIVER;
        engine.response = Response::new("Compatible endpoint", true);
        engine.start_turn("inspect").unwrap();
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{"reasoning_content":"first "}}]}),
            json!({"choices":[{"delta":{"reasoning_content":"second","tool_calls":[{"index":0,"id":"call1","extra_content":{"google":{"thought_signature":"opaque"}},"function":{"name":"run_code","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}),
        ]));
        loop {
            if let EngineStep::UseTool { id, .. } = engine.next(None).unwrap() {
                assert_eq!(id, "call1");
                break;
            }
        }
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}),
        ]));
        engine
            .next(Some(ToolResult::Denied {
                id: "call1".into(),
                reason: "read only".into(),
            }))
            .unwrap();
        let body = engine.request_body();
        assert_eq!(body["messages"][2]["reasoning_content"], "first second");
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "opaque"
        );
        assert_eq!(body["messages"][3]["tool_call_id"], "call1");
        loop {
            if let EngineStep::Done = engine.next(None).unwrap() {
                break;
            }
        }
        assert_eq!(engine.history[4]["content"], "done");
    }

    #[test]
    fn openrouter_conversations_are_sticky_and_anthropic_models_cache() {
        let mut engine = engine();
        let body = engine.request_body();
        let session = body["session_id"].as_str().unwrap().to_owned();
        assert_eq!(session.len(), 32);
        assert!(body.get("cache_control").is_none());
        engine.models[0].id = "anthropic/claude-sonnet-5.5".into();
        engine.history.push(json!({"role":"user","content":"next"}));
        let body = engine.request_body();
        // The same key for every request of the conversation, another for the next one.
        assert_eq!(body["session_id"], session);
        assert_eq!(body["cache_control"], json!({"type":"ephemeral"}));
        assert_ne!(super::session_id().unwrap(), session);
        // A declarative endpoint gets neither field.
        engine.service.cache_hints = false;
        let body = engine.request_body();
        assert!(body.get("session_id").is_none() && body.get("cache_control").is_none());
    }
    #[test]
    fn grok_does_not_invent_zero_cache_reads_for_unmeasured_requests() {
        for cached in [None, Some(0), Some(1_152)] {
            let mut engine = grok_engine();
            let mut usage = json!({"prompt_tokens": 4937, "completion_tokens": 4});
            if let Some(tokens) = cached {
                usage["prompt_tokens_details"] = json!({"cached_tokens":tokens});
            }
            engine.start_turn("next").unwrap();
            engine.request = Some(Request::scripted(vec![json!({
                "choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}],
                "usage":usage
            })]));
            let mut reads = Vec::new();
            loop {
                match engine.next(None).unwrap() {
                    EngineStep::Event { kind, payload } if kind == "grok.usage" => {
                        assert_eq!(payload["usage"]["inputTokens"], 4937);
                        assert_eq!(payload["usage"]["totalTokens"], 4941);
                        reads.push(payload["usage"]["cachedInputTokens"].as_u64());
                    }
                    EngineStep::Done => break,
                    _ => {}
                }
            }
            assert_eq!(reads, [cached]);
        }
    }

    #[test]
    fn usage_event_reports_each_request_prompt_cache() {
        let mut engine = engine();
        engine.request_usage = TokenUsage::default();
        engine.report_usage(
            TokenUsage {
                model: Some("maker/model".into()),
                input: 10,
                cache_read: 900,
                cache_write: 90,
                output: 5,
                ..Default::default()
            },
            true,
        );
        let event = engine
            .ready
            .iter()
            .find_map(|step| match step {
                EngineStep::Event { payload, .. } => Some(payload.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            event["usage"],
            json!({"totalTokens":1005,"inputTokens":1000,"cachedInputTokens":900,"cacheWriteTokens":90,
                "model":"openrouter/maker/model", "contextWindow":131072})
        );
    }

    fn grok_engine() -> Direct {
        let mut engine = engine();
        engine.service.id = "grok";
        engine.service.prefix = "";
        engine.models[0].id = "grok-4.7".into();
        engine.models[0].context = 256000;
        engine.with_grok_options(BTreeMap::from([(
            "grok-4.7".into(),
            crate::accounts::grok::ModelOptions {
                window: 256000,
                windows: vec![256000, 500000],
                efforts: vec!["low".into(), "high".into()],
                default_effort: Some("high".into()),
            },
        )]))
    }

    #[test]
    fn grok_effort_reaches_the_request_and_the_window_follows_the_selection() {
        let mut engine = grok_engine();
        let (target, fixture) = Target::fixture(
            "Grok fixture",
            vec![sse(json!({
                "model":"grok-4.7","choices":[{"delta":{"content":"finished"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":4750,"completion_tokens":12}
            }))],
        );
        engine.service.target = target;
        let mut choice = ModelChoice {
            model: Some("grok-4.7".into()),
            effort: Some("low".into()),
            ..Default::default()
        };
        choice.model_context.window = Some(500000);
        engine.set_model(&choice).unwrap();
        let mut wrong = choice.clone();
        wrong.effort = Some("xhigh".into());
        assert!(engine.set_model(&wrong).is_err());
        wrong.effort = None;
        wrong.model_context.window = Some(300000);
        assert!(engine.set_model(&wrong).is_err());
        engine.start_turn("Which effort?").unwrap();
        let mut window = None;
        loop {
            match engine.next(None).unwrap() {
                EngineStep::Event { kind, payload } if kind == "grok.usage" => {
                    window = payload["usage"]["contextWindow"].as_u64()
                }
                EngineStep::Done => break,
                _ => {}
            }
        }
        let fixture = fixture.lock().unwrap();
        assert_eq!(fixture.requests.len(), 1);
        let body: Value = serde_json::from_slice(&fixture.requests[0]).unwrap();
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(window, Some(500000));
        assert_eq!(engine.confirmed_model_for_turn().as_ref(), Some(&choice));
        engine.set_model(&ModelChoice::default()).unwrap();
        assert!(engine.request_body().get("reasoning_effort").is_none());
        assert_eq!(engine.window(), 256000);
    }

    #[test]
    fn grok_compacts_at_the_selected_threshold_or_on_demand_without_replaying_tools() {
        use orcharness_kernel_core::engine::AutoCompact;
        for (policy, used, expected) in [
            (AutoCompact::Auto, 179199, false),
            (AutoCompact::Auto, 179200, true),
            (AutoCompact::Percent(80), 204800, true),
            (AutoCompact::Tokens(180000), 180000, true),
            (AutoCompact::Off, 255999, false),
        ] {
            let mut engine = grok_engine();
            engine.choice.model_context.auto_compact = policy;
            let system = engine.history[0].clone();
            engine.history.extend([
                json!({"role":"user","content":"read once"}),
                json!({"role":"assistant","tool_calls":[{"id":"one"}]}),
                json!({"role":"tool","tool_call_id":"one","content":"large".repeat(3000)}),
                json!({"role":"assistant","content":"completed"}),
            ]);
            engine.request_usage.input = used;
            engine.start_turn("now").unwrap();
            assert_eq!(engine.history[0], system);
            assert_eq!(engine.history[1]["content"], "read once");
            assert_eq!(
                engine.history[engine.turn_start - 1]["content"],
                "completed"
            );
            assert!(engine.history[engine.turn_start]["content"]
                .as_str()
                .unwrap()
                .ends_with("now"));
            assert_eq!(engine.turn_start, if expected { 3 } else { 5 });
            assert_eq!(
                matches!(engine.ready.front(), Some(EngineStep::Event{kind,..}) if kind=="grok.context_compacted"),
                expected
            );
            assert!(engine.compact_history().is_err());
            if policy == AutoCompact::Off {
                engine.history.truncate(engine.turn_start);
                engine.active = false;
                let report = engine.compact_history().unwrap().unwrap();
                assert_eq!(report["droppedMessages"], 2);
                assert_eq!(engine.history.len(), 3);
            }
        }
    }

    #[test]
    fn direct_context_uses_only_the_selected_model_and_omits_unknown_windows() {
        let mut engine = engine();
        engine.service.id = "grok";
        engine.service.prefix = "";
        engine.models[0].context = 500000;
        engine.models.push(Model {
            id: "grok-4.7-build-fast".into(),
            name: "Grok".into(),
            context: 256000,
            output: 0,
            images: false,
        });
        engine.selected = 1;
        for window in [256000, 0] {
            engine.models[1].context = window;
            engine.ready.clear();
            engine.request_usage = TokenUsage::default();
            engine.report_usage(
                TokenUsage {
                    model: Some("grok-4.7-build-fast".into()),
                    input: 7003,
                    output: 35,
                    ..Default::default()
                },
                false,
            );
            let Some(EngineStep::Event { kind, payload }) = engine.ready.back() else {
                panic!("no usage")
            };
            assert_eq!(kind, "grok.usage");
            let usage = &payload["usage"];
            assert_eq!(usage["totalTokens"], 7038);
            assert_eq!(usage["model"], "grok-4.7-build-fast");
            assert_eq!(
                usage.get("contextWindow").and_then(Value::as_u64),
                (window > 0).then_some(window)
            );
        }
    }
    #[test]
    fn streaming_usage_keeps_the_request_size_separate_from_billable_deltas() {
        let mut engine = engine();
        engine.service.id = "openai-compatible";
        engine.service.prefix = "";
        for output in [10, 25] {
            engine.report_usage(
                TokenUsage {
                    input: 7000,
                    output,
                    ..Default::default()
                },
                false,
            );
        }
        let Some(EngineStep::Event { kind, payload }) = engine.ready.back() else {
            panic!("no usage")
        };
        assert_eq!(kind, "openai-compatible.usage");
        assert_eq!(payload["usage"]["totalTokens"], 15);
        assert_eq!(payload["usage"]["requestTokens"], 7025);
        assert_eq!(payload["usage"]["contextWindow"], 131072);
    }

    #[test]
    fn wrong_tool_result_fails_without_starting_another_request() {
        let mut engine = engine();
        engine.start_turn("test").unwrap();
        assert!(engine
            .next(Some(ToolResult::Denied {
                id: "unexpected".into(),
                reason: "no".into()
            }))
            .is_err());
        assert!(engine.request.is_none());
        assert!(engine.exited().is_some());
    }
    fn engine_for_budget() -> Direct {
        engine()
    }

    #[test]
    fn truncated_answer_keeps_reported_tokens_and_a_budget_stop_can_resume() {
        let mut engine = engine();
        engine.start_turn("test").unwrap();
        engine.request = Some(Request::scripted(vec![
            json!({"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":2}}),
        ]));
        assert!(matches!(engine.next(None).unwrap(), EngineStep::Usage(_)));
        assert_eq!(engine.usage.total(), 12);
        assert!(matches!(
            engine.next(None).unwrap(),
            EngineStep::Event { .. }
        ));
        assert!(engine.next(None).is_err());
        assert!(!engine.exited().unwrap().cap);
        let mut engine = engine_for_budget();
        engine.start_turn("test").unwrap();
        engine.abandon_turn("budget");
        assert!(engine.exited().unwrap().cap);
    }
}
