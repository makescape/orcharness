//! Any agent of the Agent Client Protocol (`--backend acp --agent <id>`), found on the machine
//! or declared by the user (`orcharness-acp-agents`): JSON-RPC over its standard input and
//! output, this harness being the client. No agent is known here by name.
//!
//! An ACP agent comes with tools of its own, and the protocol does not list them. What holds
//! for every one of them:
//! - the system confines its process ([`confine`]): it reads neither the project nor the user's
//!   home, but its program and its sign-in, and writes in its own folder and that sign-in only;
//! - it gets our `bash` (and `delegate`) as an MCP server, through a relay of this binary
//!   ([`relay`]) that speaks on the only transport every agent has;
//! - when it asks before it acts, our tools are let through and its own refused. One of its
//!   tools that acted without asking, on that empty view, is cut. Either way its model is told
//!   to go on with ours; one that insists stops the run (`tool_check`).

use crate::acp_agents::Found;
use crate::agent::{Backend, Harness};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Our MCP server, a word no command nor other server holds: a permission request names it.
const SERVER: &str = "obtools";
/// The relay's argument, and the variable of its token.
pub const RELAY: &str = "acp-tools";
const TOKEN: &str = "ORCHARNESS_BASH_TOOLS_TOKEN";
const PROTOCOL_VERSION: u64 = 1;
const STARTUP: Duration = Duration::from_secs(120);
/// Silence that ends a turn, as for the other engines.
const STALL: Duration = Duration::from_secs(1800);
/// What an agent told to stop gets to end its turn.
const GRACE: Duration = Duration::from_secs(3);
/// How long the result of the command that the Stop cut waits after `session/cancel`: the agent
/// reads them on two channels, and would ask its model again on a result read first.
const CUT_LATE: Duration = Duration::from_secs(1);
/// How often a call that runs says so: clients count the silence of a call.
const PROGRESS: Duration = Duration::from_secs(10);
/// The earlier conversation given to an agent that cannot load its session, at most.
const HISTORY: usize = 96 * 1024;
/// Kinds of tool that change something or run a program.
const ACTS: [&str; 4] = ["execute", "edit", "delete", "move"];
/// How many times a model that used its own tools is told to go on with ours.
const REMINDERS: u32 = 3;

pub struct Acp;

// Each daemon and each runner is its own process. Even a models-only command
// (no task folder of its own) must keep clear of the host's private data.
static PRIVATE: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();

pub(crate) fn keep_data(data: &Path) {
    let _ = PRIVATE.set(vec![data.to_owned()]);
}

pub(crate) fn keep_run(cfg: &crate::agent::Config) {
    let mut paths = vec![
        cfg.workdir.clone(),
        cfg.skills_dir.clone(),
        cfg.journal.clone(),
    ];
    paths.extend(cfg.account_home.clone());
    paths.extend(cfg.project.clone());
    paths.extend(cfg.copies.clone());
    if std::env::var_os(crate::daemon::WATCH_PARENT).is_some() {
        // The daemon puts its journal and copies below the same session.
        let Some(run) = cfg.journal.parent() else {
            return;
        };
        let Some(data) = run.parent() else { return };
        if !data.is_absolute() || cfg.copies.as_deref().and_then(Path::parent) != Some(run) {
            return;
        }
        paths.push(data.to_owned());
    }
    let _ = PRIVATE.set(paths);
}

const INSTALL_ELSEWHERE: &str = "Install the ACP agent in a dedicated Python environment outside the project, harness data and login folders.";

fn protected() -> Result<Vec<PathBuf>, String> {
    let mut paths = PRIVATE.get().ok_or(INSTALL_ELSEWHERE)?.clone();
    paths.extend(crate::acp_agents::config_dir());
    for home in [
        std::env::var_os("HOME").map(PathBuf::from),
        crate::os::account_home(),
    ]
    .into_iter()
    .flatten()
    {
        paths.extend(
            [
                ".claude",
                ".codex",
                ".grok",
                ".ssh",
                ".gnupg",
                "Library/Keychains",
            ]
            .map(|name| home.join(name)),
        );
        paths.extend(crate::opencode::login_paths(&home));
    }
    for name in ["CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
        paths.extend(
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
        );
    }
    Ok(paths)
}

/// What reaches the loop: the agent's lines, the end of its output, a call of our tools.
enum Msg {
    Line(Value),
    Closed,
    Call(Value, Sender<Value>),
}

/// Why a wait ended without its answer.
enum End {
    /// The run stops for this reason.
    Stop(&'static str),
    Broken(String),
}

impl From<String> for End {
    fn from(error: String) -> Self {
        End::Broken(error)
    }
}

/// The agent's folder: its home, where its sign-in is linked, its temporary files and the empty
/// folder it opens its session in.
struct Place {
    root: PathBuf,
    /// What of the user's home it reads and writes.
    links: Vec<PathBuf>,
    /// Where our tools are served; none: it opens a session for its models alone.
    socket: Option<PathBuf>,
}

impl Place {
    fn prepare(root: PathBuf, found: &Found, socket: Option<&Path>) -> Result<Self, String> {
        let fail = |error: std::io::Error| format!("{} folder: {error}", found.agent.name);
        for name in ["home", "tmp", "workspace"] {
            crate::os::private_dir(std::fs::DirBuilder::new().recursive(true))
                .create(root.join(name))
                .map_err(fail)?;
        }
        let root = root.canonicalize().map_err(fail)?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut links = Vec::new();
        for (place, real) in home.map_or_else(Vec::new, |home| found.agent.links(&home)) {
            let real = real.canonicalize().map_err(fail)?;
            let link = root.join("home").join(place);
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).map_err(fail)?;
            }
            // One of an earlier turn, or of a sign-in that moved.
            if link.symlink_metadata().is_ok_and(|info| info.is_symlink()) {
                std::fs::remove_file(&link).map_err(fail)?;
            }
            if !link.exists() {
                crate::os::link(&real, &link).map_err(fail)?;
                links.push(real);
            }
        }
        // Under its real name, as the system matches it.
        let socket = socket.and_then(|path| {
            let folder = path.parent()?.canonicalize().ok()?;
            Some(folder.join(path.file_name()?))
        });
        Ok(Self {
            root,
            links,
            socket,
        })
    }

    fn reads(
        &self,
        program: &Path,
        path: impl Iterator<Item = PathBuf>,
        installation: Vec<PathBuf>,
        projects: &[&Path],
        private: &[PathBuf],
    ) -> Result<Vec<PathBuf>, String> {
        let Some(config) = installation.first() else {
            return Ok(programs(program, path));
        };
        let prefix = config.parent().ok_or(INSTALL_ELSEWHERE)?;
        let protected = self
            .links
            .iter()
            .chain([&self.root])
            .chain(private)
            .map(PathBuf::as_path);
        for path in protected.chain(projects.iter().copied()) {
            let path = crate::resolved(path).map_err(|_| INSTALL_ELSEWHERE)?;
            if prefix.starts_with(&path) || path.starts_with(prefix) {
                return Err(INSTALL_ELSEWHERE.into());
            }
        }
        // An activated environment may also be on PATH. Do not turn bin into
        // a grant for all its libraries or libexec. PATH itself stays intact.
        let outside =
            path.filter(|dir| !dir.canonicalize().is_ok_and(|dir| dir.starts_with(prefix)));
        let mut reads = programs(program, outside);
        // A wider lookup path (or an outer node_modules) cannot stand for this installation.
        reads.retain(|path| !prefix.starts_with(path));
        reads.extend(installation);
        reads.sort();
        reads.dedup();
        Ok(reads)
    }

    fn command(&self, found: &Found, projects: &[&Path]) -> Result<Command, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let installation = found.python_installation();
        let private = if installation.is_empty() {
            Vec::new()
        } else {
            protected()?
        };
        let mut reads = self.reads(
            &found.program,
            std::env::split_paths(&path),
            installation,
            projects,
            &private,
        )?;
        reads.push(relay_program()?);
        let (program, leading) = confine(self, &reads, projects, &found.program)?;
        let mut command = crate::native::command(&program);
        command.args(leading).args(&found.agent.args);
        for name in &found.agent.inherit {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .envs(&found.agent.env)
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env_remove("XDG_RUNTIME_DIR")
            .current_dir(self.root.join("workspace"));
        Ok(command)
    }
}

