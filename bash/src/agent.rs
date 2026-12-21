//! What every backend shares: the sandboxed `bash` tool with its limits, the
//! context, the redacted JSONL journal and the run's totals. A backend talks
//! to the model and calls `Harness::bash` for each tool call.

mod code_mode;

use crate::context::{self, Files};
use crate::sandbox::{self, Sandbox};
use crate::{bash, meter::Meter, proxy};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackendKind {
    /// `claude -p` driven over stream-json: the host's Claude login (PRD 05).
    Claude,
    Codex,
    Grok,
    /// `opencode run` with its own login; `bash` is its only tool, served over MCP.
    OpenCode,
    /// Direct Messages API calls with `x-api-key` (feature `api`).
    Api,
}

pub struct Config {
    pub task: String,
    pub workdir: PathBuf,
    pub skills_dir: PathBuf,
    pub journal: PathBuf,
    pub backend: BackendKind,
    pub model: String,
    /// Requests to the model at most; `NO_LIMIT` (the default) caps none, as orcharness-kernel.
    pub max_turns: u32,
    /// Bash calls run at most; the call past it is not run and the run stops.
    pub max_tool_calls: Option<u32>,
    /// Max output tokens per request; `None`: the backend's default.
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub cache: bool,
    /// Prompt cache lifetime: `5m` or `1h` (PRD 06).
    pub cache_ttl: String,
    /// `claude --effort` level; `None`: Claude Code's default.
    pub effort: Option<String>,
    /// The engine's fast tier for this run (Claude Code's fast mode, Codex's `serviceTier`).
    pub fast: Option<String>,
    /// `CLAUDE_CONFIG_DIR` of another login than Claude Code's own on the machine: a path,
    /// read by Claude Code alone.
    pub account_home: Option<PathBuf>,
    pub max_output_bytes: usize,
    pub default_timeout: u64,
    pub max_timeout: u64,
    /// Longest `async_after` granted: `default_timeout` with the background on (PRD 07, decision 3).
    pub max_async_after: u64,
    pub sandbox: sandbox::Backend,
    pub read_only: bool,
    pub approval_socket: Option<PathBuf>,
    /// The daemon's socket for MCP calls, and the servers the session may name.
    pub mcp_socket: Option<PathBuf>,
    pub mcp_servers: Vec<String>,
    pub policy: Arc<proxy::Policy>,
    /// claude only (PRD 05): `--session-id` (new kept session) or, with `resume`, `--resume`.
    pub session: Option<String>,
    pub resume: bool,
    /// The Stop: when this file appears, the turn is interrupted (and the file removed).
    pub stop_file: Option<PathBuf>,
    /// A second user message, sent in the same process once the first turn has ended.
    pub then: Option<String>,
    /// claude only: Claude Code's refusal fallback left active (another model takes over).
    pub refusal_fallback: bool,
    pub meter: bool,
    pub cache_history: bool,
    pub editable_context: bool,
    pub keep_outputs: bool,
    /// Select from each command's masked capture before the model display cut.
    pub code_mode: bool,
    /// PRD 07: a command still running after `async_after` goes on in the background (off: killed at the delay).
    pub background: bool,
    /// PRD 07: the second tool, `view_media`, is offered to the model.
    pub view_media: bool,
    pub trace: bool,
    pub python_rule: bool,
}

/// `max_turns` without a cap.
pub const NO_LIMIT: u32 = u32::MAX;

/// A model provider. It gets the system prompt, sends `h.first_message` as the
/// user's text, journals its `start` line with `h.start`, runs `h.bash` for each
/// tool call (and appends `h.append_meter` to its result), journals each request with
/// `h.log_request` (its turn from `h.next_turn`), and returns the stop reason (`end_turn`, `max_turns`,
/// `max_tool_calls`, or an error reason).
pub trait Backend {
    fn run(&mut self, h: &mut Harness, system: &str) -> Result<String, String>;
}

#[derive(Default)]
pub struct Totals {
    pub turns: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub tool_calls: u32,
    pub tool_errors: u32,
    proxy_denied: u32,
    /// claude only: tokens per model that answered, from the `result` event.
    pub models: Value,
}

/// Replaces every known secret value with a marker before text reaches the
/// model or the journal.
pub struct Redactor(Vec<String>);

impl Redactor {
    /// Mask each raw secret and its JSON-escaped form, which an API error
    /// body echoing the key would contain.
    pub fn new(secrets: &[&str]) -> Self {
        let mut out = Vec::new();
        for secret in secrets.iter().filter(|s| !s.is_empty()) {
            let escaped = serde_json::to_string(secret).unwrap_or_default();
            let escaped = escaped.trim_matches('"').to_string();
            if escaped != *secret {
                out.push(escaped);
            }
            out.push(secret.to_string());
        }
        Redactor(out)
    }

