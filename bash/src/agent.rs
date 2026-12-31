//! What every backend shares: the sandboxed `bash` tool with its limits, the
//! context, the redacted JSONL journal and the run's totals. A backend talks
//! to the model and calls `Harness::bash` for each tool call.

pub(crate) mod children;
mod code_mode;
pub(crate) mod control;
pub(crate) mod delegate;
pub(crate) mod hooks;
use hooks::Held;

use crate::context::{self, Files};
use crate::sandbox::{self, Sandbox};
use crate::{bash, meter::Meter, proxy};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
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
    /// Any agent of the Agent Client Protocol: `Config::agent` says which (`acp`).
    Acp,
    /// Direct Messages API calls with `x-api-key` (feature `api`).
    Api,
}

#[derive(Clone)]
pub struct Config {
    pub task: String,
    pub workdir: PathBuf,
    pub skills_dir: PathBuf,
    pub journal: PathBuf,
    pub backend: BackendKind,
    /// The ACP agent of [`BackendKind::Acp`].
    pub agent: Option<Arc<crate::acp_agents::Found>>,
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
    /// The ports other programs had when the daemon's task opened (`sandbox::taken_ports`);
    /// `None`: read when the run starts.
    pub taken_ports: Option<Vec<u16>>,
    /// The daemon's socket for MCP calls, and the servers the session may name.
    pub mcp_socket: Option<PathBuf>,
    pub mcp_servers: Vec<String>,
    /// The daemon's socket for the hooks of the extensions, around each command (`agent::hooks`).
    pub hook_socket: Option<PathBuf>,
    /// The session may propose notes (`memory`): `remember` asks the daemon, on the same socket.
    pub notes: bool,
    /// The additional folders of the session, read-only (`folders`): `put` asks the daemon, on
    /// the same socket, to write a file there.
    pub folders: Vec<PathBuf>,
    /// Where the daemon speaks to the turn while it works (`agent::control`).
    pub control_socket: Option<PathBuf>,
    /// The start of this session was admitted under a key (`daemon::starts`): its journal says on
    /// the disk that the message goes before it does.
    pub admitted: bool,
    /// Where the runs of a session keep the copies of its repository that its sub-agents write
    /// in (`copies`).
    pub copies: Option<PathBuf>,
    /// The sounds joined to the message, for a model that listens: the sha256 of what the user
    /// sent, and the file in the work folder. The task names them too, for any other model.
    pub sounds: Vec<(String, PathBuf)>,
    /// For a sub-agent in such a copy, the run's own folder: closed to its engine as the copy is.
    pub project: Option<PathBuf>,
    /// Where the runs of a session keep what its task made (`guards.rs`).
    pub created: Option<PathBuf>,
    /// The session's package caches (`Sandbox::cache`).
    pub package_cache: Option<PathBuf>,
    /// The user's own instructions and the project's CLAUDE.md too (`rules.rs`).
    pub user_rules: bool,
    /// Nobody answers the cards (`orcli -p`): Docker is refused, whatever the engine allows.
    pub unattended: bool,
    /// The client says that a person answers the cards (`attended: true` on the turn): only then
    /// does Claude Code's classifier stand in for Docker's card (`claude::classified`).
    pub attended: bool,
    pub policy: Arc<proxy::Policy>,
    /// How the engine is paid, as the rules of an organization name it (`org::connection`).
    pub connection: crate::org_policy::Connection,
    /// What the organization of this machine imposes on the run, and its audit log.
    pub org: Arc<crate::org::Org>,
    /// claude only (PRD 05): `--session-id` (new kept session) or, with `resume`, `--resume`.
    pub session: Option<String>,
    pub resume: bool,
    /// The copy of a conversation held in the engine's own CLI, which a new session starts from
    /// (`import`).
    pub import: Option<PathBuf>,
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
    /// The engine's own sub-agents, each with `bash` as its only way to act (`agent::children`).
    pub subagents: bool,
    /// The engines the run may start sub-agents on (`agent::delegate`), by a tool of ours;
    /// none: no such tool.
    pub delegates: Vec<crate::engines::Engine>,
    /// The engine's own web search, run by its provider: nothing connects from this machine.
    pub web_search: bool,
    pub trace: bool,
    pub python_rule: bool,
}

impl Config {
    /// The user asked for the Stop, and the turn has not read it yet.
    pub fn stopping(&self) -> bool {
        self.stop_file.as_ref().is_some_and(|file| file.exists())
    }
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
    /// The requests of its sub-agents, beside its own `turns`.
    agent_requests: u32,
    proxy_denied: u32,
    /// Tokens per model of the sub-agents on other engines, until the end (`delegate`).
    elsewhere: std::collections::BTreeMap<String, [u64; 4]>,
    /// claude only: tokens per model that answered, from the `result` event.
    pub models: Value,
}

