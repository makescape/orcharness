//! OpenCode backend (`--backend opencode`): OpenCode drives the model with its own login
//! and providers; the model's only tool is the harness's `bash`, which this process
//! serves as a Streamable HTTP MCP server on the loopback (`lean`, so the model sees
//! `lean_bash`), guarded by a bearer token of the run.
//!
//! Each turn runs `opencode run --standalone --format json --archived`, task on stdin
//! (validated on OpenCode 2.4.5 on macOS and 2.5.1 on Linux; 2.4.5 is the oldest accepted):
//! - its login and its sessions stay where OpenCode keeps them, `$XDG_DATA_HOME/opencode`
//!   (default `~/.local/share/opencode`, credentials in its SQLite database). Everything
//!   else is private to the Bash session (`<journal dir>/opencode`, or the run's folder):
//!   `HOME`, `TMPDIR`, the configuration, state and cache folders and the working
//!   directory. Neither the user's configuration (plugins, MCP servers, agents, rules)
//!   nor the project's (`OPENCODE_CONFIG_PROJECT_DISABLE`) reaches it, and OpenCode
//!   never runs in, nor writes to, the project folder: only `bash` does;
//! - `OPENCODE_CONFIG_CONTENT` denies every tool and allows `lean_bash` alone: a tool whose
//!   last matching rule denies `*` is not sent to the model. Its other agents are
//!   disabled (`title` too: one request less), and the agent's `system` replaces
//!   OpenCode's prompt with the harness's;
//! - each `--format json` step is one model request: `step_finish` gives its tokens
//!   (reasoning apart from output: both are billed output) and its cost;
//! - a completed `tool_use` of any other tool stops the run (`tool_check`), after the fact;
//! - a Bash session keeps one OpenCode session: OpenCode names it on the first turn
//!   (`sessionID` of its events, kept in `<profile>/session`), and the next turns pass
//!   `--session` with that name. Not a name of the harness's: OpenCode Zen refuses
//!   (`provider.free-limit`) the requests of a session whose id OpenCode did not
//!   mint (measured on 2.4.5 with `ses_` and 32 hex digits);
//! - `--standalone` everywhere: without it, `run`, `auth` and `models` start a background
//!   `opencode serve --service` that outlives them. Its private server
//!   (`serve --stdio`, its own process group) exits within about 2 s of `run`'s death,
//!   when its input closes (measured); the harness kills `run`'s group.
//!
//! OpenCode Zen (`opencode/*`, whose free models need no sign-in) refuses a request
//! that carries no `read` tool definition (`provider.free-limit`, HTTP 429, measured on
//! 2.4.5; `glob` does not do, no header or sign-in is involved). On that route only,
//! the rules keep `read` defined but usable on a path that never exists
//! (`ZEN_READ_ONLY_ON`): the model sees `read` and `lean_bash`, any `read` call is
//! refused by OpenCode and stops the run (`tool_check`), and the first request costs
//! that definition (about 200 tokens) more: such runs are transport-dependent. Other
//! providers keep the request with `lean_bash` alone.
//!
//! Sandboxes: Bubblewrap mounts none of OpenCode's folders; Seatbelt denies every home
//! folder, where they are on macOS too (`~/.local/share/opencode`, `~/.config/opencode`;
//! OpenCode 2.x keeps no folder under `~/Library`), and this module's MCP port is closed to
//! the session (`Sandbox::close_port`). A workdir containing
//! them, or a login folder outside the denied roots, is refused (`login_paths`).

use crate::agent::{self, Backend, Harness};
use crate::tools;
use serde_json::{Value, json};
use std::fs::DirBuilder;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Program override, else `opencode` in the PATH.
pub const PROGRAM_VAR: &str = "ORCHARNESS_BASH_OPENCODE";
/// The version this backend was validated on, and the oldest it accepts: older ones
/// read another configuration schema, so their tools could stay on.
pub const MIN_VERSION: (u32, u32, u32) = (2, 4, 5);
const TOOL: &str = "lean_bash";
const DELEGATE_TOOL: &str = "lean_delegate";
const AGENT: &str = "orcharness-bash";
const STARTUP: Duration = Duration::from_secs(120);
/// Silence that ends a turn: a long generation sends nothing until its part ends.
const STALL: Duration = Duration::from_secs(1800);
const SIDE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BODY: usize = 8 * 1024 * 1024;

