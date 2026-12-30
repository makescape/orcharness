//! Default backend (PRD 05): the official `claude -p` CLI, which keeps the
//! Claude login (OAuth) to itself; orcharness-bash only drives it over stream-json.
//! No native tool (`--tools ""`), no settings, plugins, hooks, skills nor
//! slash commands of Claude Code. The model sees `bash` and, unless
//! `--no-view-media`, `view_media`, served by
//! orcharness-bash as an MCP server of type `sdk` on the same stdio: Claude Code
//! relays each MCP message as a `control_request` (`mcp_message`), and each
//! `tools/call` runs through `Harness::bash` or `Harness::view_media`.
//! Closed by default: the session stops unless `system/init` lists exactly
//! these tools, and a success without that check is `tool_check`; any
//! other permission or control request is refused.
//! A `claude` that cannot start, stays silent too long, or ends on a failure
//! of its login, the API or the network ends the run as `claude_error`,
//! journaled: the bench tells it from a failure of the model (`model_error`,
//! an output limit for instance), which stays a judged trial.
//! A message for the turn that runs (`agent::control`) is one more `user` line, with the fields
//! the Agent SDK writes there: Claude Code reads it after the call at work, or answers it in a
//! turn of its own right after this one, which the run then takes for the same.

use crate::agent::children::{self, Children};
use crate::agent::control::Control;
use crate::agent::{Backend, Config, Harness, Redactor};
use crate::sandbox;
use orcharness_rpc::session::SteerStatus;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A `claude setup-token` token, passed to `claude` only.
pub const TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const SERVER: &str = "lean";
const TOOL: &str = "mcp__lean__bash";
const MEDIA_TOOL: &str = "mcp__lean__view_media";
const DELEGATE_TOOL: &str = "mcp__lean__delegate";
/// Claude Code's own: `system/init` still lists the first by its former name, `Task`.
const AGENT: &str = "Agent";
/// Our `PreToolUse` hook on it, answered as it is read ([`isolated`]).
const AGENT_HOOK: &str = "agent-isolation";
/// How a sub-agent hands its report over since Claude Code 2.1.357: its notification then only says
/// that the report went elsewhere.
const HANDBACK: &str = "SubagentHandback";
const WEB_SEARCH: &str = "WebSearch";
/// The only host variables `claude` gets (plus `DISABLE_AUTOUPDATER` and the
/// settings below): an inherited `CLAUDE*` or `ANTHROPIC*` never reaches it.
/// On macOS `USER` too: Claude Code finds its keychain login under that account.
#[cfg(not(target_os = "macos"))]
const ENV_ALLOWLIST: &[&str] = &["PATH", "HOME", "LANG", "TERM", "TMPDIR"];
#[cfg(target_os = "macos")]
const ENV_ALLOWLIST: &[&str] = &["PATH", "HOME", "LANG", "TERM", "TMPDIR", "USER"];
/// After an interrupt, how long Claude Code gets to end its turn.
const INTERRUPT_GRACE: Duration = Duration::from_secs(30);
/// How long the result of a sub-agent's command that the Stop cut waits for that interrupt.
const STOP_READ: Duration = Duration::from_secs(5);
/// Time without progress that ends the session: until `system/init`, then
/// between two messages (stream events included: a long thinking block may
/// send none for minutes); a `keep_alive` is no progress. `ORCHARNESS_BASH_CLAUDE_STALL_S` sets both (tests).
const INIT_STALL: Duration = Duration::from_secs(120);
const TURN_STALL: Duration = Duration::from_secs(1800);
const STDERR_TAIL: usize = 4096;

pub struct Claude {
    /// Empty: the host's login (`claude auth login`), read by Claude Code alone.
    pub token: String,
}

/// How the reason of a turn that Claude Code did not even begin starts.
pub(crate) const NOT_STARTED: &str = "Claude Code did not start. ";
/// Where the administrator of a machine puts Claude Code's own managed MCP servers, by its
/// documentation.
const MANAGED_MCP: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/ClaudeCode/managed-mcp.json"
} else {
    "/etc/claude-code/managed-mcp.json"
};

/// Why Claude Code quit before it began, when its administrator's own MCP `file` explains it:
/// with that file, it exits as soon as it is given `--strict-mcp-config`, as every turn here is
/// ([managed MCP](https://code.claude.com/docs/en/managed-mcp)). Its own words name no file.
fn managed_mcp(stderr: &str, file: &Path) -> Option<String> {
    (stderr.contains("enterprise MCP config") || file.exists()).then(|| {
        format!(
            "{NOT_STARTED}{} is on this machine: with that file, Claude Code refuses the MCP \
             options orcharness starts it with, and quits. Only your administrator can remove it; \
             the `mcp` key of the organization's rules replaces it for orcharness.",
            file.display()
        )
    })
}

/// How Claude Code says it is paid, in its answer to `initialize`, before it has a message.
/// Signed out, it is on its account as far as the rules go: it says so itself, and asks nothing.
fn connection(account: &Value) -> crate::org_policy::Connection {
    use crate::org_policy::Connection;
    let said = |field: &str| {
        let value = account[field].as_str().filter(|value| !value.is_empty());
        value.filter(|value| *value != "none")
    };
    match said("apiProvider") {
        _ if !account.is_object() => Connection::Other,
        Some(provider) if provider != "firstParty" => Connection::Other,
        _ if said("apiKeySource").is_some() => Connection::Api,
        _ => Connection::Account,
    }
}

/// The system prompt goes in a file: AGENTS.md and the skills index may
/// exceed what one argument can hold (128 KiB on Linux).
/// `session`: a kept session (`--session-id`), or with `true` its resume (`--resume`); `None`:
/// `--no-session-persistence` (PRD 05). `judged`: Claude Code's `auto` mode judges each `bash`
/// call, as the Kernel's bridge has it judge `run_code` (`classified`).
pub fn args(
    model: &str,
    system_file: &Path,
    max_turns: Option<u32>,
    effort: Option<&str>,
    session: Option<(&str, bool)>,
    view_media: bool,
    judged: bool,
) -> Vec<String> {
    let mcp = json!({"mcpServers": {SERVER: {"type": "sdk", "name": SERVER}}});
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        // `message_start` opens a request as soon as the model gets it: a run
        // killed before its first block keeps its input and cache tokens.
        "--include-partial-messages",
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
    // An allowed tool skips the classifier: `bash` is not one when it judges.
    let unjudged = allowed(view_media)
        .into_iter()
        .filter(|tool| !judged || *tool != TOOL);
    let unjudged = unjudged.collect::<Vec<_>>().join(",");
    if !unjudged.is_empty() {
        args.extend(["--allowedTools".to_string(), unjudged]);
    }
    for a in [
        "--setting-sources=",
        "--safe-mode",
        "--no-chrome",
        "--permission-mode",
        if judged { "auto" } else { "default" },
        "--permission-prompt-tool",
        "stdio",
        "--system-prompt-file",
        system_file.to_string_lossy().as_ref(),
        "--model",
        model,
    ] {
        args.push(a.to_string());
    }
    // Claude Code stops before the request past it: no extra request billed.
    if let Some(max) = max_turns {
        args.extend(["--max-turns".to_string(), max.to_string()]);
    }
    if let Some((id, resume)) = session {
        let flag = if resume { "--resume" } else { "--session-id" };
        // In place of --no-session-persistence (index 7 of the fixed flags).
        args.splice(7..8, [flag, id].map(String::from));
        // Without it the thinking blocks come empty, and with them what the model says between
        // two commands (`Told`). It changes what is shown, not what is thought nor billed.
        args.extend(["--thinking-display", "summarized"].map(String::from));
    }
    if let Some(level) = effort {
        args.extend(["--effort".to_string(), level.to_string()]);
    }
    args
}

/// What the model tells between two commands, for a session's thread: `said`, what it writes to
/// the user before a command, and `reasoning`. The turn's last text is its answer, not one of
/// them. Claude 5.1 and later write the first in a second thinking block of their response (as
/// the Kernel's engine reads it, `thinking_update`, and T3 Code).
#[derive(Default)]
struct Told {
    /// The response being read.
    response: String,
    text: String,
    /// The last thinking block, and whether it directly follows another one.
    thinking: Option<(String, bool)>,
}

impl Told {
    /// The rows that `block` of `response`, by `model`, settles.
    fn block(&mut self, response: &str, model: &str, block: &Value) -> Vec<Value> {
        let mut rows = Vec::new();
        if self.response != response {
            rows.extend(self.settle(false));
            self.text.clear();
            self.response = response.into();
        }
        match block["type"].as_str() {
            Some("thinking") => {
                let follows = self.thinking.is_some() && updates_as_thinking(model);
                rows.extend(self.settle(false));
                let text = block["thinking"].as_str().unwrap_or_default();
                self.thinking = Some((text.into(), follows));
            }
            Some("text") => {
                rows.extend(self.settle(false));
                self.text
                    .push_str(block["text"].as_str().unwrap_or_default());
            }
            Some("tool_use") => {
                rows.extend(self.settle(true));
                let text = std::mem::take(&mut self.text);
                if !text.trim().is_empty() {
                    rows.push(json!({"role": "said", "text": text, "message_id": response}));
                }
            }
            _ => {}
        }
        rows
    }

    /// The last thinking block, once what follows it is known.
    fn settle(&mut self, before_command: bool) -> Option<Value> {
        let (text, follows) = self.thinking.take()?;
        let role = if before_command && follows {
            "said"
        } else {
            "reasoning"
        };
        (!text.trim().is_empty()).then(|| json!({"role": role, "text": text}))
    }
}

/// Live previews can interleave by parent and block. Each keeps its own raw suffix until
/// it can be redacted or released, before any part of it is written to the journal.
#[derive(Default)]
struct LiveDeltas {
    responses: std::collections::BTreeMap<Option<String>, String>,
    blocks: Vec<LiveBlock>,
}

struct LiveBlock {
    parent: Option<String>,
    index: Option<u64>,
    role: &'static str,
    response: Option<String>,
    pending: String,
}

impl LiveBlock {
    fn row(&mut self, redactor: &Redactor, text: &str, finished: bool) -> Option<Value> {
        let text = redactor.stream(&mut self.pending, text, finished);
        (!text.is_empty()).then(|| {
            json!({
                "role": self.role, "text": text, "message_id": self.response,
            })
        })
    }
}

