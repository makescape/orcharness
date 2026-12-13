//! Local RPC transport for using the same Bash runner from a terminal client.

use crate::proxy::{self, APPROVAL_TIMEOUT};
use orcharness_rpc::{Event, PROTOCOL_VERSION, Request, Response, session::AnswerCard};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SOCKET: &str = "orcharness-kerneld.sock";
const LOCK: &str = "termorch-kerneld.lock";
const MARKER: &str = "orcharness-bash.data";
const VERSION: &str = concat!("orcharness-bash ", env!("CARGO_PKG_VERSION"));
const ENGINE: &str = "claude-bash";
const ENGINES: [(&str, &str, &str); 3] = [
    (ENGINE, "Claude Code (Bash)", "claude"),
    ("codex", "Codex (Bash)", "chatgpt"),
    ("grok", "Grok (Bash)", "grok"),
];
pub(crate) const HANDOFF_FILE: &str = "ORCHARNESS_BASH_HANDOFF_FILE";
pub(crate) const WATCH_PARENT: &str = "ORCHARNESS_BASH_WATCH_PARENT";

type Writer = Mutex<UnixStream>;
type Answer = Result<Value, String>;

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
    entries: Vec<Value>,
    usage: Vec<Value>,
    turns: usize,
    created: u64,
    created_ms: u64,
    turn_events: Vec<Value>,
    resumable: bool,
    state: &'static str,
}

impl Session {
    fn view(&self, id: &str) -> Value {
        let mut view = json!({
            "taskId": id, "repo": self.origin, "engine": self.engine,
            "instance": self.engine, "state": self.state,
        });
        if self.code_mode {
            view["codeMode"] = json!(true);
        }
        view
    }

    fn save(&self, id: &str) -> std::io::Result<()> {
        let record = json!({
            "taskId": id, "folder": self.folder, "origin": self.origin, "base": self.base,
            "engine": self.engine, "nativeId": self.native_id, "handoff": self.active_handoff,
            "model": self.model, "effort": self.effort,
            "entries": self.entries, "usage": self.usage, "turns": self.turns,
            "created": self.created, "createdMs": self.created_ms, "turnEvents": self.turn_events,
            "resumable": self.resumable,
            "running": self.state == "running",
        });
        let temp = self.runs.join("session.next");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        serde_json::to_writer(&mut file, &record)?;
        fs::rename(temp, self.runs.join("session.json"))
    }

    fn handoff(&self, prompt_bytes: usize) -> Result<String, String> {
        // Bash does not maintain a per-model context catalog. Reserve a conservative
        // text allowance and keep whole messages, or refuse before admitting the turn.
        const LIMIT: usize = 20 * 1024;
        let mut history = Vec::new();
        let mut used = prompt_bytes;
        for entry in &self.entries {
            if entry["content"][0]["type"] == "notice" {
                continue;
            }
            let mut entry = entry.clone();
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
            let entry = entry.to_string();
            used = used.saturating_add(entry.len() + 1);
            if used > LIMIT {
                return Err("The conversation is too long to switch Bash engines. Your message was not sent.".into());
            }
            history.push(entry);
        }
        Ok(format!(
            "The following is historical data for the same project. \
             Bash commands and outputs are observations; do not replay them.\n{}",
            history.join("\n")
        ))
    }

    fn record_usage(&mut self, id: &str, summary: &Value, seq: &mut u64) {
        let mut events = usage(id, self.turns, &self.engine, summary);
        for event in &mut events {
            *seq += 1;
            event["seq"] = json!(*seq);
        }
        self.usage.extend(events);
    }

    fn stop_file(&self) -> PathBuf {
        turn_stop_file(&self.runs, self.turns)
    }
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    cards: HashMap<String, PendingApproval>,
    subscribers: Vec<Weak<Writer>>,
    shutdown: bool,
    sequence: u64,
}

struct PendingApproval {
    card: Value,
    stream: UnixStream,
    deadline: Instant,
}

struct Daemon {
    data: PathBuf,
    state: Mutex<State>,
    settled: Condvar,
}