/// The relay an agent starts is this binary, under its real name: read by the agent, Linux's
/// `/proc/self/exe` is the agent's own program.
fn relay_program() -> Result<PathBuf, String> {
    let exe = crate::os::self_exe().and_then(|exe| exe.canonicalize());
    exe.map_err(|error| format!("this executable: {error}"))
}

/// What an agent's program needs of the denied folders: its package, and the programs and
/// libraries of the PATH, where its interpreter is.
fn programs(program: &Path, path: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut reads = vec![program.to_path_buf()];
    if let Ok(real) = program.canonicalize() {
        let packages = real.ancestors().filter(|dir| dir.ends_with("node_modules"));
        // The outermost `node_modules`, whose packages use one another.
        match (packages.last(), real.parent()) {
            (Some(packages), _) => reads.push(packages.into()),
            (None, Some(folder)) => reads.push(folder.into()),
            _ => reads.push(real.clone()),
        }
    }
    for dir in path.filter(|dir| dir.is_absolute() && dir.is_dir()) {
        if dir.ends_with("bin")
            && let Some(prefix) = dir.parent()
        {
            reads.extend(["lib", "libexec"].map(|name| prefix.join(name)));
        }
        reads.push(dir);
    }
    let mut reads: Vec<PathBuf> = reads
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    reads.sort();
    reads.dedup();
    reads
}

/// The program and first arguments that run `program` confined. No way to confine: no agent.
#[cfg(target_os = "macos")]
fn confine(
    place: &Place,
    reads: &[PathBuf],
    projects: &[&Path],
    program: &Path,
) -> Result<(String, Vec<std::ffi::OsString>), String> {
    let (root, links) = (&place.root, &place.links);
    let socket = place.socket.as_deref();
    let profile = crate::seatbelt::agent_profile(root, links, reads, projects, socket)?;
    let leading = vec!["-p".into(), profile.into(), program.into()];
    Ok(("/usr/bin/sandbox-exec".into(), leading))
}

#[cfg(not(target_os = "macos"))]
fn confine(
    place: &Place,
    reads: &[PathBuf],
    projects: &[&Path],
    program: &Path,
) -> Result<(String, Vec<std::ffi::OsString>), String> {
    let program = program.as_os_str().to_owned();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut leading = mounts(place, reads, projects, home.as_deref());
    leading.push(program);
    Ok(("bwrap".into(), leading))
}

/// Bubblewrap's arguments: the machine read-only, the homes and the project empty, then what the
/// agent has of them. The empty folders end read-only: a file written there would vanish with the
/// agent, which believed it was kept.
#[cfg(any(test, not(target_os = "macos")))]
fn mounts(
    place: &Place,
    reads: &[PathBuf],
    projects: &[&Path],
    home: Option<&Path>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = ["--die-with-parent", "--ro-bind", "/", "/"]
        .into_iter()
        .chain(["--dev", "/dev", "--proc", "/proc", "--unshare-pid"])
        .map(Into::into)
        .collect();
    // Other programs' sockets are in the last two.
    let mut empty: Vec<&Path> = ["/home", "/root", "/tmp", "/run/user"]
        .map(Path::new)
        .into();
    empty.extend(home);
    empty.extend(projects);
    empty.retain(|dir| dir.is_dir());
    for dir in &empty {
        args.extend(["--tmpfs".into(), (*dir).into()]);
    }
    let binds = reads.iter().map(|path| ("--ro-bind-try", path));
    let own = place.links.iter().chain([&place.root]).chain(&place.socket);
    for (how, path) in binds.chain(own.map(|path| ("--bind", path))) {
        args.extend([how.into(), path.into(), path.into()]);
    }
    // Last, once what is mounted in them has its place there. It stays as it was mounted.
    for dir in empty {
        args.extend(["--remount-ro".into(), dir.into()]);
    }
    args.push("--".into());
    args
}

/// Our tools on a Unix socket of the run's private folder, for the relay the agent starts.
struct Tools {
    socket: PathBuf,
    token: String,
}

impl Tools {
    fn serve(socket: PathBuf, sender: Sender<Msg>) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket);
        let listener = crate::os::at_socket_path(&socket, |path| UnixListener::bind(path))
            .map_err(|error| format!("ACP tools: {error}"))?;
        let token = crate::os::random_hex(16).map_err(|error| format!("ACP tools: {error}"))?;
        let expected = token.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let (expected, sender) = (expected.clone(), sender.clone());
                std::thread::spawn(move || relayed(stream, &expected, &sender));
            }
        });
        Ok(Self { socket, token })
    }

    /// The server as `session/new` takes it.
    fn server(&self) -> Result<Value, String> {
        Ok(
            json!({"name": SERVER, "command": relay_program()?, "args": [RELAY, self.socket],
            "env": [{"name": TOKEN, "value": self.token}]}),
        )
    }
}