impl LiveDeltas {
    fn read(&mut self, redactor: &Redactor, event: &Value, parent: Option<&str>) -> Vec<Value> {
        let index = event["index"].as_u64();
        let parent = parent.map(str::to_owned);
        match event["type"].as_str() {
            Some("message_start" | "message_stop") => {
                let rows = self.drain(redactor, |block| block.parent == parent);
                self.responses.remove(&parent);
                if let Some(id) = event["message"]["id"].as_str() {
                    self.responses.insert(parent, id.to_owned());
                }
                rows
            }
            Some("content_block_stop") => self.drain(redactor, |block| {
                block.parent == parent && block.index == index
            }),
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let (role, text) = match delta["type"].as_str() {
                    Some("text_delta") => ("text_delta", &delta["text"]),
                    Some("thinking_delta") => ("thinking_delta", &delta["thinking"]),
                    _ => return Vec::new(),
                };
                let Some(text) = text.as_str().filter(|text| !text.is_empty()) else {
                    return Vec::new();
                };
                let response = self.responses.get(&parent).cloned();
                let index_in_blocks = self
                    .blocks
                    .iter()
                    .position(|block| {
                        block.parent == parent && block.index == index && block.role == role
                    })
                    .unwrap_or_else(|| {
                        self.blocks.push(LiveBlock {
                            parent,
                            index,
                            role,
                            response,
                            pending: String::new(),
                        });
                        self.blocks.len() - 1
                    });
                self.blocks[index_in_blocks]
                    .row(redactor, text, false)
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn drain(
        &mut self,
        redactor: &Redactor,
        mut ended: impl FnMut(&LiveBlock) -> bool,
    ) -> Vec<Value> {
        let mut rows = Vec::new();
        self.blocks.retain_mut(|block| {
            if ended(block) {
                rows.extend(block.row(redactor, "", true));
                false
            } else {
                true
            }
        });
        rows
    }

    fn finish(&mut self, redactor: &Redactor, told: &mut Told) -> Vec<Value> {
        self.responses.clear();
        let mut rows = self.drain(redactor, |_| true);
        rows.extend(std::mem::take(told).settle(false));
        rows
    }
}

/// Claude 5.1 and later (`claude-opus-5-6`), a date being no minor version.
fn updates_as_thinking(model: &str) -> bool {
    let name = model.split_once("claude-").map_or("", |(_, name)| name);
    let mut parts = name
        .split('-')
        .skip(1)
        .map_while(|part| part.parse::<u32>().ok());
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    major > 5 || (major == 5 && (1..100).contains(&minor))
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
    /// Time to its first frame.
    duration_ms: u64,
    /// When its prompt was sent, and the time to its last usage frame.
    sent: Instant,
    wall_ms: u64,
    /// Usage and details of its last journal line (`Null`: none yet).
    logged: (Value, Value),
}

struct Session {
    child: Child,
    /// Lines for Claude Code, written by a thread of their own: a Claude Code
    /// that stops reading blocks that thread, never the loop and its stall
    /// timer. `None`: stdin closed.
    stdin: Option<Arc<mpsc::Sender<String>>>,
    lines: mpsc::Receiver<Value>,
    /// Lines read while a card waited (`ask_user`), for the loop.
    held: std::collections::VecDeque<Value>,
    /// The questions Claude Code withdrew (`control_cancel_request`), seen while a card waited.
    withdrawn: std::collections::HashSet<String>,
    stderr: Arc<Mutex<Vec<u8>>>,
    next_id: u32,
    /// It has the first message.
    asked: bool,
    /// Set for a session with sub-agents, read even while the session runs a command.
    family: Arc<Mutex<Option<Family>>>,
}

impl Session {
    /// `instead`: what a sub-agent of Claude Code that asks for a copy of its own is told.
    fn spawn(mut cmd: Command, instead: &'static str) -> std::io::Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, lines) = mpsc::channel();
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let family = Arc::new(Mutex::new(None::<Family>));
        let known = Arc::clone(&family);
        let mut pipe = child.stdin.take().expect("piped stdin");
        let (stdin, queue) = mpsc::channel::<String>();
        let stdin = Arc::new(stdin);
        // Held by the session alone: it closes Claude Code's input.
        let asked = Arc::downgrade(&stdin);
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let Ok(mut v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                // At once, even while the session runs a command: Claude Code waits for it.
                if v["request"]["callback_id"] == AGENT_HOOK
                    && let Some(stdin) = asked.upgrade()
                {
                    let answer = json!({"type": "control_response", "response": {
                        "subtype": "success", "request_id": v["request_id"],
                        "response": isolated(&v["request"]["input"], instead)}});
                    let _ = stdin.send(answer.to_string());
                }
                if known.lock().unwrap().as_mut().is_some_and(|f| f.take(&v)) {
                    // Only that the session goes on.
                    v = json!({"type": "user"});
                }
                if tx.send(v).is_err() {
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
        // Ends, closing the pipe, once the session drops its sender or a
        // write fails (Claude Code gone, or killed by `Drop`).
        std::thread::spawn(move || {
            for line in queue {
                if writeln!(pipe, "{line}").and_then(|_| pipe.flush()).is_err() {
                    break;
                }
            }
        });
        Ok(Session {
            child,
            stdin: Some(stdin),
            lines,
            held: Default::default(),
            withdrawn: Default::default(),
            stderr,
            next_id: 0,
            asked: false,
            family,
        })
    }

    /// Never blocks. A failed write means Claude Code is gone: the read loop
    /// sees it end.
    fn send(&mut self, message: &Value) {
        if let Some(stdin) = &self.stdin
            && stdin.send(message.to_string()).is_err()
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
    /// Closes stdin, gives Claude Code a moment to exit, then kills it: at once when it was asked
    /// nothing, and has nothing to keep.
    fn drop(&mut self) {
        self.stdin = None;
        let deadline = Instant::now() + Duration::from_secs(if self.asked { 5 } else { 0 });
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Its whole group, what it started included (`Claude::command`).
        crate::os::kill_group(self.child.id());
        let _ = self.child.wait();
    }
}

/// Whether Claude Code's `auto` mode judges the commands (D3'): in Auto, where T3 Code has it
/// judge its own Bash, for a client that says a person answers the cards (`--attended`). Docker
/// and a public HTTPS host then need no card of ours; other engines, and clients that say
/// nothing, keep it.
pub fn classified(cfg: &Config) -> bool {
    cfg.approval_socket.is_some() && !cfg.read_only && cfg.attended && !cfg.unattended
}

/// Asks the user through the daemon's card when Claude Code's auto mode asks before a command
/// (its classifier paused, or wants a human). `left`: the turn is stopped.
fn ask_user(h: &Harness, request: &Value, left: &mut dyn FnMut() -> bool) -> Value {
    let input = &request["input"];
    let command = input["command"].as_str().or(input["code"].as_str());
    let reason = request["decision_reason"]
        .as_str()
        .or(request["title"].as_str())
        .unwrap_or("Claude Code's auto mode asks before this command.");
    let answered = match (&h.cfg.approval_socket, command) {
        (Some(socket), Some(command)) => {
            let question = json!({"command": command, "folder": h.cfg.workdir, "reason": reason});
            // No command of this call runs yet: its wait is counted for none.
            let waits = crate::proxy::Waits::new(h.run_dir.join(".asked"));
            let settled = crate::proxy::Settled::default();
            crate::proxy::ask(socket, &settled, &question, &waits, left, command).unwrap_or_else(
                |error| match error.kind() {
                    // Too long for a card: said as a refusal, with the way around it.
                    std::io::ErrorKind::InvalidInput => {
                        (crate::proxy::Decision::Deny, Some(error.to_string()))
                    }
                    _ => (crate::proxy::Decision::Unanswered, None),
                },
            )
        }
        _ => (crate::proxy::Decision::Unanswered, None),
    };
    let refused = |message: &str| json!({"behavior": "deny", "message": message, "toolUseID": request["tool_use_id"]});
    match answered {
        (crate::proxy::Decision::Allow | crate::proxy::Decision::AllowTurn, _) => {
            json!({"behavior": "allow", "updatedInput": input, "toolUseID": request["tool_use_id"]})
        }
        (crate::proxy::Decision::Deny, Some(note)) => refused(&format!("Refused: {note}")),
        (crate::proxy::Decision::Deny, None) => refused("The user refused this command."),
        (crate::proxy::Decision::Unanswered, _) => refused(
            "Nobody answered the approval card for this command: it did not run. Ask again \
             later, or continue without it.",
        ),
    }
}

/// The answer to the hook on Claude Code's `Agent`: none of its sub-agents makes a copy of its own,
/// a worktree and a branch in the user's repository, nor works on another machine. The others start.
fn isolated(input: &Value, instead: &str) -> Value {
    if input["tool_input"]["isolation"].is_null() {
        return json!({});
    }
    json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny",
        "permissionDecisionReason": instead}})
}

/// What the model reads then ([`isolated`]).
fn instead(cfg: &Config) -> &'static str {
    match cfg.delegates.iter().any(|engine| engine.has_agents_in(cfg)) {
        true => {
            "This harness makes the copies itself, out of the project: for a sub-agent that writes \
             in one, call `delegate` with your own engine, `claude`, and `worktree: true`. For one \
             that works in this directory, call this tool again without `isolation`."
        }
        false => {
            "No copy of the repository can be made here. Call this tool again without `isolation`: \
             the sub-agent works in this same directory."
        }
    }
}

/// Claude Code's own tools the run offers besides ours (`--subagents`, `--web-search`).
fn native(cfg: &Config) -> Vec<&'static str> {
    let offered = [(cfg.subagents, AGENT), (cfg.web_search, WEB_SEARCH)];
    offered
        .into_iter()
        .filter_map(|(on, tool)| on.then_some(tool))
        .collect()
}

/// Our tools: those of `allowed`, and `delegate` (`--delegate`).
fn ours(cfg: &Config) -> Vec<&'static str> {
    let mut tools = allowed(cfg.view_media);
    tools.extend((!cfg.delegates.is_empty()).then_some(DELEGATE_TOOL));
    tools
}

/// `args`, with `native` among the tools: offered, and never asked about, nor is `delegate`,
/// whose commands ask for themselves.
fn offer(args: &mut Vec<String>, native: &[&str], delegate: bool) {
    let list = [native, if delegate { &[DELEGATE_TOOL] } else { &[] }].concat();
    if list.is_empty() {
        return;
    }
    let list = list.join(",");
    if let Some(at) = args.iter().position(|arg| arg == "--tools") {
        args[at + 1] = native.join(",");
    }
    match args.iter().position(|arg| arg == "--allowedTools") {
        Some(at) => args[at + 1].push_str(&format!(",{list}")),
        None => args.extend(["--allowedTools".to_string(), list]),
    }
}

