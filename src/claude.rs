//! Default backend (PRD 05): the official `claude -p` CLI, which keeps the
//! Claude login (OAuth) to itself; leanharness only drives it over stream-json.
//! No native tool (`--tools ""`), no settings, plugins, hooks, skills nor
//! slash commands of Claude Code. The model sees one tool, `bash`, served by
//! leanharness as an MCP server of type `sdk` on the same stdio: Claude Code
//! relays each MCP message as a `control_request` (`mcp_message`), and each
//! `tools/call` runs through `Harness::bash` (sandbox, proxy, journal).
//! Closed by default: the session stops unless `system/init` lists exactly
//! `mcp__lean__bash`; any other permission or control request is refused.
//! A `claude` that cannot start, or stays silent too long, ends the run as
//! `claude_error`, journaled: the bench tells it from a failure of the model.

use crate::agent::{Backend, Harness};
use crate::sandbox;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A `claude setup-token` token, passed to `claude` only.
pub const TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const SERVER: &str = "lean";
const TOOL: &str = "mcp__lean__bash";
/// The only host variables `claude` gets (plus `DISABLE_AUTOUPDATER` and the
/// settings below): an inherited `CLAUDE*` or `ANTHROPIC*` never reaches it.
const ENV_ALLOWLIST: &[&str] = &["PATH", "HOME", "LANG", "TERM", "TMPDIR"];
/// After an interrupt, how long Claude Code gets to end its turn.
const INTERRUPT_GRACE: Duration = Duration::from_secs(30);
/// Silence of Claude Code that ends the session: until `system/init`, then
/// between two messages (a long reply streams no frame until it is done).
/// `LEANHARNESS_CLAUDE_STALL_S` sets both (tests).
const INIT_STALL: Duration = Duration::from_secs(120);
const TURN_STALL: Duration = Duration::from_secs(1800);
const STDERR_TAIL: usize = 4096;

pub struct Claude {
    /// Empty: the host's login (`claude auth login`), read by Claude Code alone.
    pub token: String,
}

pub fn args(model: &str, system: &str) -> Vec<String> {
    let mcp = json!({"mcpServers": {SERVER: {"type": "sdk", "name": SERVER}}});
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
        "--no-session-persistence",
        "--disable-slash-commands",
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
    ]
    .map(String::from)
    .to_vec();
    args.push(mcp.to_string());
    for a in [
        "--allowedTools",
        TOOL,
        "--setting-sources=",
        "--safe-mode",
        "--no-chrome",
        "--permission-mode",
        "default",
        "--permission-prompt-tool",
        "stdio",
        "--system-prompt",
        system,
        "--model",
        model,
    ] {
        args.push(a.to_string());
    }
    args
}

/// Field by field maximum: Claude Code repeats one request's usage on each of
/// its frames, growing as the reply streams.
fn merge_max(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge_max(a.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (a, Value::Number(n)) => {
            if a.as_u64().is_none_or(|x| n.as_u64().is_some_and(|y| y > x)) {
                *a = Value::Number(n.clone());
            }
        }
        (a @ Value::Null, b) => *a = b.clone(),
        _ => {}
    }
}

/// One request to the model, as seen across its frames.
struct Request {
    id: String,
    turn: u32,
    usage: Value,
    text: String,
    stop_reason: Value,
    model: Value,
    duration_ms: u64,
}

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
    stderr: Arc<Mutex<Vec<u8>>>,
    next_id: u32,
}

impl Session {
    fn spawn(mut cmd: Command) -> std::io::Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, lines) = mpsc::channel();
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let tail = Arc::clone(&stderr);
        let mut err = child.stderr.take().expect("piped stderr");
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = err.read(&mut chunk) {
                let mut t = tail.lock().unwrap();
                t.extend_from_slice(&chunk[..n]);
                let excess = t.len().saturating_sub(STDERR_TAIL);
                t.drain(..excess);
            }
        });
        let stdin = child.stdin.take();
        Ok(Session {
            child,
            stdin,
            lines,
            stderr,
            next_id: 0,
        })
    }

    /// A failed write means Claude Code is gone: the read loop sees it end.
    fn send(&mut self, message: &Value) {
        if let Some(stdin) = &mut self.stdin
            && writeln!(stdin, "{message}")
                .and_then(|_| stdin.flush())
                .is_err()
        {
            self.stdin = None;
        }
    }

    fn respond(&mut self, id: &Value, response: Value) {
        self.send(&json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": id, "response": response}}));
    }

    fn mcp_reply(&mut self, id: &Value, reply: Value) {
        self.respond(id, json!({"mcp_response": reply}));
    }

    fn request(&mut self, request: Value) -> String {
        self.next_id += 1;
        let id = format!("lh-{}", self.next_id);
        self.send(&json!({"type": "control_request", "request_id": id, "request": request}));
        id
    }

    fn stderr_tail(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }
}

