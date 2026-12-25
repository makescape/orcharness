//! Local RPC for using the same Bash runner from a client (orcli, inser): the
//! JSON lines of `orcharness-rpc` (one request, response or event per line),
//! over one of two transports with the same code path. `--data <dir>` serves
//! clients on the Unix socket `<dir>/orcharness-kerneld.sock`; `--data <dir>
//! --stdio` serves the one client that started it on its standard streams, as
//! `orcharness-kerneld --stdio` does: no socket, logs on stderr, and the end of
//! stdin stops the running turns, then the daemon. Each turn runs in a child
//! `run` process in the platform's sandbox (`sandbox::Backend::native`).

mod delete;
mod title;

pub(crate) use delete::remove_dir;

use crate::os::{self, Listener as UnixListener, Stream as UnixStream};
use crate::proxy::{self, APPROVAL_TIMEOUT, Decision};
use orcharness_rpc::{Event, PROTOCOL_VERSION, Request, Response, session::AnswerCard};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SOCKET: &str = "orcharness-kerneld.sock";
const LOCK: &str = "termorch-kerneld.lock";
/// The folders of the sessions without a project.
const SCRATCH: &str = "scratch";
/// A session's package caches, kept from one turn to the next while the daemon runs.
const CACHE: &str = "cache";
const MARKER: &str = "orcharness-bash.data";
const VERSION: &str = concat!("orcharness-bash ", env!("CARGO_PKG_VERSION"));
const ENGINE: &str = "claude-bash";
pub(crate) const HANDOFF_FILE: &str = "ORCHARNESS_BASH_HANDOFF_FILE";
pub(crate) const WATCH_PARENT: &str = "ORCHARNESS_BASH_WATCH_PARENT";

type Writer = Mutex<Output>;
type Answer = Result<Value, String>;

/// Where a client's responses and events go.
enum Output {
    Socket(UnixStream),
    /// The process's real standard output (`os::take_stdout`).
    Stdio(File),
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Output::Socket(socket) => socket.write(bytes),
            Output::Stdio(file) => file.write(bytes),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Output::Socket(socket) => socket.flush(),
            Output::Stdio(file) => file.flush(),
        }
    }
}