/// One relay: its token, then a JSON-RPC message a line. Requests are answered as they end.
fn relayed(stream: UnixStream, expected: &str, sender: &Sender<Msg>) {
    let Ok(out) = stream.try_clone().map(|out| Arc::new(Mutex::new(out))) else {
        return;
    };
    let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
    if lines.next().as_deref() != Some(expected) {
        return;
    }
    for line in lines {
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if request["id"].is_null() || !request["method"].is_string() {
            continue;
        }
        let (out, sender) = (Arc::clone(&out), sender.clone());
        std::thread::spawn(move || {
            let say = |message: &Value| writeln!(out.lock().unwrap(), "{message}").is_ok();
            let token = request["params"]["_meta"]["progressToken"].clone();
            let (reply, answer) = channel();
            if sender.send(Msg::Call(request, reply)).is_err() {
                return;
            }
            for step in 1u32.. {
                match answer.recv_timeout(PROGRESS) {
                    Ok(answer) => {
                        say(&answer);
                        return;
                    }
                    Err(RecvTimeoutError::Timeout) if token.is_null() => {}
                    Err(RecvTimeoutError::Timeout) => {
                        let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress",
                            "params": {"progressToken": token, "progress": step}});
                        if !say(&progress) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
    }
}

/// `orcharness-bash acp-tools <socket>`: the MCP server the agent starts, its standard input and
/// output on the run's socket.
pub fn relay(socket: &Path) -> std::io::Result<()> {
    let token = std::env::var(TOKEN).map_err(std::io::Error::other)?;
    let mut stream = crate::os::at_socket_path(socket, |path| UnixStream::connect(path))?;
    writeln!(stream, "{token}")?;
    let mut answers = stream.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut stream);
        // The agent closed it: nothing more is asked.
        let _ = stream.shutdown(std::net::Shutdown::Write);
    });
    let mut out = std::io::stdout().lock();
    let mut chunk = [0; 16 * 1024];
    loop {
        match std::io::Read::read(&mut answers, &mut chunk)? {
            0 => return Ok(()),
            n => {
                out.write_all(&chunk[..n])?;
                out.flush()?;
            }
        }
    }
}

/// The agent's process and what it says.
struct Agent {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Msg>,
    name: String,
    next: u64,
    stderr: PathBuf,
}

impl Drop for Agent {
    fn drop(&mut self) {
        crate::os::kill_group(self.child.id());
        let _ = self.child.wait();
    }
}

impl Agent {
    fn start(
        found: &Found,
        place: &Place,
        projects: &[&Path],
        (sender, messages): (Sender<Msg>, Receiver<Msg>),
    ) -> Result<Self, String> {
        let name = found.agent.name.clone();
        let fail = |error: std::io::Error| format!("{name} could not start: {error}");
        let stderr = place.root.join("stderr");
        let mut command = place.command(found, projects)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&stderr).map_err(fail)?);
        let mut child = crate::os::detach(&mut command).spawn().map_err(fail)?;
        let input = child.stdin.take().expect("piped input");
        let output = child.stdout.take().expect("piped output");
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(line) = serde_json::from_str(&line)
                    && sender.send(Msg::Line(line)).is_err()
                {
                    return;
                }
            }
            let _ = sender.send(Msg::Closed);
        });
        Ok(Self {
            child,
            input,
            messages,
            name,
            next: 0,
            stderr,
        })
    }

    /// A closed pipe is told by the end of the output, with why.
    fn send(&mut self, message: Value) {
        let _ = writeln!(self.input, "{message}").and_then(|()| self.input.flush());
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn answer(&mut self, id: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn unsupported(&mut self, message: &Value) {
        self.send(json!({"jsonrpc": "2.0", "id": message["id"], "error": {
            "code": -32601, "message": format!("{} is not supported", message["method"])}}));
    }

    fn ended(&self) -> String {
        let text = std::fs::read_to_string(&self.stderr).unwrap_or_default();
        let last = text.lines().rev().find(|line| !line.trim().is_empty());
        let last: String = last.unwrap_or_default().chars().take(300).collect();
        match last.is_empty() {
            true => format!("{} ended before its turn", self.name),
            false => format!("{} ended before its turn: {last}", self.name),
        }
    }

    /// What `initialize` and `session/new` refuse, for the user.
    fn refused(&self, error: &Value) -> String {
        let words = error["message"].as_str().unwrap_or("unknown error");
        let detail = [
            &error["data"]["message"],
            &error["data"]["details"],
            &error["data"],
        ];
        let detail = detail.into_iter().find_map(Value::as_str);
        let detail = detail.filter(|detail| *detail != words);
        let detail = detail.map(|detail| format!(" ({detail})"));
        let said = format!("{}: {words}{}", self.name, detail.unwrap_or_default());
        // The protocol's `auth_required`.
        match error["code"] == -32000 {
            true => format!(
                "{said}. Sign in with {}'s own program, then try again.",
                self.name
            ),
            false => said,
        }
    }

    fn initialize(&mut self) -> u64 {
        // No file nor terminal of ours: its model has our `bash`.
        self.request(
            "initialize",
            json!({"protocolVersion": PROTOCOL_VERSION, "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                "clientInfo": {"name": "orcharness-bash", "title": "Orcharness Bash",
                    "version": env!("CARGO_PKG_VERSION")}}),
        )
    }
}

/// The models of the answer that opened a session, as the daemon lists them.
fn offered(session: &Value) -> Vec<Value> {
    if let Some(models) = session["models"]["availableModels"].as_array() {
        let current = &session["models"]["currentModelId"];
        let model = |model: &Value| {
            json!({"id": model["modelId"], "name": model["name"],
            "isDefault": model["modelId"] == *current})
        };
        return models.iter().map(model).collect();
    }
    let Some(option) = option(session, "model") else {
        return Vec::new();
    };
    // Options, or groups of them.
    let options = option["options"].as_array().into_iter().flatten();
    let options = options.flat_map(|entry| match entry["options"].as_array() {
        Some(group) => group.iter().collect(),
        None => vec![entry],
    });
    options
        .map(|entry| {
            json!({"id": entry["value"], "name": entry["name"],
            "isDefault": entry["value"] == option["currentValue"]})
        })
        .collect()
}

fn option<'v>(session: &'v Value, category: &str) -> Option<&'v Value> {
    let options = session["configOptions"].as_array()?;
    options.iter().find(|option| option["category"] == category)
}