// Opt in only on machines running disposable scenarios. No environment
// names or values come from the worktree or a harness request.
fn local_identity() -> Vec<String> {
    if std::env::var("ORCHARNESS_MASK_HOST").as_deref() != Ok("1") {
        return Vec::new();
    }
    let mut values: Vec<String> = [
        "HOME",
        "USERPROFILE",
        "LOGNAME",
        "USER",
        "USERNAME",
        "NAME",
        "EMAIL",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ]
    .into_iter()
    .filter_map(|key| std::env::var(key).ok())
    .filter(|s| !s.trim().is_empty() && s != "/")
    .collect();
    // A login can occur inside the home folder and the email address.
    values.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    values.dedup();
    values
}

/// Replaces every known secret value with a marker before text reaches the
/// model or the journal.
#[derive(Clone)]
pub struct Redactor(Vec<String>);

impl Redactor {
    /// Mask each raw secret and its JSON-escaped form, which an API error
    /// body echoing the key would contain.
    pub fn new(secrets: &[&str]) -> Self {
        let mut out = Vec::new();
        let host = local_identity();
        for secret in secrets
            .iter()
            .copied()
            .chain(host.iter().map(String::as_str))
            .filter(|s| !s.is_empty())
        {
            let escaped = json!(secret).to_string();
            let escaped = &escaped[1..escaped.len() - 1];
            if escaped != secret {
                out.push(escaped.to_owned());
            }
            out.push(secret.to_string());
        }
        Redactor(out)
    }

    /// One more secret, made since.
    fn learn(&mut self, secret: &str) {
        self.0.push(secret.to_owned());
    }

    pub fn apply(&self, text: &str) -> String {
        self.0
            .iter()
            .fold(text.to_string(), |acc, s| acc.replace(s, "[REDACTED]"))
    }