    pub fn apply(&self, text: &str) -> String {
        self.0
            .iter()
            .fold(text.to_string(), |acc, s| acc.replace(s, "[REDACTED]"))
    }

    /// Redact every string of `value` before it is serialized: JSON escaping
    /// (quotes, backslashes) would hide the raw secret from `apply`.
    pub fn apply_json(&self, value: &mut Value) {
        match value {
            Value::String(s) => *s = self.apply(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.apply_json(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.apply_json(v)),
            _ => {}
        }
    }

    pub fn clean_payload(&self, value: &mut Value) {
        match value {
            Value::Array(values) => values.iter_mut().for_each(|v| self.clean_payload(v)),
            Value::Object(map) => {
                for (key, mut v) in std::mem::take(map) {
                    self.clean_payload(&mut v);
                    map.insert(self.apply(&key), v);
                }
            }
            _ => self.apply_json(value),
        }
    }
}

pub struct RunDir(pub PathBuf);

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Shared with the proxy, which writes its decisions here before forwarding.
struct Journal {
    out: BufWriter<File>,
    redactor: Redactor,
    /// Turn stamped on proxy lines.
    turn: u32,
    proxy_denied: u32,
}

impl Journal {
    /// Redacted and stamped in place: the summary printed is its journal line.
    fn write(&mut self, record: &mut Value) -> std::io::Result<()> {
        self.redactor.apply_json(record);
        // Unix time in milliseconds (UTC).
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        record["ts_ms"] = json!(now.map_or(0, |d| d.as_millis() as u64));
        let line = record.to_string();
        writeln!(self.out, "{line}")?;
        self.out.flush()
    }
}

/// Kept outputs and background logs of a run, at most.
const OUTPUT_QUOTA: usize = 64 * 1024 * 1024;

pub fn tool_description(cfg: &Config) -> String {
    if cfg.code_mode {
        return code_mode::description(cfg);
    }
    let after = if cfg.background {
        "A command still running after `async_after` seconds goes on in the background: \
         you get its pid and log file."
    } else {
        "A command still running after `async_after` seconds is killed."
    };
    format!(
        "Run a bash command in the working directory and return its output \
         (stdout and stderr merged) and exit code. Each call starts a fresh shell: \
         chain steps with && in one command. {after} Processes started with & keep \
         running until the task ends. Output longer than {} bytes is cut \
         in the middle (head and tail kept).",
        cfg.max_output_bytes
    )
}

/// The tools the model sees, by their harness names: `bash`, and `view_media` when offered.
pub fn tools(cfg: &Config) -> Vec<&'static str> {
    let mut tools = vec!["bash"];
    if cfg.view_media {
        tools.push("view_media");
    }
    tools
}

/// FNV-1a (64 bits) of `bytes`, in hex: tells two prompts apart, nothing more.
pub fn fnv1a64(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// What a comparison pairs runs on (bench/bench_results.py): the harness's prompt and
/// tool definitions by their hashes, and the flags that change what the model sees or
/// may do. The same for the daemon's runs and the bench's (P0-3 of the Freehand audit);
/// the project's AGENTS.md, skills and the run's limits are journaled beside it.
pub fn profile(cfg: &Config) -> Value {
    let mut definitions = json!([{"name": "bash", "description": tool_description(cfg),
        "input_schema": input_schema(cfg)}]);
    if cfg.view_media {
        definitions.as_array_mut().unwrap().push(json!({"name": "view_media",
            "description": crate::media::description(), "input_schema": crate::media::input_schema()}));
    }
    json!({
        "prompt_fnv1a64": fnv1a64(context::base_prompt(cfg.python_rule).as_bytes()),
        "tools_fnv1a64": fnv1a64(definitions.to_string().as_bytes()),
        "flags": {
            "meter": cfg.meter,
            "view_media": cfg.view_media,
            "background": cfg.background,
            "keep_outputs": cfg.keep_outputs,
            "code_mode": cfg.code_mode,
            "python_rule": cfg.python_rule,
            "editable_context": cfg.editable_context,
            "cache": cfg.cache,
            "cache_ttl": cfg.cache_ttl,
            "cache_history": cfg.cache_history,
            "refusal_fallback": cfg.refusal_fallback,
            "max_output_bytes": cfg.max_output_bytes,
            "timeout": cfg.default_timeout,
            "max_timeout": cfg.max_timeout,
            "max_turns": (cfg.max_turns != NO_LIMIT).then_some(cfg.max_turns),
        },
    })
}

pub fn input_schema(cfg: &Config) -> Value {
    if cfg.code_mode {
        return code_mode::schema();
    }
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "Bash command to run."},
            "description": {"type": "string", "description": "What it does, in a few words."},
            "async_after": {
                "type": "integer",
                "description": format!(
                    "Seconds (default {}, max {}).",
                    cfg.default_timeout,
                    cfg.max_async_after
                )
            }
        },
        "required": ["command", "description"]
    })
}