/// The sub-agents of a session, read from Claude Code's lines.
struct Family {
    children: Children,
    /// The `bash` calls of the children, by the id of their `tool_use`.
    calls: std::collections::HashMap<String, String>,
    /// A child's last text: a word of its work if a tool follows, its report otherwise.
    texts: std::collections::HashMap<String, String>,
    /// The message each child is receiving: its id and model.
    writing: std::collections::HashMap<String, (String, Value)>,
    /// The report each child handed over ([`HANDBACK`]), until it is told as ended.
    handed: std::collections::HashMap<String, String>,
}

impl Family {
    /// What a request of `child` used so far, as Claude Code tells it: on the message, then at
    /// its end. Kept as it comes, for a run that ends without its `result`.
    fn spent(&mut self, child: &str, message: &Value) {
        if let Some(id) = message["id"].as_str() {
            let now = (id.to_owned(), message["model"].clone());
            self.writing.insert(child.to_owned(), now);
        }
        if let Some((id, model)) = self.writing.get(child)
            && message["usage"].is_object()
        {
            self.children
                .request(child, Some(id), model, &message["usage"]);
        }
    }

    /// `true`: the line is a sub-agent's, dealt with here. A child is known by the `tool_use`
    /// that started it, which its lines name as their parent.
    fn take(&mut self, msg: &Value) -> bool {
        let of = |key: &str| msg[key].as_str().unwrap_or_default();
        let parent = of("parent_tool_use_id").to_owned();
        match (of("type"), of("subtype")) {
            ("system", "task_started") if msg["task_type"] == "local_agent" => {
                let (key, title) = (of("tool_use_id"), of("description"));
                self.children.start(key, title, &Value::Null, &Value::Null);
                false
            }
            ("system", "task_notification") => {
                let handed = self.handed.remove(of("tool_use_id"));
                let done = msg["status"] == "completed";
                let summary = (handed.as_deref().filter(|_| done))
                    .or(Some(of("summary")).filter(|text| !text.is_empty()));
                // Stopped, its summary is only its title: that is no report.
                let said = match done || msg["status"] == "failed" {
                    true => summary,
                    false => {
                        self.children.cut(of("tool_use_id"));
                        Some(children::CUT_SHORT)
                    }
                };
                self.children.finish(of("tool_use_id"), done, said);
                false
            }
            ("assistant", _) => {
                let child = self.children.has(&parent);
                for block in msg["message"]["content"].as_array().into_iter().flatten() {
                    self.block(child.then_some(&parent), block);
                }
                if child {
                    self.spent(&parent, &msg["message"]);
                }
                child
            }
            ("stream_event", _) if self.children.has(&parent) => {
                let event = &msg["event"];
                match event["type"].as_str() {
                    Some("message_start") => self.spent(&parent, &event["message"]),
                    Some("message_delta") => self.spent(&parent, &json!({"usage": event["usage"]})),
                    _ => {}
                }
                true
            }
            ("user", _) => self.children.has(&parent),
            // Its `modelUsage` holds the children's requests (`reconcile`).
            ("result", _) => {
                self.children.counted();
                false
            }
            ("control_request", _) => {
                let call = &msg["request"]["message"];
                let id = &call["params"]["_meta"]["claudecode/toolUseId"];
                let child = id.as_str().and_then(|id| self.calls.remove(id));
                let Some(child) = child.filter(|_| call["method"] == "tools/call") else {
                    return false;
                };
                self.children.call(&child, msg.clone());
                true
            }
            _ => false,
        }
    }

    /// A block of `child`, or of the session itself.
    fn block(&mut self, child: Option<&String>, block: &Value) {
        let (name, id) = (&block["name"], block["id"].as_str().unwrap_or_default());
        match (block["type"].as_str(), child) {
            // Its next sub-agent belongs to another batch.
            (Some("text"), None) => self.children.seal(),
            (Some("tool_use"), None) if name != AGENT => self.children.seal(),
            (Some("text"), Some(child)) => {
                let text = block["text"].as_str().unwrap_or_default();
                self.children.said(child, text, true);
                self.texts.insert(child.clone(), text.to_owned());
            }
            (Some("tool_use"), Some(child)) => {
                if let Some(text) = self.texts.remove(child) {
                    self.children.said(child, &text, false);
                }
                // `delegate` too: its lane refuses it.
                if name == TOOL || name == MEDIA_TOOL || name == DELEGATE_TOOL {
                    self.calls.insert(id.to_owned(), child.clone());
                } else if name == WEB_SEARCH {
                    let query = block["input"]["query"].as_str().unwrap_or_default();
                    self.children.searched(child, &block["id"], query);
                } else if name == HANDBACK
                    && let Some(report) = block["input"]["message"].as_str()
                    && !report.trim().is_empty()
                {
                    self.handed.insert(child.clone(), report.to_owned());
                }
            }
            _ => {}
        }
    }
}

/// One call of our tools: its content and whether it is an error; `None`: `--max-tool-calls`.
fn call(
    h: &mut Harness,
    name: &str,
    input: &Value,
    refuse: Option<&str>,
) -> Result<Option<(Value, bool)>, String> {
    if name == "delegate" {
        let (text, is_error) = match refuse {
            Some(why) => (format!("error: {why}"), true),
            None => h.delegate(input)?,
        };
        return Ok(Some((json!([{"type": "text", "text": text}]), is_error)));
    }
    if name != "view_media" || refuse.is_some() {
        let ran = h.bash(input, refuse)?;
        return Ok(ran.map(|(text, e)| (json!([{"type": "text", "text": text}]), e)));
    }
    Ok(h.view_media(input)?.map(|viewed| match viewed {
        Ok(image) => (
            json!([{"type": "image", "data": image.data, "mimeType": image.media_type}]),
            false,
        ),
        Err(e) => (
            json!([{"type": "text", "text": format!("error: {e}")}]),
            true,
        ),
    }))
}

/// The arguments of a `tools/call`, which Claude Code may send as text.
fn arguments(call: &Value) -> Value {
    match &call["params"]["arguments"] {
        Value::String(raw) => serde_json::from_str(raw).unwrap_or(Value::Null),
        input => input.clone(),
    }
}

/// A message for the turn that runs: read before the next request (`next`), and as written, with
/// no command nor `@file` of Claude Code's looked for in it (`client_composed`).
fn during(id: &str, text: &str) -> Value {
    json!({"type": "user", "session_id": "", "parent_tool_use_id": null, "uuid": id,
        "priority": "next", "client_composed": true,
        "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
}

/// Whether a `result` counts the message `id` among those its turn read.
fn names(result: &Value, id: &str) -> bool {
    let ids = result["user_message_uuids"].as_array();
    match ids.filter(|ids| !ids.is_empty()) {
        Some(ids) => ids.iter().any(|known| known == id),
        None => result["user_message_uuid"] == id,
    }
}

/// Drops the way to Claude Code's input before its process is asked to end: held, it would keep
/// that input open.
struct Closing(Option<Arc<Control>>);

impl Drop for Closing {
    fn drop(&mut self) {
        if let Some(control) = &self.0 {
            control.close();
        }
    }
}

/// The tools `system/init` must list, and the only ones allowed.
fn allowed(view_media: bool) -> Vec<&'static str> {
    if view_media {
        vec![TOOL, MEDIA_TOOL]
    } else {
        vec![TOOL]
    }
}

/// `tools` lists exactly `expected`, in any order.
fn same_tools(tools: &Value, expected: &[&str]) -> bool {
    let mut listed: Vec<&str> = tools
        .as_array()
        .map_or(vec![], |t| t.iter().filter_map(Value::as_str).collect());
    listed.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    tools.as_array().is_some_and(|t| t.len() == listed.len()) && listed == expected
}

fn tool_result(rpc_id: &Value, text: &str, is_error: bool) -> Value {
    tool_content(rpc_id, json!([{"type": "text", "text": text}]), is_error)
}

fn tool_content(rpc_id: &Value, content: Value, is_error: bool) -> Value {
    json!({"jsonrpc": "2.0", "id": rpc_id, "result": {"content": content, "isError": is_error}})
}

/// JSON-RPC answer of the `lean` server to everything but `tools/call`.
fn mcp_answer(cfg: &Config, message: &Value) -> Value {
    let id = message.get("id").cloned();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
        }),
        "tools/list" => json!({"tools": crate::tools::definitions(cfg)}),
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

/// `$ORCHARNESS_BASH_CLAUDE`, else `claude` in the PATH, made absolute from the
/// harness's own directory: `claude` starts in the workdir, where a relative
/// path (or a relative PATH entry) would name another program, given the token.
pub(crate) fn program() -> std::io::Result<PathBuf> {
    let name = PathBuf::from(std::env::var_os("ORCHARNESS_BASH_CLAUDE").unwrap_or("claude".into()));
    if name.to_string_lossy().contains('/') {
        return std::path::absolute(&name);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let executable = |p: &PathBuf| p.metadata().is_ok_and(|m| crate::os::is_executable(&m));
    match std::env::split_paths(&path)
        .map(|dir| dir.join(&name))
        .find(executable)
    {
        Some(found) => std::path::absolute(found),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found in PATH", name.display()),
        )),
    }
}

/// The daemon enables this only on a new session whose transcript it can edit safely.
pub(crate) const EXPLICIT_RULES: &str = "ORCHARNESS_BASH_EXPLICIT_RULES";
pub(crate) const HISTORY_POLICY: &str = "explicit-rules-v1";

fn protected_session() -> bool {
    std::env::var_os(crate::daemon::WATCH_PARENT).is_some()
        && std::env::var_os(EXPLICIT_RULES).is_some()
}

/// Keep the same sources of context as the Claude bridge. Bash already supplies the
/// user's and project's explicit instructions through its rules module. Native notes
/// generated by the CLI could otherwise survive the replacement of a conversation.
pub(crate) fn explicit_rules(command: &mut Command) {
    command
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1");
}

/// The same executable and login for a turn or its background title.
pub(crate) fn base_command(account_home: Option<&Path>) -> std::io::Result<Command> {
    let mut cmd = Command::new(program()?);
    cmd.env_clear();
    for key in ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("DISABLE_AUTOUPDATER", "1");
    if let Some(home) = account_home {
        cmd.env("CLAUDE_CONFIG_DIR", home);
    }
    Ok(cmd)
}