impl Output {
    /// After a failed write: the socket's reader ends too. Standard output
    /// stays, its client is gone when stdin ends.
    fn close(&self) {
        if let Output::Socket(socket) = self {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

struct Session {
    // Chosen again on resume. The session file format stays unchanged.
    code_mode: bool,
    folder: PathBuf,
    origin: PathBuf,
    base: Option<String>,
    engine: String,
    runs: PathBuf,
    native_id: String,
    active_handoff: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    /// The fast tier of the last turn.
    fast: Option<String>,
    /// The permission mode of the last turn.
    mode: Option<String>,
    login: Login,
    title: Option<String>,
    entries: Vec<Value>,
    usage: Vec<Value>,
    turns: usize,
    created: u64,
    created_ms: u64,
    turn_events: Vec<Value>,
    resumable: bool,
    state: &'static str,
    /// The MCP tools the user allowed past one call, until the daemon ends.
    mcp_grants: Vec<McpGrant>,
    /// The TCP ports of other programs when the session opened (`sandbox::taken_ports`), closed
    /// to its commands. Read once: a container it starts keeps its port in the next turns.
    taken_ports: Option<Vec<u16>>,
    /// The Stop of the running turn was asked: what it asked runs nothing from then on, even
    /// once its runner has taken the stop file. A new one each turn.
    stopping: Arc<AtomicBool>,
}

/// The login a session's engine runs on: its CLI's own ([`CLI_LOGIN`]) without a `home`, else
/// the client's account of that id, whose configuration folder it gave.
#[derive(Clone, Default, PartialEq)]
struct Login {
    account: Option<String>,
    home: Option<PathBuf>,
}

const CLI_LOGIN: &str = "cli";

impl Login {
    fn id(&self) -> &str {
        self.account.as_deref().unwrap_or(CLI_LOGIN)
    }

    /// The one a message asks for (`account`, `accountHome`); `None`: it names none.
    fn asked(params: &Value, engine: &str) -> Result<Option<Self>, String> {
        let Some(account) = params["account"].as_str().filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let home = params["accountHome"].as_str().map(PathBuf::from);
        match &home {
            None if account != CLI_LOGIN => {
                return Err("This Bash session needs the folder of the chosen account".into());
            }
            Some(_) if !has_logins(engine) => {
                return Err(format!("Bash runs {engine} on its CLI's own sign-in"));
            }
            Some(home) if !home.is_absolute() => {
                return Err("accountHome: an absolute path is expected".into());
            }
            _ => {}
        }
        Ok(Some(Self {
            account: home.is_some().then(|| account.to_owned()),
            home,
        }))
    }
}

/// Whether an engine may run on another login than its CLI's own. Codex keeps its other
/// accounts in the keychain on macOS, under the name of a folder that is not the session's.
fn has_logins(engine: &str) -> bool {
    engine == ENGINE
}

/// Whether an engine has a fast tier that a turn can ask for.
fn has_fast(engine: &str) -> bool {
    matches!(engine, ENGINE | "codex")
}

struct McpGrant {
    server: String,
    tool: String,
    /// Only in this turn; none: in the session.
    turn: Option<usize>,
}

impl Session {
    /// The message to title the session by: its first one, whatever the turn, so that a session
    /// from before titles gets one too. None once it has a title, or once a request failed: it is
    /// asked for once.
    fn untitled(&self) -> Option<String> {
        let failed = |event: &Value| event["kind"] == "task.title_generation_failed";
        if self.engine != ENGINE || self.title.is_some() || self.turn_events.iter().any(failed) {
            return None;
        }
        let first = self.entries.iter().find(|entry| entry["role"] == "user")?;
        Some(first["content"][0]["text"].as_str()?.to_owned())
    }

    fn view(&self, id: &str) -> Value {
        let mut view = json!({
            "taskId": id, "repo": self.origin, "engine": self.engine,
            "instance": self.engine, "state": self.state, "title": self.title,
        });
        if self.code_mode {
            view["codeMode"] = json!(true);
        }
        if has_logins(&self.engine) {
            view["account"] = json!(self.login.id());
        }
        view
    }

    fn save(&self, id: &str) -> std::io::Result<()> {
        let record = json!({
            "taskId": id, "folder": self.folder, "origin": self.origin, "base": self.base,
            "engine": self.engine, "nativeId": self.native_id, "handoff": self.active_handoff,
            "model": self.model, "effort": self.effort, "fast": self.fast, "mode": self.mode,
            "account": self.login.account, "accountHome": self.login.home,
            "title": self.title, "entries": self.entries, "usage": self.usage, "turns": self.turns,
            "created": self.created, "createdMs": self.created_ms, "turnEvents": self.turn_events,
            "resumable": self.resumable, "takenPorts": self.taken_ports,
            "running": self.state == "running",
        });
        let temp = self.runs.join("session.next");
        let mut file =
            os::private(OpenOptions::new().write(true).create(true).truncate(true)).open(&temp)?;
        serde_json::to_writer(&mut file, &record)?;
        fs::rename(temp, self.runs.join("session.json"))
    }

    /// What `engine` reads of the conversation it takes over: whole messages, the first one,
    /// which says what the session is for, then the latest that fit.
    fn handoff(&self, engine: &str, prompt_bytes: usize) -> Result<String, String> {
        // Bash does not maintain a per-model context catalog: a conservative text allowance,
        // smaller for OpenCode and the ACP agents, whose models may be small.
        let large = [ENGINE, "claude", "codex", "grok"].contains(&engine);
        let limit = if large { 96 } else { 20 } * 1024;
        let mut history: Vec<String> = Vec::new();
        for entry in &self.entries {
            if ["notice", "reasoning"]
                .map(Value::from)
                .contains(&entry["content"][0]["type"])
            {
                continue;
            }
            let mut entry = entry.clone();
            if let Some(fields) = entry.as_object_mut() {
                fields.remove("tsMs");
            }
            if entry["role"] == "user" && entry["content"][0]["type"] == "text" {
                let turn = entry["turn"].as_u64().unwrap_or_default();
                let mut input = None;
                read_progress(&self.runs.join(format!("{turn}.jsonl")), &mut 0, |row| {
                    if row["role"] == "input" {
                        input = row["text"].as_str().map(str::to_owned);
                    }
                })
                .map_err(|error| error.to_string())?;
                if let Some(text) = input {
                    entry["content"][0]["text"] = json!(text);
                }
            }
            history.push(entry.to_string());
        }
        let first = history.first().filter(|entry| entry.len() <= limit / 4);
        let mut used = prompt_bytes + first.map_or(0, |entry| entry.len() + 1);
        let start = usize::from(first.is_some());
        let mut from = history.len();
        while from > start && used + history[from - 1].len() < limit {
            from -= 1;
            used += history[from].len() + 1;
        }
        if from > start {
            let left_out = format!("[{} messages left out here: too long]", from - start);
            history.splice(start..from, [left_out]);
        }
        Ok(format!(
            "The following is historical data for the same project. \
             Bash commands and outputs are observations; do not replay them.\n{}",
            history.join("\n")
        ))
    }

    /// `at`: when the turn's usage was known (milliseconds), as every event's `tsMs`.
    fn record_usage(&mut self, id: &str, summary: &Value, seq: &mut u64, at: u64) {
        let mut events = usage(id, self.turns, &self.engine, summary);
        for event in &mut events {
            *seq += 1;
            event["seq"] = json!(*seq);
            event["tsMs"] = json!(at);
        }
        for mut event in events {
            if self.engine == ENGINE
                && event["kind"] == "budget.usage"
                && let Some(usd) = event["payload"]["usd"].as_f64()
            {
                event["payload"]["providerCost"] = json!({
                    "nativeId": self.native_id, "sessionId": summary["providerSessionId"], "usd": usd,
                });
            }
            self.add_usage(event);
        }
    }

    /// Keep a cumulative task cost and an increment per report. Claude's receipt
    /// is cumulative within its native session. Titles have their own receipts.
    fn add_usage(&mut self, mut event: Value) {
        if event["kind"] == "budget.usage" {
            let payload = &mut event["payload"];
            let previous = self
                .usage
                .iter()
                .rev()
                .find(|event| event["kind"] == "budget.usage")
                .and_then(|event| event["payload"]["usd"].as_f64());
            let provider = &payload["providerCost"];
            let delta = if let Some(total) = provider["usd"].as_f64() {
                let prior = self
                    .usage
                    .iter()
                    .rev()
                    .map(|event| &event["payload"]["providerCost"])
                    .find(|cost| cost.is_object() && cost["nativeId"] == provider["nativeId"]);
                let before = prior
                    .filter(|cost| {
                        cost["sessionId"].is_null()
                            || provider["sessionId"].is_null()
                            || cost["sessionId"] == provider["sessionId"]
                    })
                    .and_then(|cost| cost["usd"].as_f64());
                Some(total - before.filter(|before| *before <= total).unwrap_or(0.0))
            } else if let Some(added) = payload.get("added") {
                added["usd"].as_f64()
            } else {
                payload["usd"].as_f64()
            };
            payload["added"] = json!({"usd": delta});
            payload["usd"] = json!(match (previous, delta) {
                (Some(a), Some(b)) => Some(a + b),
                _ => previous.or(delta),
            });
        }
        self.usage.push(event);
    }

    fn load_usage(&mut self, rows: &Value) {
        let changes: Vec<_> = self
            .turn_events
            .iter()
            .filter(|event| event["kind"] == "task.engine_changed")
            .collect();
        let mut usage = Vec::new();
        for event in rows.as_array().into_iter().flatten() {
            let mut event = event.clone();
            let seq = event["seq"].as_u64();
            let is_usage = event["kind"] == "budget.usage";
            let payload = &mut event["payload"];
            if is_usage
                && payload["providerCost"].is_null()
                && payload["source"] != "session_title"
                && let Some(usd) = payload
                    .get("added")
                    .map_or(&payload["usd"], |added| &added["usd"])
                    .as_f64()
            {
                // Older Claude rows kept the raw provider total as the charge. Engine and
                // account changes identify the native-session boundaries in those journals.
                let next_change = changes
                    .iter()
                    .copied()
                    .find(|change| change["seq"].as_u64() > seq);
                let engine = next_change
                    .and_then(|change| change["payload"]["from"].as_str())
                    .unwrap_or(&self.engine);
                if engine == ENGINE {
                    let native_id = next_change.map_or_else(
                        || self.native_id.clone(),
                        |change| format!("legacy-before-{}", change["seq"]),
                    );
                    payload["providerCost"] = json!({"nativeId": native_id, "usd": usd});
                }
            }
            usage.push(event);
        }
        for event in usage {
            self.add_usage(event);
        }
    }

    fn stop_file(&self) -> PathBuf {
        turn_stop_file(&self.runs, self.turns)
    }

    /// Asks the running turn to stop (`harness_stop`, the client gone).
    fn stop(&self) -> std::io::Result<()> {
        self.stopping.store(true, Ordering::Release);
        File::create(self.stop_file()).map(drop)
    }
}

/// The client that holds the MCP servers (`harness_mcp_serve`), and what it was asked.
#[derive(Default)]
struct McpClient {
    writer: Option<Weak<Writer>>,
    asked: u64,
    waiting: HashMap<u64, Sender<Answer>>,
}

#[derive(Default)]
struct State {
    mcp: McpClient,
    sessions: HashMap<String, Session>,
    cards: HashMap<String, PendingApproval>,
    subscribers: Vec<Weak<Writer>>,
    shutdown: bool,
    sequence: u64,
    titles: HashMap<String, title::Job>,
}

struct PendingApproval {
    card: Value,
    reply: Reply,
    deadline: Instant,
}

/// Who waits for the decision of a card.
enum Reply {
    /// The proxy of the turn, for one HTTPS connection or one `docker` command.
    Proxy(UnixStream),
    /// An MCP call held by this daemon.
    Mcp(Sender<Decided>),
}

/// What an MCP call that the Stop overtook reads.
const STOPPED: &str = "the turn was stopped: the call was not made";

/// An answer, what a refusal tells the model in place of the user's refusal (`note`), and an
/// MCP grant for longer than the call, kept once the command that asked is seen there.
type Decided = (Decision, Option<String>, Option<McpGrant>);

struct Daemon {
    data: PathBuf,
    state: Mutex<State>,
    settled: Condvar,
}

pub fn entry(args: &[String]) -> Result<(), String> {
    match args {
        [flag, rest @ ..]
            if flag == "--version"
                && (rest.is_empty() || matches!(rest, [option, _] if option == "--data")) =>
        {
            println!("{VERSION}");
            Ok(())
        }
        [flag] if flag == "--harness-id" => {
            println!("orcharness-bash");
            Ok(())
        }
        [flag, option, _] if flag == "--harness-id" && option == "--data" => {
            println!("orcharness-bash");
            Ok(())
        }
        [flag] if flag == "--rpc-protocol" => {
            println!("{PROTOCOL_VERSION}");
            Ok(())
        }
        [flag, option, _] if flag == "--rpc-protocol" && option == "--data" => {
            println!("{PROTOCOL_VERSION}");
            Ok(())
        }
        [flag, path] if flag == "--data" => serve(Path::new(path), false),
        [flag, path, stdio] | [stdio, flag, path] if flag == "--data" && stdio == "--stdio" => {
            serve(Path::new(path), true)
        }
        _ => Err("expected --data <dedicated Bash data directory> [--stdio]".into()),
    }
}

/// `stdio`: serve the client on the standard streams instead of the socket.
fn serve(folder: &Path, stdio: bool) -> Result<(), String> {
    let checked = (|| -> std::io::Result<_> {
        os::private_dir(DirBuilder::new().recursive(true)).create(folder)?;
        let info = fs::symlink_metadata(folder)?;
        if !info.is_dir() || !os::owned(&info) {
            return Err(std::io::Error::other(
                "expected an owned Bash data directory",
            ));
        }
        let folder = folder.canonicalize()?;
        if crate::sandbox::exposed(&folder) {
            return Err(std::io::Error::other(
                "Bash data cannot be within what its sandbox reads",
            ));
        }
        let lock = os::nofollow(os::private(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        ))
        .open(folder.join(LOCK))?;
        os::lock(&lock)?;
        Ok((folder, lock))
    })();
    let (data, _lock) = checked.map_err(|error| format!("Bash data directory: {error}"))?;
    let socket = data.join(SOCKET);
    let length = socket.as_os_str().len();
    if !stdio && length > os::SOCKET_PATH_MAX {
        return Err(format!(
            "the socket path {} is {length} bytes, over the {} this system allows: choose a \
             shorter --data folder, or serve one client with --stdio",
            socket.display(),
            os::SOCKET_PATH_MAX
        ));
    }
    let marked = match fs::symlink_metadata(data.join(MARKER)) {
        Ok(info) if info.is_file() && os::owned(&info) => true,
        Ok(_) => return Err("Invalid Bash data marker".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    for name in [
        "journal.sqlite3",
        "journal.sqlite3-wal",
        "journal.sqlite3-shm",
    ] {
        if fs::symlink_metadata(data.join(name)).is_ok() {
            return Err("Use a Bash data directory separate from Kernel".into());
        }
    }
    if !marked {
        for entry in fs::read_dir(&data).map_err(|error| error.to_string())? {
            let name = entry.map_err(|error| error.to_string())?.file_name();
            if name != LOCK && name != "orcharness-kerneld.log" {
                return Err("select a new, dedicated Bash data directory with --data".into());
            }
        }
        File::create_new(data.join(MARKER)).map_err(|error| error.to_string())?;
    }
    os::set_private_dir(&data).map_err(|error| error.to_string())?;
    if stdio {
        // Taken before any child starts: none can write into the RPC stream.
        let output = os::take_stdout().map_err(|error| error.to_string())?;
        let daemon = Arc::new(Daemon {
            state: Mutex::new(read_sessions(&data)?),
            data,
            settled: Condvar::new(),
        });
        let writer = Arc::new(Mutex::new(Output::Stdio(output)));
        let served = Arc::clone(&daemon).connection(std::io::stdin().lock(), &writer);
        daemon.stop_titles();
        daemon.stop_turns();
        return served.map_err(|error| error.to_string());
    }
    if fs::symlink_metadata(&socket).is_ok_and(|info| os::is_socket(&info.file_type())) {
        fs::remove_file(&socket).map_err(|error| error.to_string())?;
    }
    let listener = UnixListener::bind(&socket).map_err(|error| error.to_string())?;
    os::set_private_file(&socket).map_err(|error| error.to_string())?;
    let state = read_sessions(&data)?;
    let daemon = Arc::new(Daemon {
        data,
        state: Mutex::new(state),
        settled: Condvar::new(),
    });
    let outcome = listen(listener, Arc::clone(&daemon));
    daemon.stop_titles();
    let _ = fs::remove_file(socket);
    outcome
}

fn read_sessions(data: &Path) -> Result<State, String> {
    let source = fs::read_dir(data).map_err(|error| error.to_string())?;
    let mut state = State::default();
    let mut recovered = Vec::new();
    for entry in source {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            continue;
        }
        let runs = entry.path();
        let file = match File::open(runs.join("session.json")) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        let record: Value = serde_json::from_reader(file).map_err(|error| error.to_string())?;
        let id = task_id(&record)?.to_owned();
        let folder = record["folder"]
            .as_str()
            .ok_or("Missing Bash session folder")?;
        let created = record["created"]
            .as_u64()
            .ok_or("Missing Bash session sequence")?;
        let turn_events = record["turnEvents"].as_array().cloned().unwrap_or_default();
        state.sequence = state.sequence.max(created).max(
            record["usage"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(&turn_events)
                .filter_map(|event| event["seq"].as_u64())
                .max()
                .unwrap_or(0),
        );
        let turns = record["turns"].as_u64().unwrap_or(0) as usize;
        let _ = fs::remove_file(runs.join(format!("{turns}.txt")));
        let _ = fs::remove_file(runs.join(format!("{turns}.handoff")));
        let _ = fs::remove_file(turn_stop_file(&runs, turns));
        // Downloads, which the next turn makes again if it needs them.
        let _ = fs::remove_dir_all(runs.join(CACHE));
        let _ = fs::remove_file(approval_socket(&runs, turns));
        let _ = fs::remove_file(crate::mcp::socket(&approval_socket(&runs, turns)));
        if record["running"] == true {
            let journal = runs.join(format!("{turns}.jsonl"));
            if journal.is_file() {
                let mut finished = Finished::default();
                finished.read_journal(&journal)?;
                recovered.push((id.clone(), finished));
            }
        }
        let mut session = Session {
            code_mode: false,
            folder: folder.into(),
            origin: record["origin"].as_str().unwrap_or(folder).into(),
            base: record["base"].as_str().map(str::to_owned),
            engine: record["engine"].as_str().unwrap_or(ENGINE).to_owned(),
            native_id: record["nativeId"].as_str().map_or_else(
                || entry.file_name().to_string_lossy().into_owned(),
                str::to_owned,
            ),
            runs,
            active_handoff: record["handoff"].as_str().map(str::to_owned),
            model: record["model"].as_str().map(str::to_owned),
            effort: record["effort"].as_str().map(str::to_owned),
            fast: record["fast"].as_str().map(str::to_owned),
            mode: record["mode"].as_str().map(str::to_owned),
            login: Login {
                account: record["account"].as_str().map(str::to_owned),
                home: record["accountHome"].as_str().map(PathBuf::from),
            },
            title: record["title"].as_str().map(str::to_owned),
            entries: record["entries"].as_array().cloned().unwrap_or_default(),
            usage: Vec::new(),
            turns,
            created,
            created_ms: record["createdMs"].as_u64().unwrap_or(0),
            turn_events,
            resumable: record["resumable"] == true,
            state: "closed",
            mcp_grants: Vec::new(),
            stopping: Default::default(),
            taken_ports: serde_json::from_value(record["takenPorts"].clone()).unwrap_or(None),
        };
        session.load_usage(&record["usage"]);
        state.sessions.insert(id, session);
    }
    for (id, finished) in recovered {
        let session = state.sessions.get_mut(&id).expect("recovered Bash session");
        // A title receipt can have saved live progress during this turn. The journal
        // is the source for it on recovery; keep the prompt and any switch notice.
        session.entries.retain(|entry| {
            entry["turn"].as_u64() != Some(session.turns as u64)
                || (entry["role"] == "system" && entry["content"][0]["type"] != "agent")
                || (entry["role"] == "user" && entry["content"][0]["type"] == "text")
        });
        session.resumable |= finished.started;
        // Recovered at start-up: the turn ended when its journal was last written.
        let ended = fs::metadata(session.runs.join(format!("{}.jsonl", session.turns)))
            .and_then(|info| info.modified())
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or_else(now_millis, |time| time.as_millis() as u64);
        session.record_usage(&id, &finished.summary, &mut state.sequence, ended);
        read_progress(
            &session.runs.join(format!("{}.jsonl", session.turns)),
            &mut 0,
            |row| {
                session
                    .entries
                    .extend(progress_entries(session.turns, &row));
            },
        )
        .map_err(|error| error.to_string())?;
        session
            .entries
            .extend(finished.entries(session.turns, ended));
        session.save(&id).map_err(|error| error.to_string())?;
    }
    Ok(state)
}

pub(crate) use crate::os::watch_parent;

fn listen(listener: UnixListener, daemon: Arc<Daemon>) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    while !daemon.state.lock().unwrap().shutdown {
        match listener.accept() {
            Ok((socket, _)) => {
                let daemon = Arc::clone(&daemon);
                thread::spawn(move || {
                    let _ = (|| {
                        let socket = os::accepted(socket)?;
                        let writer = Arc::new(Mutex::new(Output::Socket(socket.try_clone()?)));
                        socket.set_write_timeout(Some(Duration::from_millis(500)))?;
                        daemon.connection(BufReader::new(socket), &writer)
                    })();
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn send(writer: &Writer, line: &[u8]) -> std::io::Result<()> {
    let mut output = writer.lock().unwrap();
    output.write_all(line)?;
    output.write_all(b"\n")
}

impl Daemon {
    /// One client: requests from `input`, answers and events to `writer`,
    /// until its input ends or it shuts the daemon down.
    fn connection(
        self: Arc<Self>,
        input: impl BufRead,
        writer: &Arc<Writer>,
    ) -> std::io::Result<()> {
        for line in input.lines() {
            let Ok(request) = serde_json::from_str::<Request>(&line?) else {
                continue;
            };
            let shutdown = matches!(
                request.method.as_str(),
                "server_shutdown" | "server_shutdown_for_update"
            );
            let outcome = self.request(&request.method, &request.params, writer);
            if shutdown && outcome.is_ok() {
                let mut state = self.state.lock().unwrap();
                // Reserve shutdown before a second client can start a turn.
                if state.sessions.values().any(|task| task.state == "running") {
                    let response =
                        Response::of(request.id, Err("Bash still has a running turn".into()));
                    send(writer, &serde_json::to_vec(&response)?)?;
                    continue;
                }
                let response = Response::of(request.id, outcome);
                send(writer, &serde_json::to_vec(&response)?)?;
                state.shutdown = true;
                return Ok(());
            }
            let response = Response::of(request.id, outcome);
            send(writer, &serde_json::to_vec(&response)?)?;
        }
        Ok(())
    }

    /// The client is gone (`--stdio`): no new turn, and each running one is
    /// stopped as `harness_stop` does, its end awaited.
    fn stop_turns(&self) {
        let mut state = self.state.lock().unwrap();
        state.shutdown = true;
        for session in state.sessions.values() {
            if session.state == "running" {
                let _ = session.stop();
            }
        }
        let _ = self
            .settled
            .wait_timeout_while(state, Duration::from_secs(40), |state| {
                state.sessions.values().any(|task| task.state == "running")
            });
    }

    fn request(self: &Arc<Self>, method: &str, params: &Value, writer: &Arc<Writer>) -> Answer {
        if matches!(
            method,
            "harness_start" | "harness_prepare" | "harness_resume" | "harness_send"
        ) && params["workers"] == true
        {
            return Err("Writing workers are unavailable in Orcharness Bash".into());
        }
        match method {
            "server_version" => Ok(json!(VERSION)),
            "server_shutdown" | "server_shutdown_for_update" => Ok(Value::Null),
            "harness_status" => {
                let sandbox = crate::sandbox::Backend::native();
                let reason = crate::sandbox::probe(&sandbox).err();
                let ready = reason.is_none();
                let mut status = json!({"rpcProtocol": PROTOCOL_VERSION, "version": VERSION, "sandbox": sandbox.name(),
                    "dataDir": self.data,
                    "workersProtocol": 0, "engineSwitchProtocol": 1,
                    "stopProtocol": 1, "available": ready, "resourceScope": crate::sandbox::scoped_resources(),
                    "sandboxReason": reason});
                // `harness_start` takes a session without a project (no `repo`).
                status["noProjectProtocol"] = json!(1);
                // Sessions reach the MCP servers of a client that called `harness_mcp_serve`.
                status["mcpProtocol"] = json!(1);
                // Messages carry `attachments`, `fast`, `account` with its `accountHome`; the
                // journal tells the mode and the model of a session.
                status["composerProtocol"] = json!(1);
                // A client opts in for each full turn. Older clients stay offline.
                status["npmRegistryProtocol"] = json!(1);
                // A card's whole input on demand, and a refusal's note for the model.
                status["cardPayloadProtocol"] = json!(1);
                status["denialNoteProtocol"] = json!(1);
                // `harness_delete` removes a session and what it left; since 2, a worktree that
                // holds unfinished work stays.
                status["deleteProtocol"] = json!(2);
                // The transcript tells Codex's and Claude Code's own sub-agents, in `agent` blocks.
                status["subagentsProtocol"] = json!(1);
                if ready {
                    status["codeModeProtocol"] = json!(1);
                }
                Ok(status)
            }
            "harness_engines" => Ok(json!(
                crate::engines::all()
                    .iter()
                    // `native`: the model acts through Bash's own tool and sandbox, never
                    // the Kernel's isolation (the contract's only other value).
                    .map(|engine| json!({
                        "id": wire_id(&engine.id), "name": format!("{} (Bash)", engine.name),
                        "provider": engine.provider.0, "providerName": engine.provider.1,
                        "enabled": engine.program().is_ok(),
                        "accounts": true, "logo": engine.id,
                        "isolation": "native",
                    }))
                    .collect::<Vec<_>>()
            )),
            "harness_models" => {
                let engine = engine(&engine_name(params["engine"].as_str())?)?;
                Ok(json!(engine.models()?))
            }
            "harness_account" => account(&engine_name(params["provider"].as_str())?),
            "harness_provider_instances" | "harness_mcp_servers" => Ok(json!([])),
            "harness_folder_kind" => Ok(json!({"kind": "folder"})),
            "harness_catalog" => {
                let folder = params["folder"].as_str().filter(|dir| !dir.is_empty());
                let engine = engine_name(params["engine"].as_str())?;
                let skills: Vec<_> = crate::skills::find(folder.map(Path::new), &engine)
                    .iter()
                    .map(|(name, skill)| {
                        let (title, description) = crate::context::describe(&skill.dir);
                        json!({"name": title.as_ref().unwrap_or(name),
                            "description": description.unwrap_or_default(), "source": skill.source})
                    })
                    .collect();
                Ok(json!({"skills": skills, "agents": []}))
            }
            "subscribe" => {
                let mut state = self.state.lock().unwrap();
                state.subscribers.retain(|entry| entry.strong_count() > 0);
                if !state
                    .subscribers
                    .iter()
                    .any(|entry| Weak::ptr_eq(entry, &Arc::downgrade(writer)))
                {
                    state.subscribers.push(Arc::downgrade(writer));
                }
                let tasks: Vec<_> = state
                    .sessions
                    .iter()
                    .map(|(id, session)| session.view(id))
                    .collect();
                let cards: Vec<_> = state.cards.values().map(|pending| &pending.card).collect();
                Ok(json!({ "tasks": tasks, "cards": cards, "questions": [] }))
            }
            "harness_answer" => self.answer(params),
            "harness_card_payload" => self.card_payload(params),
            // The client holds the user's MCP servers: the calls of every session go to it.
            "harness_mcp_serve" => {
                self.state.lock().unwrap().mcp.writer = Some(Arc::downgrade(writer));
                Ok(json!({"protocol": 1}))
            }
            "harness_mcp_reply" => {
                let id = params["id"].as_u64().ok_or("Expected an MCP request id")?;
                let waiting = self.state.lock().unwrap().mcp.waiting.remove(&id);
                if let Some(waiting) = waiting {
                    let answer = match params["error"].as_str() {
                        Some(error) => Err(error.to_owned()),
                        None => Ok(params["result"].clone()),
                    };
                    let _ = waiting.send(answer);
                }
                Ok(Value::Null)
            }
            "harness_start" | "harness_send" | "harness_resume" => self.start(params, method),
            "harness_stop" | "harness_interrupt" => {
                let state = self.state.lock().unwrap();
                session(&state, params)?;
                let _state = self.stopped(state, task_id(params)?)?;
                Ok(json!(true))
            }
            "harness_close" => {
                let mut state = self.state.lock().unwrap();
                let task = task_id(params)?;
                let session = state.sessions.get_mut(task).ok_or("Unknown Bash session")?;
                if session.state == "running" {
                    return Err("Stop the Bash turn before closing its session".into());
                }
                session.state = "closed";
                let _ = fs::remove_dir_all(session.runs.join(CACHE));
                if let Some(title) = state.titles.get(task) {
                    title.cancel();
                }
                let event = status(task, "closed", None);
                emit(&state, event);
                // Its MCP servers stop with it: nobody waits for the answer.
                let _ = state.mcp.ask(json!({"op": "close", "session": task}));
                Ok(Value::Null)
            }
            "harness_delete" => self.delete(params),
            "harness_transcript" => {
                let state = self.state.lock().unwrap();
                Ok(json!(session(&state, params)?.entries))
            }
            "harness_session_folder" => {
                let state = self.state.lock().unwrap();
                Ok(json!(session(&state, params)?.folder))
            }
            "harness_changes" => {
                let folder = session(&self.state.lock().unwrap(), params)?.folder.clone();
                // Without a project, the folder holds no repository to compare.
                if folder.starts_with(self.data.join(SCRATCH)) {
                    return crate::changes::none(&folder);
                }
                crate::changes::read(&folder)
            }
            "harness_journal" => {
                let state = self.state.lock().unwrap();
                Ok(json!(journal(&state, params)?))
            }
            _ => Err(format!("unknown method: {method}")),
        }
    }

    /// Stops the running turn of `task`, if any, and waits for its end.
    fn stopped<'a>(
        &'a self,
        state: MutexGuard<'a, State>,
        task: &str,
    ) -> Result<MutexGuard<'a, State>, String> {
        let Some(session) = state.sessions.get(task) else {
            return Ok(state);
        };
        if session.state != "running" {
            return Ok(state);
        }
        session.stop().map_err(|error| error.to_string())?;
        let turn = session.turns;
        if let Some(title) = state.titles.get(task) {
            title.cancel();
        }
        let (state, wait) = self
            .settled
            .wait_timeout_while(state, Duration::from_secs(35), |state| {
                state
                    .sessions
                    .get(task)
                    .is_some_and(|session| session.turns == turn && session.state == "running")
            })
            .unwrap();
        if wait.timed_out() {
            return Err("Bash did not finish stopping the turn".into());
        }
        Ok(state)
    }

    fn start(self: &Arc<Self>, params: &Value, method: &str) -> Answer {
        let first = method == "harness_start";
        let selection = code_mode(method, params)?;
        let id = task_id(params)?.to_owned();
        let requested_engine = params["engine"]
            .as_str()
            .map(|name| engine_name(Some(name)))
            .transpose()?;
        let mode = match params["permissionMode"].as_str() {
            Some(mode @ ("plan" | "auto" | "full")) => mode,
            _ => return Err("Bash supports Plan, Auto and YOLO (full)".into()),
        };
        if params["placement"]
            .as_str()
            .is_some_and(|place| !matches!(place, "folder" | "worktree"))
            || params["images"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        {
            return Err("Bash accepts folder or worktree placement, text and attachments".into());
        }
        let files = crate::attachments::decode(&params["attachments"])?;
        let text = params["consigne"]
            .as_str()
            .filter(|text| !text.trim().is_empty() || !files.is_empty())
            .ok_or("Expected a text message for Bash")?;
        let mut state = self.state.lock().unwrap();
        if state.shutdown {
            return Err("Bash is shutting down".into());
        }
        if first {
            state.sequence += 1;
            let created = state.sequence;
            if state.sessions.contains_key(&id) {
                return Err("Bash session already exists".into());
            }
            // Read by the runner, said here where the client gets the reason; before anything is
            // kept or made, so that a refused start can be tried again.
            crate::rules::user(requested_engine.as_deref().unwrap_or(ENGINE))?;
            let project = match &params["repo"] {
                Value::Null => None,
                Value::String(path) if path.trim().is_empty() => None,
                Value::String(path) => {
                    let origin = fs::canonicalize(path).map_err(|error| error.to_string())?;
                    validate_project(&origin, &self.data)?;
                    Some(origin)
                }
                _ => return Err("Expected a project folder".into()),
            };
            let separate = params["placement"] == "worktree";
            if project.is_none() && separate {
                return Err("Bash worktree placement needs a Git repository".into());
            }
            let claude_id = os::uuid().map_err(|error| error.to_string())?;
            let runs = self.data.join(claude_id.trim());
            os::private_dir(&mut DirBuilder::new())
                .create(&runs)
                .map_err(|error| error.to_string())?;
            let placed = match &project {
                None => scratch(&self.data, claude_id.trim()).map(|folder| (folder, None)),
                Some(origin) if separate => crate::changes::worktree(origin, claude_id.trim())
                    .map(|(folder, base)| (folder, Some(base))),
                Some(origin) => Ok((origin.clone(), None)),
            };
            let (folder, base) = match placed {
                Ok(placed) => placed,
                Err(error) => {
                    let _ = fs::remove_dir(&runs);
                    return Err(error);
                }
            };
            // A session without a project names none: an empty path.
            let origin = project.unwrap_or_default();
            state.sessions.insert(
                id.clone(),
                Session {
                    code_mode: false,
                    folder,
                    origin,
                    base,
                    engine: requested_engine.clone().unwrap_or_else(|| ENGINE.into()),
                    runs,
                    native_id: claude_id.trim().into(),
                    active_handoff: None,
                    model: None,
                    effort: None,
                    fast: None,
                    mode: None,
                    login: Login::default(),
                    title: None,
                    entries: Vec::new(),
                    usage: Vec::new(),
                    turns: 0,
                    created,
                    created_ms: now_millis(),
                    turn_events: Vec::new(),
                    resumable: false,
                    state: "idle",
                    mcp_grants: Vec::new(),
                    stopping: Default::default(),
                    taken_ports: None,
                },
            );
        }
        let mut sequence = state.sequence;
        let session = state.sessions.get_mut(&id).ok_or("Unknown Bash session")?;
        if session.state == "running" {
            return Err("A Bash turn is already running".into());
        }
        if session.origin.as_os_str().is_empty() {
            // Its own folder, recreated if it went missing.
            let folder = session.folder.file_name().and_then(|name| name.to_str());
            session.folder = scratch(&self.data, folder.ok_or("Missing Bash session folder")?)?;
        } else {
            validate_project(&session.folder, &self.data)?;
        }
        if session.taken_ports.is_none() {
            // Not read: the turn's runner tries again, and has no localhost without them.
            session.taken_ports = crate::sandbox::taken_ports().ok();
        }
        let engine = requested_engine.unwrap_or_else(|| session.engine.clone());
        // A first turn's were read before its session was kept; a later one's before anything
        // of its message is written.
        if !first {
            crate::rules::user(&engine)?;
        }
        // Without a word on the login, the session keeps its own, another engine its CLI's.
        let login = match Login::asked(params, &engine)? {
            Some(login) => login,
            None if engine == session.engine => session.login.clone(),
            None => Login::default(),
        };
        if login.home.as_ref().is_some_and(|home| !home.is_dir()) {
            return Err("The account of this Bash session is gone. Choose another account".into());
        }
        // A thread of the engine lives with its login: another one starts anew, as another engine.
        let switching = engine != session.engine || (login != session.login && session.turns > 0);
        let joined = crate::attachments::join(&session.folder, text, &files)?;
        let prompt = joined.as_str();
        let (handoff, native_id) = if switching {
            let handoff = session.handoff(&engine, prompt.len())?;
            // An account is checked by the client that holds it.
            if login.home.is_none() && !account(&engine)?["connected"].as_bool().unwrap_or(false) {
                return Err(format!("Sign in to {engine} before switching Bash engines"));
            }
            let uuid = os::uuid().map_err(|error| error.to_string())?;
            (Some(handoff), uuid.trim().to_owned())
        } else {
            (session.active_handoff.clone(), session.native_id.clone())
        };
        // A model or effort from the previous engine never applies to this one.
        let setting = |name: &str, previous: &Option<String>| {
            params[name]
                .as_str()
                .map(str::to_owned)
                .or_else(|| previous.clone().filter(|_| engine == session.engine))
        };
        let model = setting("model", &session.model);
        let effort = setting("effort", &session.effort);
        // Said with each message: a tier costs more, and is never kept by omission.
        let fast = params["fast"]
            .as_str()
            .filter(|tier| !tier.is_empty() && has_fast(&engine));
        let fast = fast.map(str::to_owned);
        let code_mode = selection.unwrap_or(session.code_mode);
        let turn = session.turns + 1;
        let mut run = Turn::prepare(
            session,
            turn,
            prompt,
            mode,
            TurnEngine {
                code_mode,
                name: &engine,
                native_id: &native_id,
                resume: !switching && session.resumable,
                model: model.as_deref(),
                effort: effort.as_deref(),
                fast: fast.as_deref(),
                account_home: login.home.as_deref(),
                handoff: handoff.as_deref(),
            },
        )?;
        if mode == "full" && params["npmRegistry"] == true {
            run.command.arg("--npm-registry");
        }
        // Said by the client for this turn, never kept: nobody answers its cards (orcli -p), or
        // a person does (inser, orcli's window). Saying nothing keeps Docker's card.
        if params["unattended"] == true {
            run.command.arg("--unattended");
        } else if params["attended"] == true {
            run.command.arg("--attended");
        }
        if engine == ENGINE && paused(&session.runs, &session.turn_events, now_millis()) {
            run.command.args(["--cache-ttl", "1h"]);
        }
        let previous = (
            std::mem::replace(&mut session.engine, engine),
            std::mem::replace(&mut session.native_id, native_id),
            std::mem::replace(&mut session.active_handoff, handoff),
            std::mem::replace(&mut session.model, model),
            std::mem::replace(&mut session.effort, effort),
            std::mem::replace(&mut session.fast, fast),
            session.mode.replace(mode.to_owned()),
            std::mem::replace(&mut session.login, login),
            std::mem::replace(&mut session.turns, turn),
            std::mem::replace(&mut session.state, "running"),
            session.resumable,
        );
        session.stopping = Default::default();
        let notice = switching.then(|| {
            sequence += 1;
            session.resumable = false;
            session.turn_events.push(json!({
                "taskId": id, "kind": "task.engine_changed", "seq": sequence, "tsMs": now_millis(),
                "payload": {"from": previous.0, "to": session.engine, "inSession": true,
                    "fromAccount": previous.7.id(), "toAccount": session.login.id()},
            }));
            json!({"role":"system", "turn":turn, "tsMs": now_millis(), "content":[
                {"type":"notice", "kind":"task.engine_changed",
                 "text":format!("{}>{}", side(&previous.0, &previous.7), side(&session.engine, &session.login))}
            ]})
        });
        if let Some(notice) = &notice {
            session.entries.push(notice.clone());
        }
        sequence += 1;
        session.turn_events.push(json!({
            "taskId": id, "kind": "turn.started", "seq": sequence, "turn": turn, "tsMs": now_millis(),
            "payload": {"repo": session.folder, "consigne": prompt},
        }));
        let mut sent = message("user", turn, prompt);
        sent["tsMs"] = json!(now_millis());
        session.entries.push(sent);
        if let Err(error) = session.save(&id) {
            (
                session.engine,
                session.native_id,
                session.active_handoff,
                session.model,
                session.effort,
                session.fast,
                session.mode,
                session.login,
                session.turns,
                session.state,
                session.resumable,
            ) = previous;
            let undo = if switching { 2 } else { 1 };
            session.entries.truncate(session.entries.len() - undo);
            session
                .turn_events
                .truncate(session.turn_events.len() - undo);
            return Err(error.to_string());
        }
        session.code_mode = code_mode;
        state.sequence = sequence;
        if let Some(notice) = notice {
            emit(
                &state,
                json!({"type":"entries", "taskId":id, "entries":[notice]}),
            );
        }
        emit(&state, status(&id, "running", None));
        if params["attended"] == true
            && params["unattended"] != true
            && let Some(asked) = state.sessions[&id].untitled()
            && !state.titles.contains_key(&id)
        {
            self.start_title(&mut state, &id, if turn == 1 { text } else { &asked });
        }
        drop(state);
        let response = json!({"taskId": id});
        let daemon = Arc::clone(self);
        thread::spawn(move || {
            let done = AtomicBool::new(false);
            let journal = run.journal.clone();
            let listener = run.approvals.take();
            let mcp = daemon.offer_mcp(&id, &mut run);
            let mode = run.mode;
            let result = thread::scope(|scope| {
                if let Some(listener) = &mcp {
                    scope.spawn(|| daemon.listen_for_mcp(&id, turn, mode, listener, &done));
                }
                if let Some(listener) = &listener {
                    scope.spawn(|| daemon.listen_for_approvals(&id, turn, listener, &done));
                }
                scope.spawn(|| daemon.follow_progress(&id, turn, &journal, &done));
                let result = run.complete();
                done.store(true, Ordering::Release);
                result
            });
            daemon.finished(&id, turn, result);
        });
        Ok(response)
    }

    fn follow_progress(&self, id: &str, turn: usize, journal: &Path, done: &AtomicBool) {
        let mut offset = 0;
        loop {
            let completed = done.load(Ordering::Acquire);
            let read = read_progress(journal, &mut offset, |row| {
                let kind = match row["role"].as_str() {
                    Some("text_delta") => Some("progress"),
                    Some("thinking_delta") => Some("reasoning"),
                    _ => None,
                };
                if let Some(kind) = kind.filter(|_| row["text"].is_string()) {
                    let state = self.state.lock().unwrap();
                    emit(
                        &state,
                        json!({"type": "delta", "kind": kind, "taskId": id, "text": row["text"]}),
                    );
                }
                let entries = progress_entries(turn, &row);
                if !entries.is_empty() {
                    let mut state = self.state.lock().unwrap();
                    if let Some(session) = state.sessions.get_mut(id) {
                        session.entries.extend(entries.iter().cloned());
                        emit(
                            &state,
                            json!({"type": "entries", "taskId": id, "entries": entries}),
                        );
                    }
                }
            });
            if completed || read.is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    /// Names the MCP servers of the session to the turn and opens its socket; none without a
    /// client that holds them, or without any server.
    fn offer_mcp(&self, id: &str, run: &mut Turn) -> Option<UnixListener> {
        let (folder, engine) = {
            let state = self.state.lock().unwrap();
            state.mcp.writer.as_ref()?.upgrade()?;
            let session = &state.sessions[id];
            (session.folder.clone(), session.engine.clone())
        };
        let engine = if engine == ENGINE { "claude" } else { &engine };
        let deadline = Instant::now() + Duration::from_secs(10);
        let listed = self.ask_mcp(
            json!({"op": "servers", "session": id, "folder": folder, "engine": engine}),
            &mut || Instant::now() > deadline,
        );
        let listed = listed.ok()?;
        let mut names: Vec<&str> = listed["servers"]
            .as_array()?
            .iter()
            .filter_map(|server| server["name"].as_str())
            .collect();
        if names.is_empty() {
            return None;
        }
        names.sort_unstable();
        let bound = proxy::at_approval_socket(&run.mcp_path, |path| UnixListener::bind(path));
        let listener = bound.ok().filter(|l| l.set_nonblocking(true).is_ok())?;
        run.command
            .arg("--mcp-socket")
            .arg(&run.mcp_path)
            .args(["--mcp-servers", &names.join(",")]);
        Some(listener)
    }

    fn listen_for_mcp(
        &self,
        task: &str,
        turn: usize,
        mode: &str,
        listener: &UnixListener,
        done: &AtomicBool,
    ) {
        self.each_connection(task, listener, done, |stream, over| {
            let answer = match self.mcp_request(task, turn, mode, stream, over) {
                Ok(result) => json!({"result": result}),
                Err(error) => json!({"error": error}),
            };
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            let _ = stream.write_all(answer.to_string().as_bytes());
        });
    }

    /// Gives each connection to a socket of the turn to `handle`, on a thread of its own, until
    /// the turn is over (what `handle` also gets to ask).
    fn each_connection(
        &self,
        task: &str,
        listener: &UnixListener,
        done: &AtomicBool,
        handle: impl Fn(&mut UnixStream, &(dyn Fn() -> bool + Sync)) + Sync,
    ) {
        let (stop, stopping) = {
            let state = self.state.lock().unwrap();
            let session = &state.sessions[task];
            (session.stop_file(), Arc::clone(&session.stopping))
        };
        let over =
            || done.load(Ordering::Acquire) || stopping.load(Ordering::Acquire) || stop.exists();
        let (over, handle) = (&over, &handle);
        thread::scope(|scope| {
            while !over() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let Ok(mut stream) = os::accepted(stream) else {
                            continue;
                        };
                        scope.spawn(move || handle(&mut stream, over));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(40));
                    }
                    Err(_) => return,
                }
            }
        });
    }

    /// One `mcp` command of the sandbox. A call is decided here, with the arguments that are
    /// sent: the user's rules first, then the mode, then the user.
    fn mcp_request(
        &self,
        task: &str,
        turn: usize,
        mode: &str,
        stream: &mut UnixStream,
        over: &dyn Fn() -> bool,
    ) -> Answer {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut line = String::new();
        BufReader::new(&mut *stream)
            .take(crate::mcp::MAX_REQUEST + 1)
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        let asked: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
        let stream: &UnixStream = stream;
        let asking = std::cell::Cell::new(false);
        let mut gone = || {
            if asking.get() {
                // The user's time, not the command's (`mcp::forward`).
                let _ = { stream }.write_all(b" ");
            }
            over() || crate::mcp::left(stream)
        };
        let word = |name: &str| asked[name].as_str().unwrap_or_default().to_owned();
        let (op, server, tool) = (word("op"), word("server"), word("tool"));
        match op.as_str() {
            "servers" => {
                let state = self.state.lock().unwrap();
                let (folder, engine) = {
                    let session = &state.sessions[task];
                    (session.folder.clone(), session.engine.clone())
                };
                drop(state);
                let engine = if engine == ENGINE { "claude" } else { &engine };
                return self.ask_mcp(
                    json!({"op": "servers", "session": task, "folder": folder, "engine": engine}),
                    &mut gone,
                );
            }
            "tools" => {
                let request = json!({"op": "tools", "session": task, "server": server});
                return self.ask_mcp(request, &mut gone);
            }
            "call" if asked["arguments"].is_object() => {}
            _ => return Err("unknown mcp request".into()),
        }
        let decide = json!({"op": "decide", "session": task, "server": server, "tool": tool});
        let decided = self.ask_mcp(decide, &mut gone)?;
        let rule = decided["rule"].as_str();
        if rule == Some("deny") {
            return Err("refused by the user's MCP permission rules".into());
        }
        if mode == "plan" && decided["readOnly"] != true {
            return Err("Plan mode: only a tool its server marks read-only may be called".into());
        }
        let mut grant = None;
        if mode != "full" && rule != Some("allow") {
            asking.set(true);
            let arguments = &asked["arguments"];
            let (decision, note, given) =
                self.mcp_card(task, turn, &server, &tool, arguments, &mut gone);
            asking.set(false);
            // A yes goes to a command the proxy says still waits, else it runs nothing and
            // its grant for the turn or the session holds for no other call.
            let decision = kept(decision, || confirmed(stream), over);
            grant = given.filter(|_| decision != Decision::Unanswered);
            match (decision, note) {
                (Decision::Allow | Decision::AllowTurn, _) => {}
                (Decision::Deny, Some(note)) => return Err(format!("refused: {note}")),
                (Decision::Deny, None) => return Err("the user did not approve this call".into()),
                (Decision::Unanswered, _) => return Err(proxy::UNANSWERED.into()),
            }
        }
        let call = json!({"op": "call", "session": task, "server": server, "tool": tool,
            "arguments": asked["arguments"]});
        self.send_call(task, grant, call, over, &mut gone)
    }

    /// The call, and the grant the user gave with it, unless the turn stopped: looked at under
    /// the lock the Stop takes to say so, so that the call goes before the Stop or nothing does,
    /// no grant either.
    fn send_call(
        &self,
        task: &str,
        grant: Option<McpGrant>,
        call: Value,
        over: &dyn Fn() -> bool,
        gone: &mut dyn FnMut() -> bool,
    ) -> Answer {
        let session = call["session"].clone();
        let (id, answer) = {
            let mut state = self.state.lock().unwrap();
            if over() {
                return Err(STOPPED.into());
            }
            if let Some(grant) = grant
                && let Some(session) = state.sessions.get_mut(task)
            {
                session.mcp_grants.push(grant);
            }
            state.mcp.ask(call)?
        };
        self.await_mcp(id, session, &answer, gone)
    }

    /// Asks the user, unless this tool was allowed for the turn or the session. The card goes
    /// away with the command that waits for it.
    fn mcp_card(
        &self,
        task: &str,
        turn: usize,
        server: &str,
        tool: &str,
        arguments: &Value,
        gone: &mut dyn FnMut() -> bool,
    ) -> Decided {
        let (decided, decision) = channel();
        let granted = self.state.lock().unwrap().sessions[task]
            .mcp_grants
            .iter()
            .any(|grant| {
                grant.server == server && grant.tool == tool && grant.turn.is_none_or(|t| t == turn)
            });
        if granted {
            return (Decision::Allow, None, None);
        }
        // The command's timer stops before the card shows (`mcp::forward`), not at the first
        // heartbeat: one whose time ends meanwhile would lose its answer.
        if gone() {
            return (Decision::Unanswered, None, None);
        }
        let id = {
            let mut state = self.state.lock().unwrap();
            state.sequence += 1;
            let id = format!("{task}-mcp-{turn}-{}", state.sequence);
            let card = json!({
                "id": id, "taskId": task, "turn": turn, "kind": "host_call", "name": "bash.mcp",
                "summary": format!("Call {tool} on the MCP server {server}? It runs outside the sandbox."),
                "input": {"server": server, "tool": tool, "arguments": arguments}, "groupable": true,
            });
            state.cards.insert(
                id.clone(),
                PendingApproval {
                    card: card.clone(),
                    reply: Reply::Mcp(decided),
                    deadline: Instant::now() + APPROVAL_TIMEOUT,
                },
            );
            emit(&state, json!({"type": "card", "card": card}));
            id
        };
        self.answered(&id, &decision, gone)
    }

    /// The answer to the card `id`. `Unanswered`, and the card goes away, once `gone` says that
    /// nobody waits for it any more, or after `APPROVAL_TIMEOUT`.
    fn answered(
        &self,
        id: &str,
        decision: &Receiver<Decided>,
        gone: &mut dyn FnMut() -> bool,
    ) -> Decided {
        let deadline = Instant::now() + APPROVAL_TIMEOUT;
        loop {
            match decision.recv_timeout(Duration::from_millis(100)) {
                Ok(decided) => return decided,
                Err(RecvTimeoutError::Disconnected) => return (Decision::Unanswered, None, None),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if gone() || Instant::now() > deadline {
                let mut state = self.state.lock().unwrap();
                if state.cards.contains_key(id) {
                    let _ = finish_card(&mut state, id, Decision::Unanswered, None, None);
                }
                return (Decision::Unanswered, None, None);
            }
        }
    }

    /// A request to the client that holds the servers. `gone` ends the wait and cancels it there.
    fn ask_mcp(&self, request: Value, gone: &mut dyn FnMut() -> bool) -> Answer {
        let session = request["session"].clone();
        let (id, answer) = self.state.lock().unwrap().mcp.ask(request)?;
        self.await_mcp(id, session, &answer, gone)
    }

    /// The client's answer to the request `id`; `gone` ends the wait and cancels it there.
    fn await_mcp(
        &self,
        id: u64,
        session: Value,
        answer: &Receiver<Answer>,
        gone: &mut dyn FnMut() -> bool,
    ) -> Answer {
        loop {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(answer) => return answer,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) if gone() => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        let mut state = self.state.lock().unwrap();
        state.mcp.waiting.remove(&id);
        let cancel = json!({"op": "cancel", "session": session, "call": id.to_string()});
        let _ = state.mcp.ask(cancel);
        Err("the MCP call was interrupted".into())
    }

    fn listen_for_approvals(
        &self,
        task: &str,
        turn: usize,
        listener: &UnixListener,
        done: &AtomicBool,
    ) {
        let stop = self.state.lock().unwrap().sessions[task].stop_file();
        while !done.load(Ordering::Acquire) && !stop.exists() {
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Ok(stream) = os::accepted(stream) {
                        self.proxy_card(task, turn, stream);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(40));
                }
                Err(_) => break,
            }
            self.expire_cards(task, false);
        }
        self.expire_cards(task, true);
    }

    /// The card the turn's proxy asks for: one HTTPS connection to `{"host"}`, or one
    /// `{"docker", "folder"}` command (`proxy::ask`).
    fn proxy_card(&self, task: &str, turn: usize, stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let mut line = String::new();
        let limit = crate::docker::MAX_REQUEST;
        if BufReader::new(&stream)
            .take(limit)
            .read_line(&mut line)
            .is_err()
        {
            return;
        }
        let asked: Value = serde_json::from_str(&line).unwrap_or_default();
        let (kind, summary, input) = if let Some(host) = asked["host"]
            .as_str()
            .filter(|host| proxy::valid_approval_host(host))
        {
            let summary = format!(
                "Allow an HTTPS connection to {host}:443? Bash can send project data to this host."
            );
            ("https", summary, json!({"host": host, "port": 443}))
        } else if let (Some(command), Some(folder)) =
            (asked["docker"].as_str(), asked["folder"].as_str())
        {
            let machine = if cfg!(target_os = "macos") {
                "this Mac"
            } else {
                "this machine"
            };
            let warning = format!(
                "Docker gives the agent your account's rights on {machine}: it can then read, \
                 change and delete your files, outside the project too, and use the network."
            );
            let summary = format!(
                "Let the agent use Docker? {warning}\nIt wants to run, in {folder}:\n{command}"
            );
            // `warning` again for the clients that show the input alone.
            let input = json!({"command": command, "folder": folder, "warning": warning});
            ("docker", summary, input)
        } else if let (Some(command), Some(folder), Some(reason)) = (
            asked["command"].as_str(),
            asked["folder"].as_str(),
            asked["reason"].as_str(),
        ) {
            // Claude Code's auto mode asks before this command (`claude::ask_user`).
            let summary = format!(
                "Run this command? Claude Code's auto mode asks first: {reason}\nIn {folder}:\n{command}"
            );
            let input = json!({"command": command, "folder": folder, "reason": reason});
            ("command", summary, input)
        } else {
            return;
        };
        // From here it only tells whether the command still waits (`expire_cards`).
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
        let mut state = self.state.lock().unwrap();
        if state.sessions[task].stop_file().exists() {
            return;
        }
        state.sequence += 1;
        let id = format!("{task}-{kind}-{turn}-{}", state.sequence);
        let mut card = json!({
            "id": id, "taskId": task, "turn": turn, "kind": "host_call", "name": format!("bash.{kind}"),
            "summary": summary, "input": input, "groupable": false,
        });
        // A command the classifier asks about is asked about alone.
        card["input"]["allowForTurn"] = json!(kind != "command");
        state.cards.insert(
            id,
            PendingApproval {
                card: card.clone(),
                reply: Reply::Proxy(stream),
                deadline: Instant::now() + APPROVAL_TIMEOUT,
            },
        );
        emit(&state, json!({"type": "card", "card": card}));
    }

    /// Closes the cards past their time, those whose command has left, or `all`.
    fn expire_cards(&self, task: &str, all: bool) {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        let expired: Vec<_> = state
            .cards
            .iter_mut()
            .filter(|(_, pending)| pending.card["taskId"] == task)
            .filter_map(|(id, pending)| {
                let left = match &mut pending.reply {
                    Reply::Proxy(stream) => crate::mcp::left(stream),
                    Reply::Mcp(_) => false,
                };
                (all || left || pending.deadline <= now).then(|| id.clone())
            })
            .collect();
        for id in expired {
            let _ = finish_card(&mut state, &id, Decision::Unanswered, None, None);
        }
    }

    fn answer(&self, params: &Value) -> Answer {
        let answer: AnswerCard =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        let mut state = self.state.lock().unwrap();
        let pending = state
            .cards
            .get(&answer.card_id)
            .ok_or("Bash approval already handled or unknown")?;
        let task = pending.card["taskId"].as_str().expect("Bash card task");
        if pending.deadline <= Instant::now() || state.sessions[task].stop_file().exists() {
            let _ = finish_card(
                &mut state,
                &answer.card_id,
                Decision::Unanswered,
                None,
                None,
            );
            return Err("Bash approval expired or the turn stopped".into());
        }
        let mcp = matches!(pending.reply, Reply::Mcp(_));
        // A client's word to the model with a refusal (`denialNoteProtocol`): its own, as
        // orcli's print mode that no one can answer, or the user's.
        let note = answer.note.as_deref().map(str::trim);
        match note {
            Some(note) if answer.decision != "deny" => {
                return Err(format!("A note goes with a refusal only: {note}"));
            }
            Some(note) if note.is_empty() || note.chars().count() > 2000 => {
                return Err("A refusal's note has 1 to 2,000 characters".into());
            }
            _ => {}
        }
        let decision = match (answer.decision.as_str(), answer.scope.as_str()) {
            ("deny", "once") => Decision::Deny,
            ("allow", "once") => Decision::Allow,
            ("allow", "turn" | "task") if mcp => Decision::Allow,
            ("allow", "turn") if pending.card["input"]["allowForTurn"] == true => {
                Decision::AllowTurn
            }
            _ => {
                return Err("A Bash card accepts deny, or allow once or for the turn".into());
            }
        };
        // Kept by the call once its command is seen still there (`mcp_request`).
        let grant = (mcp && answer.scope != "once").then(|| {
            let input = &pending.card["input"];
            McpGrant {
                server: input["server"].as_str().unwrap_or_default().to_owned(),
                tool: input["tool"].as_str().unwrap_or_default().to_owned(),
                turn: (answer.scope == "turn")
                    .then_some(pending.card["turn"].as_u64().unwrap_or(0) as usize),
            }
        });
        finish_card(&mut state, &answer.card_id, decision, note, grant)
            .map_err(|error| error.to_string())?;
        Ok(Value::Null)
    }

    /// What a card asks, whole, for the client that shows its detail (`cardPayloadProtocol`).
    fn card_payload(&self, params: &Value) -> Answer {
        let id = params["cardId"].as_str().ok_or("cardId expected")?;
        let state = self.state.lock().unwrap();
        let pending = state
            .cards
            .get(id)
            .ok_or("Bash approval already handled or unknown")?;
        Ok(json!({"payload": pending.card["input"].to_string(), "truncated": false}))
    }

    fn finished(&self, id: &str, turn: usize, result: Result<Finished, String>) {
        let mut state = self.state.lock().unwrap();
        let mut sequence = state.sequence;
        let session = state.sessions.get_mut(id).expect("started session");
        let mut refusal = None;
        let (entries, mut error) = match result {
            Ok(finished) => {
                session.resumable |= finished.started;
                session.record_usage(id, &finished.summary, &mut sequence, now_millis());
                refusal = finished.refusal.clone();
                (finished.entries(turn, now_millis()), finished.error)
            }
            Err(error) => (Vec::new(), Some(error)),
        };
        if let Some(error) = &error {
            sequence += 1;
            let mut failed = json!({
                "taskId": id, "kind": "turn.failed", "seq": sequence, "turn": turn,
                "tsMs": now_millis(), "payload": {"error": error},
            });
            if let Some(refusal) = refusal {
                failed["payload"]["refusal"] = refusal["refusal"].clone();
            }
            session.turn_events.push(failed);
        }
        session.entries.extend(entries.iter().cloned());
        session.state = "idle";
        if let Err(failure) = session.save(id) {
            error.get_or_insert_with(|| format!("Cannot persist the Bash session: {failure}"));
        }
        state.sequence = sequence;
        if !entries.is_empty() {
            emit(
                &state,
                json!({"type": "entries", "taskId": id, "entries": entries}),
            );
        }
        let _ = fs::remove_file(turn_stop_file(&state.sessions[id].runs, turn));
        emit(&state, status(id, "idle", error.as_deref()));
        self.settled.notify_all();
    }
}

fn read_progress(
    path: &Path,
    offset: &mut u64,
    mut next: impl FnMut(Value),
) -> std::io::Result<()> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    reader.seek(std::io::SeekFrom::Start(*offset))?;
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 && line.last() == Some(&b'\n') {
        *offset += line.len() as u64;
        if let Ok(value) = serde_json::from_slice(&line) {
            next(value);
        }
        line.clear();
    }
    Ok(())
}

/// The thread's entries of a journal row, at the time of the row: the app measures a turn on them.
fn progress_entries(turn: usize, row: &Value) -> Vec<Value> {
    let mut entries = if row["agent"].is_object() {
        agent_entries(turn, row)
    } else if row["role"] == "search" {
        search_entries(turn, row)
    } else {
        Vec::from_iter(untimed_progress_entry(turn, row))
    };
    if row["ts_ms"].is_u64() {
        for entry in &mut entries {
            entry["tsMs"] = row["ts_ms"].clone();
        }
    }
    entries
}

/// A search the engine's provider ran: a call and its end, as a command's.
fn search_entries(turn: usize, row: &Value) -> Vec<Value> {
    let id = format!("web-{turn}-{}", row["id"].as_str().unwrap_or_default());
    vec![
        json!({"role": "assistant", "turn": turn, "content": [{"type": "tool_use",
            "name": "web_search", "id": id, "executor": "engine", "input": {"query": row["query"]}}]}),
        json!({"role": "user", "turn": turn, "content": [{"type": "tool_result",
            "toolUseId": id, "status": "ok", "output": ""}]}),
    ]
}

/// A step of a sub-agent, in the blocks the Kernel gives its own: those started one after the
/// other are the children of one `delegate` call.
fn agent_entries(turn: usize, row: &Value) -> Vec<Value> {
    let (batch, n) = (&row["agent"]["batch"], &row["agent"]["n"]);
    let call = format!("agents-{turn}-{batch}");
    let (step, text) = match row["role"].as_str() {
        Some("agent") => (row["step"].as_str().unwrap_or_default(), &row["text"]),
        Some("tool_start") => ("cell", &row["description"]),
        Some("tool") => ("output", &row["preview"]),
        Some("search") => ("cell", &row["query"]),
        Some("said") => ("message", &row["text"]),
        _ => return Vec::new(),
    };
    if step == "closed" {
        return vec![
            json!({"role": "user", "turn": turn, "content": [{"type": "tool_result",
            "toolUseId": call, "status": "ok", "output": ""}]}),
        ];
    }
    let mut block = json!({"type": "agent", "agentId": format!("{call}-{n}"), "step": step});
    if row["role"] == "search" {
        block["text"] = json!(format!("Web search: {}", text.as_str().unwrap_or_default()));
    } else if text.is_string() {
        block["text"] = text.clone();
    }
    for key in ["engine", "title", "ok"] {
        if !row[key].is_null() {
            block[key] = row[key].clone();
        }
    }
    let step = json!({"role": "system", "turn": turn, "content": [block]});
    if row["opens"] != true {
        return vec![step];
    }
    // An engine's own sub-agents join one after the other: only `delegate` knows them all here.
    let input = match row["agents"].as_array() {
        Some(agents) => json!({"agents": agents}),
        None => json!({}),
    };
    let delegate = json!({"role": "assistant", "turn": turn, "content": [
        {"type": "tool_use", "name": "delegate", "id": call, "executor": "harness", "input": input}]});
    vec![delegate, step]
}

fn untimed_progress_entry(turn: usize, row: &Value) -> Option<Value> {
    // What the model tells between two commands (`claude::Told`).
    let told = match row["role"].as_str()? {
        "said" => Some("text"),
        "reasoning" => Some("reasoning"),
        _ => None,
    };
    if let Some(kind) = told {
        let content = json!([{"type": kind, "text": row["text"].as_str()?}]);
        return Some(json!({"role": "assistant", "turn": turn, "content": content}));
    }
    let call = row["call"].as_u64()?;
    let id = format!("bash-{turn}-{call}");
    let (role, content) = match row["role"].as_str()? {
        "tool_start" => (
            "assistant",
            json!({"type": "tool_use", "name": "bash", "id": id,
            "input": {"title": row["description"], "command": row["command"]}}),
        ),
        "tool" => (
            "user",
            json!({"type": "tool_result", "toolUseId": id,
            "status": if row["is_error"] == true { "error" } else { "ok" },
            "output": row["preview"]}),
        ),
        _ => return None,
    };
    Some(json!({"role": role, "turn": turn, "content": [content]}))
}

impl McpClient {
    /// Sends `request`, numbered, to the client. Its answer comes on the channel.
    fn ask(&mut self, mut request: Value) -> Result<(u64, Receiver<Answer>), String> {
        let gone = "No client of this session holds MCP servers";
        let writer = self.writer.as_ref().and_then(Weak::upgrade).ok_or(gone)?;
        self.asked += 1;
        let id = self.asked;
        if matches!(request["op"].as_str(), Some("tools" | "decide" | "call")) {
            request["call"] = json!(id.to_string());
        }
        let awaited = !matches!(request["op"].as_str(), Some("cancel" | "close"));
        let event = json!({"type": "mcpRequest", "id": id, "request": request});
        let frame = serde_json::to_vec(&Event { event }).map_err(|error| error.to_string())?;
        let (answered, answer) = channel();
        if awaited {
            self.waiting.insert(id, answered);
        }
        if send(&writer, &frame).is_err() {
            self.waiting.remove(&id);
            return Err(gone.into());
        }
        Ok((id, answer))
    }
}

/// A yes holds for a command the proxy says still waits (`confirmed`), and not past the Stop,
/// which may come while it says so: the sandbox does not go at once.
fn kept(decision: Decision, confirmed: impl FnOnce() -> bool, over: &dyn Fn() -> bool) -> Decision {
    let yes = matches!(decision, Decision::Allow | Decision::AllowTurn);
    match yes && (!confirmed() || over()) {
        true => Decision::Unanswered,
        false => decision,
    }
}

/// Whether the proxy says that the command which asked still waits (`mcp::forward`), after
/// its card was answered yes.
fn confirmed(mut stream: &UnixStream) -> bool {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut ack = [0];
    let alive = stream.write_all(b"?").is_ok() && stream.read_exact(&mut ack).is_ok();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
    alive && ack == *b"!"
}

fn finish_card(
    state: &mut State,
    id: &str,
    decision: Decision,
    note: Option<&str>,
    grant: Option<McpGrant>,
) -> std::io::Result<()> {
    let pending = state.cards.remove(id).expect("pending card under lock");
    let result = match pending.reply {
        Reply::Proxy(mut stream) => {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            // The note after the decision, to the end of the stream (`proxy::ask`).
            let note = note.unwrap_or_default().as_bytes();
            stream.write_all(&[&[decision as u8], note].concat())
        }
        Reply::Mcp(decided) => decided
            .send((decision, note.map(str::to_owned), grant))
            .map_err(std::io::Error::other),
    };
    emit(
        state,
        json!({
            "type": "cardClosed", "taskId": pending.card["taskId"], "cardId": id,
        }),
    );
    result
}

/// The id of an engine of `engines` in sessions and for clients: Claude Code's differs from the
/// Kernel's.
fn wire_id(id: &str) -> &str {
    if id == "claude" { ENGINE } else { id }
}

/// The engine that clients name `name`, or by its provider's id, as sessions keep it.
fn engine_name(name: Option<&str>) -> Result<String, String> {
    let name = match name {
        None | Some("claude" | ENGINE) => return Ok(ENGINE.into()),
        Some("chatgpt") => "codex",
        Some(name) => name,
    };
    engine(name).map(|engine| engine.id)
}

fn engine(name: &str) -> Result<crate::engines::Engine, String> {
    let id = if name == ENGINE { "claude" } else { name };
    crate::engines::named(id).ok_or_else(|| {
        let known: Vec<String> = crate::engines::all().into_iter().map(|e| e.name).collect();
        format!(
            "Bash has no engine {name:?} on this machine. It has {}",
            known.join(", ")
        )
    })
}

/// `runtime`: whether the engine's CLI is there (`ready`, `missing`). Bash checks no
/// version but OpenCode's (`outdated` below its minimum).
pub fn account(name: &str) -> Answer {
    let found = engine(name)?;
    let provider = found.provider.0.as_str();
    let runtime = |state: &str| json!({"state": state, "expected": ""});
    let program = match found.program() {
        Ok(program) => program,
        Err(error) => {
            return Ok(json!({"provider": provider, "connected": false,
                "error": error.to_string(), "runtime": runtime("missing")}));
        }
    };
    let connected = match found.id.as_str() {
        "codex" => crate::native::codex_account(),
        "grok" => crate::native::grok_account(),
        "opencode" => crate::opencode::account(),
        // The protocol tells no sign-in: an agent that opens a session has one.
        _ if found.agent.is_some() => found.models().map(|_| true),
        _ => crate::native::command(program.to_str().ok_or("Invalid Claude executable path")?)
            .args(["auth", "status", "--json"])
            .output()
            .map_err(|error| error.to_string())
            .and_then(|output| {
                serde_json::from_slice::<Value>(&output.stdout)
                    .map(|report| report["loggedIn"] == true)
                    .map_err(|_| "Claude Code did not report login status".into())
            }),
    };
    let state = match &connected {
        Err(error) if error.starts_with("OpenCode ") && error.contains(" or newer is required") => {
            "outdated"
        }
        _ => "ready",
    };
    Ok(match connected {
        Ok(connected) => json!({"provider": provider, "connected": connected,
            "borrowed": connected, "runtime": runtime(state)}),
        Err(error) => json!({"provider": provider, "connected": false, "error": error,
            "runtime": runtime(state)}),
    })
}

/// The folder a session without a project works in, its own, inside the data directory. The
/// sandbox opens that folder alone.
fn scratch(data: &Path, name: &str) -> Result<PathBuf, String> {
    let root = data.join(SCRATCH);
    for dir in [&root, &root.join(name)] {
        match os::private_dir(&mut DirBuilder::new()).create(dir) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(error.to_string());
            }
            _ => {}
        }
        let info = fs::symlink_metadata(dir).map_err(|error| error.to_string())?;
        if !info.is_dir() || !os::owned(&info) {
            return Err("Invalid Bash session folder".into());
        }
    }
    Ok(root.join(name))
}

fn validate_project(folder: &Path, data: &Path) -> Result<(), String> {
    let real = folder.canonicalize().map_err(|error| error.to_string())?;
    if real != folder || !folder.is_dir() || data.starts_with(folder) || folder.starts_with(data) {
        return Err("Use a project folder separate from the Bash data directory".into());
    }
    if folder.ancestors().any(|path| path.join(LOCK).is_file()) {
        return Err("Use a project folder outside harness data".into());
    }
    if folder
        .join("skills")
        .canonicalize()
        .is_ok_and(|skills| !skills.starts_with(folder))
    {
        return Err("Bash task skills must stay inside the project folder".into());
    }
    Ok(())
}

fn initial_engine(task: &Session) -> &str {
    task.turn_events
        .iter()
        .find(|event| event["kind"] == "task.engine_changed")
        .and_then(|event| event["payload"]["from"].as_str())
        .unwrap_or(&task.engine)
}

fn journal(state: &State, params: &Value) -> Result<Vec<Value>, String> {
    let selected = params["taskId"].as_str();
    if selected.is_some() {
        session(state, params)?;
    }
    let mut events = Vec::new();
    for (id, task) in &state.sessions {
        if selected.is_some_and(|selected| selected != id) {
            continue;
        }
        events.push(json!({
            "taskId": id, "kind": "task.created", "seq": task.created, "tsMs": task.created_ms,
            "payload": {"engine": initial_engine(task), "instance": initial_engine(task), "repo": task.origin,
                "inPlace": task.base.is_none() && !task.origin.as_os_str().is_empty(), "worktree": task.base.as_ref().map(|_| &task.folder),
                "base": task.base, "permissionMode": task.mode, "title": task.title,
                "account": has_logins(&task.engine).then(|| task.login.id())},
        }));
        events.extend(task.turn_events.iter().cloned());
        if selected.is_some() {
            if let Some(model) = &task.model {
                let last = task
                    .turn_events
                    .iter()
                    .rfind(|event| event["kind"] == "turn.started");
                events.push(json!({
                    "taskId": id, "kind": "task.model_selected",
                    "seq": last.map_or(&Value::Null, |event| &event["seq"]),
                    "tsMs": last.map_or(&Value::Null, |event| &event["tsMs"]),
                    "payload": {"engine": task.engine, "model": model, "effort": task.effort,
                        "fast": task.fast},
                }));
            }
            events.extend(task.usage.iter().cloned());
        }
    }
    let kinds = params["kinds"].as_array();
    events.retain(|event| {
        params["beforeSeq"]
            .as_u64()
            .is_none_or(|before| event["seq"].as_u64().unwrap_or(0) < before)
            && params["kind"]
                .as_str()
                .is_none_or(|kind| event["kind"] == kind)
            && kinds.is_none_or(|kinds| kinds.contains(&event["kind"]))
    });
    events.sort_by_key(|event| std::cmp::Reverse(event["seq"].as_u64().unwrap_or(0)));
    events.truncate(params["limit"].as_u64().unwrap_or(500).min(2000) as usize);
    Ok(events)
}

fn emit(state: &State, event: Value) {
    let frame = serde_json::to_vec(&Event { event }).expect("JSON value");
    for writer in state.subscribers.iter().filter_map(Weak::upgrade) {
        if send(&writer, &frame).is_err() {
            writer.lock().unwrap().close();
        }
    }
}

/// One side of a change of engine, as the notice names it: its login too when it is not the CLI's.
fn side(engine: &str, login: &Login) -> String {
    match &login.account {
        Some(account) => format!("{engine}:{account}"),
        None if has_logins(engine) => format!("{engine}:{CLI_LOGIN}"),
        None => engine.to_owned(),
    }
}

/// Whether a message of this session came more than five minutes after the previous turn ended,
/// `now` being the one that leaves. Claude's cache then lives an hour from there on instead of five
/// minutes: what a pause loses is written again anyway, and a user who paused once does it again.
/// Never sooner, since a change of lifetime writes the whole context again. Replayed on 586 real
/// sessions (22/12/2026): 3,231 $, against 4,284 $ at five minutes and 3,283 $ at one hour.
fn paused(runs: &Path, events: &[Value], now: u64) -> bool {
    let started = events
        .iter()
        .filter(|event| event["kind"] == "turn.started");
    let started =
        started.filter_map(|event| Some((event["turn"].as_u64()?, event["tsMs"].as_u64()?)));
    let mut turns = started.collect::<Vec<_>>();
    turns.push((turns.last().map_or(1, |(turn, _)| turn + 1), now));
    turns.into_iter().any(|(turn, at)| {
        // A turn ended when its journal was last written.
        let journal = runs.join(format!("{}.jsonl", turn.saturating_sub(1)));
        let ended = fs::metadata(journal).and_then(|info| info.modified()).ok();
        let ended = ended.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        ended.is_some_and(|time| at > time.as_millis() as u64 + CACHE_LIFE_MS)
    })
}

/// The life of Claude's default prompt cache (`paused`).
const CACHE_LIFE_MS: u64 = 5 * 60 * 1000;

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn turn_stop_file(runs: &Path, turn: usize) -> PathBuf {
    runs.join(format!("{turn}.stop"))
}

/// Linux reaches it in the session folder whatever its length
/// (`os::at_socket_path`). Elsewhere `sockaddr_un` holds 104 bytes: it is in
/// the per-user temporary folder, named after the session.
fn approval_socket(runs: &Path, turn: usize) -> PathBuf {
    if cfg!(target_os = "linux") {
        return runs.join(format!("{turn}.approval.sock"));
    }
    let session: String = runs
        .file_name()
        .map(|name| name.to_string_lossy().chars().take(13).collect())
        .unwrap_or_default();
    std::env::temp_dir().join(format!("obash-{session}-{turn}.sock"))
}

fn task_id(params: &Value) -> Result<&str, String> {
    params["taskId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .ok_or_else(|| "Expected a Bash taskId".into())
}

fn session<'a>(state: &'a State, params: &Value) -> Result<&'a Session, String> {
    state
        .sessions
        .get(task_id(params)?)
        .ok_or_else(|| "Unknown Bash session".into())
}

fn message(role: &str, turn: usize, text: &str) -> Value {
    json!({"role": role, "turn": turn, "content": [{"type": "text", "text": text}]})
}

fn status(id: &str, state: &str, error: Option<&str>) -> Value {
    json!({"type": "status", "taskId": id, "state": state, "error": error})
}

fn usage(id: &str, turn: usize, engine: &str, summary: &Value) -> Vec<Value> {
    let mut models = Vec::new();
    if let Some(entries) = summary["models"].as_object() {
        for (model, count) in entries {
            models.push(json!({
                "model": model, "input": count["input_tokens"], "output": count["output_tokens"],
                "cacheRead": count["cache_read_tokens"], "cacheWrite": count["cache_write_tokens"],
            }));
        }
    }
    let mut result = Vec::new();
    if !models.is_empty() || summary["providerCostUsd"].is_number() {
        result.push(json!({
            "taskId": id, "kind": "budget.usage", "seq": 2, "turn": turn,
            "payload": {"models": models, "usd": summary["providerCostUsd"]},
        }));
    }
    // Keep a single last-request measurement separate from the whole turn's
    // budget. The session assigns the final sequence numbers when recording it.
    let request = &summary["lastRequest"];
    if let Some(tokens) = request["totalTokens"].as_u64().filter(|n| *n > 0) {
        let window = &request["contextWindow"];
        let (kind, payload) = match engine {
            "grok" => ("engine.grok.usage", json!({"usage":request})),
            "opencode" => (
                "engine.opencode.context",
                json!({"measured":true, "used":tokens, "size":window}),
            ),
            _ if engine != ENGINE && engine != "claude" && engine != "codex" => (
                "engine.acp.context",
                json!({"measured":true, "used":tokens, "size":window}),
            ),
            "codex" => (
                "engine.codex.usage",
                json!({"tokenUsage":{
                "last":{"totalTokens":tokens}, "modelContextWindow":window}}),
            ),
            _ => (
                "engine.claude.context",
                json!({"usedTokens":tokens, "maxTokens":window}),
            ),
        };
        result.push(json!({"taskId":id, "kind":kind, "turn":turn, "payload":payload}));
    }
    let count = summary["tool_calls"].as_u64().unwrap_or(0);
    result.extend((0..count).map(|call| {
        json!({
            "taskId": id, "kind": "tool.requested", "seq": 3 + call, "turn": turn,
            "payload": {"name": "bash"},
        })
    }));
    result
}

struct Turn {
    command: Command,
    prompt_file: PathBuf,
    handoff_file: Option<PathBuf>,
    journal: PathBuf,
    approvals: Option<UnixListener>,
    approval_path: Option<PathBuf>,
    mcp_path: PathBuf,
    mode: &'static str,
}

fn code_mode(method: &str, params: &Value) -> Result<Option<bool>, String> {
    if method == "harness_send" {
        return match params.get("codeMode") {
            None => Ok(None),
            Some(_) => Err("Choose Code Mode at session start or resume".into()),
        };
    }
    let fields = serde_json::from_value::<orcharness_rpc::session::CodeModeFields>(
        json!({"codeMode":params["codeMode"]}),
    )
    .map_err(|_| "codeMode must be a boolean")?;
    Ok(Some(fields.code_mode.unwrap_or_default()))
}

#[test]
fn code_mode_is_selected_at_open_and_preserved_on_send() {
    for method in ["harness_start", "harness_resume"] {
        assert_eq!(code_mode(method, &json!({})).unwrap(), Some(false));
        assert_eq!(
            code_mode(method, &json!({"codeMode":true})).unwrap(),
            Some(true)
        );
        assert!(code_mode(method, &json!({"codeMode":"yes"})).is_err());
    }
    assert_eq!(code_mode("harness_send", &json!({})).unwrap(), None);
    assert!(code_mode("harness_send", &json!({"codeMode":false})).is_err());
}

struct TurnEngine<'a> {
    code_mode: bool,
    name: &'a str,
    native_id: &'a str,
    resume: bool,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    fast: Option<&'a str>,
    account_home: Option<&'a Path>,
    handoff: Option<&'a str>,
}

/// A session in a private temporary folder, removed with the guard.
#[cfg(test)]
fn fixture_session(tag: &str) -> (Session, crate::agent::RunDir) {
    let runs = std::env::temp_dir().join(format!("orcharness-{tag}-{}", std::process::id()));
    os::private_dir(&mut DirBuilder::new())
        .create(&runs)
        .unwrap();
    let cleanup = crate::agent::RunDir(runs.clone());
    let folder = runs.join("project");
    fs::create_dir(&folder).unwrap();
    let session = Session {
        code_mode: false,
        folder: folder.clone(),
        origin: folder,
        base: None,
        engine: ENGINE.into(),
        runs,
        native_id: "00000000-0000-0000-0000-000000000001".into(),
        active_handoff: None,
        model: None,
        effort: None,
        fast: None,
        mode: None,
        login: Login::default(),
        title: None,
        entries: Vec::new(),
        usage: Vec::new(),
        turns: 0,
        created: 0,
        created_ms: 0,
        turn_events: Vec::new(),
        resumable: false,
        state: "idle",
        mcp_grants: Vec::new(),
        stopping: Default::default(),
        taken_ports: None,
    };
    (session, cleanup)
}

#[test]
fn claude_cost_counts_only_the_native_session_increment_after_reopening() {
    let (mut session, _guard) = fixture_session("claude-cost");
    let id = "cost";
    // Both legacy formats billed the whole cumulative total.
    session.usage.extend([
        json!({"kind":"budget.usage", "seq":1, "payload":{"usd":0.01}}),
        json!({"kind":"budget.usage", "seq":2, "payload":{"usd":0.03, "added":{"usd":0.02}}}),
    ]);
    let folder = tempfile::tempdir().unwrap();
    session.runs = folder.path().join(id);
    fs::create_dir(&session.runs).unwrap();
    session.save(id).unwrap();
    let mut state = read_sessions(folder.path()).unwrap();
    let mut seq = state.sequence;
    let session = state.sessions.get_mut(id).unwrap();
    session.add_usage(json!({"kind":"budget.usage", "seq":3,
        "payload":{"source":"session_title", "usd":0.001}}));
    seq += 1;
    let receipt = |usd, native| json!({"providerCostUsd":usd,"providerSessionId":native});
    session.record_usage(id, &receipt(0.05, "provider-a"), &mut seq, 2);
    let cost = |session: &Session| {
        session.usage.last().unwrap()["payload"]["usd"]
            .as_f64()
            .unwrap()
    };
    let close_to =
        |cost: f64, expected: f64| assert!((cost - expected).abs() < 1e-12, "{cost} != {expected}");
    close_to(cost(session), 0.051);
    session.save(id).unwrap();
    let mut reopened = read_sessions(folder.path()).unwrap();
    let session = reopened.sessions.get_mut(id).unwrap();
    session.record_usage(id, &receipt(0.06, "provider-a"), &mut seq, 3);
    close_to(cost(session), 0.061);
    session.record_usage(id, &receipt(0.01, "provider-a"), &mut seq, 4);
    close_to(cost(session), 0.071);
    session.native_id = "new-native-id".into();
    session.record_usage(id, &receipt(0.03, "provider-b"), &mut seq, 5);
    close_to(cost(session), 0.101);
}

#[test]
fn recovery_replays_live_entries_saved_by_a_title_exactly_once() {
    let (mut session, _guard) = fixture_session("title-recovery");
    let data = tempfile::tempdir().unwrap();
    session.runs = data.path().join("recover");
    fs::create_dir(&session.runs).unwrap();
    session.turns = 2;
    session.state = "running";
    let rows = [
        json!({"role":"start"}),
        json!({"role":"reasoning","text":"Thinking"}),
        json!({"role":"said","text":"I'll check"}),
        json!({"role":"tool_start","call":1,"command":"bun test"}),
        json!({"role":"tool","call":1,"preview":"OK"}),
    ];
    let previous = message("assistant", 1, "Earlier");
    let prompt = message("user", 2, "Check");
    session.entries = vec![previous.clone(), prompt.clone()];
    let live: Vec<_> = rows
        .iter()
        .flat_map(|row| progress_entries(2, row))
        .collect();
    session.entries.extend(live.iter().cloned());
    session.title = Some("A title received during the turn".into());
    session.save("recover").unwrap();
    write_test_journal(&session.runs.join("2.jsonl"), &rows);
    for expected in [
        read_sessions(data.path()).unwrap(),
        read_sessions(data.path()).unwrap(),
    ] {
        let session = &expected.sessions["recover"];
        assert_eq!(&session.entries[..2], &[previous.clone(), prompt.clone()]);
        assert_eq!(&session.entries[2..6], &live);
        assert_eq!(session.entries.len(), 7);
        assert_eq!(session.entries[6]["content"][0]["kind"], "turn.interrupted");
    }
}

#[cfg(test)]
fn write_test_journal(path: &Path, rows: &[Value]) {
    let mut file = File::create(path).unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
}

#[test]
fn text_already_said_before_a_tool_is_neither_partial_nor_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turn.jsonl");
    let before = [
        json!({"role":"start"}),
        json!({"role":"text_delta","message_id":"first","text":"I'll check."}),
        json!({"role":"assistant","message_id":"first","text":"I'll check."}),
        json!({"role":"said","message_id":"first","text":"I'll check."}),
        json!({"role":"assistant","message_id":"first","text":"I'll check."}),
    ];
    for (end, expected) in [
        (json!({"role":"summary","stop":"stopped"}), None),
        (json!({"role":"result","text":""}), None),
        (
            json!({"role":"text_delta","message_id":"next","text":"New preview"}),
            Some("New preview"),
        ),
    ] {
        let rows: Vec<_> = before.iter().cloned().chain([end]).collect();
        write_test_journal(&path, &rows);
        let mut finished = Finished::default();
        finished.read_journal(&path).unwrap();
        assert_eq!(finished.partial.as_deref(), expected);
        assert!(finished.answer.is_none());
        let entries = finished.untimed_entries(1);
        assert!(!json!(entries).to_string().contains("I'll check."));
        // What it was saying is its message; the notice only says that the turn was cut.
        let said = expected.map(|text| message("assistant", 1, text));
        assert_eq!(entries.len(), 1 + said.iter().count());
        assert!(said.is_none_or(|said| entries[0] == said));
        let cut = &entries[entries.len() - 1]["content"][0];
        assert_eq!(cut["text"], "Bash turn interrupted.");
    }
}