pub struct Harness<'a> {
    pub cfg: &'a Config,
    pub redactor: Redactor,
    pub totals: Totals,
    /// Private directory of the run (proxy socket, backend files).
    pub run_dir: PathBuf,
    outputs: Option<File>,
    saved_bytes: usize,
    started: Instant,
    pub meter: Option<Meter>,
    metered_turn: Option<u32>,
    /// Freehand's environment lines (`context::environment`), for a new session's first message.
    environment: String,
    /// What the comparison pairs on (`profile`), journaled on the `start` line.
    profile: Value,
    /// Whether the engine's session is new (the first message carries the environment).
    new_session: bool,
    /// Prompt tokens of the run's first request: the turn-0 size when the session is new.
    first_request: Option<u64>,
    /// Sizes and hash of what the harness sends, added to the `start` line.
    start_facts: Value,
    pub(crate) sandbox: Sandbox,
    journal: Arc<Mutex<Journal>>,
}

impl Harness<'_> {
    pub fn write(&self, mut record: Value) -> Result<(), String> {
        let written = self.journal.lock().unwrap().write(&mut record);
        written.map_err(|e| format!("journal write failed: {e}"))
    }

    /// The user's text of this run: the environment lines then the task for a new
    /// session (`new_session`), the task alone for a session the engine continues.
    pub fn first_message(&mut self, new_session: bool) -> String {
        self.new_session = new_session;
        if new_session {
            context::first_message(&self.environment, &self.cfg.task)
        } else {
            self.cfg.task.clone()
        }
    }

    /// The `start` line: the backend's `record` with the comparison profile, the tools
    /// the model sees (`tools`, harness names) and what the harness sends around the task.
    pub fn start(&self, mut record: Value, tools: &[&str]) -> Result<(), String> {
        let mut profile = self.profile.clone();
        profile["tools"] = json!(tools);
        record["role"] = json!("start");
        record["profile"] = profile;
        record["new_session"] = json!(self.new_session);
        // The environment lines as the first message carried them (none: a continued session).
        record["environment"] = json!(self.new_session.then_some(&self.environment));
        record["max_tool_calls"] = json!(self.cfg.max_tool_calls);
        record["sandbox"] = json!(self.cfg.sandbox.name());
        if let (Value::Object(map), Value::Object(facts)) = (&mut record, &self.start_facts) {
            for (key, value) in facts {
                map.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        self.write(record)
    }

    /// Open the next turn: tool and proxy lines from here carry its number.
    pub fn next_turn(&mut self) -> u32 {
        self.totals.turns += 1;
        self.journal.lock().unwrap().turn = self.totals.turns;
        self.totals.turns
    }

    /// Journal the request of `turn` (from `next_turn`). `replaces`: the usage of
    /// this request's previous line (`Null` for its first), whose tokens the
    /// totals already hold: a request journaled again counts once.
    pub fn log_request(
        &mut self,
        turn: u32,
        usage: &Value,
        replaces: &Value,
        extra: Value,
    ) -> Result<(), String> {
        let tokens = |k: &str| usage[k].as_u64().unwrap_or(0);
        let delta = |k: &str| tokens(k).saturating_sub(replaces[k].as_u64().unwrap_or(0));
        if let Some(meter) = &mut self.meter {
            let model = extra["model"].as_str().unwrap_or(&self.cfg.model);
            meter.request(turn, model, usage, replaces, &self.cfg.cache_ttl, &extra);
        }
        if turn == 1 && usage["input_tokens"].is_u64() {
            let prompt = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ];
            self.first_request = Some(prompt.iter().map(|k| tokens(k)).sum());
        }
        let t = &mut self.totals;
        t.input_tokens += delta("input_tokens");
        t.output_tokens += delta("output_tokens");
        t.cache_read_tokens += delta("cache_read_input_tokens");
        t.cache_write_tokens += delta("cache_creation_input_tokens");
        let mut record = json!({
            "turn": turn,
            "role": "assistant",
            "input_tokens": tokens("input_tokens"),
            "output_tokens": tokens("output_tokens"),
            "cache_read_tokens": tokens("cache_read_input_tokens"),
            "cache_write_tokens": tokens("cache_creation_input_tokens"),
        });
        if let Value::Object(map) = extra {
            record.as_object_mut().unwrap().extend(map);
        }
        self.write(record)
    }

    /// The meter line, once per request, added to `text` and journaled (`meter`).
    pub fn append_meter(&mut self, text: &mut String) -> Result<(), String> {
        if let Some(meter) = &self.meter
            && self.metered_turn != Some(self.totals.turns)
        {
            let line = meter.text(&self.totals, self.started);
            text.push_str(&line);
            self.metered_turn = Some(self.totals.turns);
            let turn = self.totals.turns;
            self.write(json!({"role": "meter", "turn": turn, "text": line.trim_start()}))?;
        }
        Ok(())
    }

    fn keep_local_output(&self, text: &str) -> Option<PathBuf> {
        let dir = self.outputs.as_ref()?;
        let name = format!("{}.txt", self.totals.tool_calls);
        // Pin the original parent in the unconfined sandbox. Never overwrite an entry.
        crate::os::create_in(dir, &name)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .ok()?;
        let host_path = self.run_dir.join("outputs");
        let visible = host_path.symlink_metadata().ok()?;
        if !crate::os::same_file(&dir.metadata().ok()?, &visible) {
            return None;
        }
        let path = if self.cfg.sandbox == sandbox::Backend::Bwrap {
            PathBuf::from("/run/lh/outputs")
        } else {
            host_path
        };
        Some(path.join(name))
    }

    /// One tool call. `None`: past `--max-tool-calls`, not run nor counted,
    /// the backend stops the run. `refuse`: counted and journaled as an error
    /// without running (unknown tool, call cut by the output limit).
    /// Otherwise the text for the model and whether it is an error.
    pub fn bash(
        &mut self,
        input: &Value,
        refuse: Option<&str>,
    ) -> Result<Option<(String, bool)>, String> {
        if self.cfg.code_mode && refuse.is_none() {
            return code_mode::execute(self, input);
        }
        Ok(self
            .command(input, refuse)?
            .map(|reply| (reply.output, reply.failed)))
    }

    fn command(
        &mut self,
        input: &Value,
        refuse: Option<&str>,
    ) -> Result<Option<code_mode::CommandReply>, String> {
        let cfg = self.cfg;
        if cfg
            .max_tool_calls
            .is_some_and(|max| self.totals.tool_calls >= max)
        {
            return Ok(None);
        }
        self.totals.tool_calls += 1;
        // With a Stop file, a runner sees each action start (the pilot's Stop point).
        if cfg.stop_file.is_some() {
            let turn = self.totals.turns;
            let (command, description) = (&input["command"], &input["description"]);
            self.write(
                json!({"turn": turn, "role": "tool_start", "call": self.totals.tool_calls,
                "command": command, "description": description}),
            )?;
        }
        let (mut output, is_error, mut record, retained) = match refuse {
            Some(msg) => (format!("error: {msg}"), true, json!({"error": msg}), None),
            None => {
                // Half of what is left: background logs never overrun the quota.
                let cap = OUTPUT_QUOTA.saturating_sub(self.saved_bytes) / 2048;
                let ran = run_tool(cfg, &mut self.sandbox, input, &self.redactor, cap);
                self.saved_bytes += cap * 1024 * (ran.2["backgrounded"] == true) as usize;
                ran
            }
        };
        let captured_size = output.len();
        if let Some(text) = retained {
            if self.saved_bytes + text.len() <= OUTPUT_QUOTA {
                // A failed write can still have left a partial file.
                self.saved_bytes += text.len();
                let path = if matches!(cfg.sandbox, sandbox::Backend::Docker(_)) {
                    self.sandbox.keep_docker_output(text)
                } else {
                    self.keep_local_output(&text)
                };
                if let Some(path) = path {
                    let access = if cfg.sandbox.isolated() {
                        "read-only copy"
                    } else {
                        "modifiable copy"
                    };
                    output.push_str(&format!(
                        "\n[captured output ({access}): {}]",
                        path.display()
                    ));
                    record["retained_output"] = json!(path);
                } else {
                    output.push_str("\n[captured output unavailable]");
                    record["retained_output_error"] = json!("copy unavailable");
                }
            } else {
                output.push_str("\n[session output quota reached]");
                if cfg.code_mode {
                    record["retained_output_error"] = json!("session output quota reached");
                }
            }
        }
        if cfg.code_mode {
            output.truncate(captured_size);
        }
        self.totals.tool_errors += is_error as u32;
        record["description"] = input["description"].clone();
        record["turn"] = json!(self.totals.turns);
        record["role"] = json!("tool");
        record["is_error"] = json!(is_error);
        if cfg.stop_file.is_some() {
            record["call"] = json!(self.totals.tool_calls);
            record["preview"] = json!(output.chars().take(1024).collect::<String>());
        }
        let reply = code_mode::CommandReply::new(output, is_error, &record, cfg.code_mode);
        self.write(record)?;
        Ok(Some(reply))
    }
}