/// Kernel names an agent's own choice "default". Only interpret that alias
/// in the absence of both ACP selectors, since it is also a valid model id.
fn agent_chooses_model(session: &Value, wanted: &str) -> bool {
    wanted.is_empty()
        || (wanted == "default"
            && session["models"].is_null()
            && option(session, "model").is_none())
}

/// Both discovery and a turn require the same protocol before opening or loading a session.
fn session_params(initialize: &Value, cwd: &Path) -> Result<Value, String> {
    if initialize["protocolVersion"].as_u64() != Some(PROTOCOL_VERSION) {
        return Err(format!(
            "This agent must support ACP protocol version {PROTOCOL_VERSION}."
        ));
    }
    Ok(json!({"cwd": cwd, "mcpServers": []}))
}

/// The models of `found`, from a session it opens for that alone.
pub fn models(found: &Found) -> Result<Vec<Value>, String> {
    let root = crate::agent::RunDir(std::env::temp_dir().join(format!(
        "obash-acp-{}-{}",
        std::process::id(),
        crate::os::random_hex(4).map_err(|error| error.to_string())?
    )));
    let place = Place::prepare(root.0.clone(), found, None)?;
    let nowhere = place.root.join("workspace");
    let mut agent = Agent::start(found, &place, &[&nowhere], channel())?;
    let wait = |agent: &mut Agent, id: u64| {
        let until = Instant::now() + STARTUP;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match agent.messages.recv_timeout(left) {
                Ok(Msg::Line(line)) if line["method"].is_string() => {
                    if !line["id"].is_null() {
                        agent.unsupported(&line);
                    }
                }
                Ok(Msg::Line(line)) if line["id"] == id => {
                    return match line.get("result") {
                        Some(result) => Ok(result.clone()),
                        None => Err(agent.refused(&line["error"])),
                    };
                }
                Ok(Msg::Line(_) | Msg::Call(..)) => {}
                Ok(Msg::Closed) | Err(RecvTimeoutError::Disconnected) => return Err(agent.ended()),
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("{} did not answer", agent.name));
                }
            }
        }
    };
    let id = agent.initialize();
    let params = session_params(&wait(&mut agent, id)?, &nowhere)?;
    let id = agent.request("session/new", params);
    Ok(offered(&wait(&mut agent, id)?))
}

/// Whether the agent tried a tool of its own since its last prompt.
#[derive(Clone, Copy, Default, PartialEq)]
enum Stray {
    #[default]
    No,
    /// One was refused: some agents end their turn on that.
    Refused,
    /// One ran, and the prompt was cut: whatever it says it ended on.
    Cut,
}

/// A call the agent told of.
#[derive(Default)]
struct Open {
    kind: String,
    title: String,
    /// We ran something for it, or refused it.
    settled: bool,
}

struct Turn<'r, 'a> {
    h: &'r mut Harness<'a>,
    agent: Agent,
    session: String,
    open: HashMap<String, Open>,
    strayed: Stray,
    /// The words since the last call, and those of its reasoning.
    text: String,
    thought: String,
    words: u32,
    /// The model request being answered, for the journal.
    request: Option<u32>,
    /// The session's earlier turns come back as it loads.
    replaying: bool,
    /// Input, output, cache read, cache written, once the agent told any.
    spent: Option<[u64; 4]>,
    cost: Option<f64>,
    context: (Value, Value),
}

/// The tokens of a prompt's answer: `usage`, or where some agents put it. The input then holds
/// what was read from a cache, or not: the total tells.
fn spent(end: &Value) -> Option<[u64; 4]> {
    let usage = [&end["usage"], &end["_meta"]["usage"]];
    let usage = usage.into_iter().find(|usage| usage.is_object())?;
    let n = |key: &str| usage[key].as_u64().unwrap_or(0);
    let (input, output) = (n("inputTokens"), n("outputTokens"));
    let (read, written) = (n("cachedReadTokens"), n("cachedWriteTokens"));
    Some(match n("totalTokens") == input + output {
        true => [input.saturating_sub(read + written), output, read, written],
        false => [input, output + n("thoughtTokens"), read, written],
    })
}