fn executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| crate::os::is_executable(&m))
}

/// `$ORCHARNESS_BASH_OPENCODE`, else `opencode` in an absolute PATH entry.
pub fn program() -> std::io::Result<PathBuf> {
    let missing = || {
        std::io::Error::other(format!(
            "OpenCode CLI is missing. Install OpenCode {}.{}.{} or newer, or set {PROGRAM_VAR}.",
            MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2
        ))
    };
    if let Some(named) = std::env::var_os(PROGRAM_VAR).filter(|v| !v.is_empty()) {
        let named = std::path::absolute(PathBuf::from(named))?;
        return if executable(&named) {
            Ok(named)
        } else {
            Err(missing())
        };
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("opencode"))
        .find(|candidate| executable(candidate))
        .ok_or_else(missing)
}

/// Where OpenCode keeps its login and sessions: `$XDG_DATA_HOME`, else `~/.local/share`.
pub fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))
}

/// OpenCode's login and configuration folders for `home`, which Bubblewrap must never mount.
pub fn login_paths(home: &Path) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join(".local/share/opencode"),
        home.join(".config/opencode"),
    ];
    for name in ["XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
        if let Some(dir) = std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            paths.push(dir.join("opencode"));
        }
    }
    paths
        .into_iter()
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect()
}

/// `opencode vX.Y.Z` (or `X.Y.Z`) as numbers; a suffix such as `-beta` is ignored.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let token = text.split_whitespace().last()?.trim_start_matches('v');
    let mut parts = token.split(['.', '-', '+']).map(|p| p.parse::<u32>());
    Some((
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    ))
}