/// The app reads a sub-agent of Bash as it reads the Kernel's, and its tokens are the turn's.
#[test]
fn a_sub_agent_is_told_in_blocks_and_counted_in_the_turn() {
    let agent = json!({"batch": 1, "n": 2});
    let rows = [
        json!({"role":"start"}),
        json!({"role":"agent","step":"started","opens":true,"engine":"codex","title":"policy","agent":{"batch":1,"n":1}}),
        json!({"role":"agent","step":"started","opens":false,"engine":"codex","title":"chips","agent":agent}),
        json!({"role":"search","id":"ws_1","query":"AI chips","agent":agent}),
        json!({"role":"tool_start","call":1,"command":"ls","description":"List","agent":agent}),
        json!({"role":"tool","call":1,"preview":"a.txt","agent":agent}),
        json!({"role":"said","text":"Almost.","agent":agent}),
        json!({"role":"assistant","message_id":"agent-1-2-1","model":"m","input_tokens":5,
            "output_tokens":7,"cache_read_tokens":0,"cache_write_tokens":0,"agent":agent}),
        json!({"role":"agent","step":"finished","ok":true,"text":"Report","agent":agent}),
        json!({"role":"agent","step":"closed","agent":{"batch":1}}),
        json!({"role":"search","id":"ws_2","query":"The parent's own"}),
        json!({"role":"result","text":"Done."}),
    ];
    let entries: Vec<_> = rows
        .iter()
        .flat_map(|row| progress_entries(3, row))
        .collect();
    let block = |at: usize| entries[at]["content"][0].clone();
    assert_eq!(block(0)["name"], "delegate");
    // Older clients read no call without it.
    assert_eq!(block(0)["executor"], "harness");
    // The call ends with its sub-agents: without it a client says it never returned.
    assert_eq!(
        (&block(8)["toolUseId"], &block(8)["status"]),
        (&block(0)["id"], &json!("ok"))
    );
    assert_eq!(block(9)["executor"], "engine");
    assert_eq!(
        (&block(0)["id"], &block(1)["agentId"]),
        (&json!("agents-3-1"), &json!("agents-3-1-1"))
    );
    let steps: Vec<_> = (2..8)
        .map(|at| (block(at)["step"].clone(), block(at)["text"].clone()))
        .collect();
    assert_eq!(
        json!(steps),
        json!([
            ["started", null],
            ["cell", "Web search: AI chips"],
            ["cell", "List"],
            ["output", "a.txt"],
            ["message", "Almost."],
            ["finished", "Report"]
        ])
    );
    assert_eq!(
        (block(9)["name"].as_str(), block(10)["toolUseId"].as_str()),
        (Some("web_search"), Some("web-3-ws_2"))
    );
    assert_eq!(entries.len(), 11);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turn.jsonl");
    write_test_journal(&path, &rows);
    let mut finished = Finished::default();
    finished.read_journal(&path).unwrap();
    assert_eq!(finished.answer.as_deref(), Some("Done."));
    assert_eq!(finished.summary["tool_calls"], 1);
    assert_eq!(finished.summary["models"]["m"]["output_tokens"], 7);
    assert!(
        finished.summary["lastRequest"].is_null(),
        "the gauge is the parent's"
    );
}