impl Turn<'_, '_> {
    /// The answer to the request `id`; everything else the agent says meanwhile is dealt with.
    fn wait(&mut self, id: u64, silence: Duration) -> Result<Value, End> {
        let mut heard = Instant::now();
        let mut stopped: Option<Instant> = None;
        let mut unsent: Option<(Sender<Value>, Value)> = None;
        loop {
            if stopped.is_none()
                && let Some(file) = self.h.cfg.stop_file.as_ref().filter(|file| file.exists())
            {
                let _ = std::fs::remove_file(file);
                self.h.sandbox.end_background(false);
                let turn = self.h.totals.turns;
                self.h.write(json!({"role": "stop", "turn": turn}))?;
                if self.session.is_empty() {
                    return Err(End::Stop("stopped"));
                }
                let cancel = json!({"jsonrpc": "2.0", "method": "session/cancel",
                    "params": {"sessionId": self.session}});
                self.agent.send(cancel);
                stopped = Some(Instant::now());
            }
            if stopped.is_some_and(|at| at.elapsed() > GRACE) {
                return Err(End::Stop("stopped"));
            }
            // For an agent that waits for its call before it ends.
            if stopped.is_some_and(|at| at.elapsed() > CUT_LATE)
                && let Some((reply, answer)) = unsent.take()
            {
                let _ = reply.send(answer);
            }
            if heard.elapsed() > silence {
                let seconds = silence.as_secs();
                let error = format!("{} sent nothing for {seconds} s", self.agent.name);
                return Err(End::Broken(error));
            }
            let message = match self.agent.messages.recv_timeout(Duration::from_millis(50)) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => Msg::Closed,
            };
            heard = Instant::now();
            match message {
                Msg::Closed if stopped.is_some() => return Err(End::Stop("stopped")),
                Msg::Closed => return Err(End::Broken(self.agent.ended())),
                Msg::Call(request, reply) => {
                    let (answer, stop) = self.call(&request)?;
                    match self.h.cfg.stopping() {
                        true => unsent = Some((reply, answer)),
                        false => drop(reply.send(answer)),
                    }
                    // The command's time is not the agent's silence.
                    heard = Instant::now();
                    if let Some(stop) = stop {
                        return Err(End::Stop(stop));
                    }
                }
                Msg::Line(line) if line["method"].is_string() => self.told(&line)?,
                Msg::Line(line) if line["id"] == id => {
                    if stopped.is_some() {
                        return Err(End::Stop("stopped"));
                    }
                    return match line.get("result") {
                        Some(result) => Ok(result.clone()),
                        None => Err(End::Broken(self.agent.refused(&line["error"]))),
                    };
                }
                Msg::Line(_) => {}
            }
        }
    }

    /// A call of our tools.
    fn call(&mut self, request: &Value) -> Result<(Value, Option<&'static str>), End> {
        if request["method"] == "tools/call" {
            self.asks()?;
            self.say()?;
            // The protocol does not say which call of the agent asked for it.
            self.open.values_mut().for_each(|call| call.settled = true);
        }
        Ok(crate::tools::answer(self.h, request)?)
    }

    /// The model answers: a request of the run opens.
    fn asks(&mut self) -> Result<(), End> {
        if self.request.is_none() {
            let turn = self.h.next_turn();
            if turn > self.h.cfg.max_turns {
                return Err(End::Stop("max_turns"));
            }
            self.request = Some(turn);
        }
        Ok(())
    }

    /// A request or a notification of the agent.
    fn told(&mut self, message: &Value) -> Result<(), End> {
        let params = &message["params"];
        match message["method"].as_str().unwrap_or_default() {
            "session/update" if !self.replaying => self.update(&params["update"]),
            "session/request_permission" => {
                let call = &params["toolCall"];
                let (answer, allowed) = permission(params);
                if !allowed && let Some(id) = call["toolCallId"].as_str() {
                    if self.strayed == Stray::No {
                        self.strayed = Stray::Refused;
                    }
                    self.open.entry(id.into()).or_default().settled = true;
                    self.h.write(json!({"role": "denied", "source": "harness",
                        "tool": call["title"], "kind": call["kind"]}))?;
                }
                self.agent.answer(&message["id"], answer);
                Ok(())
            }
            _ => {
                if !message["id"].is_null() {
                    self.agent.unsupported(message);
                }
                Ok(())
            }
        }
    }

    fn update(&mut self, update: &Value) -> Result<(), End> {
        let words = update["content"]["text"].as_str().unwrap_or_default();
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" if !words.is_empty() => {
                self.asks()?;
                self.think()?;
                self.text.push_str(words);
                if self.h.cfg.stop_file.is_some() && self.h.cfg.policy.secrets.is_empty() {
                    let id = self.words_id();
                    self.h
                        .write(json!({"role": "text_delta", "text": words, "message_id": id}))?;
                }
            }
            "agent_thought_chunk" if !words.is_empty() => {
                self.asks()?;
                self.say()?;
                self.thought.push_str(words);
            }
            "tool_call" | "tool_call_update" => {
                self.asks()?;
                self.think()?;
                self.say()?;
                self.track(update)?;
            }
            "usage_update" => {
                self.context = (update["used"].clone(), update["size"].clone());
                if update["cost"]["currency"] == "USD" {
                    self.cost = update["cost"]["amount"].as_f64().or(self.cost);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// One of its own tools that changed something or ran a program, unasked: its turn is cut.
    fn track(&mut self, update: &Value) -> Result<(), End> {
        let Some(id) = update["toolCallId"].as_str() else {
            return Ok(());
        };
        let call = self.open.entry(id.into()).or_default();
        for (field, key) in [(&mut call.kind, "kind"), (&mut call.title, "title")] {
            if let Some(value) = update[key].as_str() {
                value.clone_into(field);
            }
        }
        // As soon as it runs: a long command would hold the turn.
        let acts = matches!(update["status"].as_str(), Some("in_progress" | "completed"));
        let own = ACTS.contains(&call.kind.as_str()) && !call.title.contains(SERVER);
        let stray = (acts && own && !call.settled && self.strayed != Stray::Cut).then(|| {
            json!({"role": "denied", "source": "harness", "late": true,
                "tool": call.title, "kind": call.kind})
        });
        if matches!(update["status"].as_str(), Some("completed" | "failed")) {
            self.open.remove(id);
        }
        if let Some(stray) = stray {
            self.strayed = Stray::Cut;
            self.h.write(stray)?;
            self.agent
                .send(json!({"jsonrpc": "2.0", "method": "session/cancel",
                "params": {"sessionId": self.session}}));
        }
        Ok(())
    }

    fn words_id(&self) -> String {
        format!("acp-{}", self.words)
    }

    /// What the model wrote before a call, told as the thread goes.
    fn say(&mut self) -> Result<(), String> {
        let text = std::mem::take(&mut self.text);
        if text.trim().is_empty() {
            return Ok(());
        }
        let (turn, id) = (self.h.totals.turns, self.words_id());
        self.words += 1;
        self.h
            .write(json!({"role": "said", "turn": turn, "text": text, "message_id": id}))
    }

    fn think(&mut self) -> Result<(), String> {
        let text = std::mem::take(&mut self.thought);
        if text.trim().is_empty() {
            return Ok(());
        }
        self.h.write(json!({"role": "reasoning", "text": text}))
    }

    /// The model of the run, among those the session offers.
    fn choose(&mut self, session: &Value) -> Result<Value, End> {
        let offered = offered(session);
        let wanted = self.h.cfg.model.clone();
        let current = offered.iter().find(|model| model["isDefault"] == true);
        if agent_chooses_model(session, &wanted) {
            return Ok(current.map_or(Value::Null, |model| model["id"].clone()));
        }
        if !offered.iter().any(|model| model["id"] == wanted.as_str()) {
            return Err(End::Broken(format!(
                "{} has no model {wanted:?}",
                self.agent.name
            )));
        }
        self.set(session, "model", &wanted)?;
        Ok(json!(wanted))
    }

    /// Sets the model, or the option of `category` when the agent has one.
    fn set(&mut self, session: &Value, category: &str, value: &str) -> Result<(), End> {
        let request = match option(session, category) {
            Some(option) => self.agent.request(
                "session/set_config_option",
                json!({"sessionId": self.session, "configId": option["id"], "value": value}),
            ),
            None if category == "model" => self.agent.request(
                "session/set_model",
                json!({"sessionId": self.session, "modelId": value}),
            ),
            None => return Ok(()),
        };
        self.wait(request, STARTUP).map(drop)
    }

    /// Opens the session: the earlier one when the agent keeps its sessions. `true`: it knows
    /// the conversation.
    fn open(
        &mut self,
        saved: Option<&str>,
        tools: &Tools,
        cwd: &Path,
    ) -> Result<(Value, bool), End> {
        let id = self.agent.initialize();
        let agent = self.wait(id, STARTUP)?;
        let mut params = session_params(&agent, cwd)?;
        params["mcpServers"] = json!([tools.server()?]);
        if let Some(saved) = saved.filter(|_| agent["agentCapabilities"]["loadSession"] == true) {
            params["sessionId"] = json!(saved);
            let id = self.agent.request("session/load", params.clone());
            self.replaying = true;
            let loaded = self.wait(id, STARTUP);
            self.replaying = false;
            match loaded {
                Ok(session) => {
                    saved.clone_into(&mut self.session);
                    return Ok((session, true));
                }
                Err(End::Stop(stop)) => return Err(End::Stop(stop)),
                // Gone: a new one, with what was said.
                Err(End::Broken(error)) => self
                    .h
                    .write(json!({"role": "session_lost", "error": error}))?,
            }
            params
                .as_object_mut()
                .expect("an object")
                .remove("sessionId");
        }
        let id = self.agent.request("session/new", params);
        let session = self.wait(id, STARTUP)?;
        let id = session["sessionId"].as_str();
        let id = id.ok_or_else(|| format!("{} opened no session", self.agent.name))?;
        id.clone_into(&mut self.session);
        Ok((session, false))
    }
}

/// The answer to a permission request, and whether it lets the call through: ours, and what
/// changes nothing. Its process sees neither the project nor the user's files.
fn permission(params: &Value) -> (Value, bool) {
    let call = &params["toolCall"];
    let ours = [&call["title"], &call["name"], &call["_meta"]]
        .into_iter()
        .any(|value| value.to_string().contains(SERVER));
    let harmless = matches!(call["kind"].as_str(), Some("read" | "search" | "think"));
    let wanted = match ours || harmless {
        true => ["allow_once", "allow_always"],
        false => ["reject_once", "reject_always"],
    };
    let options = params["options"].as_array().map_or(&[][..], Vec::as_slice);
    let chosen = wanted
        .iter()
        .find_map(|kind| options.iter().find(|option| option["kind"] == *kind));
    let outcome = match chosen {
        Some(option) => json!({"outcome": "selected", "optionId": option["optionId"]}),
        None => json!({"outcome": "cancelled"}),
    };
    let allowed = chosen.is_some() && (ours || harmless);
    (json!({"outcome": outcome}), allowed)
}

fn instructions(system: &str, workdir: &Path, delegates: bool) -> String {
    let more = match delegates {
        true => ", and `delegate`,",
        false => "",
    };
    format!(
        "{system}\n\nYour tools for this work are `bash`{more} of the MCP server `{SERVER}`. Its commands \
         run in the project directory {}. Your own shell, file and edit tools see an empty folder: they \
         are refused, so never use them.",
        workdir.display()
    )
}

/// What was said in the session, for an agent that starts another one: `(who, what)`.
type Said = Vec<(String, String)>;

fn earlier(said: &Said) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut room = HISTORY;
    for (who, text) in said.iter().rev() {
        let entry = format!("{who}:\n{text}");
        if entry.len() > room {
            kept.push("[earlier messages left out]".into());
            break;
        }
        room -= entry.len();
        kept.push(entry);
    }
    kept.reverse();
    format!(
        "The conversation so far:\n\n{}\n\nThe new message:\n",
        kept.join("\n\n")
    )
}