fn run_tool(
    cfg: &Config,
    sandbox: &mut Sandbox,
    input: &Value,
    redactor: &Redactor,
    cap_kib: usize,
) -> (String, bool, Value, Option<String>) {
    let Some(command) = input["command"].as_str() else {
        let msg = "error: missing string field `command`".to_string();
        return (msg, true, json!({"error": "missing command"}), None);
    };
    if !input["description"]
        .as_str()
        .is_some_and(|d| !d.trim().is_empty())
    {
        let msg = "error: missing string field `description`".to_string();
        return (
            msg,
            true,
            json!({"command": command, "error": "missing description"}),
            None,
        );
    }
    let asked = &input["async_after"];
    let secs = asked
        .as_u64()
        .unwrap_or(cfg.default_timeout)
        .clamp(1, cfg.max_async_after);
    let ran = if cfg.background {
        sandbox.exec_background(command, secs, cfg.max_timeout, cap_kib)
    } else {
        sandbox
            .exec(command, Duration::from_secs(secs))
            .map(|out| (out, None))
    };
    match ran {
        Ok((out, job)) => {
            let (head, tail) = out.text.split_at(if out.dropped > 0 {
                out.gap
            } else {
                out.text.len()
            });
            let retained = cfg.keep_outputs && (out.dropped > 0 || !out.complete);
            let mut clean = redactor.apply(head);
            let gap = clean.len();
            if out.dropped > 0 {
                clean.push_str(&redactor.apply(tail));
            }
            // A program selects from the masked capture, before the model display cut.
            // Exit information never comes from parsing that text.
            let mut text = if cfg.code_mode {
                String::new()
            } else {
                bash::truncate(&clean, out.dropped, cfg.max_output_bytes)
            };
            if out.dropped > 0 {
                clean.insert_str(gap, &bash::omission(out.dropped));
            }
            let incomplete = "\n[capture ended before the output stream closed]";
            if !out.complete && !cfg.code_mode {
                text.push_str(incomplete);
            }
            // Said after the cut, so never lost; how to get more time when there is any.
            if out.timed_out && !cfg.code_mode {
                text.push_str(&format!("\n[timed out after {secs}s"));
                if secs < cfg.max_timeout {
                    let max = cfg.max_timeout;
                    text.push_str(&format!(
                        ": rerun with a larger `async_after`, up to {max}s"
                    ));
                }
                text.push(']');
            }
            let mut record = json!({
                "command": command,
                "exit_code": out.exit_code,
                "timed_out": out.timed_out,
                "duration_ms": out.duration.as_millis() as u64,
                "output_bytes": out.text.len() + out.dropped,
                "capture_dropped_bytes": out.dropped,
                "capture_complete": out.complete,
                "async_after": secs,
                "async_after_asked": asked,
            });
            if let Some((pid, log)) = job {
                if cfg.code_mode {
                    text = clean;
                } else {
                    text.push_str(&format!(
                        "\n[still running after {secs}s, in the background: pid {pid}, log {log}. \
                     Read it with `tail {log}`, stop it with `kill -- -{pid}`]"
                    ));
                }
                (record["backgrounded"], record["pid"]) = (json!(true), json!(pid));
                record["log"] = json!(log);
                return (text, false, record, None);
            }
            let keep = retained || (cfg.keep_outputs && clean.len() > cfg.max_output_bytes);
            if cfg.code_mode {
                text = if keep {
                    clean.clone()
                } else {
                    std::mem::take(&mut clean)
                };
            } else {
                let code = out.exit_code.map_or("none".into(), |c| c.to_string());
                text.push_str(&format!("\n[exit code: {code}]"));
            }
            if keep && !out.complete {
                clean.push_str(incomplete);
            }
            (
                text,
                out.timed_out || out.exit_code != Some(0),
                record,
                keep.then_some(clean),
            )
        }
        Err(e) => (
            format!("error: could not run bash in the sandbox: {e}"),
            true,
            json!({"command": command, "error": e.to_string()}),
            None,
        ),
    }
}