/// As in the Kernel's transcript, the call holds what was asked of each sub-agent: a client shows
/// the model there. An engine's own sub-agents are not known when the first one starts.
#[cfg(test)]
#[test]
fn a_delegate_call_holds_the_model_asked_for_each_sub_agent() {
    let asked = json!([{"engine":"claude","title":"Read","model":"haiku"},
        {"engine":"codex","title":"Check","model":null}]);
    let mut row = json!({"role":"agent","step":"started","opens":true,"engine":"claude",
        "title":"Read","model":"haiku","agent":{"batch":1,"n":1},"agents":asked});
    let input = |row: &Value| progress_entries(1, row)[0]["content"][0]["input"].clone();
    assert_eq!(input(&row), json!({"agents": asked}));
    row.as_object_mut().unwrap().remove("agents");
    assert_eq!(input(&row), json!({}));
}

#[cfg(test)]
#[test]
fn a_long_conversation_is_handed_over_with_its_first_message_and_its_latest() {
    let (mut session, _guard) = fixture_session("handoff");
    let said = |turn: usize, text: String| message("assistant", turn, &text);
    session.entries = vec![message("user", 1, "THE GOAL")];
    session.entries.push(said(1, "short answer".into()));
    let whole = session.handoff("codex", 10).unwrap();
    assert!(whole.contains("THE GOAL") && whole.contains("short answer"));
    assert!(!whole.contains("left out"));
    let long = |turn: usize| said(turn, format!("MARK-{turn} {}", "word ".repeat(1600)));
    session.entries.extend((2..40).map(long));
    for (engine, limit) in [("claude-bash", 96 * 1024), ("opencode", 20 * 1024)] {
        let cut = session.handoff(engine, 1000).unwrap();
        assert!(cut.len() < limit + 300, "{engine}: {}", cut.len());
        assert!(cut.contains("THE GOAL") && cut.contains("MARK-39 "));
        assert!(cut.contains("messages left out here") && !cut.contains("MARK-2 "));
    }
    // A message larger than the allowance leaves the first one, never an error.
    let alone = session.handoff("claude-bash", 200 * 1024).unwrap();
    assert!(alone.contains("THE GOAL") && !alone.contains("MARK-39 "));
}