impl Claude {
    /// `restarted`: a new session after a refusal (`REFUSAL_RESTARTS`), never the
    /// `--session-id` or `--resume` one, with the requests the run has left.
    fn command(
        &self,
        h: &Harness,
        system_file: &Path,
        restarted: bool,
    ) -> std::io::Result<Command> {
        let cfg = h.cfg;
        let mut cmd = base_command(cfg.account_home.as_deref())?;
        if protected_session() {
            explicit_rules(&mut cmd);
        }
        // A session of its own either way: Stop kills its group, and nothing it
        // signals reaches the runner's terminal, group or session.
        if std::env::var_os(crate::daemon::WATCH_PARENT).is_some() {
            crate::os::detach(&mut cmd);
        } else {
            crate::os::new_session(&mut cmd);
        }
        let session = cfg.session.as_deref().filter(|_| !restarted);
        let mut args = args(
            &cfg.model,
            system_file,
            (cfg.max_turns != crate::agent::NO_LIMIT)
                .then(|| cfg.max_turns.saturating_sub(h.totals.turns)),
            cfg.effort.as_deref(),
            session.map(|id| (id, cfg.resume)),
            cfg.view_media,
            classified(cfg),
        );
        offer(&mut args, &native(cfg), !cfg.delegates.is_empty());
        cmd.args(args);
        if let Some(file) = cfg.import.as_ref().filter(|_| !cfg.resume && !restarted) {
            cmd.args(crate::import::claude_args(file));
        }
        if cfg.subagents {
            // A child lives and reports in its parent's turn, which is this run.
            cmd.env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1");
        }
        if cfg.fast.is_some() {
            // The flag's settings hold without any settings file (`--setting-sources=`).
            cmd.args(["--settings", r#"{"fastMode":true}"#]);
        }
        // Claude Code gives up on a call silent for too long and tells the model that its outcome
        // is unknown (measured with 2.1.356): a sub-agent works for as long as it needs
        // (`delegate`), and a card waits for its user.
        cmd.env("CLAUDE_CODE_SDK_MCP_TOOL_IDLE_TIMEOUT", "86400000");
        // Freehand's loop has no automatic compaction: neither has Claude Code's here
        // (its `DISABLE_AUTO_COMPACT`; one that happens anyway is journaled).
        cmd.env("DISABLE_AUTO_COMPACT", "1");
        // By default a refused answer is not retried on another model: the run
        // stays on `--model`, as orcharness-kernel's Claude engine does by default.
        // `--refusal-fallback`: Claude Code 2.1.336 routes a refusal by its category
        // (bio, cyber, frontier_llm for claude-opus-5-5); any other category, such as
        // `reasoning_extraction`, falls back only with the catch-all route.
        if cfg.refusal_fallback {
            cmd.env("CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL", "1");
        } else {
            cmd.env("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1");
        }
        if !self.token.is_empty() {
            cmd.env(TOKEN_VAR, &self.token);
        }
        if let Some(n) = h.cfg.max_tokens {
            cmd.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", n.to_string());
        }
        if !h.cfg.cache {
            cmd.env("DISABLE_PROMPT_CACHING", "1");
        }
        // 5m writes cost 5 $/M, 1h ones 8 $/M (measured on the subscription, PRD 06).
        cmd.env("CLAUDE_CODE_PROMPT_CACHE_TTL", &h.cfg.cache_ttl);
        // With docker the workdir is a container path: `claude`, which has no
        // tool, starts in the run's private directory instead.
        let cwd = match h.cfg.sandbox {
            sandbox::Backend::Docker(_) => &h.run_dir,
            _ => &h.cfg.workdir,
        };
        cmd.current_dir(cwd);
        Ok(cmd)
    }
}

/// Journal a request as known so far, unless its last line already says it:
/// on each frame that changes its usage, before each of its tool calls (a run
/// killed meanwhile keeps the billed request) and when it is over. A later line of the same
/// `message_id` replaces the earlier one, and the totals count it once.
fn log(h: &mut Harness, r: &mut Request) -> Result<(), String> {
    let created = &r.usage["cache_creation"];
    let mut extra = json!({
        "message_id": r.id,
        "model": r.model,
        "stop_reason": r.stop_reason,
        "duration_ms": r.duration_ms,
        "wall_ms": r.wall_ms,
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
    if r.logged == (r.usage.clone(), extra.clone()) {
        return Ok(());
    }
    let replaces = std::mem::replace(&mut r.logged, (r.usage.clone(), extra.clone())).0;
    h.log_request(r.turn, &r.usage, &replaces, extra)
}

/// Journal the open request and keep it with the finished ones (`done`).
fn flush(
    h: &mut Harness,
    current: &mut Option<Request>,
    done: &mut Vec<Request>,
) -> Result<(), String> {
    if let Some(mut r) = current.take() {
        log(h, &mut r)?;
        done.push(r);
    }
    Ok(())
}

/// `error` of an assistant message that says the login, the account or the
/// service failed, not the model.
const INFRA_ERRORS: &[&str] = &[
    "authentication_failed",
    "billing_error",
    "rate_limit",
    "overloaded",
    "server_error",
];

/// Stop reason of a `result`. A failure is Claude Code's (`claude_error`, out
/// of the comparison) only on a sign of the login, the account, the network
/// or the service: an `error` of `INFRA_ERRORS` on an assistant message, an
/// HTTP 401, 403, 429 or 5xx, or such words in the text. Any other failure is
/// the model's (an output limit, a refusal), judged as such.
fn result_stop(result: &Value, assistant_error: Option<&str>, checked: bool) -> &'static str {
    if result["subtype"] == "success" && result["is_error"] != true {
        return if checked { "end_turn" } else { "tool_check" };
    }
    if result["subtype"] == "error_max_turns" {
        return "max_turns";
    }
    let status = result["api_error_status"].as_u64().unwrap_or(0);
    let text = format!("{} {}", result["result"], result["errors"]);
    let server = text
        .split("API Error: ")
        .skip(1)
        .any(|rest| rest.starts_with('5'));
    let infra = assistant_error.is_some_and(|e| INFRA_ERRORS.contains(&e))
        || matches!(status, 401 | 403 | 429 | 500..=599)
        || server
        || ["Connection error", "/login", "Not logged in"]
            .iter()
            .any(|w| text.contains(w));
    if infra { "claude_error" } else { "model_error" }
}

/// Token kinds: their key in `usage`, then in Claude Code's `modelUsage`.
const KINDS: [(&str, &str); 4] = [
    ("input_tokens", "inputTokens"),
    ("output_tokens", "outputTokens"),
    ("cache_read_input_tokens", "cacheReadInputTokens"),
    ("cache_creation_input_tokens", "cacheCreationInputTokens"),
];

/// The `result` event. Per model, the requests seen are raised to its
/// `modelUsage` when it counts more (frames not seen); with one model, the
/// sum is raised to the `result`'s `usage` too. These totals win when larger,
/// the ones bench/bench_results.py prices; any gap is journaled.
fn reconcile(h: &mut Harness, result: &Value, done: &[Request]) -> Result<(), String> {
    if let Some(meter) = &mut h.meter {
        meter.sdk_result(result);
    }
    let usage = &result["usage"];
    let mut per: std::collections::BTreeMap<String, [u64; 4]> = Default::default();
    for r in done {
        let n = per
            .entry(r.model.as_str().unwrap_or_default().into())
            .or_default();
        for (i, (key, _)) in KINDS.iter().enumerate() {
            n[i] += r.usage[key].as_u64().unwrap_or(0);
        }
    }
    for (model, counted) in result["modelUsage"].as_object().into_iter().flatten() {
        let n = per.entry(model.clone()).or_default();
        for (i, (_, key)) in KINDS.iter().enumerate() {
            n[i] = n[i].max(counted[key].as_u64().unwrap_or(0));
        }
    }
    per.retain(|_, n| n.iter().any(|&x| x > 0));
    let mut sums = [0u64; 4];
    for (i, (key, _)) in KINDS.iter().enumerate() {
        sums[i] = per.values().map(|n| n[i]).sum();
        if per.len() <= 1 {
            sums[i] = sums[i].max(usage[key].as_u64().unwrap_or(0));
        }
    }
    if per.len() == 1
        && let Some(n) = per.values_mut().next()
    {
        *n = sums;
    }
    // The models that answered, with the summary's token fields.
    let fields = [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ];
    h.totals.models = Value::Object(
        per.iter()
            .map(|(model, n)| {
                let tokens = fields.iter().zip(n).map(|(f, v)| (f.to_string(), json!(v)));
                (model.clone(), Value::Object(tokens.collect()))
            })
            .collect(),
    );
    let t = &mut h.totals;
    let seen = [
        &mut t.input_tokens,
        &mut t.output_tokens,
        &mut t.cache_read_tokens,
        &mut t.cache_write_tokens,
    ];
    let mut gaps = serde_json::Map::new();
    for ((key, _), (seen, n)) in KINDS.iter().zip(seen.into_iter().zip(sums)) {
        if n != *seen {
            gaps.insert((*key).into(), json!({"requests": *seen, "result": n}));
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
        "session_id": result["session_id"],
        "usage": usage,
        "model_usage": result["modelUsage"],
        "permission_denials": result["permission_denials"],
        "safety_stops": result["safety_stops"],
        "terminal_reason": result["terminal_reason"],
    }))?;
    if !gaps.is_empty() {
        h.write(json!({"role": "reconcile", "gaps": gaps}))?;
    }
    Ok(())
}

/// New sessions after a refusal no other model takes over (`--refusal-fallback`):
/// that session's context keeps the text that set the refusal off, a new one does
/// not until the model reads it again.
const REFUSAL_RESTARTS: u32 = 2;

/// The first message of a session started again after a refusal.
const RESTART_NOTE: &str = "A previous session on this task ended on a model refusal. Its work is \
already in the working directory: check what is done, then finish the task without redoing it.";

impl Backend for Claude {
    fn run(&mut self, h: &mut Harness, system: &str) -> Result<String, String> {
        // No request at all: Claude Code would still send the task once.
        if h.cfg.max_turns == 0 {
            return Ok("max_turns".into());
        }
        // In the run's private directory, mounted in no sandbox.
        let system_file = h.engine_dir.join("system-prompt.md");
        std::fs::write(&system_file, system)
            .map_err(|e| format!("cannot write {}: {e}", system_file.display()))?;
        let mut then = h.cfg.then.clone();
        let mut restarts = 0;
        loop {
            let stop = self.session(h, &system_file, restarts > 0, &mut then)?;
            if stop != "refusal"
                || !h.cfg.refusal_fallback
                || restarts == REFUSAL_RESTARTS
                || h.totals.turns >= h.cfg.max_turns
            {
                return Ok(stop);
            }
            restarts += 1;
            h.write(
                json!({"role": "restart", "reason": "refusal", "turn": h.totals.turns,
                "restart": restarts}),
            )?;
        }
    }
}

impl Claude {
    /// One Claude Code process and its session; `then` is sent once, by the session
    /// whose turn ends first.
    fn session(
        &mut self,
        h: &mut Harness,
        system_file: &Path,
        restarted: bool,
        then: &mut Option<String>,
    ) -> Result<String, String> {
        // Not the model's failure: the bench reads `claude_error` as infrastructure.
        let mut s = match self
            .command(h, system_file, restarted)
            .and_then(|command| Session::spawn(command, instead(h.cfg)))
        {
            Ok(s) => s,
            Err(e) => {
                h.write(json!({"role": "error", "error": format!("cannot start claude: {e}")}))?;
                return Ok("claude_error".into());
            }
        };
        let _closing = Closing(h.control.clone());
        if !h.cfg.subagents {
            return self.converse(h, &mut s, system_file, restarted, then);
        }
        let (family, stdin) = (Arc::clone(&s.family), s.stdin.clone().map(Mutex::new));
        let set = |children| {
            let (calls, texts, writing, handed) = Default::default();
            *family.lock().unwrap() = Some(Family {
                children,
                calls,
                texts,
                writing,
                handed,
            });
        };
        let take = || family.lock().unwrap().take().map(|family| family.children);
        let answer = |h: &mut Harness, msg: Value| {
            let message = &msg["request"]["message"];
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let ran = call(h, name, &arguments(message), None).ok().flatten();
            let (content, is_error) =
                ran.unwrap_or_else(|| (json!([{"type": "text", "text": "error: not run"}]), true));
            let reply = tool_content(&message["id"], content, is_error);
            // Cut by the Stop: Claude Code reads that first (`unsent`, in `converse`).
            let until = Instant::now() + STOP_READ;
            while h.cfg.stopping() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let line = json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": msg["request_id"], "response": {"mcp_response": reply}}});
            if let Some(stdin) = &stdin {
                let _ = stdin.lock().unwrap().send(line.to_string());
            }
        };
        children::during(h, "claude", set, take, answer, |h| {
            self.converse(h, &mut s, system_file, restarted, then)
        })?
    }

    fn converse(
        &mut self,
        h: &mut Harness,
        s: &mut Session,
        system_file: &Path,
        restarted: bool,
        then: &mut Option<String>,
    ) -> Result<String, String> {
        let stall = std::env::var("ORCHARNESS_BASH_CLAUDE_STALL_S")
            .ok()
            .and_then(|s| s.parse().ok())
            .map(Duration::from_secs);
        let mut init = json!({"subtype": "initialize", "sdkMcpServers": [SERVER]});
        if h.cfg.subagents {
            // `Task`, its name before.
            init["hooks"] = json!({"PreToolUse": [
                {"matcher": "Agent|Task", "hookCallbackIds": [AGENT_HOOK]}]});
        }
        let init_id = s.request(init);
        let (mut checked, mut seen) = (false, Vec::<String>::new());
        // Claude Code's auto mode is on: its classifier judged each command (`classified`).
        let mut judging = false;
        let mut current: Option<Request> = None;
        let mut done: Vec<Request> = Vec::new();
        let mut stop: Option<String> = None;
        let mut interrupted: Option<Instant> = None;
        let mut last_sent = Instant::now();
        let mut progress = Instant::now();
        let mut assistant_error: Option<String> = None;
        let mut told = Told::default();
        let mut live = LiveDeltas::default();
        // The turn's last `rate_limit_info` that refused it.
        let mut rejected: Option<Value> = None;
        // The model of the last request, the last switch and refusal journaled.
        let mut answering: Option<Value> = None;
        let mut switched: Option<(Value, Value)> = None;
        let mut refused: Option<u32> = None;
        let cfg = h.cfg;
        let control = h.control.clone();
        // The id of the first message, by which a result says that it holds this one alone.
        let first = control.as_ref().and_then(|_| crate::os::uuid().ok());
        // The turn ended on this reason, but a message that came during it is still to be read.
        let mut answered: Option<&'static str> = None;
        // The result of a command that the Stop cut, for after the interrupt: Claude Code would
        // ask the model again on it, a request that is paid and whose words come after the Stop.
        let mut unsent: Option<(Value, Value)> = None;
        // Stop for `why`: Claude Code ends its turn and sends its result.
        let interrupt =
            |s: &mut Session, stop: &mut Option<String>, at: &mut Option<Instant>, why| {
                if stop.is_none() {
                    *stop = Some(String::from(why));
                    let mut request = json!({"subtype": "interrupt"});
                    // Else Claude Code would answer it after the Stop.
                    if control.as_ref().is_some_and(|control| control.pending()) {
                        request["cancel_queued"] = json!(true);
                    }
                    s.request(request);
                    *at = Some(Instant::now());
                }
            };
        loop {
            // The Stop: the file is consumed, the turn interrupted (`stopped`), its lag journaled.
            if let Some(file) = cfg.stop_file.as_ref().filter(|f| f.exists()) {
                let age = file.metadata().and_then(|m| m.modified()).ok();
                let lag = age
                    .and_then(|t| t.elapsed().ok())
                    .map_or(0, |d| d.as_millis());
                interrupt(s, &mut stop, &mut interrupted, "stopped");
                // Gone once Claude Code was told: the calls of its sub-agents wait for that.
                let _ = std::fs::remove_file(file);
                // Between two calls, jobs left in the background stop with the turn.
                h.sandbox.end_background(false);
                if let Some(family) = s.family.lock().unwrap().as_mut() {
                    family.children.stop();
                }
                h.write(json!({"role": "stop", "turn": h.totals.turns, "lag_ms": lag as u64}))?;
                if answered.is_some() || !s.asked {
                    // Before its first turn, or between two: no result ends what has not begun.
                    break;
                }
            }
            if let Some((id, reply)) = unsent.take() {
                s.mcp_reply(&id, reply);
            }
            let begun = checked && answered.is_none();
            let silence = stall.unwrap_or(if begun { TURN_STALL } else { INIT_STALL });
            let deadline = interrupted.map_or(progress + silence, |t| t + INTERRUPT_GRACE);
            let mut wait = deadline.saturating_duration_since(Instant::now());
            if cfg.stop_file.is_some() {
                wait = wait.min(Duration::from_millis(20));
            }
            let next = match s.held.pop_front() {
                Some(msg) => Ok(msg),
                None => s.lines.recv_timeout(wait),
            };
            let msg = match next {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                // It did not go on: the turn ends on the answer it has.
                Err(_) if answered.is_some() => {
                    stop = answered.map(str::to_owned);
                    break;
                }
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
                        let unbegun = !s.asked && !cfg.stopping();
                        if let Some(why) =
                            managed_mcp(&tail, Path::new(MANAGED_MCP)).filter(|_| unbegun)
                        {
                            return Err(why);
                        }
                    }
                    break;
                }
            };
            let kind = msg["type"].as_str().unwrap_or_default();
            // A `keep_alive`, or any message not handled below, is no progress.
            let handled = [
                "control_response",
                "control_request",
                "system",
                "assistant",
                "stream_event",
                "user",
                "result",
            ];
            if handled.contains(&kind) {
                progress = Instant::now();
            }
            if matches!(kind, "system" | "assistant" | "stream_event") {
                answered = None;
            }
            match kind {
                "control_response" if msg["response"]["request_id"] == init_id.as_str() => {
                    if stop.is_some() || cfg.stopping() {
                        continue;
                    }
                    if msg["response"]["subtype"] != "success" {
                        let error = &msg["response"]["error"];
                        h.write(json!({"role": "error", "error": "initialize refused", "detail": error}))?;
                        stop = Some("claude_error".into());
                        break;
                    }
                    // The last word on its login is its own, and it has no message yet. A token
                    // given to the run is a subscription's (`TOKEN_VAR`).
                    if self.token.is_empty() && cfg.org.rules().is_some() {
                        let account = &msg["response"]["response"]["account"];
                        cfg.org.check_engine("claude", connection(account))?;
                    }
                    let mut text = h.first_message(!h.cfg.resume || restarted)?;
                    if restarted {
                        text = format!("{RESTART_NOTE}\n\n{text}");
                    }
                    let mut message = json!({"type": "user", "session_id": "", "parent_tool_use_id": null,
                        "message": {"role": "user", "content": [{"type": "text", "text": text}]}});
                    if let Some(id) = &first {
                        message["uuid"] = json!(id);
                    }
                    s.send(&message);
                    s.asked = true;
                    if let (Some(control), Some(stdin)) = (&control, s.stdin.clone()) {
                        control.open(Box::new(move |id, text| {
                            match stdin.send(during(id, text).to_string()) {
                                Ok(()) => SteerStatus::Steered,
                                Err(_) => SteerStatus::Unavailable,
                            }
                        }));
                    }
                    last_sent = Instant::now();
                }
                "system" if msg["subtype"] == "init" => {
                    let tools = &msg["tools"];
                    let system_bytes = std::fs::metadata(system_file).map_or(0, |m| m.len());
                    let mut start = json!({
                        "backend": "claude",
                        "claude_code_version": msg["claude_code_version"],
                        "model": msg["model"],
                        "api_key_source": msg["apiKeySource"],
                        "session_id": msg["session_id"],
                        "tools": tools,
                        "cache_ttl": h.cfg.cache_ttl,
                        "effort": h.cfg.effort,
                        "system_bytes": system_bytes,
                        "tools_bytes": crate::tools::definitions(cfg).to_string().len(),
                        "engine_compaction": "off (DISABLE_AUTO_COMPACT)",
                    });
                    if protected_session() {
                        start["history_policy"] = json!(HISTORY_POLICY);
                    }
                    h.start(start, &crate::agent::tools(cfg))?;
                    let mut expected = ours(cfg);
                    expected.extend(native(cfg));
                    let listed = tools
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|tool| match tool {
                            tool if tool == "Task" => json!(AGENT),
                            tool => tool.clone(),
                        });
                    if !same_tools(&listed.collect(), &expected) {
                        let error = format!("system/init lists {tools}, expected {expected:?}");
                        h.write(json!({"role": "error", "error": error}))?;
                        stop = Some("tool_check".into());
                        break;
                    }
                    checked = true;
                    if classified(cfg) {
                        // Not every account has the mode: Claude Code then starts in `default`
                        // and asks for each command, which runs as before, Docker with its card.
                        judging = msg["permissionMode"] == "auto";
                        if !judging {
                            h.write(json!({"role": "permission_mode", "requested": "auto",
                                "effective": msg["permissionMode"]}))?;
                        }
                        if let Some(approvals) = &h.approvals {
                            approvals.judged(judging);
                        }
                    }
                }
                // Its classifier refused a command: the model reads why from Claude Code.
                "system" if msg["subtype"] == "permission_denied" => {
                    let reason = h
                        .redactor
                        .apply(msg["message"].as_str().unwrap_or_default());
                    h.write(json!({"role": "denied", "source": "engine",
                        "tool": msg["tool_name"], "reason": reason}))?;
                }
                // Claude Code's refusal notices (recorded with 2.1.336): the switch to
                // another model, or a refusal no other model takes over.
                "system"
                    if matches!(
                        msg["subtype"].as_str(),
                        Some("model_refusal_fallback" | "model_fallback")
                    ) =>
                {
                    let pair = (msg["original_model"].clone(), msg["fallback_model"].clone());
                    // A notice after the switch it announces was seen: already journaled.
                    if switched.take() == Some(pair) {
                        continue;
                    }
                    h.write(json!({
                        "role": "model_switch",
                        "turn": h.totals.turns,
                        "from": msg["original_model"],
                        "to": msg["fallback_model"],
                        "trigger": msg["trigger"],
                        "direction": msg["direction"],
                        "scope": msg["scope"],
                        "request_id": msg["request_id"],
                        "category": msg["api_refusal_category"],
                    }))?;
                    answering = Some(msg["fallback_model"].clone());
                }
                // Claude Code compacted its context although asked not to: said, not hidden.
                "system" if msg["subtype"] == "compact_boundary" => {
                    h.write(json!({"role": "engine_compaction", "turn": h.totals.turns,
                        "detail": msg["compact_metadata"]}))?;
                }
                "system" if msg["subtype"] == "model_refusal_no_fallback" => {
                    if refused != Some(h.totals.turns) {
                        refused = Some(h.totals.turns);
                        h.write(json!({"role": "refusal", "turn": h.totals.turns,
                            "model": msg["original_model"], "request_id": msg["request_id"],
                            "category": msg["api_refusal_category"]}))?;
                    }
                }
                "assistant" | "stream_event" => {
                    if let Some(e) = msg["error"].as_str() {
                        assistant_error = Some(e.to_string());
                    }
                    // A request's frames: `message_start` (id, model, input and
                    // cache usage), its `assistant` messages, then `message_delta`
                    // (final usage, stop reason), all merged in one request.
                    let event = &msg["event"];
                    let followed = checked
                        && cfg.stop_file.is_some()
                        && cfg.policy.secrets.is_empty()
                        && self.token.is_empty();
                    if followed && kind == "stream_event" {
                        for row in live.read(&h.redactor, event, msg["parent_tool_use_id"].as_str())
                        {
                            h.write(row)?;
                        }
                    }
                    let m = match (kind, event["type"].as_str()) {
                        ("assistant", _) => msg["message"].clone(),
                        (_, Some("message_start")) => event["message"].clone(),
                        (_, Some("message_delta")) => match &current {
                            Some(r) => json!({"id": r.id, "usage": event["usage"],
                                "stop_reason": event["delta"]["stop_reason"],
                                "stop_details": event["delta"]["stop_details"]}),
                            None => continue,
                        },
                        _ => continue,
                    };
                    let id = m["id"].as_str().unwrap_or_default().to_string();
                    if m["model"] == "<synthetic>" || id.is_empty() {
                        continue;
                    }
                    if current.as_ref().is_none_or(|r| r.id != id) && !seen.contains(&id) {
                        flush(h, &mut current, &mut done)?;
                        seen.push(id.clone());
                        let turn = h.next_turn();
                        // Another model answers, no notice said so: journaled as seen.
                        if let Some(from) = answering.replace(m["model"].clone())
                            && from != m["model"]
                        {
                            switched = Some((from.clone(), m["model"].clone()));
                            h.write(json!({"role": "model_switch", "turn": turn,
                                "from": from, "to": m["model"], "trigger": "observed"}))?;
                        }
                        current = Some(Request {
                            id,
                            turn,
                            usage: json!({}),
                            text: String::new(),
                            stop_reason: Value::Null,
                            model: m["model"].clone(),
                            duration_ms: last_sent.elapsed().as_millis() as u64,
                            sent: last_sent,
                            wall_ms: last_sent.elapsed().as_millis() as u64,
                            logged: (Value::Null, Value::Null),
                        });
                        // Counted over the run's sessions.
                        if turn > h.cfg.max_turns {
                            interrupt(s, &mut stop, &mut interrupted, "max_turns");
                        }
                    }
                    if let Some(r) = current.as_mut().filter(|r| r.id == m["id"]) {
                        merge_max(&mut r.usage, &m["usage"]);
                        for block in m["content"].as_array().into_iter().flatten() {
                            if let Some(t) = block["text"].as_str() {
                                r.text.push_str(t);
                            }
                            if block["name"] == WEB_SEARCH && msg["parent_tool_use_id"].is_null() {
                                h.write(
                                    json!({"role": "search", "turn": r.turn, "id": block["id"],
                                    "query": block["input"]["query"]}),
                                )?;
                            }
                            if followed && msg["parent_tool_use_id"].is_null() {
                                let model = r.model.as_str().unwrap_or_default();
                                for row in told.block(&r.id, model, block) {
                                    h.write(row)?;
                                }
                            }
                        }
                        if !m["stop_reason"].is_null() {
                            r.stop_reason = m["stop_reason"].clone();
                        }
                        if r.stop_reason == "refusal" && refused != Some(r.turn) {
                            refused = Some(r.turn);
                            h.write(json!({"role": "refusal", "turn": r.turn,
                                "model": r.model, "message_id": r.id,
                                "category": m["stop_details"]["category"]}))?;
                        }
                        // A run killed before the next event keeps the tokens seen.
                        if r.logged.0 != r.usage {
                            r.wall_ms = r.sent.elapsed().as_millis() as u64;
                            log(h, r)?;
                        }
                    }
                }
                "control_request" => {
                    let id = msg["request_id"].clone();
                    let req = &msg["request"];
                    match req["subtype"].as_str().unwrap_or_default() {
                        "mcp_message" if req["message"]["method"] == "tools/call" => {
                            let message = &req["message"];
                            let rpc_id = message.get("id").cloned().unwrap_or(json!(0));
                            if stop.is_some() {
                                s.mcp_reply(&id, tool_result(&rpc_id, "Operation aborted", true));
                                continue;
                            }
                            let name = message["params"]["name"].as_str().unwrap_or_default();
                            let input = arguments(message);
                            let known = name == "bash"
                                || (name == "view_media" && cfg.view_media)
                                || (name == "delegate" && !cfg.delegates.is_empty());
                            let unknown =
                                format!("unknown tool {name}; only {:?} exist", ours(cfg));
                            let refuse = if req["server_name"] != SERVER || !known {
                                Some(unknown.as_str())
                            } else if !checked {
                                Some("the session's tools are not checked yet")
                            } else {
                                None
                            };
                            // Journaled before the command runs; the request stays
                            // open: later frames of its message journal it again.
                            if let Some(r) = current.as_mut() {
                                log(h, r)?;
                            }
                            let answer = call(h, name, &input, refuse)?;
                            match answer {
                                Some((mut content, is_error)) => {
                                    let mut meter = String::new();
                                    h.append_meter(&mut meter)?;
                                    if !meter.is_empty() {
                                        let blocks = content.as_array_mut().unwrap();
                                        match blocks[0]["text"].as_str() {
                                            Some(text) => {
                                                blocks[0]["text"] = json!(text.to_owned() + &meter)
                                            }
                                            None => {
                                                blocks.push(json!({"type": "text", "text": meter}))
                                            }
                                        }
                                    }
                                    if h.cfg.trace {
                                        // A text as is; an image's bytes never reach the journal.
                                        let mut traced = content.clone();
                                        for block in traced.as_array_mut().unwrap() {
                                            block.as_object_mut().unwrap().remove("data");
                                        }
                                        if let [only] = &content.as_array().unwrap()[..]
                                            && let Some(text) = only["text"].as_str()
                                        {
                                            traced = json!(text);
                                        }
                                        h.write(json!({"role":"sdk_tool_result","turn":h.totals.turns,"id":rpc_id,"content":traced,"is_error":is_error}))?;
                                    }
                                    let reply = tool_content(&rpc_id, content, is_error);
                                    if cfg.stopping() {
                                        unsent = Some((id, reply));
                                    } else {
                                        s.mcp_reply(&id, reply);
                                    }
                                }
                                None => {
                                    let text = "error: not run, the tool-call limit is reached";
                                    s.mcp_reply(&id, tool_result(&rpc_id, text, true));
                                    interrupt(s, &mut stop, &mut interrupted, "max_tool_calls");
                                }
                            }
                            // The command's time is not Claude Code's silence.
                            last_sent = Instant::now();
                            progress = last_sent;
                        }
                        "mcp_message" if req["server_name"] == SERVER => {
                            let reply = mcp_answer(cfg, &req["message"]);
                            s.mcp_reply(&id, reply);
                        }
                        // Answered as it was read (`Session::spawn`).
                        "hook_callback" if req["callback_id"] == AGENT_HOOK => {
                            let isolation = &req["input"]["tool_input"]["isolation"];
                            if !isolation.is_null() {
                                h.write(json!({"role": "denied", "source": "harness",
                                    "tool": AGENT, "isolation": isolation}))?;
                            }
                        }
                        "can_use_tool" if req["tool_name"] == TOOL && judging && stop.is_none() => {
                            let stopped = cfg.stop_file.clone();
                            let (lines, held, child) = (&s.lines, &mut s.held, &mut s.child);
                            let withdrawn = &mut s.withdrawn;
                            // The card goes with the Stop, with Claude Code, or with its question,
                            // withdrawn now or while another card waited.
                            let left = &mut || {
                                loop {
                                    match lines.try_recv() {
                                        Ok(line) => {
                                            if line["type"] == "control_cancel_request" {
                                                withdrawn.insert(line["request_id"].to_string());
                                            }
                                            held.push_back(line);
                                        }
                                        Err(mpsc::TryRecvError::Empty) => break,
                                        Err(mpsc::TryRecvError::Disconnected) => return true,
                                    }
                                }
                                withdrawn.contains(&id.to_string())
                                    || stopped.as_ref().is_some_and(|file| file.exists())
                                    || !matches!(child.try_wait(), Ok(None))
                            };
                            let answer = ask_user(h, req, left);
                            s.withdrawn.remove(&id.to_string());
                            s.respond(&id, answer);
                            // The user's time is not Claude Code's silence.
                            last_sent = Instant::now();
                            progress = last_sent;
                        }
                        "can_use_tool"
                            if [ours(cfg), native(cfg)]
                                .concat()
                                .contains(&req["tool_name"].as_str().unwrap_or_default())
                                && checked
                                && stop.is_none() =>
                        {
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
                                "message": "Only the tools of the lean server are allowed in this harness.",
                                "toolUseID": req["tool_use_id"]}),
                            );
                            h.write(json!({"role": "denied", "tool": req["tool_name"]}))?;
                        }
                        other => {
                            let error = format!("{other} refused by orcharness-bash");
                            s.send(&json!({"type": "control_response", "response": {
                                "subtype": "error", "request_id": id, "error": error}}));
                            h.write(json!({"role": "refused", "request": other,
                                "server": req["server_name"]}))?;
                        }
                    }
                }
                "rate_limit_event" if msg["rate_limit_info"]["status"] == "rejected" => {
                    rejected = Some(msg["rate_limit_info"].clone());
                }
                "result" => {
                    for row in live.finish(&h.redactor, &mut told) {
                        h.write(row)?;
                    }
                    flush(h, &mut current, &mut done)?;
                    reconcile(h, &msg, &done)?;
                    if msg["is_error"] == true
                        && let text = msg["result"].as_str().unwrap_or_default()
                        && let Some(refusal) = crate::refusal::claude(text, rejected.as_ref())
                    {
                        h.write(json!({"role": "refusal", "text": text, "refusal": refusal}))?;
                    }
                    // An error result: its line says which.
                    if stop.is_none() {
                        let mut why = result_stop(&msg, assistant_error.as_deref(), checked);
                        // The model's failure was a refusal no other model took over.
                        if why == "model_error" && refused == Some(h.totals.turns) {
                            why = "refusal";
                        }
                        if why == "tool_check" {
                            let error = "a success without system/init: tools never checked";
                            h.write(json!({"role": "error", "error": error}))?;
                        }
                        // Not read by this turn, nor cancelled: Claude Code goes on with it.
                        let waits = msg["queued_turn_count"].as_u64().is_some_and(|n| n > 0)
                            || first.as_ref().is_some_and(|id| names(&msg, id));
                        if let Some(control) = &control
                            && control.ended(|id| names(&msg, id), why == "end_turn" && waits)
                        {
                            // Its answer is no longer the run's last word: the thread tells it.
                            let last = done.last();
                            let text = msg["result"]
                                .as_str()
                                .filter(|text| !text.trim().is_empty())
                                .or(last.map(|request| request.text.as_str()))
                                .unwrap_or_default();
                            if !text.trim().is_empty() {
                                h.write(json!({"role": "said", "turn": h.totals.turns,
                                    "text": text, "message_id": last.map(|r| &r.id)}))?;
                            }
                            answered = Some(why);
                            (assistant_error, refused) = (None, None);
                            last_sent = Instant::now();
                            progress = last_sent;
                            continue;
                        }
                        stop = Some(why.into());
                    } else if let Some(control) = &control {
                        control.ended(|id| names(&msg, id), false);
                    }
                    // `--then`: the second message, in the same session, after a finished or stopped turn.
                    if let Some(text) = then
                        .take()
                        .filter(|_| matches!(stop.as_deref(), Some("end_turn" | "stopped")))
                    {
                        // A turn of its own: what the user allowed for the last one asks again.
                        if let Some(approvals) = &h.approvals {
                            approvals.new_turn();
                        }
                        if let Some(family) = s.family.lock().unwrap().as_mut() {
                            family.children.resume();
                        }
                        s.send(&json!({"type": "user", "session_id": "", "parent_tool_use_id": null,
                            "message": {"role": "user", "content": [{"type": "text", "text": text}]}}));
                        (stop, interrupted, assistant_error, refused) = (None, None, None, None);
                        last_sent = Instant::now();
                        progress = last_sent;
                        continue;
                    }
                    break;
                }
                _ => {}
            }
        }
        for row in live.finish(&h.redactor, &mut told) {
            h.write(row)?;
        }
        flush(h, &mut current, &mut done)?;
        Ok(stop.unwrap_or_else(|| "claude_error".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_live_delta_kinds_mask_split_secrets_and_flush_unmatched_suffixes() {
        let redactor = Redactor::new(&["proxy-credential", "proxy"]);
        let mut live = LiveDeltas::default();
        for (index, role, key) in [(0, "text_delta", "text"), (1, "thinking_delta", "thinking")] {
            let delta = |text| {
                json!({"type": "content_block_delta", "index": index,
                "delta": {"type": role, (key): text}})
            };
            let first = live.read(&redactor, &delta("é proxy"), None);
            assert_eq!(first[0]["text"], "é ");
            let second = live.read(&redactor, &delta("-credential! pro"), None);
            assert_eq!(second[0]["text"], "[REDACTED]! ");
            assert_eq!(second[0]["role"], role);
            if index == 0 {
                let end = live.read(
                    &redactor,
                    &json!({"type":"content_block_stop", "index":index}),
                    None,
                );
                assert_eq!(end[0]["text"], "pro");
            }
        }
        let end = live.finish(&redactor, &mut Told::default());
        assert_eq!(end.len(), 1);
        assert_eq!(end[0]["text"], "pro");
        assert_eq!(end[0]["role"], "thinking_delta");
        let first = json!({"type": "content_block_delta", "index":0,
            "delta":{"type":"text_delta", "text":"pro"}});
        assert!(live.read(&redactor, &first, None).is_empty());
        let next = json!({"type": "content_block_delta", "index":0,
            "delta":{"type":"text_delta", "text":"se"}});
        assert_eq!(live.read(&redactor, &next, None)[0]["text"], "prose");
    }

    #[test]
    fn finishing_a_cut_response_commits_its_pending_reasoning_once() {
        let mut told = Told::default();
        let mut live = LiveDeltas::default();
        let redactor = Redactor::new(&[]);
        assert!(
            told.block(
                "response",
                "claude-opus-5-6",
                &json!({"type": "thinking", "thinking": "Last thought."})
            )
            .is_empty()
        );
        assert_eq!(
            live.finish(&redactor, &mut told),
            [json!({"role": "reasoning", "text": "Last thought."})]
        );
        assert!(live.finish(&redactor, &mut told).is_empty());
    }

    /// What is written before a command is said to the user, a last text is the answer; the
    /// second thinking block of a recent model counts as such a text.
    #[test]
    fn what_the_model_says_before_a_command_is_told_apart_from_its_reasoning_and_answer() {
        let thinking = |text: &str| json!({"type": "thinking", "thinking": text});
        let text = |text: &str| json!({"type": "text", "text": text});
        let tool = json!({"type": "tool_use", "id": "t", "name": TOOL, "input": {}});
        let told = |model: &str, blocks: &[(&str, &Value)]| {
            let mut told = Told::default();
            let mut rows: Vec<Value> = Vec::new();
            for (response, block) in blocks {
                rows.extend(told.block(response, model, block));
            }
            rows.extend(told.settle(false));
            let row = |row: &Value| format!("{} {}", row["role"], row["text"]).replace('"', "");
            rows.iter().map(row).collect::<Vec<_>>()
        };
        let (why, then) = (thinking("Why."), thinking("29 of 30 pass."));
        let update = [("a", &why), ("a", &then), ("a", &tool)];
        let expected = ["reasoning Why.", "said 29 of 30 pass."];
        assert_eq!(told("claude-opus-5-6", &update), expected);
        let expected = ["reasoning Why.", "reasoning 29 of 30 pass."];
        assert_eq!(told("claude-opus-5", &update), expected);
        let (hidden, look) = (thinking(""), text("I look."));
        let spoken = [
            ("a", &hidden),
            ("a", &look),
            ("a", &tool),
            ("b", &why),
            ("b", &look),
        ];
        assert_eq!(
            told("claude-opus-5-6", &spoken),
            ["said I look.", "reasoning Why."]
        );
    }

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
    fn only_signs_of_the_login_account_or_service_make_a_claude_error() {
        let failed = |extra: Value| {
            let mut r = json!({"type": "result", "subtype": "success", "is_error": true});
            r.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            r
        };
        let limit = failed(
            json!({"result": "API Error: Claude's response exceeded the 32000 output token maximum."}),
        );
        assert_eq!(result_stop(&limit, None, true), "model_error");
        assert_eq!(result_stop(&failed(json!({})), None, true), "model_error");
        for (result, error) in [
            (failed(json!({})), Some("authentication_failed")),
            (failed(json!({"api_error_status": 529})), None),
            (failed(json!({"api_error_status": 401})), None),
            (
                failed(json!({"result": "API Error: 500 {\"type\":\"error\"}"})),
                None,
            ),
            (
                failed(json!({"result": "API Error: Connection error."})),
                None,
            ),
            (
                failed(json!({"result": "Invalid API key · Please run /login"})),
                None,
            ),
        ] {
            assert_eq!(
                result_stop(&result, error, true),
                "claude_error",
                "{result}"
            );
        }
        let max = json!({"subtype": "error_max_turns", "is_error": true});
        assert_eq!(result_stop(&max, None, true), "max_turns");
        let ok = json!({"subtype": "success", "is_error": false});
        assert_eq!(result_stop(&ok, None, true), "end_turn");
        assert_eq!(result_stop(&ok, None, false), "tool_check");
    }

    #[test]
    fn flags_never_include_bare_and_keep_one_tool() {
        let plain = args("m", Path::new("/s"), Some(1), None, None, false, false);
        assert!(!plain.contains(&"--effort".to_string()));
        assert!(plain.contains(&"--no-session-persistence".to_string()));
        // No request cap by default (`agent::NO_LIMIT`): no `--max-turns` at all.
        let uncapped = args("m", Path::new("/s"), None, None, None, false, false);
        assert!(!uncapped.contains(&"--max-turns".to_string()));
        let kept = args(
            "m",
            Path::new("/s"),
            Some(1),
            None,
            Some(("id", false)),
            false,
            false,
        );
        assert!(!kept.contains(&"--no-session-persistence".to_string()));
        assert!(kept.windows(2).any(|w| w == ["--session-id", "id"]));
        let resumed = args(
            "m",
            Path::new("/s"),
            Some(1),
            None,
            Some(("id", true)),
            false,
            false,
        );
        assert!(resumed.windows(2).any(|w| w == ["--resume", "id"]));
        let a = args(
            "m",
            Path::new("/run/sys.md"),
            Some(7),
            Some("low"),
            None,
            false,
            false,
        );
        assert!(!a.contains(&"--bare".to_string()));
        assert_eq!(a[a.len() - 2..], ["--effort", "low"]);
        let at = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        assert_eq!(at("--tools"), "");
        assert_eq!(at("--allowedTools"), TOOL);
        assert_eq!(at("--system-prompt-file"), "/run/sys.md");
        assert_eq!(at("--max-turns"), "7");
        assert_eq!(
            serde_json::from_str::<Value>(&at("--mcp-config")).unwrap(),
            json!({"mcpServers": {"lean": {"type": "sdk", "name": "lean"}}})
        );
    }

    #[test]
    fn native_tools_are_offered_and_never_asked_about() {
        let at =
            |a: &[String], flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        let mut plain = args("m", Path::new("/s"), None, None, None, false, false);
        offer(&mut plain, &[], false);
        assert_eq!(
            (at(&plain, "--tools"), at(&plain, "--allowedTools")),
            (String::new(), TOOL.into())
        );
        // Judged, `bash` is not allowed beforehand: they are.
        let mut judged = args("m", Path::new("/s"), None, None, None, false, true);
        offer(&mut judged, &[AGENT, WEB_SEARCH], false);
        assert_eq!(at(&judged, "--tools"), "Agent,WebSearch");
        assert_eq!(at(&judged, "--allowedTools"), "Agent,WebSearch");
        // `delegate` is ours: never among Claude Code's own.
        let mut both = args("m", Path::new("/s"), None, None, None, false, false);
        offer(&mut both, &[AGENT], true);
        assert_eq!(at(&both, "--tools"), "Agent");
        let allowed = format!("{TOOL},Agent,{DELEGATE_TOOL}");
        assert_eq!(at(&both, "--allowedTools"), allowed);
    }

    /// Lines as Claude Code 2.1.356 writes them, cut to what is read.
    #[test]
    fn a_sub_agent_s_lines_are_told_apart_from_its_parent_s() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.jsonl");
        let (children, calls) = Children::recorded(std::fs::File::create(&path).unwrap());
        let (ids, texts, writing, handed) = Default::default();
        let mut family = Family {
            children,
            calls: ids,
            texts,
            writing,
            handed,
        };
        let said = |parent: Value, content: Value| json!({"type": "assistant", "parent_tool_use_id": parent, "message": {"content": content}});
        let start = |id: &str| {
            json!({"type": "system", "subtype": "task_started",
            "task_type": "local_agent", "tool_use_id": id, "description": format!("Task {id}")})
        };
        let call = |id: &str| {
            json!({"type": "control_request", "request_id": "r", "request": {
            "subtype": "mcp_message", "message": {"method": "tools/call", "id": 2,
                "params": {"name": "bash", "_meta": {"claudecode/toolUseId": id}}}}})
        };
        let bash = |id: &str| json!([{"type": "tool_use", "id": id, "name": TOOL, "input": {}}]);
        for (line, child) in [
            (
                said(
                    Value::Null,
                    json!([{"type": "tool_use", "id": "a", "name": "Agent"}]),
                ),
                false,
            ),
            (start("a"), false),
            (start("b"), false),
            (
                said(json!("a"), json!([{"type": "text", "text": "First."}])),
                true,
            ),
            (said(json!("a"), bash("t1")), true),
            (call("t1"), true),
            (
                json!({"type": "stream_event", "parent_tool_use_id": "b"}),
                true,
            ),
            (
                said(json!("a"), json!([{"type": "text", "text": "The report."}])),
                true,
            ),
            // The parent's own command is not a child's, and closes the batch.
            (said(Value::Null, bash("t2")), false),
            (call("t2"), false),
            (
                json!({"type": "system", "subtype": "task_notification", "tool_use_id": "a",
                "status": "completed", "summary": "The report."}),
                false,
            ),
            (start("c"), false),
            (
                json!({"type": "system", "subtype": "task_notification", "tool_use_id": "c",
                "status": "stopped", "summary": "Task c"}),
                false,
            ),
        ] {
            assert_eq!(family.take(&line), child, "{line}");
        }
        assert_eq!(calls.try_recv().unwrap().0, json!({"batch": 1, "n": 1}));
        // The one stopped is cut: what its lane still runs ends.
        let (stamp, cut, frame) = calls.try_recv().unwrap();
        assert_eq!((stamp, frame), (json!({"batch": 2, "n": 1}), Value::Null));
        assert!(cut.load(std::sync::atomic::Ordering::Acquire));
        assert!(calls.try_recv().is_err());
        family.children.end();
        let rows: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let brief: Vec<_> = rows
            .iter()
            .map(|r| {
                json!([
                    r["agent"]["batch"],
                    r["agent"]["n"],
                    r["step"],
                    r["ok"],
                    r["text"]
                ])
            })
            .collect();
        let cut = "Stopped: the turn ended before this sub-agent.";
        assert_eq!(
            json!(brief),
            json!([
                [1, 1, "started", null, null],
                [1, 2, "started", null, null],
                [1, 1, null, null, "First."],
                [1, 1, "finished", true, "The report."],
                [2, 1, "started", null, null],
                [2, 1, "finished", false, cut],
                [1, 2, "finished", false, cut],
                // The calls that started them end once none of their sub-agents works.
                [1, null, "closed", null, null],
                [2, null, "closed", null, null],
            ])
        );
    }

    /// Claude Code 2.1.357 sends a report by a call of the sub-agent, and a notice in its place. One
    /// that failed or was stopped after it keeps the reason.
    #[test]
    fn a_report_handed_over_is_told_instead_of_its_notice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.jsonl");
        let (children, _calls) = Children::recorded(std::fs::File::create(&path).unwrap());
        let (calls, texts, writing, handed) = Default::default();
        let mut family = Family {
            children,
            calls,
            texts,
            writing,
            handed,
        };
        let notice = "This agent's report was delivered to you as a message.";
        for (id, message, status) in [
            ("a", "Three facts, https://example.com", "completed"),
            ("b", " ", "completed"),
            ("c", "Half of it", "failed"),
        ] {
            family.take(&json!({"type": "system", "subtype": "task_started",
                "task_type": "local_agent", "tool_use_id": id, "description": id}));
            assert!(
                family.take(&json!({"type": "assistant", "parent_tool_use_id": id,
                "message": {"content": [{"type": "tool_use", "id": "h", "name": HANDBACK,
                    "input": {"message": message}}]}}))
            );
            family.take(
                &json!({"type": "system", "subtype": "task_notification", "tool_use_id": id,
                "status": status, "summary": notice}),
            );
        }
        family.children.end();
        let rows = std::fs::read_to_string(&path).unwrap();
        let told: Vec<Value> = rows
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["step"] == "finished")
            .map(|row| row["text"].clone())
            .collect();
        assert_eq!(
            json!(told),
            json!(["Three facts, https://example.com", notice, notice])
        );
    }

    /// Told as they come, a request several times: once in the count. Claude Code's own total
    /// holds them, and without it theirs remains.
    #[test]
    fn the_requests_of_a_sub_agent_are_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.jsonl");
        let (children, _calls) = Children::recorded(std::fs::File::create(&path).unwrap());
        let (calls, texts, writing, handed) = Default::default();
        let mut family = Family {
            children,
            calls,
            texts,
            writing,
            handed,
        };
        let message = |id: &str, output: u64| {
            json!({"type": "assistant", "parent_tool_use_id": "a", "message": {
            "id": id, "model": "m", "content": [], "usage": {"input_tokens": 5, "output_tokens": output}}})
        };
        family.take(&json!({"type": "system", "subtype": "task_started",
            "task_type": "local_agent", "tool_use_id": "a", "description": "A"}));
        family.take(&message("one", 1));
        family.take(&json!({"type": "stream_event", "parent_tool_use_id": "a",
            "event": {"type": "message_delta", "usage": {"output_tokens": 9}}}));
        family.take(&message("one", 9));
        assert!(!family.take(&json!({"type": "result"})));
        family.take(&message("two", 3));
        assert_eq!(family.children.end(), (2, [5, 3, 0, 0]));
        let rows = std::fs::read_to_string(&path).unwrap();
        assert_eq!(rows.matches("agent-1-1-one").count(), 2, "{rows}");
        assert_eq!(rows.matches("agent-1-1-two").count(), 1, "{rows}");
    }

    #[test]
    fn code_mode_changes_the_existing_mcp_bash_tool_only() {
        let mut cfg = crate::agent::tests::code_config();
        cfg.view_media = false;
        let tools = crate::tools::definitions(&cfg);
        assert_eq!(tools.as_array().unwrap().len(), 1);
        assert_eq!(tools[0]["name"], "bash");
        assert_eq!(
            tools[0]["inputSchema"]["required"],
            json!(["code", "description"])
        );
        assert!(
            tools[0]["description"]
                .as_str()
                .unwrap()
                .contains("JavaScript")
        );
        assert!(same_tools(&json!([TOOL]), &allowed(false)));
    }

    #[test]
    fn in_auto_claude_code_judges_bash_and_view_media_stays_allowed() {
        let a = args("m", Path::new("/s"), Some(1), None, None, true, true);
        let at = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        assert_eq!(at("--permission-mode"), "auto");
        assert_eq!(at("--allowedTools"), MEDIA_TOOL);
        let a = args("m", Path::new("/s"), Some(1), None, None, false, true);
        assert!(!a.contains(&"--allowedTools".to_string()), "{a:?}");
        let a = args("m", Path::new("/s"), Some(1), None, None, false, false);
        let at = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        assert_eq!(
            (at("--permission-mode"), at("--allowedTools")),
            ("default".into(), TOOL.into())
        );
    }

    #[test]
    fn view_media_is_listed_allowed_and_checked_only_when_enabled() {
        let a = args("m", Path::new("/s"), Some(1), None, None, true, false);
        let at = a.iter().position(|x| x == "--allowedTools").unwrap() + 1;
        assert_eq!(a[at], "mcp__lean__bash,mcp__lean__view_media");
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
        let mut cfg = crate::agent::tests::cfg(false);
        let names = |cfg: &Config| {
            let tools = mcp_answer(cfg, &list)["result"]["tools"].clone();
            tools
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&cfg), [json!("bash"), json!("view_media")]);
        let both = json!([MEDIA_TOOL, TOOL]);
        assert!(same_tools(&both, &allowed(true)));
        assert!(!same_tools(&json!([TOOL]), &allowed(true)));
        cfg.view_media = false;
        assert_eq!(names(&cfg), [json!("bash")]);
        assert!(!same_tools(&both, &allowed(false)));
        assert!(same_tools(&json!([TOOL]), &allowed(false)));
        assert!(!same_tools(&json!([TOOL, TOOL]), &allowed(true)));
    }

    #[test]
    fn an_image_is_an_mcp_image_block() {
        let reply = tool_content(
            &json!(3),
            json!([{"type": "image", "data": "AA==", "mimeType": "image/png"}]),
            false,
        );
        assert_eq!(reply["result"]["content"][0]["mimeType"], "image/png");
        assert_eq!(reply["result"]["isError"], false);
    }
}