impl Drop for Session {
    /// Closes stdin, gives Claude Code a moment to exit, then kills it.
    fn drop(&mut self) {
        self.stdin = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn tool_result(rpc_id: &Value, text: &str, is_error: bool) -> Value {
    json!({"jsonrpc": "2.0", "id": rpc_id, "result": {
        "content": [{"type": "text", "text": text}], "isError": is_error}})
}

/// JSON-RPC answer of the `lean` server to everything but `tools/call`.
fn mcp_answer(h: &Harness, message: &Value) -> Value {
    let id = message.get("id").cloned();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
        }),
        "tools/list" => json!({"tools": [{
            "name": "bash",
            "description": crate::agent::tool_description(h.cfg),
            "inputSchema": crate::agent::input_schema(h.cfg),
        }]}),
        "ping" => json!({}),
        _ if id.is_none() => json!({}),
        _ => {
            return json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": -32601, "message": format!("{method} not supported by this server")}});
        }
    };
    // Notifications get the acknowledgement the Agent SDK sends (id 0).
    json!({"jsonrpc": "2.0", "id": id.unwrap_or(json!(0)), "result": result})
}

impl Claude {
    fn command(&self, h: &Harness, system: &str) -> Command {
        let program = std::env::var_os("LEANHARNESS_CLAUDE").unwrap_or("claude".into());
        let mut cmd = Command::new(program);
        cmd.args(args(&h.cfg.model, system)).env_clear();
        for key in ENV_ALLOWLIST {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.env("DISABLE_AUTOUPDATER", "1");
        if !self.token.is_empty() {
            cmd.env(TOKEN_VAR, &self.token);
        }
        if let Some(n) = h.cfg.max_tokens {
            cmd.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", n.to_string());
        }
        if !h.cfg.cache {
            cmd.env("DISABLE_PROMPT_CACHING", "1");
        }
        // With docker the workdir is a container path: `claude`, which has no
        // tool, starts in the run's private directory instead.
        let cwd = match h.cfg.sandbox {
            sandbox::Backend::Docker(_) => &h.run_dir,
            _ => &h.cfg.workdir,
        };
        cmd.current_dir(cwd);
        cmd
    }
}

/// Journal a request and add its tokens to the totals.
fn flush(h: &mut Harness, current: &mut Option<Request>) -> Result<(), String> {
    let Some(r) = current.take() else {
        return Ok(());
    };
    let created = &r.usage["cache_creation"];
    let mut extra = json!({
        "message_id": r.id,
        "model": r.model,
        "stop_reason": r.stop_reason,
        "duration_ms": r.duration_ms,
        "text": r.text,
    });
    for (field, key) in [
        ("cache_write_5m_tokens", "ephemeral_5m_input_tokens"),
        ("cache_write_1h_tokens", "ephemeral_1h_input_tokens"),
    ] {
        if let Some(n) = created[key].as_u64() {
            extra[field] = json!(n);
        }
    }
    h.log_request(r.turn, &r.usage, extra)
}

/// The `result` event: its totals win over the requests seen when they are
/// larger (a request whose frames were not all seen); any gap is journaled.
fn reconcile(h: &mut Harness, result: &Value) -> Result<(), String> {
    let usage = &result["usage"];
    let t = &mut h.totals;
    let pairs = [
        ("input_tokens", &mut t.input_tokens),
        ("output_tokens", &mut t.output_tokens),
        ("cache_read_input_tokens", &mut t.cache_read_tokens),
        ("cache_creation_input_tokens", &mut t.cache_write_tokens),
    ];
    let mut gaps = serde_json::Map::new();
    for (key, seen) in pairs {
        if let Some(n) = usage[key].as_u64()
            && n != *seen
        {
            gaps.insert(key.into(), json!({"requests": *seen, "result": n}));
            *seen = (*seen).max(n);
        }
    }
    h.write(json!({
        "role": "result",
        "subtype": result["subtype"],
        "is_error": result["is_error"],
        "text": result["result"],
        "errors": result["errors"],
        "num_turns": result["num_turns"],
        "total_cost_usd": result["total_cost_usd"],
        "usage": usage,
        "model_usage": result["modelUsage"],
        "permission_denials": result["permission_denials"],
    }))?;
    if !gaps.is_empty() {
        h.write(json!({"role": "reconcile", "gaps": gaps}))?;
    }
    Ok(())
}

impl Backend for Claude {
    fn run(&mut self, h: &mut Harness, system: &str) -> Result<String, String> {
        let cmd = self.command(h, system);
        // Not the model's failure: the bench reads `claude_error` as infrastructure.
        let mut s = match Session::spawn(cmd) {
            Ok(s) => s,
            Err(e) => {
                h.write(json!({"role": "error", "error": format!("cannot start claude: {e}")}))?;
                return Ok("claude_error".into());
            }
        };
        let stall = std::env::var("LEANHARNESS_CLAUDE_STALL_S")
            .ok()
            .and_then(|s| s.parse().ok())
            .map(Duration::from_secs);
        let init_id = s.request(json!({"subtype": "initialize", "sdkMcpServers": [SERVER]}));
        let (mut checked, mut seen) = (false, Vec::<String>::new());
        let mut current: Option<Request> = None;
        let mut stop: Option<String> = None;
        let mut interrupted: Option<Instant> = None;
        let mut last_sent = Instant::now();
        // Stop for `why`: Claude Code ends its turn and sends its result.
        let interrupt =
            |s: &mut Session, stop: &mut Option<String>, at: &mut Option<Instant>, why| {
                if stop.is_none() {
                    *stop = Some(String::from(why));
                    s.request(json!({"subtype": "interrupt"}));
                    *at = Some(Instant::now());
                }
            };
        loop {
            let silence = stall.unwrap_or(if checked { TURN_STALL } else { INIT_STALL });
            let wait = interrupted.map_or(silence, |t| {
                (t + INTERRUPT_GRACE).saturating_duration_since(Instant::now())
            });
            let msg = match s.lines.recv_timeout(wait) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) if interrupted.is_none() => {
                    let phase = if checked { "turn" } else { "initialize" };
                    let error =
                        format!("claude sent nothing for {} s ({phase})", silence.as_secs());
                    let tail = s.stderr_tail();
                    h.write(json!({"role": "error", "error": error, "stderr": tail}))?;
                    stop = Some("claude_error".into());
                    break;
                }
                Err(_) => {
                    if stop.is_none() {
                        let tail = s.stderr_tail();
                        h.write(json!({"role": "error", "error": "claude ended without a result", "stderr": tail}))?;
                    }
                    break;
                }
            };
            match msg["type"].as_str().unwrap_or_default() {
                "control_response" if msg["response"]["request_id"] == init_id.as_str() => {
                    if msg["response"]["subtype"] != "success" {
                        let error = &msg["response"]["error"];
                        h.write(json!({"role": "error", "error": "initialize refused", "detail": error}))?;
                        stop = Some("claude_error".into());
                        break;
                    }
                    s.send(&json!({"type": "user", "session_id": "", "parent_tool_use_id": null,
                        "message": {"role": "user", "content": [{"type": "text", "text": h.cfg.task}]}}));
                    last_sent = Instant::now();
                }
                "system" if msg["subtype"] == "init" => {
                    let tools = &msg["tools"];
                    h.write(json!({
                        "role": "start",
                        "backend": "claude",
                        "claude_code_version": msg["claude_code_version"],
                        "model": msg["model"],
                        "api_key_source": msg["apiKeySource"],
                        "tools": tools,
                    }))?;
                    if *tools != json!([TOOL]) {
                        let error = format!("system/init lists {tools}, expected [\"{TOOL}\"]");
                        h.write(json!({"role": "error", "error": error}))?;
                        stop = Some("tool_check".into());
                        break;
                    }
                    checked = true;
                }
                "assistant" => {
                    let m = &msg["message"];
                    let id = m["id"].as_str().unwrap_or_default().to_string();
                    if m["model"] == "<synthetic>" || id.is_empty() {
                        continue;
                    }
                    if current.as_ref().is_none_or(|r| r.id != id) && !seen.contains(&id) {
                        flush(h, &mut current)?;
                        seen.push(id.clone());
                        current = Some(Request {
                            id,
                            turn: h.next_turn(),
                            usage: json!({}),
                            text: String::new(),
                            stop_reason: Value::Null,
                            model: m["model"].clone(),
                            duration_ms: last_sent.elapsed().as_millis() as u64,
                        });
                        if seen.len() > h.cfg.max_turns as usize {
                            interrupt(&mut s, &mut stop, &mut interrupted, "max_turns");
                        }
                    }
                    if let Some(r) = current.as_mut().filter(|r| r.id == m["id"]) {
                        merge_max(&mut r.usage, &m["usage"]);
                        for block in m["content"].as_array().into_iter().flatten() {
                            if let Some(t) = block["text"].as_str() {
                                r.text.push_str(t);
                            }
                        }
                        if !m["stop_reason"].is_null() {
                            r.stop_reason = m["stop_reason"].clone();
                        }
                    }
                }
                "control_request" => {
                    let id = msg["request_id"].clone();
                    let req = &msg["request"];
                    match req["subtype"].as_str().unwrap_or_default() {
                        "mcp_message" if req["message"]["method"] == "tools/call" => {
                            let call = &req["message"];
                            let rpc_id = call.get("id").cloned().unwrap_or(json!(0));
                            if stop.is_some() {
                                s.mcp_reply(&id, tool_result(&rpc_id, "Operation aborted", true));
                                continue;
                            }
                            let name = call["params"]["name"].as_str().unwrap_or_default();
                            let mut input = call["params"]["arguments"].clone();
                            if let Value::String(raw) = &input {
                                input = serde_json::from_str(raw).unwrap_or(Value::Null);
                            }
                            let unknown = format!("unknown tool {name}; only `bash` exists");
                            let refuse = if req["server_name"] != SERVER || name != "bash" {
                                Some(unknown.as_str())
                            } else if !checked {
                                Some("the session's tools are not checked yet")
                            } else {
                                None
                            };
                            // The request stays open: later frames of its message
                            // still add to its line, written at the next message.
                            match h.bash(&input, refuse)? {
                                Some((text, is_error)) => {
                                    s.mcp_reply(&id, tool_result(&rpc_id, &text, is_error))
                                }
                                None => {
                                    let text = "error: not run, the tool-call limit is reached";
                                    s.mcp_reply(&id, tool_result(&rpc_id, text, true));
                                    interrupt(
                                        &mut s,
                                        &mut stop,
                                        &mut interrupted,
                                        "max_tool_calls",
                                    );
                                }
                            }
                            last_sent = Instant::now();
                        }
                        "mcp_message" if req["server_name"] == SERVER => {
                            let reply = mcp_answer(h, &req["message"]);
                            s.mcp_reply(&id, reply);
                        }
                        "can_use_tool" if req["tool_name"] == TOOL && checked && stop.is_none() => {
                            s.respond(
                                &id,
                                json!({"behavior": "allow",
                                "updatedInput": req["input"], "toolUseID": req["tool_use_id"]}),
                            );
                        }
                        "can_use_tool" => {
                            s.respond(
                                &id,
                                json!({"behavior": "deny",
                                "message": "Only bash is allowed in this harness.",
                                "toolUseID": req["tool_use_id"]}),
                            );
                            h.write(json!({"role": "denied", "tool": req["tool_name"]}))?;
                        }
                        other => {
                            let error = format!("{other} refused by leanharness");
                            s.send(&json!({"type": "control_response", "response": {
                                "subtype": "error", "request_id": id, "error": error}}));
                            h.write(json!({"role": "refused", "request": other,
                                "server": req["server_name"]}))?;
                        }
                    }
                }
                "result" => {
                    flush(h, &mut current)?;
                    reconcile(h, &msg)?;
                    // An error result (signed out, API down...): its line says which.
                    if stop.is_none() {
                        let ok = msg["subtype"] == "success" && msg["is_error"] != true;
                        stop = Some(if ok { "end_turn" } else { "claude_error" }.into());
                    }
                    break;
                }
                _ => {}
            }
        }
        flush(h, &mut current)?;
        Ok(stop.unwrap_or_else(|| "claude_error".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_of_repeated_frames_is_merged_field_by_field() {
        let mut usage = json!({});
        merge_max(
            &mut usage,
            &json!({"input_tokens": 5, "output_tokens": 1, "cache_creation": {"ephemeral_5m_input_tokens": 9}}),
        );
        merge_max(
            &mut usage,
            &json!({"input_tokens": 5, "output_tokens": 40, "cache_creation": {"ephemeral_1h_input_tokens": 2}}),
        );
        assert_eq!(
            usage,
            json!({"input_tokens": 5, "output_tokens": 40,
                   "cache_creation": {"ephemeral_5m_input_tokens": 9, "ephemeral_1h_input_tokens": 2}})
        );
    }

    #[test]
    fn flags_never_include_bare_and_keep_one_tool() {
        let a = args("m", "sys");
        assert!(!a.contains(&"--bare".to_string()));
        let at = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        assert_eq!(at("--tools"), "");
        assert_eq!(at("--allowedTools"), TOOL);
        assert_eq!(at("--system-prompt"), "sys");
        assert_eq!(
            serde_json::from_str::<Value>(&at("--mcp-config")).unwrap(),
            json!({"mcpServers": {"lean": {"type": "sdk", "name": "lean"}}})
        );
    }
}