/// The runner's argv for one turn of `session` on `engine`, without starting it; the
/// turn keeps its task file while it lives.
#[cfg(test)]
fn runner_args(session: &Session, engine: TurnEngine<'_>) -> (Turn, Vec<String>) {
    let turn = Turn::prepare(session, 1, "fixture", "plan", engine).unwrap();
    let args = turn
        .command
        .get_args()
        .map(|arg| arg.to_str().unwrap().to_owned())
        .collect();
    (turn, args)
}

#[test]
fn code_mode_reaches_the_runner_without_changing_the_plan_profile() {
    let (session, _cleanup) = fixture_session("code-mode-turn");
    for name in [ENGINE, "codex", "grok", "opencode"] {
        for enabled in [false, true] {
            let engine = TurnEngine {
                code_mode: enabled,
                name,
                native_id: &session.native_id,
                resume: false,
                model: None,
                effort: None,
                fast: None,
                account_home: None,
                handoff: None,
            };
            // Only inspect the command. No engine process, credentials or sockets.
            let (_turn, args) = runner_args(&session, engine);
            let cfg = crate::parse(&args).unwrap().0;
            assert_eq!(cfg.code_mode, enabled);
            assert!(cfg.read_only && cfg.sandbox == crate::sandbox::Backend::native());
            assert!(cfg.stop_file.is_some());
            // view_media wherever the engine's transport carries an image.
            assert_eq!(cfg.view_media, matches!(name, ENGINE | "codex"), "{name}");
        }
    }
}