impl Backend for Acp {
    fn run(&mut self, h: &mut Harness, system: &str) -> Result<String, String> {
        if h.cfg.max_turns == 0 {
            return Ok("max_turns".into());
        }
        let found = h.cfg.agent.clone().ok_or("no ACP agent is named")?;
        let kept = h.cfg.session.is_some();
        let root = match h.cfg.journal.parent().filter(|_| kept) {
            Some(dir) => dir.join(format!("acp-{}", found.agent.id)),
            None => h.engine_dir.join("acp"),
        };
        let socket = h.engine_dir.join("tools.sock");
        let (sender, messages) = channel();
        let tools = Tools::serve(socket.clone(), sender.clone())?;
        let place = Place::prepare(root, &found, Some(&socket))?;
        // By our session's name: one that worked on another engine meanwhile has a new one.
        let name = h.cfg.session.as_deref().unwrap_or("run");
        let session_file = place.root.join(format!("{name}.session"));
        let said_file = place.root.join(format!("{name}.said.json"));
        let saved = std::fs::read_to_string(&session_file).ok();
        let said = std::fs::read(&said_file).ok();
        let said = said.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let mut said: Said = said.map_or_else(Vec::new, |value| {
            let entries = value.as_array().into_iter().flatten();
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            entries.map(|e| (text(&e[0]), text(&e[1]))).collect()
        });
        // The folder it works in through our `bash`, and the one that is a copy of.
        let mut projects = vec![&*h.cfg.workdir];
        projects.extend(h.cfg.project.as_deref());
        let agent = Agent::start(&found, &place, &projects, (sender, messages))?;
        let mut turn = Turn {
            h,
            agent,
            session: String::new(),
            open: HashMap::new(),
            strayed: Stray::No,
            text: String::new(),
            thought: String::new(),
            words: 1,
            request: None,
            replaying: false,
            spent: None,
            cost: None,
            context: (Value::Null, Value::Null),
        };
        let mut answer = String::new();
        let ended = turn.take(
            &tools,
            &place,
            saved.as_deref().filter(|_| kept),
            system,
            &mut said,
            &mut answer,
        );
        if kept {
            let entries: Vec<Value> = said.iter().map(|(who, text)| json!([who, text])).collect();
            let _ = std::fs::write(&session_file, &turn.session);
            std::fs::write(&said_file, json!(entries).to_string())
                .map_err(|error| format!("{} session: {error}", found.agent.name))?;
        }
        match ended {
            Ok(()) => Ok("end_turn".into()),
            Err(End::Stop(stop)) => Ok(stop.into()),
            Err(End::Broken(error)) => {
                let error = turn.h.redactor.apply(&error);
                let at = turn.h.totals.turns;
                turn.h
                    .write(json!({"role": "error", "turn": at, "error": error}))?;
                Err(error)
            }
        }
    }
}