    /// Emit the safe part of a stream, keeping any suffix that can still grow into a secret.
    pub fn stream(&self, pending: &mut String, text: &str, finished: bool) -> String {
        pending.push_str(text);
        let mut clean = String::new();
        let mut consumed = 0;
        while consumed < pending.len() {
            let rest = &pending[consumed..];
            if !finished
                && self
                    .0
                    .iter()
                    .any(|secret| secret.len() > rest.len() && secret.starts_with(rest))
            {
                break;
            }
            if let Some(secret) = self
                .0
                .iter()
                .filter(|secret| rest.starts_with(*secret))
                .max_by_key(|secret| secret.len())
            {
                clean.push_str("[REDACTED]");
                consumed += secret.len();
            } else {
                let ch = rest.chars().next().expect("nonempty remaining text");
                clean.push(ch);
                consumed += ch.len_utf8();
            }
        }
        pending.drain(..consumed);
        clean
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
    if let Some((name, ..)) = delegate::definition(cfg) {
        tools.push(name);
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
/// the project's AGENTS.md, skills and the run's limits are journaled beside it, as the
/// engine's own tools and `delegate` are, which a session alone has (`start`'s `tools`).
pub fn profile(cfg: &Config) -> Value {
    let mut definitions = json!([{"name": "bash", "description": tool_description(cfg),
        "input_schema": input_schema(cfg)}]);
    if cfg.view_media {
        definitions.as_array_mut().unwrap().push(json!({"name": "view_media",
            "description": crate::media::description(), "input_schema": crate::media::input_schema()}));
    }
    json!({
        "prompt_fnv1a64": fnv1a64(context::base_prompt(cfg.python_rule, cfg.user_rules).as_bytes()),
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
    /// Where the engine's own files go: `run_dir`, or a sub-agent's folder in it (`delegate`).
    pub engine_dir: PathBuf,
    outputs: Option<File>,
    /// Shared with the sub-agents' lanes: one quota for the run.
    saved_bytes: Arc<AtomicUsize>,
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
    /// What the user settled for the turn, cleared for `--then`'s next one.
    pub(crate) approvals: Option<proxy::Approvals>,
    /// How far the results told what the cards did (`proxy::TOLD`).
    told: u64,
    journal: Arc<Mutex<Journal>>,
    /// A sub-agent's harness: what its rows carry (`agent::children`).
    stamp: Option<Value>,
    /// The sub-agent of another engine this harness runs: what it ends on (`delegate`).
    report: Option<Arc<Mutex<delegate::Report>>>,
    /// The batches of sub-agents of the run, its engine's own and the other's.
    batches: Arc<AtomicU32>,
    /// Claude Code's token, empty for the machine's login.
    token: String,
    /// What the daemon asks of the turn; none for a run that no daemon started, and for a
    /// sub-agent, which nobody speaks to.
    pub(crate) control: Option<Arc<control::Control>>,
    /// The daemon's socket for the hooks, once a command asked.
    hooks: Option<hooks::Line>,
    /// What accompanies the user's message once: unfinished sub-agent work, or the
    /// current visible prefix after an edit. These must never be combined. Before either, the
    /// user's notes (`daemon::MEMORY_FILE`).
    left: Option<String>,
}

impl Harness<'_> {
    pub fn write(&self, mut record: Value) -> Result<(), String> {
        if let Some(stamp) = &self.stamp {
            record["agent"] = stamp.clone();
        }
        if let Some(report) = &self.report {
            if !report.lock().unwrap().read(&record) {
                return Ok(());
            }
            // The run's turn: its own count is that of its requests.
            record["turn"] = json!(self.journal.lock().unwrap().turn);
        }
        let written = self.journal.lock().unwrap().write(&mut record);
        written.map_err(|e| format!("journal write failed: {e}"))
    }

    /// The user's text of this run: the environment lines then the task for a new
    /// session (`new_session`), the task alone for a session the engine continues.
    ///
    /// For the daemon, `sent` is journaled before: from there on the engine may have it.
    pub fn first_message(&mut self, new_session: bool) -> Result<String, String> {
        if self.cfg.control_socket.is_some() && self.stamp.is_none() {
            self.write(json!({"role": "sent"}))?;
            if self.cfg.admitted {
                let journal = self.journal.lock().unwrap();
                let synced = journal.out.get_ref().sync_all();
                let dir = self.cfg.journal.parent().unwrap_or(Path::new("."));
                synced
                    .and_then(|()| crate::os::sync_dir(dir))
                    .map_err(|error| format!("journal not on the disk, nothing sent: {error}"))?;
            }
        }
        self.new_session = new_session;
        let task = match self.left.take() {
            Some(left) => format!("{left}\n{}", self.cfg.task),
            None => self.cfg.task.clone(),
        };
        Ok(match new_session {
            true => context::first_message(&self.environment, &task),
            false => task,
        })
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
        if self.stamp.is_none() {
            self.journal.lock().unwrap().turn = self.totals.turns;
        }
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

    /// What the cards did since the last result (`proxy::TOLD`), naming their host or command,
    /// masked as an output is: for the model-facing result only, never in the bytes of a
    /// command the harness reads itself (`view_media`, Code Mode's).
    pub(crate) fn told(&mut self) -> Vec<String> {
        use std::io::{Read, Seek, SeekFrom};
        let file = self.run_dir.join("outputs").join(proxy::TOLD);
        let Ok(mut file) = File::open(file) else {
            return Vec::new();
        };
        const BATCH: usize = 64 << 10;
        let size = file.metadata().map_or(0, |info| info.len());
        let mut bytes = Vec::new();
        if size <= self.told || file.seek(SeekFrom::Start(self.told)).is_err() {
            return Vec::new();
        }
        // Whole lines, as bytes, a batch at most: a character cut at the end waits for its
        // line to end, and a line longer than a batch comes in parts, each ended on a character.
        let _ = file
            .take((size - self.told).min(BATCH as u64))
            .read_to_end(&mut bytes);
        let end = match bytes.iter().rposition(|byte| *byte == b'\n') {
            Some(end) => end + 1,
            None if bytes.len() == BATCH => match std::str::from_utf8(&bytes) {
                Err(error) if error.error_len().is_none() => error.valid_up_to(),
                _ => BATCH,
            },
            None => 0,
        };
        bytes.truncate(end);
        self.told += bytes.len() as u64;
        let told = self.redactor.apply(&String::from_utf8_lossy(&bytes));
        told.lines().map(str::to_owned).collect()
    }

    /// `told`, after an ordinary result.
    fn tell(&mut self, text: &mut String) {
        for line in self.told() {
            text.push('\n');
            text.push_str(&line);
        }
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
        let calls = self.totals.tool_calls;
        let name = match &self.stamp {
            Some(agent) => format!("agent-{}-{}-{calls}.txt", agent["batch"], agent["n"]),
            None => format!("{calls}.txt"),
        };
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
        // Asked once the client saw the command, and before anything of it runs.
        let guarded = match refuse {
            None => self.guard(input)?,
            Some(_) => None,
        };
        let ran = refuse.is_none() && guarded.is_none();
        let (mut output, is_error, mut record, retained) = match (refuse, guarded) {
            (Some(msg), _) => (format!("error: {msg}"), true, json!({"error": msg}), None),
            (None, Some(Held::Refused(reason))) => {
                let record = json!({"command": input["command"], "error": reason, "denied": true});
                (hooks::refusal(&reason), true, record, None)
            }
            (None, Some(Held::Stopped)) => {
                let said = "The turn was stopped. Nothing was run.";
                let record =
                    json!({"command": input["command"], "error": said, "interrupted": true});
                (said.to_owned(), true, record, None)
            }
            (None, None) => {
                // Half of what is left: background logs never overrun the quota.
                let mut cap = 0;
                let _ = self.saved_bytes.fetch_update(Relaxed, Relaxed, |saved| {
                    cap = OUTPUT_QUOTA.saturating_sub(saved) / 2048;
                    Some(saved + cap * 1024)
                });
                let ran = run_tool(cfg, &mut self.sandbox, input, &self.redactor, cap);
                if ran.2["backgrounded"] != true {
                    self.saved_bytes.fetch_sub(cap * 1024, Relaxed);
                }
                ran
            }
        };
        let captured_size = output.len();
        if let Some(text) = retained {
            // Counted first: a failed write can still have left a partial file.
            let kept = self.saved_bytes.fetch_update(Relaxed, Relaxed, |saved| {
                Some(saved + text.len()).filter(|total| *total <= OUTPUT_QUOTA)
            });
            if kept.is_ok() {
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
        } else {
            self.tell(&mut output);
        }
        self.totals.tool_errors += is_error as u32;
        let ended = match record["backgrounded"] == true {
            true => "background",
            false if is_error => "failed",
            false => "completed",
        };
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
        if ran {
            self.observe(input, ended)?;
        }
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
                "log_cut": out.cut,
                "async_after": secs,
                "async_after_asked": asked,
            });
            if let Some((pid, log)) = job {
                if cfg.code_mode {
                    text = clean;
                } else {
                    let read = sandbox::read_log(&log);
                    text.push_str(&format!(
                        "\n[still running after {secs}s, in the background: pid {pid}, log {log}. \
                     Read it with `{read}`, stop it with `kill -- -{pid}`]"
                    ));
                }
                (record["backgrounded"], record["pid"]) = (json!(true), json!(pid));
                record["status_file"] = json!(sandbox::status_file(&log));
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
/// The system prompt: the base, the project's instructions, what the sandbox can reach.
/// `loopback_failed`: why commands cannot use localhost (`Sandbox::loopback`). A run without
/// `--user-rules`, as the bench's, has no user: its prompt is a161c85's to the byte
/// (`main.rs`, `a_bench_prompt_is_a161c85_s_to_the_byte`); what came with the daemon's
/// sessions (localhost, Seatbelt's facts) is said to a session's model only. With the size of
/// the instructions `--user-rules` gave.
pub fn system_prompt(
    cfg: &Config,
    files: &mut dyn Files,
    loopback_failed: Option<&str>,
) -> Result<(String, Option<usize>), String> {
    with_rules(cfg, files, &note(cfg, loopback_failed))
}

/// What the model is told of its mode and of what its sandbox reaches. `loopback_failed`: as
/// for `system_prompt`. A session's (`--user-rules`) words on localhost are its own.
pub fn note(cfg: &Config, loopback_failed: Option<&str>) -> String {
    let session = cfg.user_rules;
    let mut note = cfg.policy.prompt_note(session);
    if cfg.read_only {
        note = "Plan mode: inspect the project and propose a plan. The project is read-only and network access is blocked.\n".into();
    } else if cfg.approval_socket.is_some() {
        // The daemon's alone: its registries open without a card, whoever asks.
        note = "Auto mode: work inside the project. Commands reach the npm, PyPI, crates.io and Go registries; another public HTTPS host may need the user's approval. If refused, continue without that connection.\n".into();
    } else if note.is_empty() && cfg.sandbox.isolated() {
        note = match session {
            true => "The sandbox has no network access beyond localhost.\n",
            false => "The sandbox has no network access.\n",
        }
        .into();
    }
    if cfg.sandbox == sandbox::Backend::Seatbelt && session {
        note.push_str("`/tmp` is not writable: use `$TMPDIR`. `ps`, `lsof` and `pkill` see no process: keep the pid of what you start.\n");
        // Only when it failed: a localhost that works needs no word.
        if let Some(why) = loopback_failed.filter(|_| !cfg.read_only) {
            note.push_str(&format!(
                "No command can listen or connect on localhost: {why}.\n"
            ));
        }
    }
    note
}

/// The system prompt with `note`, from the files read.
fn with_rules(
    cfg: &Config,
    files: &mut dyn Files,
    note: &str,
) -> Result<(String, Option<usize>), String> {
    let engine = match cfg.backend {
        BackendKind::Claude | BackendKind::Api => "claude",
        BackendKind::Codex => "codex",
        BackendKind::Grok => "grok",
        BackendKind::OpenCode => "opencode",
        BackendKind::Acp => "acp",
    };
    // AGENTS.md and the skills index are read where bash runs, the user's file here.
    let rules = match cfg.user_rules {
        true => {
            let user = crate::rules::user(engine)?.map(|(_, text)| text);
            let (w, user) = (&cfg.workdir, user.as_deref());
            Some(crate::rules::section(files, w, engine, user))
        }
        false => None,
    };
    let mut system = context::system_prompt(
        files,
        &cfg.workdir,
        &cfg.skills_dir,
        note,
        cfg.python_rule,
        rules.as_deref(),
    );
    if !cfg.mcp_servers.is_empty() {
        system.push_str(&crate::mcp::prompt(&cfg.mcp_servers));
    }
    if !cfg.folders.is_empty() {
        system.push_str(&crate::folders::prompt(&cfg.folders));
    }
    if cfg.notes {
        system.push_str(crate::memory::PROMPT);
    }
    Ok((system, rules.map(|rules| rules.len())))
}

/// The name of a run's private folder starts so, by its process.
fn run_name(pid: u32) -> String {
    // Short: programs put Unix sockets in its `tmp`, whose paths hold 103 bytes on macOS.
    format!("obash-{pid}-")
}

/// Removes the private folder of the run `pid`, killed before it could.
pub fn forget_run(pid: u32) {
    let name = run_name(pid);
    for entry in std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.file_name().to_string_lossy().starts_with(&name) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// One turn: how it ended, and its summary.
pub fn run(
    cfg: &Config,
    backend: &mut dyn Backend,
    credential: &str,
) -> Result<(String, Value), String> {
    // Before a file, a sandbox or an engine: the daemon said yes for its own command line, and a
    // run by hand was asked nothing yet.
    cfg.org.check_run(cfg)?;
    let mut journaled = false;
    let ended = match attempt(cfg, backend, credential, &mut journaled) {
        // The Stop cut what prepares the engine (the sandbox's check, a file read there): nothing
        // is broken.
        Err(error) if cfg.stopping() => {
            eprintln!("stopped before the engine started: {error}");
            stopped(cfg, journaled)
        }
        ended => ended,
    };
    cfg.org.run_ended(ended.is_ok());
    ended
}

/// The end of a run that the Stop cut before its engine started.
fn stopped(cfg: &Config, journaled: bool) -> Result<(String, Value), String> {
    let mut options = OpenOptions::new();
    match journaled {
        true => options.append(true),
        false => options.write(true).create_new(true),
    };
    let file = crate::os::private(&mut options)
        .open(&cfg.journal)
        .map_err(|e| format!("cannot write journal {}: {e}", cfg.journal.display()))?;
    let mut journal = Journal {
        out: BufWriter::new(file),
        redactor: Redactor::new(&[]),
        turn: 0,
        proxy_denied: 0,
    };
    let mut summary = json!({"role": "summary", "stop": "stopped", "turns": 0,
        "input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0,
        "tool_calls": 0, "tool_errors": 0});
    journal
        .write(&mut json!({"role": "stop", "turn": 0}))
        .and_then(|()| journal.write(&mut summary))
        .map_err(|e| format!("journal write failed: {e}"))?;
    if let Some(file) = &cfg.stop_file {
        let _ = std::fs::remove_file(file);
    }
    Ok(("stopped".into(), summary))
}

/// `journaled`: set once the journal of this run exists.
fn attempt(
    cfg: &Config,
    backend: &mut dyn Backend,
    credential: &str,
    journaled: &mut bool,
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
        "{}{:x}",
        run_name(std::process::id()),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos())
    )));
    crate::os::private_dir(&mut std::fs::DirBuilder::new())
        .create(&run_dir.0)
        .map_err(|e| format!("cannot create {}: {e}", run_dir.0.display()))?;
    let socket = run_dir.0.join("proxy.sock");
    // Empty until the journal exists: the proxy forwards nothing before.
    let events: proxy::Events = Arc::new(Mutex::new(None));
    // Docker has the account's rights: it would write in an additional folder without its card.
    let hosted = cfg.org.host_commands();
    let docker = (hosted && cfg.sandbox.isolated() && cfg.folders.is_empty()).then(|| {
        let approval = cfg.approval_socket.as_deref();
        let unattended = cfg.unattended;
        crate::docker::Docker::find(
            &cfg.workdir,
            &run_dir.0,
            cfg.read_only,
            unattended,
            approval,
        )
    });
    let docker = docker.flatten().map(Arc::new);
    let token = credential;
    let (credential, approvals) = proxy::start(
        &socket,
        Arc::clone(&cfg.policy),
        Arc::clone(&events),
        cfg.approval_socket.clone(),
        cfg.mcp_socket.clone(),
        docker.clone(),
        Arc::clone(&cfg.org),
    )
    .map_err(|e| format!("proxy: {e}"))?;
    secrets.push(&credential);
    let (w, s) = (&cfg.workdir, &cfg.skills_dir);
    let mut sandbox = Sandbox::new(
        cfg.sandbox.clone(),
        w,
        s,
        &socket,
        &credential,
        &cfg.policy,
        cfg.created.as_deref(),
    )
    .map_err(|e| format!("sandbox: {e}"))?;
    sandbox.read_only = cfg.read_only;
    // Plan writes nothing, the caches neither: its commands get none.
    let cache = cfg.package_cache.as_ref();
    if let Some(cache) = cache.filter(|_| cfg.sandbox.isolated() && !cfg.read_only) {
        let made = crate::os::private_dir(std::fs::DirBuilder::new().recursive(true))
            .create(cache)
            .and_then(|()| cache.canonicalize())
            .map_err(|e| format!("--cache {}: {e}", cache.display()))?;
        // Where `main` checked it (`resolved`), not where a link changed since leads.
        if made != *cache {
            return Err(format!(
                "--cache {}: it moved to {}",
                cache.display(),
                made.display()
            ));
        }
        sandbox.cache = Some(made);
    }
    sandbox.loopback = cfg
        .taken_ports
        .clone()
        .map_or_else(sandbox::taken_ports, Ok);
    sandbox.copies = cfg.copies.clone();
    sandbox.mcp = !cfg.mcp_servers.is_empty();
    sandbox.notes = cfg.notes;
    sandbox.open_folders(&cfg.folders);
    sandbox.docker = docker.is_some();
    // The folder also holds the count of the user's answers (`proxy::WAITED`), which the
    // commands' timers read: there whenever someone can be asked, kept outputs or not.
    let asks = cfg.approval_socket.is_some() || cfg.mcp_socket.is_some();
    let container = matches!(cfg.sandbox, sandbox::Backend::Docker(_));
    let outputs = if (cfg.keep_outputs || asks) && !container {
        let path = run_dir.0.join("outputs");
        std::fs::create_dir(&path).map_err(|e| e.to_string())?;
        sandbox.outputs = Some(path.clone());
        let kept = cfg.keep_outputs.then(|| File::open(path));
        kept.transpose().map_err(|e| e.to_string())?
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
    *journaled = true;
    let journal = Arc::new(Mutex::new(Journal {
        out: BufWriter::new(file),
        redactor: Redactor::new(&secrets),
        turn: 0,
        proxy_denied: 0,
    }));
    let control = cfg.control_socket.as_ref().map(|socket| {
        let control = Arc::new(control::Control::new(Arc::clone(&journal)));
        // The turn works without it: its client is told that nobody answers.
        if let Err(error) = control.listen(socket) {
            eprintln!("warning: this turn takes no message while it works: {error}");
        }
        control
    });
    let shared = Arc::clone(&journal);
    *events.lock().unwrap() = Some(Box::new(move |mut ev: Value| {
        let mut journal = shared.lock().unwrap();
        journal.proxy_denied += (ev["decision"] == "denied") as u32;
        // What became of a card the model reads after its next result, by the host it names
        // (`Harness::tell`): most programs only say that the proxy answered 403.
        ev["turn"] = json!(journal.turn);
        journal.write(&mut ev)
    }));

    let failed = sandbox.loopback.as_ref().err().cloned();
    let (mut system, rules) = system_prompt(cfg, &mut sandbox, failed.as_deref())?;
    // Where bash runs: the host, or the container with docker.
    let (system_name, repository) = sandbox.system_and_repository(&cfg.workdir);
    let environment = context::environment(
        &cfg.workdir,
        &cfg.skills_dir,
        &system_name,
        repository.as_deref(),
        SystemTime::now(),
    );
    let daemon = std::env::var_os(crate::daemon::WATCH_PARENT).is_some();
    let recap = daemon && std::env::var_os(crate::daemon::RECAP).is_some();
    let fresh = daemon && std::env::var_os(crate::daemon::FRESH_CONTEXT).is_some();
    let mut h = Harness {
        cfg,
        redactor: Redactor::new(&secrets),
        totals: Totals::default(),
        run_dir: run_dir.0.clone(),
        engine_dir: run_dir.0.clone(),
        outputs,
        saved_bytes: Arc::default(),
        started,
        meter: cfg.meter.then(Meter::default),
        metered_turn: None,
        environment,
        profile: profile(cfg),
        new_session: false,
        approvals: Some(approvals),
        told: 0,
        first_request: None,
        start_facts: Value::Null,
        sandbox,
        journal,
        stamp: None,
        report: None,
        batches: Arc::default(),
        token: token.to_owned(),
        control,
        hooks: None,
        // Plan writes nothing, a patch neither: the next turn that may tells it.
        left: (cfg.copies.as_ref())
            .filter(|_| !cfg.read_only && !recap && !fresh)
            .and_then(|dir| crate::copies::untold(dir, &cfg.workdir)),
    };
    if daemon {
        h.write(json!({"role":"input", "text": cfg.task}))?;
        if (recap || fresh)
            && (cfg.resume
                || cfg.session.is_none()
                || std::env::var_os(crate::claude::EXPLICIT_RULES).is_none()
                || recap == fresh
                || std::env::var_os(crate::daemon::HANDOFF_FILE).is_some() != recap)
        {
            return Err("Cannot verify the new Bash conversation and its initial context.".into());
        }
        if let Some(path) = std::env::var_os(crate::daemon::HANDOFF_FILE) {
            let handoff = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
            if recap {
                // This revision belongs only in the first user message, not in the stable
                // system prompt or the task that a future handoff could read from disk.
                h.left = Some(h.redactor.apply(&handoff));
            } else {
                system.push_str("\n\n");
                system.push_str(&h.redactor.apply(&handoff));
            }
        }
    }
    // What the hooks of the extensions add to the message: right before it, as with the Kernel.
    if daemon && let Some(path) = std::env::var_os(crate::daemon::HOOKS_FILE) {
        let context = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let context = h.redactor.apply(&context);
        h.left = Some(match h.left.take() {
            Some(left) => format!("{left}\n\n{context}\n"),
            None => format!("{context}\n"),
        });
    }
    if cfg.import.is_some() {
        let left = h.left.take().unwrap_or_default();
        h.left = Some(format!("{}\n\n{left}", crate::import::NOTE));
    }
    // The user's notes: with the message, before anything else that goes with it. The system
    // prompt keeps its cache, and the task written above holds none of them.
    if daemon && let Some(path) = std::env::var_os(crate::daemon::MEMORY_FILE) {
        let notes = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let notes = h.redactor.apply(&notes);
        h.left = Some(match h.left.take() {
            Some(left) => format!("{notes}\n\n{left}"),
            None => format!("{notes}\n"),
        });
    }
    h.start_facts = json!({
        "system_bytes": system.len(),
        "system_fnv1a64": fnv1a64(system.as_bytes()),
        "environment_bytes": h.environment.len(),
    });
    if cfg.sandbox == sandbox::Backend::Seatbelt && !cfg.read_only {
        h.start_facts["loopback"] = match &h.sandbox.loopback {
            Ok(taken) => json!({"taken_ports": taken}),
            Err(why) => json!({"closed": why}),
        };
    }
    if let Some(rules) = rules {
        h.start_facts["rules_bytes"] = json!(rules);
    }
    let stop = match cfg.stopping() {
        true => Ok("stopped".into()),
        false => backend.run(&mut h, &system),
    };
    if let Some(control) = &h.control {
        control.close();
    }
    let Harness {
        mut sandbox,
        journal,
        mut totals,
        meter,
        new_session,
        first_request,
        ..
    } = h;
    let guards = std::mem::take(&mut sandbox.guards);
    // Background processes of the task die with the sandbox, on every exit path.
    drop(sandbox);
    if let Some(docker) = docker {
        docker.settle();
    }
    if let Err(error) = guards.keep(cfg.read_only) {
        eprintln!("warning: the files of this turn will be protected in the next one: {error}");
    }
    let stop = match stop {
        // What an engine says of its end once it was asked to stop is no breakdown.
        Err(error) if cfg.stopping() => {
            eprintln!("stopped: {error}");
            "stopped".into()
        }
        stop => stop?,
    };
    // From here the proxy forwards nothing; every request it let out is already journaled.
    events.lock().unwrap().take();
    totals.proxy_denied = journal.lock().unwrap().proxy_denied;
    totals.settle();
    let mut summary = json!({
            "role": "summary",
            "stop": stop,
            "turns": totals.turns + totals.agent_requests,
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
            agent: None,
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
            taken_ports: None,
            mcp_socket: None,
            mcp_servers: Vec::new(),
            hook_socket: None,
            notes: false,
            folders: Vec::new(),
            control_socket: None,
            admitted: false,
            copies: None,
            sounds: Vec::new(),
            project: None,
            created: None,
            package_cache: None,
            user_rules: false,
            unattended: false,
            attended: false,
            policy: Arc::default(),
            connection: crate::org_policy::Connection::Account,
            org: Arc::default(),
            session: None,
            resume: false,
            import: None,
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
            subagents: false,
            delegates: Vec::new(),
            web_search: false,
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
            &Default::default(),
            None,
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
    #[cfg(unix)]
    #[ignore = "set ORCHARNESS_MASK_HOST=1 with the login environment of the real account"]
    fn real_directory_listing_hides_the_local_owner() {
        use std::process::Command;

        assert_eq!(std::env::var("ORCHARNESS_MASK_HOST").as_deref(), Ok("1"));
        let id = Command::new("id").arg("-un").output().unwrap();
        assert!(id.status.success());
        let login = std::str::from_utf8(&id.stdout).unwrap().trim();
        assert!(!login.is_empty());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "pass\n").unwrap();
        let ls = Command::new("ls")
            .current_dir(dir.path())
            .args(["-l", "app.py"])
            .output()
            .unwrap();
        assert!(ls.status.success());
        let listing = std::str::from_utf8(&ls.stdout).unwrap();
        assert!(listing.contains(login));
        let clean = Redactor::new(&[]).apply(listing);
        assert!(clean.contains("app.py") && !clean.contains(login));
    }

    #[test]
    fn local_identity_is_masked_in_opted_in_tool_results() {
        // Keep the runner's identity and environment out of the test data.
        if std::env::var("USER").as_deref() != Ok("noya")
            || std::env::var("ORCHARNESS_MASK_HOST").as_deref() != Ok("1")
        {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env("USER", "noya")
                .env("LOGNAME", "noya")
                .env("HOME", "/home/noya")
                .env("EMAIL", "test@example.invalid")
                .env("ORCHARNESS_MASK_HOST", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let line = "-rw-r--r-- 1 noya staff 40 app.py\n/home/noya test@example.invalid";
        let redactor = Redactor::new(&["fixture-value"]);
        let safe = redactor.apply(line);
        assert!(safe.contains("app.py") && !safe.contains("noya"));
        assert!(!safe.contains("/home") && !safe.contains("@example"));
        let mut pending = String::new();
        let mut first = redactor.stream(&mut pending, "1 no", false);
        first.push_str(&redactor.stream(&mut pending, "ya staff fixture-value", true));
        assert_eq!(first, "1 [REDACTED] staff [REDACTED]");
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

    /// The notice's own commands, as the model runs them: stopped, the command says so.
    #[test]
    fn a_background_command_stopped_as_its_notice_says_reads_stopped() {
        let input = json!({"command": "echo up; sleep 30", "description": "d", "async_after": 1});
        let mut sb = none_sandbox();
        let run = |sb: &mut Sandbox, command: &str| {
            let input = json!({"command": command, "description": "d"});
            run_tool(&cfg(true), sb, &input, &Redactor(vec![]), 1024).0
        };
        let (out, _, _, _) = run_tool(&cfg(true), &mut sb, &input, &Redactor(vec![]), 1024);
        let quoted = |after: &str| {
            let rest = &out[out.find(after).unwrap() + after.len()..];
            rest[..rest.find('`').unwrap()].to_owned()
        };
        let (read, stop) = (quoted("Read it with `"), quoted("stop it with `"));
        assert!(run(&mut sb, &read).starts_with("[still running]\nup\n"));
        run(&mut sb, &stop);
        let end = Instant::now() + Duration::from_secs(3);
        let mut said = run(&mut sb, &read);
        while !said.starts_with("[stopped by a signal]\nup\n") && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
            said = run(&mut sb, &read);
        }
        assert!(said.starts_with("[stopped by a signal]\nup\n"), "{said}");
    }

    #[test]
    fn a_command_past_async_after_goes_on_in_the_background() {
        let input = json!({"command": "echo start; sleep 3; echo fin", "description": "d", "async_after": 1});
        let (mut sb, start) = (none_sandbox(), Instant::now());
        let (out, is_error, rec, kept) =
            run_tool(&cfg(true), &mut sb, &input, &Redactor(vec![]), 1024);
        assert!(start.elapsed() < Duration::from_secs(3) && !is_error && kept.is_none());
        let log = rec["log"].as_str().unwrap();
        let (status, quoted) = (
            sandbox::quote(&format!("{log}.status")),
            sandbox::quote(log),
        );
        let hint = format!(
            "Read it with `cat {status}; tail -c 4000 {quoted}`, stop it with `kill -- -{}`]",
            rec["pid"]
        );
        assert!(out.starts_with("start\n") && out.ends_with(&hint), "{out}");
        assert_eq!(rec["backgrounded"], true);
        std::thread::sleep(Duration::from_secs(3));
        let text = std::fs::read_to_string(log).unwrap();
        assert!(text.ends_with("fin\n"), "{text}");
        let status = std::fs::read_to_string(format!("{log}.status")).unwrap();
        assert_eq!(status, "[exit code: 0]\n");
        drop(sb);
        assert!(
            !std::path::Path::new(log).exists()
                && !std::path::Path::new(&format!("{log}.status")).exists(),
            "log kept after the task"
        );
    }
}