/// The version of `program`, refused below [`MIN_VERSION`]. Run in the private `root`,
/// data home included: even `--version` opens OpenCode's log and database folder.
fn check_version(program: &Path, root: &Path) -> Result<String, String> {
    let output = crate::os::detach(command(program, &root.join("tmp"), root)?.arg("--version"))
        .output()
        .map_err(|error| format!("OpenCode CLI could not start: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = parse_version(&text).filter(|_| output.status.success());
    match version {
        Some(found) if found >= MIN_VERSION => Ok(format!("{}.{}.{}", found.0, found.1, found.2)),
        _ => Err(format!(
            "OpenCode {}.{}.{} or newer is required, found {:?}",
            MIN_VERSION.0,
            MIN_VERSION.1,
            MIN_VERSION.2,
            text.trim()
        )),
    }
}

/// `provider/model`, with the effort as OpenCode's variant (`provider/model#high`).
fn model_arg(model: &str, effort: Option<&str>) -> Result<Option<String>, String> {
    if model.is_empty() {
        return match effort {
            Some(_) => Err(
                "OpenCode applies an effort to a chosen model: pass --model provider/model".into(),
            ),
            None => Ok(None),
        };
    }
    let valid = model
        .split_once('/')
        .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty())
        && !model.starts_with('-')
        && !model.contains(|c: char| c.is_whitespace() || c == '#');
    if !valid {
        return Err(format!(
            "OpenCode models are named provider/model, not {model:?}"
        ));
    }
    Ok(Some(match effort {
        Some(effort) => format!("{model}#{effort}"),
        None => model.to_owned(),
    }))
}

/// A session id as OpenCode mints them (`ses_` and letters or digits), safe as an argument.
pub(crate) fn session_id(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("ses_")?;
    (!rest.is_empty() && rest.len() <= 64 && rest.chars().all(|c| c.is_ascii_alphanumeric()))
        .then_some(id)
}

/// The one path `read` is allowed on, for OpenCode Zen: a root folder that no user
/// can create, so the tool stays defined (Zen requires it) and never reads anything.
const ZEN_READ_ONLY_ON: &str = "/nonexistent-orcharness-bash-never/*";

/// Every tool refused, then the harness's `bash` allowed, and its `delegate` when it serves it:
/// the last matching rule wins, and a tool whose last rule denies `*` is not sent to the model.
/// `zen`: `read` allowed on `ZEN_READ_ONLY_ON` only, so that its definition is sent.
fn rules(zen: bool, delegates: bool) -> Value {
    let mut rules = vec![json!({"action": "*", "resource": "*", "effect": "deny"})];
    if zen {
        rules.push(json!({"action": "read", "resource": ZEN_READ_ONLY_ON, "effect": "allow"}));
    }
    rules.push(json!({"action": TOOL, "resource": "*", "effect": "allow"}));
    if delegates {
        rules.push(json!({"action": DELEGATE_TOOL, "resource": "*", "effect": "allow"}));
    }
    Value::Array(rules)
}

/// Whether `model` goes through OpenCode Zen, whose requests need `read` defined. None named:
/// OpenCode chooses, one of Zen's without another sign-in.
fn zen(model: &str) -> bool {
    model.is_empty() || model.starts_with("opencode/")
}

/// `OPENCODE_CONFIG_CONTENT`: the harness's agent with its system prompt, `bash` alone
/// (and `read` defined but refused, on Zen).
fn config(system: &str, url: &str, token: &str, zen: bool, delegates: bool) -> Value {
    let mut agents = serde_json::Map::new();
    agents.insert(
        AGENT.into(),
        json!({"mode": "primary", "description": "orcharness-bash: one bash tool",
            "system": system, "permissions": rules(zen, delegates)}),
    );
    for id in ["build", "plan", "general", "explore", "title"] {
        agents.insert(id.into(), json!({"disabled": true}));
    }
    for id in ["summary", "compaction"] {
        agents.insert(id.into(), json!({"permissions": rules(zen, delegates)}));
    }
    json!({
        "update": "disable",
        "share": "disabled",
        "snapshots": false,
        "lsp": false,
        "formatter": false,
        "plugins": ["-opencode.browser"],
        "permissions": rules(zen, delegates),
        // Freehand's loop has no automatic compaction: OpenCode's is off (2.4.5's `compaction`).
        "compaction": {"auto": false, "background": false},
        "default_agent": AGENT,
        "agents": agents,
        "mcp": {"servers": {"lean": {"type": "remote", "url": url,
            "headers": {"Authorization": format!("Bearer {token}")}}}},
    })
}

fn instructions(system: &str, workdir: &Path, delegates: bool) -> String {
    let only = match delegates {
        true => format!("`delegate` is {DELEGATE_TOOL}, and you have no other tool"),
        false => "it is your only tool".into(),
    };
    format!(
        "{system}\n\nThe bash tool is named {TOOL} here, and {only}. Its commands run \
         in the project directory {} under the harness's sandbox. The working directory and \
         temporary folder named below belong to the engine: ignore them.",
        workdir.display()
    )
}

fn create_dirs(root: &Path) -> Result<(), String> {
    for name in ["home", "config", "state", "cache", "tmp", "workspace"] {
        crate::os::private_dir(DirBuilder::new().recursive(true))
            .create(root.join(name))
            .map_err(|error| format!("OpenCode profile: {error}"))?;
    }
    Ok(())
}

/// The isolated environment, `data` (the login) aside.
fn command(program: &Path, data: &Path, root: &Path) -> Result<Command, String> {
    let program = program.to_str().ok_or("OpenCode path is not UTF-8")?;
    let mut command = crate::native::command(program);
    command
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", data)
        .env("OPENCODE_CONFIG_PROJECT_DISABLE", "1")
        .env("OPENCODE_DISABLE_CLAUDE_CODE", "1")
        .env("OPENCODE_DISABLE_FILEWATCHER", "1")
        .current_dir(root.join("workspace"));
    Ok(command)
}

/// A child in a session of its own, killed with its group on drop and when this
/// process dies (`os::detach`).
struct Agent(Child);

impl Agent {
    fn spawn(command: &mut Command) -> Result<Self, String> {
        crate::os::detach(command)
            .spawn()
            .map(Agent)
            .map_err(|error| format!("OpenCode CLI could not start: {error}"))
    }

    fn wait_for(&mut self, limit: Duration) -> Option<ExitStatus> {
        let until = Instant::now() + limit;
        loop {
            match self.0.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                _ => return None,
            }
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        crate::os::kill_group(self.0.id());
        let _ = self.0.wait();
    }
}

/// A short OpenCode command outside a turn, in a throwaway profile.
/// A throwaway private profile, removed on drop.
fn scratch() -> Result<agent::RunDir, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = agent::RunDir(std::env::temp_dir().join(format!(
        "orcharness-bash-opencode-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )));
    let _ = std::fs::remove_dir_all(&root.0);
    create_dirs(&root.0)?;
    Ok(root)
}

fn side(
    program: &Path,
    data: &Path,
    local: Option<&local::Local>,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    let root = scratch()?;
    let mut command = command(program, data, &root.0)?;
    if let Some(local) = local {
        let mut content = json!({});
        local.add_to(&mut content);
        command.env("OPENCODE_CONFIG_CONTENT", content.to_string());
    }
    command.args(args).stdout(Stdio::piped());
    let mut agent = Agent::spawn(&mut command)?;
    let mut stdout = agent.0.stdout.take().expect("piped output");
    let (send, read) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    let bytes = read
        .recv_timeout(SIDE_TIMEOUT)
        .map_err(|_| format!("OpenCode did not answer {}", args.join(" ")))?;
    match agent.wait_for(Duration::from_secs(5)) {
        Some(status) if status.success() => Ok(bytes),
        _ => Err(format!("OpenCode failed: {}", args.join(" "))),
    }
}

fn resolve() -> Result<(PathBuf, PathBuf), String> {
    let program = program().map_err(|error| error.to_string())?;
    check_version(&program, &scratch()?.0)?;
    let data = data_home().ok_or("OpenCode needs HOME to find its login")?;
    Ok((program, data))
}

/// Providers with at least one connection (`auth list`, no secret in it).
fn connected(
    program: &Path,
    data: &Path,
    local: Option<&local::Local>,
) -> Result<Vec<String>, String> {
    let listed = side(
        program,
        data,
        local,
        &["auth", "list", "--standalone", "--format", "json"],
    )?;
    let providers: Value =
        serde_json::from_slice(&listed).map_err(|_| "OpenCode connection list is unreadable")?;
    Ok(providers
        .as_array()
        .ok_or("OpenCode connection list is unreadable")?
        .iter()
        .filter(|p| p["connections"].as_array().is_some_and(|c| !c.is_empty()))
        .filter_map(|p| p["id"].as_str().map(str::to_owned))
        .collect())
}

pub fn account() -> Result<bool, String> {
    let (program, data) = resolve()?;
    account_with(&program, &data)
}

fn account_with(program: &Path, data: &Path) -> Result<bool, String> {
    Ok(!connected(program, data, local::load(data)?.as_ref())?.is_empty())
}

pub fn models() -> Result<Vec<Value>, String> {
    let (program, data) = resolve()?;
    models_with(&program, &data)
}

/// `models`: one `provider/model` per line, those of every connected provider and,
/// without a sign-in, OpenCode Zen's free models.
fn models_with(program: &Path, data: &Path) -> Result<Vec<Value>, String> {
    let local = local::load(data)?;
    let listed = side(program, data, local.as_ref(), &["models", "--standalone"])?;
    let models: Vec<Value> = String::from_utf8_lossy(&listed)
        .lines()
        .map(str::trim)
        .filter(|line| matches!(model_arg(line, None), Ok(Some(_))))
        .map(|id| json!({"id": id, "name": id}))
        .collect();
    if models.is_empty() {
        return Err(
            "OpenCode has no signed-in provider. Sign in using opencode auth login.".into(),
        );
    }
    Ok(models)
}

/// `orcharness-bash login opencode`: OpenCode's own sign-in, in the user's profile.
pub fn login() -> Result<(), String> {
    use std::io::IsTerminal;
    let (program, _) = resolve()?;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("OpenCode sign-in needs an interactive terminal".into());
    }
    let status = Command::new(program)
        .args(["auth", "login", "--standalone"])
        .current_dir("/tmp")
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!("OpenCode sign-in ended with {status}"));
    }
    if account()? {
        Ok(())
    } else {
        Err("OpenCode sign-in finished but no provider is connected".into())
    }
}