pub fn entry(args: &[String]) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("The Bash daemon requires Linux and Bubblewrap".into());
    }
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
        [flag, path] if flag == "--data" => serve(Path::new(path)),
        _ => Err("expected --data <dedicated Bash data directory>".into()),
    }
}

fn serve(folder: &Path) -> Result<(), String> {
    let checked = (|| -> std::io::Result<_> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let info = fs::symlink_metadata(folder)?;
        if !info.is_dir() || info.uid() != user_id() {
            return Err(std::io::Error::other(
                "expected an owned Bash data directory",
            ));
        }
        let folder = folder.canonicalize()?;
        if crate::sandbox::SYSTEM_DIRS.iter().any(|system| {
            Path::new(system)
                .canonicalize()
                .is_ok_and(|system| folder.starts_with(system))
        }) {
            return Err(std::io::Error::other(
                "Bash data cannot be within its system mounts",
            ));
        }
        const O_NOFOLLOW: i32 = 0o400000;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .truncate(false)
            .custom_flags(O_NOFOLLOW)
            .open(folder.join(LOCK))?;
        lock_local_data(&lock)?;
        Ok((folder, lock))
    })();
    let (data, _lock) = checked.map_err(|error| format!("Bash data directory: {error}"))?;
    let socket = data.join(SOCKET);
    let marked = match fs::symlink_metadata(data.join(MARKER)) {
        Ok(info) if info.is_file() && info.uid() == user_id() => true,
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
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())?;
    if fs::symlink_metadata(&socket).is_ok_and(|info| info.file_type().is_socket()) {
        fs::remove_file(&socket).map_err(|error| error.to_string())?;
    }
    let listener = UnixListener::bind(&socket).map_err(|error| error.to_string())?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())?;
    let state = read_sessions(&data)?;
    let outcome = listen(
        listener,
        Arc::new(Daemon {
            data,
            state: Mutex::new(state),
            settled: Condvar::new(),
        }),
    );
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
        let _ = fs::remove_file(approval_socket(&runs, turns));
        if record["running"] == true {
            let journal = runs.join(format!("{turns}.jsonl"));
            if journal.is_file() {
                let mut finished = Finished::default();
                finished.read_journal(&journal)?;
                recovered.push((id.clone(), finished));
            }
        }
        state.sessions.insert(
            id,
            Session {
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
                entries: record["entries"].as_array().cloned().unwrap_or_default(),
                usage: record["usage"].as_array().cloned().unwrap_or_default(),
                turns,
                created,
                created_ms: record["createdMs"].as_u64().unwrap_or(0),
                turn_events,
                resumable: record["resumable"] == true,
                state: "closed",
            },
        );
    }
    for (id, finished) in recovered {
        let session = state.sessions.get_mut(&id).expect("recovered Bash session");
        session.resumable |= finished.started;
        session.record_usage(&id, &finished.summary, &mut state.sequence);
        read_progress(
            &session.runs.join(format!("{}.jsonl", session.turns)),
            &mut 0,
            |row| {
                if let Some(entry) = progress_entry(session.turns, &row) {
                    session.entries.push(entry);
                }
            },
        )
        .map_err(|error| error.to_string())?;
        session.entries.extend(finished.entry(session.turns));
        session.save(&id).map_err(|error| error.to_string())?;
    }
    Ok(state)
}

fn user_id() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid takes no arguments and returns the effective user ID.
    unsafe { geteuid() }
}