/// Run the task with `backend`. `secrets` (API key, OAuth token) are masked
/// everywhere. Returns the stop reason and the summary, also the last
/// journal line.
pub fn run(
    cfg: &Config,
    backend: &mut dyn Backend,
    credential: &str,
) -> Result<(String, Value), String> {
    let started = Instant::now();
    let mut secrets: Vec<&str> = cfg
        .policy
        .secrets
        .iter()
        .map(|s| s.value.as_str())
        .collect();
    secrets.push(credential);

    // Private directory for the proxy socket, removed on every exit path.
    let run_dir = RunDir(std::env::temp_dir().join(format!(
        "orcharness-bash-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    )));
    crate::os::private_dir(&mut std::fs::DirBuilder::new())
        .create(&run_dir.0)
        .map_err(|e| format!("cannot create {}: {e}", run_dir.0.display()))?;
    let socket = run_dir.0.join("proxy.sock");
    // Empty until the journal exists: the proxy forwards nothing before.
    let events: proxy::Events = Arc::new(Mutex::new(None));
    let credential = proxy::start(
        &socket,
        Arc::clone(&cfg.policy),
        Arc::clone(&events),
        cfg.approval_socket.clone(),
        cfg.mcp_socket.clone(),
    )
    .map_err(|e| format!("proxy: {e}"))?;
    secrets.push(&credential);
    let names = cfg.policy.secrets.iter().map(|s| s.name.clone()).collect();
    let (w, s) = (&cfg.workdir, &cfg.skills_dir);
    let mut sandbox = Sandbox::new(cfg.sandbox.clone(), w, s, &socket, &credential, names)
        .map_err(|e| format!("sandbox: {e}"))?;
    sandbox.read_only = cfg.read_only;
    sandbox.mcp = cfg.mcp_socket.is_some();
    let outputs = if cfg.keep_outputs && !matches!(cfg.sandbox, sandbox::Backend::Docker(_)) {
        let path = run_dir.0.join("outputs");
        std::fs::create_dir(&path).map_err(|e| e.to_string())?;
        sandbox.outputs = Some(path.clone());
        Some(File::open(path).map_err(|e| e.to_string())?)
    } else {
        None
    };
    if cfg.editable_context {
        let path = run_dir.0.join("context.json");
        std::fs::write(&path, "[]").map_err(|e| e.to_string())?;
        sandbox.context_file = Some(path);
    }
    sandbox.stop_file = cfg.stop_file.clone();
    // Fail before the first model call rather than burn every turn on errors.
    match sandbox.exec("true", Duration::from_secs(30)) {
        Ok(out) if out.exit_code == Some(0) => {}
        Ok(out) => return Err(format!("sandbox check failed: {}", out.text)),
        Err(e) => {
            return Err(format!(
                "sandbox unusable ({e}): install bubblewrap with user namespaces allowed \
                 (Linux), check sandbox-exec (macOS), or pass --sandbox none (no isolation)"
            ));
        }
    }

    // 0600 from creation: the journal holds commands and outputs.
    let file = crate::os::private(OpenOptions::new().write(true).create_new(true))
        .open(&cfg.journal)
        .map_err(|e| format!("cannot create journal {}: {e}", cfg.journal.display()))?;
    let journal = Arc::new(Mutex::new(Journal {
        out: BufWriter::new(file),
        redactor: Redactor::new(&secrets),
        turn: 0,
        proxy_denied: 0,
    }));
    let shared = Arc::clone(&journal);
    *events.lock().unwrap() = Some(Box::new(move |mut ev: Value| {
        let mut journal = shared.lock().unwrap();
        journal.proxy_denied += (ev["decision"] == "denied") as u32;
        ev["turn"] = json!(journal.turn);
        journal.write(&mut ev)
    }));

    let mut note = cfg.policy.prompt_note();
    if cfg.read_only {
        note = "Plan mode: inspect the project and propose a plan. The project is read-only and network access is blocked.\n".into();
    } else if cfg.approval_socket.is_some() {
        note = "Auto mode: work inside the project. Public HTTPS connections need the user's approval. The user can allow the public npm registry for this turn. If refused, continue without that connection.\n".into();
    } else if note.is_empty() && cfg.sandbox.isolated() {
        note = "The sandbox has no network access.\n".into();
    }
    // AGENTS.md and the skills index are read where bash runs.
    let mut system = context::system_prompt(
        &mut sandbox,
        &cfg.workdir,
        &cfg.skills_dir,
        &note,
        cfg.python_rule,
    );
    if cfg.mcp_socket.is_some() {
        system.push_str(&crate::mcp::prompt(&cfg.mcp_servers));
    }
    // Where bash runs: the host, or the container with docker.
    let (system_name, repository) = sandbox.system_and_repository(&cfg.workdir);
    let environment = context::environment(
        &cfg.workdir,
        &cfg.skills_dir,
        &system_name,
        repository.as_deref(),
        SystemTime::now(),
    );
    let mut h = Harness {
        cfg,
        redactor: Redactor::new(&secrets),
        totals: Totals::default(),
        run_dir: run_dir.0.clone(),
        outputs,
        saved_bytes: 0,
        started,
        meter: cfg.meter.then(Meter::default),
        metered_turn: None,
        environment,
        profile: profile(cfg),
        new_session: false,
        first_request: None,
        start_facts: Value::Null,
        sandbox,
        journal,
    };
    if std::env::var_os(crate::daemon::WATCH_PARENT).is_some() {
        h.write(json!({"role":"input", "text": cfg.task}))?;
        if let Some(path) = std::env::var_os(crate::daemon::HANDOFF_FILE) {
            let handoff = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
            system.push_str("\n\n");
            system.push_str(&h.redactor.apply(&handoff));
        }
    }
    h.start_facts = json!({
        "system_bytes": system.len(),
        "system_fnv1a64": fnv1a64(system.as_bytes()),
        "environment_bytes": h.environment.len(),
    });
    let stop = backend.run(&mut h, &system);
    let Harness {
        sandbox,
        journal,
        mut totals,
        meter,
        new_session,
        first_request,
        ..
    } = h;
    let stop = stop?;
    // Background processes of the task die with the sandbox, on every exit path.
    drop(sandbox);
    // From here the proxy forwards nothing; every request it let out is already journaled.
    events.lock().unwrap().take();
    totals.proxy_denied = journal.lock().unwrap().proxy_denied;
    let mut summary = json!({
            "role": "summary",
            "stop": stop,
            "turns": totals.turns,
            "input_tokens": totals.input_tokens,
            "output_tokens": totals.output_tokens,
            "cache_read_tokens": totals.cache_read_tokens,
            "cache_write_tokens": totals.cache_write_tokens,
            "tool_calls": totals.tool_calls,
            "tool_errors": totals.tool_errors,
            "proxy_denied": totals.proxy_denied,
            "duration_s": started.elapsed().as_secs_f64(),
            // Turn 0 when `new_session`: the prompt of the first request, as the engine counted it.
            "first_request_input_tokens": first_request,
            "new_session": new_session,
    });
    if !totals.models.is_null() {
        summary["models"] = totals.models;
    }
    if let Some(meter) = meter {
        summary["meter"] = meter.summary(started);
    }
    let written = journal.lock().unwrap().write(&mut summary);
    written.map_err(|e| format!("journal write failed: {e}"))?;
    Ok((stop, summary))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn cfg(cache: bool) -> Config {
        Config {
            task: "t".into(),
            workdir: std::env::temp_dir(),
            skills_dir: std::env::temp_dir(),
            journal: std::env::temp_dir().join("unused.jsonl"),
            backend: BackendKind::Api,
            model: "m".into(),
            max_turns: 1,
            max_tool_calls: None,
            max_tokens: Some(10),
            temperature: None,
            cache,
            cache_ttl: "5m".into(),
            effort: None,
            fast: None,
            account_home: None,
            max_output_bytes: 100,
            default_timeout: 5,
            max_timeout: 10,
            max_async_after: 5,
            sandbox: sandbox::Backend::None,
            read_only: false,
            approval_socket: None,
            mcp_socket: None,
            mcp_servers: Vec::new(),
            policy: Arc::default(),
            session: None,
            resume: false,
            stop_file: None,
            then: None,
            refusal_fallback: false,
            meter: false,
            cache_history: false,
            editable_context: false,
            keep_outputs: false,
            code_mode: false,
            background: true,
            view_media: true,
            trace: false,
            python_rule: true,
        }
    }

    fn none_sandbox() -> Sandbox {
        let tmp = std::env::temp_dir();
        Sandbox::new(
            sandbox::Backend::None,
            &tmp,
            &tmp,
            &tmp.join("none.sock"),
            "c",
            vec![],
        )
        .unwrap()
    }

    pub fn code_config() -> Config {
        Config {
            code_mode: true,
            background: false,
            ..cfg(false)
        }
    }

    #[test]
    fn redactor_masks_secret() {
        let r = Redactor(vec!["sk-abc".into()]);
        assert_eq!(r.apply("key=sk-abc!"), "key=[REDACTED]!");
    }

    #[test]
    fn journal_redacts_secret_needing_json_escape() {
        let secret = "sk-\"q\\b";
        let r = Redactor::new(&[secret, "", "tok-2"]);
        // The second string is an API error body echoing the key, already escaped.
        let echoed = format!("HTTP 400: {}", json!({"key": secret}));
        let mut v = json!({"error": format!("bad key {secret}"), "list": [echoed, "tok-2"]});
        r.apply_json(&mut v);
        let line = v.to_string();
        assert!(!line.contains("sk-") && !line.contains("tok-2"));
        assert_eq!(line.matches("[REDACTED]").count(), 3);
    }

    fn tool(cfg: &Config, input: Value) -> (String, bool, Value, Option<String>) {
        run_tool(cfg, &mut none_sandbox(), &input, &Redactor(vec![]), 1024)
    }

    #[test]
    fn code_mode_sees_the_masked_middle_before_the_display_cut() {
        let input = json!({"command": "printf '%0200d\\na.c:4:5: error: fixture-value\\n%0200d\\n' 0 0; exit 2", "description":"fixture"});
        let mut cfg = cfg(false);
        cfg.background = false;
        let run = |cfg: &Config| {
            run_tool(
                cfg,
                &mut none_sandbox(),
                &input,
                &Redactor::new(&["fixture-value"]),
                1024,
            )
        };
        let (ordinary, _, _, _) = run(&cfg);
        assert!(ordinary.contains("bytes omitted") && !ordinary.contains("a.c:4"));
        cfg.code_mode = true;
        let (out, failed, record, kept) = run(&cfg);
        assert!(failed && record["exit_code"] == 2 && kept.is_none());
        assert!(out.contains("a.c:4:5: error: [REDACTED]"));
        assert!(!out.contains("fixture-value") && !out.contains("[exit code:"));
    }

    #[test]
    fn nonzero_exit_is_an_error() {
        let (out, is_error, _, _) = tool(
            &cfg(false),
            json!({"command": "exit 4", "description": "d"}),
        );
        assert!(is_error && out.ends_with("[exit code: 4]"));
    }

    #[test]
    fn without_background_a_delay_says_how_much_longer_can_be_asked() {
        let cfg = Config {
            background: false,
            ..cfg(false)
        };
        let cmd = json!({"command": "sleep 5", "description": "d", "async_after": 1});
        let (out, is_error, rec, _) = tool(&cfg, cmd);
        assert!(is_error && rec["timed_out"] == true, "{out}");
        let hint =
            "[timed out after 1s: rerun with a larger `async_after`, up to 10s]\n[exit code: none]";
        assert!(out.ends_with(hint), "{out}");
    }

    #[test]
    fn a_cut_output_is_kept_whole_unless_no_keep_outputs() {
        let input = json!({"command": "head -c 100000 /dev/zero | tr '\\0' x", "description": "d"});
        let (out, _, _, kept) = tool(
            &Config {
                keep_outputs: true,
                ..cfg(false)
            },
            input.clone(),
        );
        assert!(out.contains("bytes omitted") && kept.unwrap() == "x".repeat(100_000));
        assert!(tool(&cfg(false), input).3.is_none());
    }

    #[test]
    fn schema_requires_command_and_description() {
        let schema = input_schema(&cfg(false));
        assert_eq!(schema["required"], json!(["command", "description"]));
        assert!(
            schema["properties"]["async_after"]["description"] == "Seconds (default 5, max 5)."
        );
        assert!(schema["properties"].get("timeout").is_none());
    }

    #[test]
    fn tool_rejects_missing_command_or_description_and_clamps_async_after() {
        let (out, is_error, _, _) = tool(&cfg(false), json!({"description": "d"}));
        assert!(is_error && out.contains("`command`"));
        for description in [json!(null), json!(""), json!(3)] {
            let (out, is_error, rec, _) = tool(
                &cfg(false),
                json!({"command": "echo hi", "description": description}),
            );
            assert!(is_error && out.contains("`description`") && rec["exit_code"].is_null());
        }
        let cmd = json!({"command": "echo hi", "description": "d", "async_after": 0});
        let (out, is_error, rec, _) = tool(&cfg(false), cmd);
        assert!(!is_error && out == "hi\n\n[exit code: 0]", "{out:?}");
        // The delay asked and the one applied are journaled, the output's size too.
        let asked = (
            &rec["async_after_asked"],
            &rec["async_after"],
            &rec["output_bytes"],
        );
        assert_eq!(asked, (&json!(0), &json!(1), &json!(3)));
        // With the background on, a longer delay than the default is not granted.
        let cmd = json!({"command": "true", "description": "d", "async_after": 600});
        let (_, _, rec, _) = tool(&cfg(false), cmd);
        assert_eq!(rec["async_after"], json!(5));
    }

    #[test]
    fn a_command_past_async_after_goes_on_in_the_background() {
        let input = json!({"command": "echo start; sleep 3; echo fin", "description": "d", "async_after": 1});
        let (mut sb, start) = (none_sandbox(), Instant::now());
        let (out, is_error, rec, kept) =
            run_tool(&cfg(true), &mut sb, &input, &Redactor(vec![]), 1024);
        assert!(start.elapsed() < Duration::from_secs(3) && !is_error && kept.is_none());
        let log = rec["log"].as_str().unwrap();
        let hint = format!(
            "Read it with `tail {log}`, stop it with `kill -- -{}`]",
            rec["pid"]
        );
        assert!(out.starts_with("start\n") && out.ends_with(&hint), "{out}");
        assert_eq!(rec["backgrounded"], true);
        std::thread::sleep(Duration::from_secs(3));
        let text = std::fs::read_to_string(log).unwrap();
        assert!(text.ends_with("fin\n[exit code: 0]\n"), "{text}");
        drop(sb);
        assert!(
            !std::path::Path::new(log).exists(),
            "log kept after the task"
        );
    }
}
