//! The direct API engines (OpenRouter, an OpenAI-compatible endpoint): the chat loop the host
//! drives itself, without an engine CLI, with `run_code` and the session's capability tools.
use super::{
    openrouter::Model,
    response::Response,
    transport::{Request, Target, Wire},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use orcharness_kernel_core::engine::{
    compose_instructions, render_result_with_note, tool_input_schema, Capabilities, DeltaKind,
    Engine, EngineError, EngineExit, EngineStep, ModelChoice, TokenUsage, ToolResult,
    TOOL_DESCRIPTION,
};
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::image::ToolImage;
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::collections::VecDeque;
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
    key: SecretValue,
    models: Vec<Model>,
    selected: usize,
    capabilities: Capabilities,
    history: Vec<Value>,
    /// Number of messages already emitted from this append-only history.
    traced_messages: Option<usize>,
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
        key: SecretValue,
        models: Vec<Model>,
        capabilities: Capabilities,
        rules: Option<&str>,
        notes: Option<&str>,
    ) -> Result<Self, String> {
        if models.is_empty() {
            return Err(format!("{} catalog empty", service.name()));
        }
        let mut tools = vec![
            json!({"type":"function","function":{"name":"run_code","description":TOOL_DESCRIPTION,"parameters":tool_input_schema()}}),
        ];
        tools.extend(capabilities.tools().into_iter().map(|t| json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.input_schema}})));
        let instructions = compose_instructions(&capabilities.instructions(), rules, notes);
        let response = Response::new(
            service.name(),
            service.id == crate::providers::declarative::DRIVER,
        );
        Ok(Self {
            service,
            key,
            models,
            selected: 0,
            capabilities,
            traced_messages: None,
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
            failed: None,
            request_usage: TokenUsage::default(),
            mode: PermissionMode::Auto,
            session: session_id()?,
        })
    }

    fn begin_request(&mut self) -> Result<(), EngineError> {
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
        if let Some(previous) = &mut self.traced_messages {
            let frame: serde_json::Map<String, Value> = body
                .as_object()
                .expect("request body")
                .iter()
                .filter(|(k, _)| k.as_str() != "messages")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            self.ready.push_back(EngineStep::Event {
                kind: format!("{}.request_trace", self.service.id),
                payload: json!({"session":self.session,"frame":frame,"keep":*previous,"append":self.history[*previous..]}),
            });
            *previous = self.history.len();
        }
        self.request = Some(
            Request::start(&self.service.target, self.key.clone(), body).map_err(EngineError)?,
        );
        Ok(())
    }

    fn request_body(&self) -> Value {
        let model = &self.models[self.selected];
        let mut body = json!({"model":model.id,"messages":self.history,"tools":self.tools,"tool_choice":"auto","parallel_tool_calls":false,
            "stream":true,"stream_options":{"include_usage":true}});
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

    fn report_usage(&mut self, usage: TokenUsage) {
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
        self.ready.push_back(EngineStep::Event {
            kind: format!("{}.usage", self.service.id),
            payload: json!({"usage":{
                "totalTokens": delta.total(),
                "inputTokens": prompt,
                "cachedInputTokens": delta.cache_read,
                "cacheWriteTokens": delta.cache_write + delta.cache_write_long,
            }}),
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
            self.begin_request()?;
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
                    self.ready.extend(self.response.chunk(value)?);
                    self.prompt_accepted = true;
                    if let Some(usage) = self.response.usage(&self.models[self.selected].id) {
                        self.report_usage(usage);
                    }
                    if let Some(step) = self.ready.pop_front() {
                        return Ok(step);
                    }
                }
                Ok(Wire::Done) => {
                    self.request.take();
                    let fresh = Response::new(
                        self.service.name(),
                        self.service.id == crate::providers::declarative::DRIVER,
                    );
                    let response = std::mem::replace(&mut self.response, fresh);
                    let cached_input = response.measured_cache_read();
                    let response =
                        response.finish(&self.capabilities, &self.models[self.selected].id)?;

                    self.response_index += 1;
                    if self.capabilities.meter {
                        let input = response.usage.as_ref().map(|u| u.total() - u.output);
                        self.ready.push_back(EngineStep::Event {
                            kind: format!("{}.response_usage", self.service.id),
                            payload: json!({"responseIndex":self.response_index,"inputTokens":input,
                                "cachedInputTokens":cached_input,
                                "outputTokens":response.usage.as_ref().map(|u|u.output)}),
                        });
                    }
                    if let Some(usage) = response.usage {
                        self.report_usage(usage);
                    }
                    if response.text.trim().is_empty() && response.pending.is_empty() {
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
        if choice.effort.is_some() || choice.fast.is_some() {
            return Err(EngineError(
                "effort and fast mode not offered by this provider".into(),
            ));
        }
        self.selected = match choice.model.as_deref().filter(|id| *id != "default") {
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
        Ok(())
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
        self.usage = TokenUsage::default();
        self.prompt_accepted = false;
        self.history.push(
            json!({"role":"user","content":format!("{}\n\n{}",self.mode.engine_note(),prompt)}),
        );
        self.active = true;
        Ok(())
    }
    fn prompt_accepted(&self) -> bool {
        self.prompt_accepted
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
    fn usage_event_reports_each_request_prompt_cache() {
        let mut engine = engine();
        engine.request_usage = TokenUsage::default();
        engine.report_usage(TokenUsage {
            model: Some("maker/model".into()),
            input: 10,
            cache_read: 900,
            cache_write: 90,
            output: 5,
            ..Default::default()
        });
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
            json!({"totalTokens":1005,"inputTokens":1000,"cachedInputTokens":900,"cacheWriteTokens":90})
        );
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