impl Turn<'_, '_> {
    /// The whole turn: the session, the prompt, the answer.
    fn take(
        &mut self,
        tools: &Tools,
        place: &Place,
        saved: Option<&str>,
        system: &str,
        said: &mut Said,
        answer: &mut String,
    ) -> Result<(), End> {
        let (session, knows) = self.open(saved, tools, &place.root.join("workspace"))?;
        let model = self.choose(&session)?;
        if let Some(effort) = self.h.cfg.effort.clone() {
            self.set(&session, "thought_level", &effort)?;
        }
        let first = self.h.first_message(!knows)?;
        let task = self.h.cfg.task.clone();
        let mut text = first;
        if !knows {
            if !said.is_empty() {
                text = format!("{}{text}", earlier(said));
            }
            let (workdir, delegates) = (&self.h.cfg.workdir, !self.h.cfg.delegates.is_empty());
            text = format!("{}\n\n{text}", instructions(system, workdir, delegates));
        }
        self.h.start(
            json!({"backend": "acp", "agent_id": self.h.cfg.agent.as_ref().map(|a| &a.agent.id),
                "model": model, "session_loaded": knows}),
            &crate::agent::tools(self.h.cfg),
        )?;
        said.push(("User".into(), self.h.redactor.apply(&task)));
        let mut reminders = 0;
        let ended = loop {
            let prompt =
                json!({"sessionId": self.session, "prompt": [{"type": "text", "text": text}]});
            self.strayed = Stray::No;
            let id = self.agent.request("session/prompt", prompt);
            let ended = self.wait(id, STALL);
            if let Ok(end) = &ended
                && let Some(more) = spent(end)
            {
                let sums = self.spent.get_or_insert_default();
                sums.iter_mut().zip(more).for_each(|(sum, n)| *sum += n);
            }
            let again = match (&ended, self.strayed) {
                (Ok(_), Stray::Cut) => true,
                (Ok(end), Stray::Refused) => end["stopReason"] == "cancelled",
                _ => false,
            };
            if !again {
                break ended;
            }
            // What it wrote meanwhile rests on what its own tool saw.
            self.say()?;
            reminders += 1;
            if reminders > REMINDERS {
                let error = format!("{} keeps using tools of its own", self.agent.name);
                self.h
                    .write(json!({"role": "error", "phase": "tool_check", "error": error}))?;
                break Err(End::Stop("tool_check"));
            }
            text = format!(
                "Your own tools are refused here and see an empty folder: nothing they did \
                 counts. Go on with the task using only the tools of the MCP server `{SERVER}` \
                 (`bash` runs in the project)."
            );
        };
        self.think()?;
        answer.clone_from(&self.text);
        self.count(&model)?;
        if !answer.trim().is_empty() {
            said.push(("You".into(), self.h.redactor.apply(answer)));
        }
        let end = ended?;
        // `max_tokens`, `refusal`: the model's own end, with what it wrote.
        let clean = end["stopReason"]
            .as_str()
            .is_none_or(|why| why == "end_turn");
        if !clean {
            let why = format!("{} ended on {}", self.agent.name, end["stopReason"]);
            self.h
                .write(json!({"role": "result", "text": answer, "is_error": true}))?;
            return Err(End::Broken(why));
        }
        let cost = self.cost;
        self.h.write(
            json!({"role": "result", "text": answer, "is_error": false, "total_cost_usd": cost}),
        )?;
        Ok(())
    }