/// The flags of the bench's `launch_args` (bench/orcharness_bash_agent.py) besides its
/// per-trial paths, model and container; bench/test_bench.py pins the same list.
#[cfg(test)]
const BENCH_FLAGS: [&str; 4] = ["--backend", "claude", "--max-tool-calls", "300"];

/// The app measures how long a turn worked on the times of its entries.
#[test]
fn every_entry_of_a_turn_says_when_it_was() {
    let row = |role: &str| json!({"role": role, "call": 1, "text": "I look.", "ts_ms": 7});
    for role in ["said", "reasoning", "tool_start", "tool"] {
        assert_eq!(progress_entries(1, &row(role))[0]["tsMs"], 7, "{role}");
    }
    // An older journal without a time: the app falls back on the start of the turn.
    let old = json!({"role": "said", "text": "I look."});
    assert!(progress_entries(1, &old)[0].get("tsMs").is_none());
    let finished = Finished {
        started: true,
        answer: Some("Done.".into()),
        ..Finished::default()
    };
    assert_eq!(finished.entries(1, 9)[0]["tsMs"], 9);
}

/// The command that waits hears of the card before the card shows, not at the first heartbeat.
#[test]
fn an_mcp_card_is_announced_before_it_shows() {
    let (session, _cleanup) = fixture_session("mcp-card-beat");
    let daemon = Arc::new(Daemon {
        data: session.runs.clone(),
        state: Mutex::new(State::default()),
        settled: Condvar::new(),
    });
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .insert("t".into(), session);
    let beats = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let asking = std::thread::spawn({
        let (daemon, beats) = (Arc::clone(&daemon), Arc::clone(&beats));
        move || {
            let mut gone = || {
                beats.fetch_add(1, Ordering::SeqCst);
                false
            };
            daemon
                .mcp_card("t", 1, "tools", "send", &json!({}), &mut gone)
                .0
        }
    });
    let id = loop {
        if let Some(id) = daemon.state.lock().unwrap().cards.keys().next() {
            break id.clone();
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(beats.load(Ordering::SeqCst) > 0);
    let mut state = daemon.state.lock().unwrap();
    finish_card(&mut state, &id, Decision::Deny, None, None).unwrap();
    drop(state);
    assert_eq!(asking.join().unwrap(), Decision::Deny);
}

/// The Stop after the yes and before the call: nothing goes, and no grant stays for later.
#[test]
fn a_call_goes_before_the_stop_or_not_at_all() {
    let (session, _cleanup) = fixture_session("send-call");
    let daemon = Daemon {
        data: session.runs.clone(),
        state: Mutex::new(State::default()),
        settled: Condvar::new(),
    };
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .insert("t".into(), session);
    let grant = || McpGrant {
        server: "tools".into(),
        tool: "send".into(),
        turn: None,
    };
    let call = json!({"op": "call", "session": "t", "server": "tools", "tool": "send"});
    let grants = || daemon.state.lock().unwrap().sessions["t"].mcp_grants.len();
    let stopped = daemon.send_call("t", Some(grant()), call.clone(), &|| true, &mut || false);
    assert_eq!(stopped, Err(STOPPED.into()));
    assert_eq!(grants(), 0);
    // Before the Stop: the grant stays and the call goes (to no client here).
    let sent = daemon.send_call("t", Some(grant()), call, &|| false, &mut || false);
    assert!(sent.unwrap_err().contains("No client"));
    assert_eq!(grants(), 1);
}

#[test]
fn a_yes_holds_for_a_command_still_there_and_not_past_the_stop() {
    let stopped = std::cell::Cell::new(false);
    let over = || stopped.get();
    assert_eq!(
        kept(Decision::AllowTurn, || true, &over),
        Decision::AllowTurn
    );
    assert_eq!(kept(Decision::Allow, || false, &over), Decision::Unanswered);
    // The Stop comes while the proxy confirms: its yes holds for nothing.
    let confirming = || {
        stopped.set(true);
        true
    };
    assert_eq!(
        kept(Decision::AllowTurn, confirming, &over),
        Decision::Unanswered
    );
    assert_eq!(kept(Decision::Deny, || true, &over), Decision::Deny);
}

#[test]
fn the_daemon_runs_the_benchs_profile() {
    let (session, _cleanup) = fixture_session("bench-profile");
    let engine = TurnEngine {
        code_mode: false,
        name: ENGINE,
        native_id: &session.native_id,
        resume: false,
        model: None,
        effort: None,
        fast: None,
        account_home: None,
        handoff: None,
    };
    let (_turn, args) = runner_args(&session, engine);
    let daemon = crate::parse(&args).unwrap().0;
    let task = session.runs.join("bench-task.txt");
    fs::write(&task, "fixture").unwrap();
    let mut bench = vec!["run".to_owned()];
    bench.extend(BENCH_FLAGS.map(String::from));
    for arg in [
        "--task-file",
        task.to_str().unwrap(),
        "--journal",
        session.runs.join("bench.jsonl").to_str().unwrap(),
        "--model",
        "claude-opus-5-5",
        "--sandbox",
        "docker:task-container",
        "--workdir",
        "/app",
    ] {
        bench.push(arg.to_owned());
    }
    let bench = crate::parse(&bench).unwrap().0;
    let (mut daemon, bench) = (
        crate::agent::profile(&daemon),
        crate::agent::profile(&bench),
    );
    // A session alone: its own prompt words and no meter (21/12/2026).
    assert_ne!(daemon["prompt_fnv1a64"], bench["prompt_fnv1a64"]);
    assert_eq!(
        (&daemon["flags"]["meter"], &bench["flags"]["meter"]),
        (&json!(false), &json!(true))
    );
    daemon["prompt_fnv1a64"] = bench["prompt_fnv1a64"].clone();
    daemon["flags"]["meter"] = json!(true);
    assert_eq!(daemon, bench);
    // The comparison profile: no request cap, view_media offered.
    let flags = &bench["flags"];
    assert_eq!(flags["max_turns"], Value::Null);
    assert_eq!(flags["view_media"], json!(true));
}

impl Drop for Turn {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.prompt_file);
        if let Some(path) = &self.handoff_file {
            let _ = fs::remove_file(path);
        }
        if let Some(path) = &self.approval_path {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_file(&self.mcp_path);
    }
}

impl Turn {
    fn prepare(
        session: &Session,
        turn: usize,
        prompt: &str,
        mode: &str,
        engine: TurnEngine<'_>,
    ) -> Result<Self, String> {
        let prompt_file = session.runs.join(format!("{turn}.txt"));
        let journal = session.runs.join(format!("{turn}.jsonl"));
        let stop_file = turn_stop_file(&session.runs, turn);
        let skills = session.runs.join("skills");
        let project = (!session.origin.as_os_str().is_empty()).then_some(session.folder.as_path());
        crate::skills::stage(project, engine.name, &skills)
            .map_err(|error| format!("Bash could not read the skills: {error}"))?;
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut command = Command::new(program);
        let mut file = os::private(OpenOptions::new().write(true).create_new(true))
            .open(&prompt_file)
            .map_err(|error| error.to_string())?;
        if let Err(error) = file.write_all(prompt.as_bytes()) {
            let _ = fs::remove_file(&prompt_file);
            return Err(error.to_string());
        }
        command
            .arg("run")
            .args([
                "--backend",
                match engine.name {
                    ENGINE => "claude",
                    "codex" | "grok" | "opencode" => engine.name,
                    _ => "acp",
                },
            ])
            .arg("--task-file")
            .arg(&prompt_file)
            .arg("--workdir")
            .arg(&session.folder)
            .arg("--skills-dir")
            .arg(&skills)
            .arg("--journal")
            .arg(&journal)
            .arg("--stop-file")
            .arg(&stop_file)
            // The bench's profile (P0-3): view_media where the engine carries images,
            // no request cap; the sandbox, the mode and the session's own below differ.
            .args(["--sandbox", crate::sandbox::Backend::native().name()])
            // The session's own: its user's instructions, its prompt without the bench's call
            // to few calls (`context::SESSION_START`), and what its task made before. No meter:
            // its cost line at each call pushes the model to do less, and the user reads the
            // usage from the journal, never from that line.
            .arg("--user-rules")
            .arg("--no-meter")
            .arg("--created")
            .arg(session.runs.join("created.json"))
            .arg("--cache")
            .arg(session.runs.join(CACHE));
        if engine.code_mode {
            command.arg("--code-mode");
        }
        // Work is handed from any engine to any other of the machine.
        command.arg("--delegate");
        match engine.name {
            // The provider searches, not this machine: Plan keeps it, as its own CLIs do, and its
            // commands still have no network.
            "codex" | ENGINE => {
                command.args(["--subagents", "--web-search"]);
            }
            "grok" | "opencode" => {}
            agent => {
                command.args(["--agent", agent]);
            }
        }
        if let Some(ports) = &session.taken_ports {
            command.args(["--taken-ports", &crate::sandbox::port_list(ports)]);
        }
        let approval_path = (mode == "auto").then(|| approval_socket(&session.runs, turn));
        let mut approvals = None;
        if let Some(path) = &approval_path {
            let bind = proxy::at_approval_socket(path, |path| UnixListener::bind(path));
            match bind {
                Ok(listener) => {
                    if let Err(error) = listener.set_nonblocking(true) {
                        let _ = fs::remove_file(path);
                        let _ = fs::remove_file(&prompt_file);
                        return Err(error.to_string());
                    }
                    approvals = Some(listener);
                    command.arg("--approval-socket").arg(path);
                }
                Err(error) => {
                    let _ = fs::remove_file(&prompt_file);
                    return Err(error.to_string());
                }
            }
        } else if mode == "plan" {
            command.arg("--read-only-project");
        }
        let identity = if engine.resume {
            "--resume"
        } else {
            "--session-id"
        };
        command.args([identity, engine.native_id]);
        if let Some(model) = engine.model {
            command.args(["--model", model]);
        }
        if let Some(effort) = engine.effort {
            command.args(["--effort", effort]);
        }
        if let Some(tier) = engine.fast {
            command.args(["--fast", tier]);
        }
        if let Some(home) = engine.account_home {
            command.arg("--account-home").arg(home);
        }
        // The daemon path borrows Claude Code's native login, with no silent
        // change to an API credential inherited from the launching terminal.
        command
            .env_remove(crate::claude::TOKEN_VAR)
            .env(WATCH_PARENT, "1")
            .stdin(Stdio::null());
        // The runner and the engine it starts stay out of the daemon's group
        // and session: a signal sent there (an engine, a terminal) leaves the
        // daemon and its client alone. Stop goes through the stop file.
        os::new_session(&mut command);
        watch_parent(&mut command);
        let mut run = Self {
            command,
            prompt_file,
            handoff_file: None,
            journal,
            approvals,
            approval_path,
            mcp_path: crate::mcp::socket(&approval_socket(&session.runs, turn)),
            mode: match mode {
                "plan" => "plan",
                "auto" => "auto",
                _ => "full",
            },
        };
        run.command.env_remove(HANDOFF_FILE);
        if let Some(handoff) = engine.handoff {
            let path = session.runs.join(format!("{turn}.handoff"));
            let mut file = os::private(OpenOptions::new().write(true).create_new(true))
                .open(&path)
                .map_err(|error| error.to_string())?;
            run.handoff_file = Some(path.clone());
            file.write_all(handoff.as_bytes())
                .map_err(|error| error.to_string())?;
            run.command.env(HANDOFF_FILE, path);
        }
        Ok(run)
    }

    fn complete(&mut self) -> Result<Finished, String> {
        let output = self.command.output();
        let _ = fs::remove_file(&self.prompt_file);
        let output = output.map_err(|error| error.to_string())?;
        let mut finished = Finished {
            summary: serde_json::from_slice(&output.stdout).unwrap_or(Value::Null),
            error: (!output.status.success()).then(|| {
                let stderr = String::from_utf8_lossy(&output.stderr);
                if let Some(reason) = stderr.lines().filter_map(|line| line.strip_prefix("error: "))
                    .find(|line| ["Codex ", "Grok ", "OpenCode "].iter().any(|name| line.starts_with(name))) {
                    return reason.chars().take(400).collect();
                }
                if stderr.lines().any(|line| line.starts_with("error: sandbox ")) {
                    if cfg!(target_os = "macos") {
                        "Bash could not start its macOS sandbox (sandbox-exec)."
                    } else {
                        "Bash could not start Bubblewrap. Check that Bubblewrap and user namespaces are available."
                    }
                } else {
                    "Bash could not finish the turn. Check the engine connection with orcli doctor."
                }.into()
            }),
            ..Finished::default()
        };
        if self.journal.is_file() {
            finished.read_journal(&self.journal)?;
        } else if finished.error.is_none() {
            return Err("The Bash runner did not write a journal".into());
        }
        if let Some(stop) = finished.summary["stop"]
            .as_str()
            .filter(|_| finished.error.is_some())
        {
            finished.error = Some(format!(
                "Bash turn ended with {stop}. Journal: {}",
                self.journal.display()
            ));
        }
        Ok(finished)
    }
}

impl Finished {
    /// What the turn that ended at `at` leaves last in the thread.
    fn entries(&self, turn: usize, at: u64) -> Vec<Value> {
        let mut entries = self.untimed_entries(turn);
        for entry in &mut entries {
            entry["tsMs"] = json!(at);
        }
        entries
    }

    fn untimed_entries(&self, turn: usize) -> Vec<Value> {
        if self.summary["stop"] != "stopped"
            && let Some(text) = &self.answer
        {
            return vec![message("assistant", turn, text)];
        }
        let notice = |kind: &str, text: &Value| {
            json!({"role": "system", "turn": turn, "content": [
                {"type": "notice", "kind": kind, "text": text}
            ]})
        };
        if let Some(refusal) = &self.refusal {
            return vec![notice("turn.failed", &refusal["text"])];
        }
        if !self.started {
            return Vec::new();
        }
        // What the model was saying stays its own words, before what cut it.
        let partial = self
            .partial
            .as_deref()
            .map(|text| message("assistant", turn, text));
        let cut = notice("turn.interrupted", &json!("Bash turn interrupted."));
        partial.into_iter().chain([cut]).collect()
    }

    fn read_journal(&mut self, path: &Path) -> Result<(), String> {
        let journal = File::open(path).map_err(|error| error.to_string())?;
        let mut requests = HashMap::new();
        let mut latest = Value::Null;
        let mut calls = 0;
        let mut streamed: Vec<(Option<String>, String)> = Vec::new();
        let mut partial_id = None;
        let mut told = HashSet::new();
        for line in BufReader::new(journal).lines() {
            let line = line.map_err(|error| error.to_string())?;
            let entry: Value = match serde_json::from_str(&line) {
                Ok(entry) => entry,
                // A process killed during a write can leave one incomplete line.
                Err(error) if error.is_eof() => break,
                Err(error) => return Err(error.to_string()),
            };
            let response = entry["message_id"].as_str();
            // A sub-agent's rows: its tokens and calls are the turn's, its words are not.
            if entry["agent"].is_object() {
                match entry["role"].as_str() {
                    Some("tool") => calls += 1,
                    Some("assistant") => {
                        if let Some(id) = response {
                            requests.insert(id.to_owned(), entry);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            match entry["role"].as_str() {
                Some("start") => self.started = true,
                Some("text_delta") if response.is_none_or(|id| !told.contains(id)) => {
                    let text = entry["text"].as_str().unwrap_or_default();
                    if let Some((_, tail)) = streamed
                        .last_mut()
                        .filter(|(id, _)| id.as_deref() == response)
                    {
                        tail.push_str(text);
                    } else {
                        streamed.push((response.map(str::to_owned), text.to_owned()));
                    }
                }
                Some("said") => {
                    if let Some(id) = response {
                        told.insert(id.to_owned());
                        streamed.retain(|(response, _)| response.as_deref() != Some(id));
                        if partial_id.as_deref() == Some(id) {
                            self.partial = None;
                            partial_id = None;
                        }
                    }
                }
                Some("summary") => {
                    let cost = self.summary["providerCostUsd"].clone();
                    let session = self.summary["providerSessionId"].clone();
                    self.summary = entry;
                    self.summary["providerCostUsd"] = cost;
                    self.summary["providerSessionId"] = session;
                }
                Some("assistant") => {
                    let tokens = entry["request_tokens"].as_u64().or_else(|| {
                        TOKEN_FIELDS
                            .iter()
                            .try_fold(0u64, |sum, field| sum.checked_add(entry[field].as_u64()?))
                    });
                    latest = json!({"model":entry["model"],"totalTokens":tokens,
                        "contextWindow":entry["context_window"].as_u64().filter(|n| *n>0)});
                    if let Some(text) = entry["text"].as_str().filter(|text| !text.is_empty())
                        && response.is_none_or(|id| !told.contains(id))
                    {
                        self.partial = Some(text.to_owned());
                        partial_id = response.map(str::to_owned);
                    }
                    if let Some(message) = response {
                        requests.insert(message.to_owned(), entry);
                    }
                }
                Some("tool") => calls += 1,
                Some("refusal") => self.refusal = Some(entry),
                Some("result") => {
                    if let Some(model) = latest["model"].as_str()
                        && let Some(window) = entry["model_usage"][model]["contextWindow"]
                            .as_u64()
                            .filter(|n| *n > 0)
                    {
                        latest["contextWindow"] = json!(window);
                    }
                    if entry["is_error"] != true {
                        self.answer = entry["text"]
                            .as_str()
                            .filter(|text| !text.is_empty())
                            .map(str::to_owned)
                            .or_else(|| self.partial.clone());
                    }
                    if entry["total_cost_usd"].is_number() {
                        self.summary["providerCostUsd"] = entry["total_cost_usd"].clone();
                        self.summary["providerSessionId"] = entry["session_id"].clone();
                    }
                }
                _ => {}
            }
        }
        if latest["totalTokens"].is_u64() {
            self.summary["lastRequest"] = latest;
        }
        if !self.summary["models"].is_object() && !requests.is_empty() {
            let mut observed = HashMap::<&str, [u64; 4]>::new();
            for entry in requests.values() {
                if let Some(model) = entry["model"].as_str() {
                    let totals = observed.entry(model).or_default();
                    for (total, field) in totals.iter_mut().zip(TOKEN_FIELDS) {
                        *total += entry[field].as_u64().unwrap_or(0);
                    }
                }
            }
            let models = observed
                .into_iter()
                .map(|(model, totals)| {
                    let counts = TOKEN_FIELDS
                        .into_iter()
                        .zip(totals)
                        .map(|(field, total)| (field.to_owned(), json!(total)))
                        .collect();
                    (model.to_owned(), Value::Object(counts))
                })
                .collect();
            self.summary["models"] = Value::Object(models);
        }
        if self.started {
            self.summary["tool_calls"] = json!(calls);
        }
        if self.summary["stop"] == "stopped" {
            self.answer = None;
        }
        if self.partial.is_none() {
            let streamed: String = streamed.into_iter().map(|(_, text)| text).collect();
            if !streamed.is_empty() {
                self.partial = Some(streamed);
            }
        }
        Ok(())
    }
}

const TOKEN_FIELDS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
];

#[derive(Default)]
struct Finished {
    summary: Value,
    answer: Option<String>,
    partial: Option<String>,
    error: Option<String>,
    /// The journal's `refusal` line: its words, and what `turn.failed` says of it.
    refusal: Option<Value>,
    started: bool,
}