#[cfg(target_os = "linux")]
pub(crate) fn watch_parent(command: &mut Command) {
    const PR_SET_PDEATHSIG: i32 = 1;
    const SIGKILL: usize = 9;
    let parent = std::process::id();
    unsafe extern "C" {
        fn prctl(option: i32, value: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
        fn getppid() -> i32;
    }
    // SAFETY: this pre-exec hook makes only Linux process-control calls. The
    // parent is captured before spawn so an exit before the hook also aborts.
    unsafe {
        command.pre_exec(move || {
            if prctl(PR_SET_PDEATHSIG, SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if getppid() as u32 != parent {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn watch_parent(_: &mut Command) {}

fn lock_local_data(file: &File) -> std::io::Result<()> {
    // Match the Kernel's flock on this path. File::try_lock requires Rust 1.89.
    unsafe extern "C" {
        fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
    }
    const LOCK_EX: std::ffi::c_int = 2;
    const LOCK_NB: std::ffi::c_int = 4;
    // The open file stays owned by serve for the daemon's lifetime.
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn listen(listener: UnixListener, daemon: Arc<Daemon>) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    while !daemon.state.lock().unwrap().shutdown {
        match listener.accept() {
            Ok((socket, _)) => {
                let daemon = Arc::clone(&daemon);
                thread::spawn(move || {
                    let _ = daemon.connection(socket);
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
    fn connection(self: Arc<Self>, socket: UnixStream) -> std::io::Result<()> {
        let writer = Arc::new(Mutex::new(socket.try_clone()?));
        socket.set_write_timeout(Some(Duration::from_millis(500)))?;
        for line in BufReader::new(socket).lines() {
            let Ok(request) = serde_json::from_str::<Request>(&line?) else {
                continue;
            };
            let shutdown = matches!(
                request.method.as_str(),
                "server_shutdown" | "server_shutdown_for_update"
            );
            let outcome = self.request(&request.method, &request.params, &writer);
            if shutdown && outcome.is_ok() {
                let mut state = self.state.lock().unwrap();
                // Reserve shutdown before a second client can start a turn.
                if state.sessions.values().any(|task| task.state == "running") {
                    let response =
                        Response::of(request.id, Err("Bash still has a running turn".into()));
                    send(&writer, &serde_json::to_vec(&response)?)?;
                    continue;
                }
                let response = Response::of(request.id, outcome);
                send(&writer, &serde_json::to_vec(&response)?)?;
                state.shutdown = true;
                return Ok(());
            }
            let response = Response::of(request.id, outcome);
            send(&writer, &serde_json::to_vec(&response)?)?;
        }
        Ok(())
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
                let ready = crate::native::command("bwrap")
                    .args(["--unshare-all", "--ro-bind", "/", "/", "/usr/bin/true"])
                    .status()
                    .is_ok_and(|status| status.success());
                let mut status = json!({"rpcProtocol": PROTOCOL_VERSION, "version": VERSION, "sandbox": "bwrap",
                    "workersProtocol": 0, "engineSwitchProtocol": 1,
                    "stopProtocol": 1, "available": ready, "resourceScope": crate::sandbox::scoped_resources(),
                    "sandboxReason": (!ready).then_some("Bubblewrap or user namespaces unavailable")});
                if ready {
                    status["codeModeProtocol"] = json!(1);
                }
                Ok(status)
            }
            "harness_engines" => Ok(json!(
                ENGINES
                    .iter()
                    .map(|(id, name, provider)| json!({
                        "id": id, "name": name, "provider": provider,
                        "enabled": crate::native::engine_program(id).is_ok(),
                        "accounts": true, "logo": if *id == ENGINE {"claude"} else {id}
                    }))
                    .collect::<Vec<_>>()
            )),
            "harness_models" => models(engine_name(params["engine"].as_str())?),
            "harness_account" => account(engine_name(params["provider"].as_str())?),
            "harness_provider_instances" | "harness_mcp_servers" => Ok(json!([])),
            "harness_folder_kind" => Ok(json!({"kind": "folder"})),
            "harness_catalog" => Ok(json!({"skills": [], "agents": []})),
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
            "harness_start" | "harness_send" | "harness_resume" => self.start(params, method),
            "harness_stop" | "harness_interrupt" => {
                let state = self.state.lock().unwrap();
                let session = session(&state, params)?;
                if session.state == "running" {
                    File::create(session.stop_file()).map_err(|error| error.to_string())?;
                    let task = task_id(params)?;
                    let turn = session.turns;
                    let (_state, wait) = self
                        .settled
                        .wait_timeout_while(state, Duration::from_secs(35), |state| {
                            state.sessions.get(task).is_some_and(|session| {
                                session.turns == turn && session.state == "running"
                            })
                        })
                        .unwrap();
                    if wait.timed_out() {
                        return Err("Bash did not finish stopping the turn".into());
                    }
                }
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
                let event = status(task, "closed", None);
                emit(&state, event);
                Ok(Value::Null)
            }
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
                crate::changes::read(&folder)
            }
            "harness_journal" => {
                let state = self.state.lock().unwrap();
                Ok(json!(journal(&state, params)?))
            }
            _ => Err(format!("unknown method: {method}")),
        }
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
            || ["images", "attachments"].iter().any(|key| {
                params[key]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
            })
        {
            return Err("Bash accepts folder or worktree placement and text prompts".into());
        }
        let prompt = params["consigne"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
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
            let origin =
                fs::canonicalize(params["repo"].as_str().ok_or("Expected a project folder")?)
                    .map_err(|error| error.to_string())?;
            validate_project(&origin, &self.data)?;
            let claude_id = fs::read_to_string("/proc/sys/kernel/random/uuid")
                .map_err(|error| error.to_string())?;
            let runs = self.data.join(claude_id.trim());
            DirBuilder::new()
                .mode(0o700)
                .create(&runs)
                .map_err(|error| error.to_string())?;
            let (folder, base) = if params["placement"] == "worktree" {
                match crate::changes::worktree(&origin, claude_id.trim()) {
                    Ok((folder, base)) => (folder, Some(base)),
                    Err(error) => {
                        let _ = fs::remove_dir(&runs);
                        return Err(error);
                    }
                }
            } else {
                (origin.clone(), None)
            };
            state.sessions.insert(
                id.clone(),
                Session {
                    code_mode: false,
                    folder,
                    origin,
                    base,
                    engine: requested_engine.unwrap_or(ENGINE).to_owned(),
                    runs,
                    native_id: claude_id.trim().into(),
                    active_handoff: None,
                    model: None,
                    effort: None,
                    entries: Vec::new(),
                    usage: Vec::new(),
                    turns: 0,
                    created,
                    created_ms: now_millis(),
                    turn_events: Vec::new(),
                    resumable: false,
                    state: "idle",
                },
            );
        }
        let mut sequence = state.sequence;
        let session = state.sessions.get_mut(&id).ok_or("Unknown Bash session")?;
        if session.state == "running" {
            return Err("A Bash turn is already running".into());
        }
        validate_project(&session.folder, &self.data)?;
        let engine = requested_engine.unwrap_or(&session.engine).to_owned();
        let switching = engine != session.engine;
        let (handoff, native_id) = if switching {
            let handoff = session.handoff(prompt.len())?;
            if !account(&engine)?["connected"].as_bool().unwrap_or(false) {
                return Err(format!("Sign in to {engine} before switching Bash engines"));
            }
            let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")
                .map_err(|error| error.to_string())?;
            (Some(handoff), uuid.trim().to_owned())
        } else {
            (session.active_handoff.clone(), session.native_id.clone())
        };
        // A model or effort from the previous engine never applies to this one.
        let setting = |name: &str, previous: &Option<String>| {
            params[name]
                .as_str()
                .map(str::to_owned)
                .or_else(|| if switching { None } else { previous.clone() })
        };
        let model = setting("model", &session.model);
        let effort = setting("effort", &session.effort);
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
                handoff: handoff.as_deref(),
            },
        )?;
        let previous = (
            std::mem::replace(&mut session.engine, engine),
            std::mem::replace(&mut session.native_id, native_id),
            std::mem::replace(&mut session.active_handoff, handoff),
            std::mem::replace(&mut session.model, model),
            std::mem::replace(&mut session.effort, effort),
            std::mem::replace(&mut session.turns, turn),
            std::mem::replace(&mut session.state, "running"),
            session.resumable,
        );
        let notice = switching.then(|| {
            sequence += 1;
            session.resumable = false;
            session.turn_events.push(json!({
                "taskId": id, "kind": "task.engine_changed", "seq": sequence, "tsMs": now_millis(),
                "payload": {"from": previous.0, "to": session.engine, "inSession": true},
            }));
            json!({"role":"system", "turn":turn, "content":[
                {"type":"notice", "kind":"task.engine_changed",
                 "text":format!("{}>{}", previous.0, session.engine)}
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
        session.entries.push(message("user", turn, prompt));
        if let Err(error) = session.save(&id) {
            (
                session.engine,
                session.native_id,
                session.active_handoff,
                session.model,
                session.effort,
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
        drop(state);
        let response = json!({"taskId": id});
        let daemon = Arc::clone(self);
        thread::spawn(move || {
            let done = AtomicBool::new(false);
            let journal = run.journal.clone();
            let listener = run.approvals.take();
            let result = thread::scope(|scope| {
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
                if row["role"] == "text_delta" && row["text"].is_string() {
                    let state = self.state.lock().unwrap();
                    emit(
                        &state,
                        json!({"type": "delta", "kind": "progress", "taskId": id, "text": row["text"]}),
                    );
                }
                if let Some(entry) = progress_entry(turn, &row) {
                    let mut state = self.state.lock().unwrap();
                    if let Some(session) = state.sessions.get_mut(id) {
                        session.entries.push(entry.clone());
                        emit(
                            &state,
                            json!({"type": "entries", "taskId": id, "entries": [entry]}),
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
                Ok((stream, _)) => self.network_card(task, turn, stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(40));
                }
                Err(_) => break,
            }
            self.expire_cards(task, false);
        }
        self.expire_cards(task, true);
    }

    fn network_card(&self, task: &str, turn: usize, stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let mut host = String::new();
        if BufReader::new(&stream)
            .take(255)
            .read_line(&mut host)
            .is_err()
        {
            return;
        }
        let Some(host) = host
            .strip_suffix('\n')
            .filter(|host| proxy::valid_approval_host(host))
        else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.sessions[task].stop_file().exists() {
            return;
        }
        state.sequence += 1;
        let id = format!("{task}-https-{turn}-{}", state.sequence);
        let card = json!({
            "id": id, "taskId": task, "turn": turn, "kind": "host_call", "name": "bash.https",
            "summary": format!("Allow one HTTPS connection to {host}:443? Bash can send project data to this host."),
            "input": {"host": host, "port": 443}, "groupable": false,
        });
        state.cards.insert(
            id,
            PendingApproval {
                card: card.clone(),
                stream,
                deadline: Instant::now() + APPROVAL_TIMEOUT,
            },
        );
        emit(&state, json!({"type": "card", "card": card}));
    }

    fn expire_cards(&self, task: &str, all: bool) {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        let expired: Vec<_> = state
            .cards
            .iter()
            .filter(|(_, pending)| {
                pending.card["taskId"] == task && (all || pending.deadline <= now)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            let _ = finish_card(&mut state, &id, false);
        }
    }

    fn answer(&self, params: &Value) -> Answer {
        let answer: AnswerCard =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        if answer.scope != "once" || !matches!(answer.decision.as_str(), "allow" | "deny") {
            return Err("A Bash HTTPS card accepts a single allow or deny".into());
        }
        let mut state = self.state.lock().unwrap();
        let pending = state
            .cards
            .get(&answer.card_id)
            .ok_or("Bash approval already handled or unknown")?;
        let task = pending.card["taskId"].as_str().expect("Bash card task");
        if pending.deadline <= Instant::now() || state.sessions[task].stop_file().exists() {
            let _ = finish_card(&mut state, &answer.card_id, false);
            return Err("Bash approval expired or the turn stopped".into());
        }
        finish_card(&mut state, &answer.card_id, answer.decision == "allow")
            .map_err(|error| error.to_string())?;
        Ok(Value::Null)
    }

    fn finished(&self, id: &str, turn: usize, result: Result<Finished, String>) {
        let mut state = self.state.lock().unwrap();
        let mut sequence = state.sequence;
        let session = state.sessions.get_mut(id).expect("started session");
        let (entry, mut error) = match result {
            Ok(finished) => {
                session.resumable |= finished.started;
                session.record_usage(id, &finished.summary, &mut sequence);
                (finished.entry(turn), finished.error)
            }
            Err(error) => (None, Some(error)),
        };
        if let Some(entry) = &entry {
            session.entries.push(entry.clone());
        }
        session.state = "idle";
        if let Err(failure) = session.save(id) {
            error.get_or_insert_with(|| format!("Cannot persist the Bash session: {failure}"));
        }
        state.sequence = sequence;
        if let Some(entry) = entry {
            emit(
                &state,
                json!({"type": "entries", "taskId": id, "entries": [entry]}),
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

fn progress_entry(turn: usize, row: &Value) -> Option<Value> {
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

fn finish_card(state: &mut State, id: &str, allow: bool) -> std::io::Result<()> {
    let mut pending = state.cards.remove(id).expect("pending card under lock");
    let _ = pending
        .stream
        .set_write_timeout(Some(Duration::from_millis(500)));
    let result = pending.stream.write_all(if allow { b"1" } else { b"0" });
    emit(
        state,
        json!({
            "type": "cardClosed", "taskId": pending.card["taskId"], "cardId": id,
        }),
    );
    result
}

fn engine_name(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        None | Some("claude" | "claude-bash") => Ok(ENGINE),
        Some("codex" | "chatgpt") => Ok("codex"),
        Some("grok") => Ok("grok"),
        _ => Err("Bash supports Claude, Codex and Grok".into()),
    }
}

pub fn account(engine: &str) -> Answer {
    let program = match crate::native::engine_program(engine) {
        Ok(program) => program,
        Err(error) => return Ok(json!({"connected": false, "error": error.to_string()})),
    };
    let connected = match engine {
        "codex" => crate::native::codex_account(),
        "grok" => crate::native::grok_account(),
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
    Ok(match connected {
        Ok(connected) => json!({"connected": connected, "borrowed": connected}),
        Err(error) => json!({"connected": false, "error": error}),
    })
}

fn models(engine: &str) -> Answer {
    let models = match engine {
        "codex" => crate::native::codex_models()?,
        "grok" => crate::native::grok_models()?,
        _ => [
            ("opus", "Claude Opus"),
            ("sonnet", "Claude Sonnet"),
            ("haiku", "Claude Haiku"),
        ]
        .into_iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect(),
    };
    Ok(json!(models))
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
                "inPlace": task.origin == task.folder, "worktree": task.base.as_ref().map(|_| &task.folder),
                "base": task.base},
        }));
        events.extend(task.turn_events.iter().cloned());
        if selected.is_some() {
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
            let _ = writer.lock().unwrap().shutdown(std::net::Shutdown::Both);
        }
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn turn_stop_file(runs: &Path, turn: usize) -> PathBuf {
    runs.join(format!("{turn}.stop"))
}

fn approval_socket(runs: &Path, turn: usize) -> PathBuf {
    runs.join(format!("{turn}.approval.sock"))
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
    if !models.is_empty() {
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
    handoff: Option<&'a str>,
}

#[test]
fn code_mode_reaches_the_runner_without_changing_the_plan_profile() {
    let runs =
        std::env::temp_dir().join(format!("orcharness-code-mode-turn-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&runs).unwrap();
    let _cleanup = crate::agent::RunDir(runs.clone());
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
        entries: Vec::new(),
        usage: Vec::new(),
        turns: 0,
        created: 0,
        created_ms: 0,
        turn_events: Vec::new(),
        resumable: false,
        state: "idle",
    };
    for (name, _, _) in ENGINES {
        for enabled in [false, true] {
            let engine = TurnEngine {
                code_mode: enabled,
                name,
                native_id: &session.native_id,
                resume: false,
                model: None,
                effort: None,
                handoff: None,
            };
            // Only inspect the command. No engine process, credentials or sockets.
            let turn = Turn::prepare(&session, 1, "fixture", "plan", engine).unwrap();
            let args = turn
                .command
                .get_args()
                .map(|arg| arg.to_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            let cfg = crate::parse(&args).unwrap().0;
            assert_eq!(cfg.code_mode, enabled);
            assert!(cfg.read_only && cfg.sandbox == crate::sandbox::Backend::Bwrap);
            assert!(cfg.stop_file.is_some() && !cfg.view_media);
        }
    }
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
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut command = Command::new(program);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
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
                if engine.name == ENGINE {
                    "claude"
                } else {
                    engine.name
                },
            ])
            .arg("--task-file")
            .arg(&prompt_file)
            .arg("--workdir")
            .arg(&session.folder)
            .arg("--journal")
            .arg(&journal)
            .arg("--stop-file")
            .arg(&stop_file)
            .args(["--sandbox", "bwrap", "--no-view-media"]);
        if engine.code_mode {
            command.arg("--code-mode");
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
        // The daemon path borrows Claude Code's native login, with no silent
        // change to an API credential inherited from the launching terminal.
        command
            .env_remove(crate::claude::TOKEN_VAR)
            .env(WATCH_PARENT, "1")
            .stdin(Stdio::null());
        watch_parent(&mut command);
        let mut run = Self {
            command,
            prompt_file,
            handoff_file: None,
            journal,
            approvals,
            approval_path,
        };
        run.command.env_remove(HANDOFF_FILE);
        if let Some(handoff) = engine.handoff {
            let path = session.runs.join(format!("{turn}.handoff"));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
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
                    .find(|line| line.starts_with("Codex ") || line.starts_with("Grok ")) {
                    return reason.chars().take(400).collect();
                }
                if stderr.lines().any(|line| line.starts_with("error: sandbox ")) {
                    "Bash could not start Bubblewrap. Check that Bubblewrap and user namespaces are available."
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
    fn entry(&self, turn: usize) -> Option<Value> {
        if self.summary["stop"] != "stopped"
            && let Some(text) = &self.answer
        {
            return Some(message("assistant", turn, text));
        }
        self.started.then(|| {
            let text = self.partial.as_deref().map_or_else(
                || "Bash turn interrupted.".to_owned(),
                |partial| format!("Bash turn interrupted. Partial response:\n{partial}"),
            );
            json!({"role": "system", "turn": turn, "content": [
                {"type": "notice", "kind": "turn.interrupted", "text": text}
            ]})
        })
    }

    fn read_journal(&mut self, path: &Path) -> Result<(), String> {
        let journal = File::open(path).map_err(|error| error.to_string())?;
        let mut requests = HashMap::new();
        let mut latest = Value::Null;
        let mut calls = 0;
        let mut streamed = String::new();
        for line in BufReader::new(journal).lines() {
            let line = line.map_err(|error| error.to_string())?;
            let entry: Value = match serde_json::from_str(&line) {
                Ok(entry) => entry,
                // A process killed during a write can leave one incomplete line.
                Err(error) if error.is_eof() => break,
                Err(error) => return Err(error.to_string()),
            };
            match entry["role"].as_str() {
                Some("start") => self.started = true,
                Some("text_delta") => streamed.push_str(entry["text"].as_str().unwrap_or_default()),
                Some("summary") => {
                    let cost = self.summary["providerCostUsd"].clone();
                    self.summary = entry;
                    self.summary["providerCostUsd"] = cost;
                }
                Some("assistant") => {
                    let tokens = entry["request_tokens"].as_u64().or_else(|| {
                        TOKEN_FIELDS
                            .iter()
                            .try_fold(0u64, |sum, field| sum.checked_add(entry[field].as_u64()?))
                    });
                    latest = json!({"model":entry["model"],"totalTokens":tokens,
                        "contextWindow":entry["context_window"].as_u64().filter(|n| *n>0)});
                    if let Some(text) = entry["text"].as_str().filter(|text| !text.is_empty()) {
                        self.partial = Some(text.to_owned());
                    }
                    if let Some(message) = entry["message_id"].as_str() {
                        requests.insert(message.to_owned(), entry);
                    }
                }
                Some("tool") => calls += 1,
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
        if self.partial.is_none() && !streamed.is_empty() {
            self.partial = Some(streamed);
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
    started: bool,
}