/// What reaches the turn loop: OpenCode's events, the end of its output, MCP requests.
enum Msg {
    Event(Value),
    Closed,
    Call(Value, mpsc::Sender<Value>),
}

/// The `bash` MCP server: `POST /mcp` on 127.0.0.1, JSON answers, no event stream.
struct Server {
    port: u16,
    token: String,
    done: Arc<AtomicBool>,
}

impl Server {
    fn start(sender: mpsc::Sender<Msg>) -> Result<Self, String> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("OpenCode MCP: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let token = crate::os::random_hex(16).map_err(|e| format!("OpenCode MCP token: {e}"))?;
        let done = Arc::new(AtomicBool::new(false));
        let (expected, stop) = (format!("Bearer {token}"), Arc::clone(&done));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    let (expected, sender) = (expected.clone(), sender.clone());
                    std::thread::spawn(move || connection(stream, &expected, &sender));
                }
            }
        });
        Ok(Self { port, token, done })
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        // Wakes the accept loop, which then ends.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: Option<&Value>) -> std::io::Result<()> {
    let body = body.map(Value::to_string).unwrap_or_default();
    let kind = if body.is_empty() {
        ""
    } else {
        "content-type: application/json\r\n"
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{kind}content-length: {}\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// One HTTP/1.1 connection, kept alive: each POST carries one JSON-RPC message.
fn connection(stream: TcpStream, expected: &str, sender: &mpsc::Sender<Msg>) {
    let _ = stream.set_read_timeout(Some(STALL));
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        // Lines are bounded: no newline within 64 KiB ends the connection.
        let mut line = |text: &mut String| reader.by_ref().take(64 * 1024).read_line(text);
        let mut start = String::new();
        if line(&mut start).unwrap_or(0) == 0 {
            return;
        }
        let (mut length, mut authorized, mut close, mut header_bytes) = (0usize, false, false, 0);
        loop {
            let mut header = String::new();
            let read = line(&mut header).unwrap_or(0);
            header_bytes += read;
            if read == 0 || header_bytes > 64 * 1024 {
                return;
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
                match name.as_str() {
                    "content-length" => length = value.parse().unwrap_or(usize::MAX),
                    "authorization" => authorized = value == expected,
                    "connection" => close = value.eq_ignore_ascii_case("close"),
                    _ => {}
                }
            }
        }
        let mut parts = start.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if !authorized {
            let _ = respond(&mut out, "401 Unauthorized", None);
            return;
        }
        if length > MAX_BODY {
            let _ = respond(&mut out, "413 Payload Too Large", None);
            return;
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let written = if path != "/mcp" {
            respond(&mut out, "404 Not Found", None)
        } else if method != "POST" {
            // No server-initiated stream: the client polls nothing.
            respond(&mut out, "405 Method Not Allowed", None)
        } else {
            match serde_json::from_slice::<Value>(&body) {
                Ok(request) if request["method"].is_string() && !request["id"].is_null() => {
                    let (reply, answer) = mpsc::channel();
                    match sender
                        .send(Msg::Call(request, reply))
                        .ok()
                        .and_then(|_| answer.recv().ok())
                    {
                        Some(response) => respond(&mut out, "200 OK", Some(&response)),
                        None => respond(&mut out, "503 Service Unavailable", None),
                    }
                }
                Ok(_) => respond(&mut out, "202 Accepted", None),
                Err(_) => respond(&mut out, "400 Bad Request", None),
            }
        };
        if written.is_err() || close {
            return;
        }
    }
}

/// `step_finish` tokens as the journal counts them.
fn usage(part: &Value) -> (Value, u64, u64) {
    let tokens = &part["tokens"];
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let (input, output, reasoning) = (
        n(&tokens["input"]),
        n(&tokens["output"]),
        n(&tokens["reasoning"]),
    );
    let (read, write) = (n(&tokens["cache"]["read"]), n(&tokens["cache"]["write"]));
    let counts = json!({"input_tokens": input, "output_tokens": output + reasoning,
        "cache_read_input_tokens": read, "cache_creation_input_tokens": write});
    (counts, input + output + reasoning + read + write, reasoning)
}

/// The last line OpenCode wrote on stderr, at most 300 characters.
fn tail(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default();
    line.chars().take(300).collect()
}

/// The backend. Both fields are found from the environment when `None` (tests set them).
#[derive(Default)]
pub struct OpenCode {
    pub program: Option<PathBuf>,
    /// OpenCode's data home (its login): `data_home()` by default.
    pub data: Option<PathBuf>,
}

impl Backend for OpenCode {
    fn run(&mut self, h: &mut Harness, system: &str) -> Result<String, String> {
        if h.cfg.max_turns == 0 {
            return Ok("max_turns".into());
        }
        let program = match &self.program {
            Some(program) => program.clone(),
            None => program().map_err(|error| error.to_string())?,
        };
        let data = match &self.data {
            Some(data) => data.clone(),
            None => data_home().ok_or("OpenCode needs HOME to find its login")?,
        };
        // Resolve once for both the login check and this request. A named external
        // model is never rerouted to the local service.
        let local = local::load(&data)?;
        let selected = match local::select(local.as_ref(), &h.cfg.model)? {
            Some(selected) => {
                if !connected(&program, &data, local.as_ref())?
                    .iter()
                    .any(|id| id == local::PROVIDER)
                {
                    return Err("Connect orcharness-local with opencode auth login first.".into());
                }
                selected
            }
            None => h.cfg.model.clone(),
        };
        let model = model_arg(&selected, h.cfg.effort.as_deref())?;
        let root = match (&h.cfg.session, h.cfg.journal.parent()) {
            (Some(_), Some(dir)) if !dir.as_os_str().is_empty() => dir.join("opencode"),
            _ => h.engine_dir.join("opencode"),
        };
        create_dirs(&root)?;
        // The OpenCode session of this Bash session, once OpenCode has named it.
        let session_file = h.cfg.session.as_ref().map(|_| root.join("session"));
        let bound =
            crate::daemon::guarded_thread("opencode", session_file.as_deref(), h.cfg.resume)?;
        let mut session = bound.clone().or_else(|| {
            session_file
                .as_ref()
                .and_then(|file| std::fs::read_to_string(file).ok())
                .and_then(|text| session_id(text.trim()).map(str::to_owned))
        });
        let version = check_version(&program, &root)?;
        let (sender, messages) = mpsc::channel();
        let server = Server::start(sender.clone())?;
        h.sandbox.close_port(server.port);
        let zen = zen(&selected);
        let delegates = !h.cfg.delegates.is_empty();
        let mut content = config(
            &instructions(system, &h.cfg.workdir, delegates),
            &server.url(),
            &server.token,
            zen,
            delegates,
        );
        if let Some(local) = local {
            h.sandbox.close_port(local.port);
            if selected == local.id() {
                local.add_to(&mut content);
            }
        }
        let log = root.join("opencode.stderr");
        let stderr = std::fs::File::create(&log).map_err(|e| format!("OpenCode log: {e}"))?;
        let mut command = command(&program, &data, &root)?;
        command
            .env("OPENCODE_CONFIG_CONTENT", content.to_string())
            .args(["run", "--standalone", "--format", "json", "--archived"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr);
        if let Some(model) = &model {
            command.args(["--model", model]);
        }
        if let Some(id) = &session {
            command.args(["--session", id]);
        }
        // The call that the Stop cut, unanswered until OpenCode is gone (dropped after it): it would
        // ask its model again on any answer.
        let mut _unanswered = None;
        let mut agent = Agent::spawn(&mut command)?;
        let mut input = agent.0.stdin.take().expect("piped input");
        let task = h.first_message(session.is_none())?;
        // A task larger than the pipe never blocks the loop.
        std::thread::spawn(move || {
            let _ = input.write_all(task.as_bytes());
        });
        let stdout = agent.0.stdout.take().expect("piped output");
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(event) = serde_json::from_str(&line)
                    && sender.send(Msg::Event(event)).is_err()
                {
                    return;
                }
            }
            let _ = sender.send(Msg::Closed);
        });
        h.start(
            json!({"backend": "opencode", "version": version,
            "model": model, "session": session, "auth": "opencode",
            "engine_compaction": "off (compaction.auto false)",
            // Tools the model sees besides bash: `read` (refused) on OpenCode Zen.
            "defined_tools": if zen { json!([TOOL, "read"]) } else { json!([TOOL]) }}),
            &[agent::tools(h.cfg), if zen { vec!["read"] } else { vec![] }].concat(),
        )?;
        // The request being answered, from its first sign to its `step_finish`: OpenCode's
        // output can reach the harness after the step's bash call (measured on Linux).
        let (mut step, mut requests, mut cost) = (None::<u32>, 0u32, None::<f64>);
        let (mut text, mut answer) = (String::new(), String::new());
        let (mut progress, mut started) = (Instant::now(), false);
        loop {
            if let Some(file) = h.cfg.stop_file.as_ref().filter(|f| f.exists()) {
                let lag = file.metadata().and_then(|m| m.modified()).ok();
                let lag = lag
                    .and_then(|t| t.elapsed().ok())
                    .map_or(0, |d| d.as_millis());
                let _ = std::fs::remove_file(file);
                h.sandbox.end_background(false);
                h.write(json!({"role": "stop", "turn": h.totals.turns, "lag_ms": lag as u64}))?;
                return Ok("stopped".into());
            }
            let silence = if started { STALL } else { STARTUP };
            if progress.elapsed() > silence {
                let error = format!("OpenCode sent nothing for {} s", silence.as_secs());
                h.write(json!({"role": "error", "error": error, "stderr": tail(&log)}))?;
                return Err(error);
            }
            let message = match messages.recv_timeout(Duration::from_millis(50)) {
                Ok(message) => message,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("OpenCode output and MCP server both ended".into());
                }
            };
            (progress, started) = (Instant::now(), true);
            let event = match message {
                Msg::Call(request, reply) => {
                    if request["method"] == "tools/call" && step.is_none() {
                        requests += 1;
                        if requests > h.cfg.max_turns {
                            return Ok("max_turns".into());
                        }
                        (step, text) = (Some(h.next_turn()), String::new());
                    }
                    let (response, stop) = tools::answer(h, &request)?;
                    if h.cfg.stopping() {
                        _unanswered = Some(reply);
                        continue;
                    }
                    let _ = reply.send(response);
                    progress = Instant::now();
                    match stop {
                        Some(stop) => return Ok(stop.into()),
                        None => continue,
                    }
                }
                Msg::Closed => {
                    let status = agent.wait_for(Duration::from_secs(5));
                    if status.is_some_and(|s| s.success()) && requests > 0 {
                        h.write(json!({"role": "result", "text": answer, "total_cost_usd": cost}))?;
                        return Ok("end_turn".into());
                    }
                    let error = match status {
                        Some(status) if status.success() => {
                            "OpenCode ended without a model request".into()
                        }
                        Some(status) => {
                            format!("OpenCode exited ({status}) before its turn completed")
                        }
                        None => "OpenCode closed its output before its turn completed".into(),
                    };
                    h.write(json!({"role": "error", "error": error, "stderr": tail(&log)}))?;
                    let detail = tail(&log);
                    return Err(if detail.is_empty() {
                        error
                    } else {
                        format!("{error}: {}", h.redactor.apply(&detail))
                    });
                }
                Msg::Event(event) => event,
            };
            if let Some(expected) = &bound
                && let Some(actual) = event.get("sessionID")
                && actual != expected
            {
                return Err("OpenCode did not resume the requested conversation.".into());
            }
            if session.is_none()
                && let (Some(file), Some(id)) = (
                    &session_file,
                    event["sessionID"].as_str().and_then(session_id),
                )
            {
                std::fs::write(file, id).map_err(|e| format!("OpenCode session: {e}"))?;
                session = Some(id.to_owned());
            }
            let part = &event["part"];
            let kind = event["type"].as_str().unwrap_or_default();
            if step.is_none() && ["step_start", "text", "step_finish"].contains(&kind) {
                requests += 1;
                if requests > h.cfg.max_turns {
                    return Ok("max_turns".into());
                }
                (step, text) = (Some(h.next_turn()), String::new());
            }
            let turn = step.unwrap_or(h.totals.turns);
            match kind {
                "text" => {
                    let delta = part["text"].as_str().unwrap_or_default();
                    text.push_str(delta);
                    if h.cfg.stop_file.is_some() && h.cfg.policy.secrets.is_empty() {
                        h.write(json!({"role": "text_delta", "text": delta}))?;
                    }
                }
                // OpenCode compacted its session although asked not to: said, not hidden.
                kind if kind.contains("compaction") => {
                    h.write(json!({"role": "engine_compaction", "turn": turn, "event": kind}))?;
                }
                "tool_use"
                    if part["tool"] != TOOL && !(delegates && part["tool"] == DELEGATE_TOOL) =>
                {
                    h.write(json!({"role": "error", "turn": turn, "phase": "tool_check",
                        "error": format!("OpenCode ran a tool of its own: {}", part["tool"])}))?;
                    return Ok("tool_check".into());
                }
                "step_finish" => {
                    step = None;
                    let (counts, total, reasoning) = usage(part);
                    if let Some(price) = part["cost"].as_f64() {
                        *cost.get_or_insert(0.0) += price;
                    }
                    h.log_request(
                        turn,
                        &counts,
                        &Value::Null,
                        json!({"model": (!selected.is_empty()).then(|| selected.clone()), "message_id": part["messageID"],
                            "request_tokens": total, "reasoning_tokens": reasoning,
                            "stop_reason": part["reason"], "cost_usd": part["cost"]}),
                    )?;
                    if !text.trim().is_empty() {
                        answer = text.clone();
                    }
                }
                "error" => {
                    let error = &event["error"];
                    let kind = error["type"].as_str().unwrap_or("error");
                    let message = error["message"].as_str().unwrap_or("unknown error");
                    let hint = match kind {
                        "provider.free-limit" => {
                            ". OpenCode Zen's free quota is reached, or the request missed the read \
                             tool it requires: sign in to a provider with opencode auth login and \
                             choose one of its models"
                        }
                        _ => "",
                    };
                    h.write(json!({"role": "error", "turn": turn, "phase": "opencode",
                        "type": kind, "error": message}))?;
                    return Err(format!("OpenCode {kind}: {message}{hint}"));
                }
                _ => {}
            }
        }
    }
}

mod local;
#[cfg(test)]
mod tests;