    /// The turn's tokens, one row: the protocol gives them at its end, if at all.
    fn count(&mut self, model: &Value) -> Result<(), String> {
        let Some(turn) = self.request.take() else {
            return Ok(());
        };
        let [input, output, read, written] = self.spent.unwrap_or_default();
        let counts = json!({"input_tokens": input, "output_tokens": output,
            "cache_read_input_tokens": read, "cache_creation_input_tokens": written});
        let (used, window) = self.context.clone();
        self.h.log_request(
            turn,
            &counts,
            &Value::Null,
            json!({"model": model, "message_id": format!("{}:{turn}", self.session),
                "measured": self.spent.is_some(), "cost_usd": self.cost,
                "request_tokens": used,
                "context_window": window}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_installation_is_read_only_without_granting_its_prefix() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path().canonicalize().unwrap();
        let prefix = root.join("venv");
        let packages = prefix.join("lib/python3.13/site-packages");
        let cfg = prefix.join("pyvenv.cfg");
        let bin = prefix.join("bin");
        std::fs::create_dir_all(&packages).unwrap();
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(&cfg, []).unwrap();
        let program = bin.join("agent-acp");
        std::fs::write(&program, []).unwrap();
        let place = Place {
            root: root.join("run"),
            links: vec![root.join("login")],
            socket: None,
        };
        let reads = place
            .reads(
                &program,
                [bin.clone()].into_iter(),
                vec![cfg.clone(), packages.clone(), bin.clone()],
                &[&root.join("project")],
                &[root.join("data")],
            )
            .unwrap();
        let args = mounts(&place, &reads, &[], Some(&root));
        for path in [&cfg, &packages, &bin] {
            assert!(
                args.windows(3)
                    .any(|s| s[0] == "--ro-bind-try" && s[1] == path.as_os_str() && s[2] == s[1])
            );
            assert!(
                !args
                    .windows(2)
                    .any(|s| s[0] == "--bind" && s[1] == path.as_os_str())
            );
        }
        assert!(!reads.contains(&prefix));
        assert!(!reads.contains(&prefix.join("lib")));
    }

    #[test]
    fn python_installation_stays_outside_tasks_host_and_login() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path().canonicalize().unwrap();
        let place = Place {
            root: root.join("run"),
            links: vec![root.join("login")],
            socket: None,
        };
        let project = root.join("project");
        let data = root.join("data");
        let separate = root.join("venv");
        let alias = root.join("alias");
        std::fs::create_dir(&separate).unwrap();
        std::os::unix::fs::symlink(&separate, &alias).unwrap();
        let check = |prefix: &Path, project: &Path| {
            place.reads(
                &prefix.join("bin/agent-acp"),
                std::iter::empty(),
                vec![
                    prefix.join("pyvenv.cfg"),
                    prefix.join("lib/python3.13/site-packages"),
                ],
                &[project],
                std::slice::from_ref(&data),
            )
        };
        check(&separate, &project).unwrap();
        for path in [&project, &data, &place.root, &place.links[0]] {
            for prefix in [root.clone(), path.clone(), path.join("venv")] {
                assert_eq!(check(&prefix, &project).unwrap_err(), INSTALL_ELSEWHERE);
            }
        }
        assert_eq!(
            check(&separate, &alias.join("project")).unwrap_err(),
            INSTALL_ELSEWHERE
        );
        assert_eq!(check(&separate, &alias).unwrap_err(), INSTALL_ELSEWHERE);
        let missing = root.join("missing");
        std::os::unix::fs::symlink(root.join("absent"), &missing).unwrap();
        assert_eq!(check(&separate, &missing).unwrap_err(), INSTALL_ELSEWHERE);
    }

    /// What a permission request names is let through when it is ours or changes nothing.
    #[test]
    fn our_tools_are_let_through_and_the_agent_s_own_refused() {
        let options = json!([{"optionId": "yes", "kind": "allow_once"},
            {"optionId": "no", "kind": "reject_once"}]);
        let ask = |call: Value| {
            let (answer, allowed) = permission(&json!({"toolCall": call, "options": options}));
            (answer["outcome"]["optionId"].clone(), allowed)
        };
        for ours in [
            json!({"title": "obtools__bash", "kind": "other"}),
            json!({"title": "Use tool", "kind": "execute", "_meta": {"name": "mcp__obtools__bash"}}),
            json!({"title": "Read", "kind": "read"}),
        ] {
            assert_eq!(ask(ours), (json!("yes"), true));
        }
        for own in [
            json!({"title": "Execute `ls`", "kind": "execute"}),
            // What a command says is no name of a tool.
            json!({"title": "Execute", "kind": "execute", "rawInput": {"command": "echo obtools"}}),
            json!({"title": "notion: update page", "kind": "other"}),
            json!({"title": "Edit"}),
        ] {
            assert_eq!(ask(own), (json!("no"), false));
        }
        let (none, allowed) = permission(&json!({"toolCall": {"kind": "edit"}, "options": []}));
        assert_eq!(
            (none["outcome"]["outcome"].as_str(), allowed),
            (Some("cancelled"), false)
        );
    }

    #[test]
    fn tokens_are_counted_once_whatever_the_agent_counts_in_its_input() {
        let apart = json!({"usage": {"inputTokens": 10, "outputTokens": 5, "thoughtTokens": 3,
            "cachedReadTokens": 80, "totalTokens": 98}});
        assert_eq!(spent(&apart), Some([10, 8, 80, 0]));
        let within = json!({"_meta": {"usage": {"inputTokens": 90, "outputTokens": 8,
            "cachedReadTokens": 80, "reasoningTokens": 3, "totalTokens": 98}}});
        assert_eq!(spent(&within), Some([10, 8, 80, 0]));
        assert_eq!(spent(&json!({"stopReason": "end_turn"})), None);
    }

    #[test]
    fn catalog_requires_acp_v1_before_opening_a_session() {
        let cwd = Path::new("workspace");
        let valid = json!({"protocolVersion": 1, "agentInfo": {"version": "2.0"}});
        assert_eq!(
            session_params(&valid, cwd).unwrap(),
            json!({"cwd": "workspace", "mcpServers": []})
        );
        for reply in [
            json!({"protocolVersion": 2}),
            json!({"protocolVersion": 0}),
            json!({"protocolVersion": u64::MAX}),
            json!({"protocolVersion": -1}),
            json!({"protocolVersion": 1.0}),
            json!({"protocolVersion": "1"}),
            json!({"protocolVersion": true}),
            json!({"protocolVersion": null}),
            json!({"protocolVersion": [1]}),
            json!({"protocolVersion": {"detail": "private text"}}),
            json!({"protocolVersion": 2, "agentCapabilities": {"loadSession": true}}),
            json!({"agentCapabilities": {"loadSession": true}}),
            Value::Null,
        ] {
            let error = session_params(&reply, cwd).unwrap_err();
            assert_eq!(error, "This agent must support ACP protocol version 1.");
        }
    }

    #[test]
    fn only_a_session_without_model_selection_uses_the_default_alias() {
        let own = json!({"sessionId": "s", "modes": {}, "configOptions": [{"category": "mode"}]});
        assert!(agent_chooses_model(&own, ""));
        assert!(agent_chooses_model(&own, "default"));
        for other in ["other", "Default", " default"] {
            assert!(!agent_chooses_model(&own, other));
        }
        for menu in [
            json!({"models": {"availableModels": [{"modelId": "default"}]}}),
            json!({"models": {"availableModels": [{"modelId": "other"}]}}),
            json!({"configOptions": [{"category": "model", "options": [{"value": "default"}]}]}),
            json!({"models": {"availableModels": []}}),
            json!({"configOptions": [{"category": "model"}]}),
        ] {
            assert!(!agent_chooses_model(&menu, "default"));
            assert!(agent_chooses_model(&menu, ""));
        }
    }

    #[test]
    fn models_are_read_from_either_form_of_a_session() {
        let listed = json!({"models": {"currentModelId": "b", "availableModels": [
            {"modelId": "a", "name": "A"}, {"modelId": "b", "name": "B"}]}});
        let option = json!({"configOptions": [{"id": "mode", "category": "mode"},
            {"id": "m", "category": "model", "currentValue": "b", "options": [
                {"name": "Group", "options": [{"value": "a", "name": "A"}]},
                {"value": "b", "name": "B"}]}]});
        for session in [listed, option] {
            let models = offered(&session);
            assert_eq!(
                models[0],
                json!({"id": "a", "name": "A", "isDefault": false})
            );
            assert_eq!(models[1]["isDefault"], true);
        }
        assert!(offered(&json!({"sessionId": "s"})).is_empty());
    }

    /// The homes and the project are empty, then come back what the agent has of them.
    #[test]
    fn on_linux_the_agent_sees_neither_the_project_nor_the_home() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let place = Place {
            root: folder("root"),
            links: vec![folder("home/.agent")],
            socket: None,
        };
        let (work, copied, home) = (folder("work"), folder("copied"), folder("home"));
        let args = mounts(
            &place,
            &[folder("home/bin")],
            &[&work, &copied],
            Some(&home),
        );
        let args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = |how: &str, path: &Path| {
            let path = path.to_string_lossy();
            let pair = args
                .windows(2)
                .position(|two| two[0] == how && two[1] == path);
            pair.unwrap_or_else(|| panic!("{how} {path}: {args:?}"))
        };
        for hidden in [&work, &copied, &home] {
            assert!(at("--tmpfs", hidden) < at("--bind", &place.root));
            assert!(at("--bind", &home.join(".agent")) < at("--remount-ro", hidden));
        }
        assert!(at("--tmpfs", &home) < at("--ro-bind-try", &home.join("bin")));
        assert!(at("--tmpfs", &home) < at("--bind", &home.join(".agent")));
        assert_eq!(args.last().unwrap(), "--");
    }

    #[test]
    fn an_earlier_conversation_keeps_its_latest_messages() {
        let said = |text: &str| ("User".to_owned(), text.to_owned());
        let all = earlier(&vec![said("first"), said("last")]);
        assert!(all.find("first") < all.find("last") && !all.contains("left out"));
        let cut = earlier(&vec![said(&"x".repeat(HISTORY)), said("last")]);
        assert!(cut.contains("left out") && cut.contains("last") && !cut.contains("xxx"));
    }
}
