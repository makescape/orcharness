//! The `docker` command of the sandbox: the machine's own Docker, run on the host, typed as
//! usual anywhere in a command.
//!
//! Docker's socket stays closed to the sandbox: who uses it has this account's rights (a
//! `docker run -v` of the account's home reads and writes it all; `$HOME` in a command is the
//! sandbox's, expanded before Docker sees it). The command goes the way of `mcp`, by the run's
//! proxy and its credential, to the runner. The runner asks the user as for an HTTPS host
//! (`proxy::ask`, Auto only), unless Claude Code's auto mode judged the call in a turn a person
//! attends (`judged`), then runs the `docker` it found when it started, in the command's
//! folder, and passes the streams and the exit code on. The card, or that judgement, is the
//! boundary. The checks below only keep what was granted to that one executable, on the user's
//! own Docker configuration.
//!
//! After the HTTP answer the connection carries frames of [`CHUNK`] bytes at most. To the
//! sandbox: a kind, a length (4 bytes, big-endian), the bytes. From it: a length and bytes of
//! standard input, one frame for each [`WANT`], empty at the end. The end of the connection is
//! the end of the command (Stop, timeout, a reader that left): Docker is then ended too.

use crate::os::{self, Stream as UnixStream};
use crate::proxy::Decision;
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The proxy's name for this module: never resolved.
pub const HOST: &str = "docker.orcharness.internal";
/// Set in the sandbox's environment when this machine has Docker.
pub const ENABLED: &str = "ORCHARNESS_DOCKER";
/// One command, its arguments and variables included.
pub const MAX_REQUEST: u64 = 2 << 20;
const CHUNK: usize = 64 << 10;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const WANT: u8 = 3;
const EXIT: u8 = 4;
/// The shell's status for a command that may not run.
const REFUSED: u8 = 126;
/// Between `SIGTERM`, which lets `docker run` and `docker compose up` end their containers,
/// and `SIGKILL`.
const GRACE: Duration = Duration::from_secs(3);
/// For the last output once Docker has exited.
const DRAIN: Duration = Duration::from_secs(2);

/// What Docker gets of the host's environment, besides a PATH: where its configuration,
/// context and credential helpers are.
const HOST_ENV: [&str; 12] = [
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "DOCKER_CONFIG",
    "DOCKER_CONTEXT",
    "DOCKER_HOST",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
];

/// Variables that do what `--config`, `--context` and `--host` do.
const REDIRECTS: [&str; 6] = [
    "DOCKER_CONFIG",
    "DOCKER_CONTEXT",
    "DOCKER_HOST",
    "DOCKER_TLS",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
];

const NOT_IN_PLAN: &str =
    "Docker is not available in Plan mode. Describe the Docker steps in the plan.";
const NOBODY_TO_ASK: &str = "Docker needs the user's approval, which only an interactive Auto \
                             session can ask for. Continue without Docker.";
const UNATTENDED: &str = "nobody can approve Docker in this run: it runs unattended (orcli's print \
                          mode). Continue without Docker, and say what needs it.";
const IN_PROJECT: &str = "Docker's own configuration lies in the project, which the agent can \
                          change: refused. Continue without Docker.";
const USER_REFUSED: &str = "the user refused Docker for this turn. Continue without it, and say \
                            what was not checked.";
const UNANSWERED: &str = "nobody answered the approval card, so Docker did not run. Run the \
                          command again to ask again, or continue without Docker.";
const CHANGED: &str = "the docker program of this machine changed since the turn started: \
                       refused until the next turn.";

/// The host side, for one run.
pub struct Docker {
    program: PathBuf,
    /// What `program` was when the run started.
    found: String,
    env: Vec<(&'static str, OsString)>,
    workdir: PathBuf,
    /// The daemon's socket for the card, or why this run refuses Docker at once.
    approval: Result<PathBuf, &'static str>,
    /// A runner lives for one turn, and so does what the user settled; `--then`'s next turn
    /// starts anew (`new_turn`), a card still open answering only the turn it was asked in.
    settled: Mutex<Arc<crate::proxy::Settled>>,
    /// Claude Code's auto mode judged the command that runs Docker, as T3 Code has it judge
    /// its own Bash's (`claude.rs`): no card of ours on top.
    pub judged: AtomicBool,
    running: AtomicUsize,
}

/// A command that may run.
pub struct Call {
    args: Vec<String>,
    env: Vec<(String, String)>,
    folder: PathBuf,
    /// The command writes its output and errors to the same place: Docker does too, so that
    /// `docker logs pg 2>&1 | tail` keeps their order.
    merged: bool,
}

impl Call {
    /// The command line, for the journal.
    pub fn shown(&self) -> String {
        shown(&self.args)
    }
}

impl Docker {
    /// The `docker` of the user's PATH, never one of a folder the task can write (`workdir`,
    /// `run_dir`). `None`: this machine has none, and the sandbox gets no such command.
    /// `unattended`: nobody answers the cards, and Claude Code's classifier (`judged`) does not
    /// stand in for them.
    pub fn find(
        workdir: &Path,
        run_dir: &Path,
        read_only: bool,
        unattended: bool,
        approval: Option<&Path>,
    ) -> Option<Self> {
        let run_dir = run_dir.canonicalize().ok()?;
        let writable = |path: &Path| path.starts_with(workdir) || path.starts_with(&run_dir);
        let path = std::env::var_os("PATH")?;
        let folders: Vec<PathBuf> = std::env::split_paths(&path)
            .filter(|folder| folder.is_absolute())
            .filter(|folder| folder.canonicalize().is_ok_and(|real| !writable(&real)))
            .collect();
        let program = folders
            .iter()
            .map(|folder| folder.join("docker"))
            .find(|file| {
                file.metadata().is_ok_and(|info| os::is_executable(&info))
                    && file.canonicalize().is_ok_and(|real| !writable(&real))
            })?;
        let mut env = vec![("PATH", std::env::join_paths(&folders).ok()?)];
        env.extend(HOST_ENV.iter().filter_map(|name| {
            let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
            Some((*name, value))
        }));
        let value = |name: &str| env.iter().find(|(key, _)| *key == name).map(|(_, v)| v);
        let config = value("DOCKER_CONFIG")
            .map(PathBuf::from)
            .or_else(|| Some(Path::new(value("HOME")?).join(".docker")))
            .map(|config| config.canonicalize().unwrap_or(config));
        // Docker runs the plugins and the credential helpers its configuration names.
        let exposed = config.is_some_and(|dir| writable(&dir) || workdir.starts_with(&dir));
        let approval = match approval {
            _ if exposed => Err(IN_PROJECT),
            _ if read_only => Err(NOT_IN_PLAN),
            _ if unattended => Err(UNATTENDED),
            None => Err(NOBODY_TO_ASK),
            Some(socket) => Ok(socket.to_path_buf()),
        };
        Some(Self {
            found: fingerprint(&program)?,
            program,
            env,
            workdir: workdir.to_path_buf(),
            approval,
            settled: Mutex::default(),
            judged: AtomicBool::new(false),
            running: AtomicUsize::new(0),
        })
    }

    /// Whether the command of `request` may run, once the user agreed when they must. `Err`:
    /// what the sandbox reads.
    pub fn admit(
        &self,
        request: &[u8],
        client: &mut UnixStream,
        waits: &crate::proxy::Waits,
    ) -> Result<Call, String> {
        let asked: Value = serde_json::from_slice(request).map_err(|_| "invalid request")?;
        let args: Vec<String> =
            serde_json::from_value(asked["args"].clone()).map_err(|_| "invalid request")?;
        let merged = asked["merged"] == true;
        // Each command runs the program found when the turn started, a version probe too.
        let same = || fingerprint(&self.program).as_ref() == Some(&self.found);
        if only_prints_a_version(&args) && self.approval != Err(IN_PROJECT) {
            if !same() {
                return Err(CHANGED.into());
            }
            // Nothing of the task but these fixed words: no card, and not from its folder.
            return Ok(Call {
                args,
                env: Vec::new(),
                folder: PathBuf::from("/"),
                merged,
            });
        }
        let socket = self.approval.as_ref().map_err(|why| why.to_string())?;
        let own = Map::new();
        let given = asked["env"].as_object().unwrap_or(&own);
        check(&args, given)?;
        let folder = Path::new(asked["folder"].as_str().unwrap_or_default())
            .canonicalize()
            .ok()
            .filter(|folder| folder.starts_with(&self.workdir))
            .ok_or(
                "Docker runs from the project folder and those beneath it only: cd there first.",
            )?;
        if !self.judged.load(SeqCst) {
            self.allowed(socket, &args, &folder, client, waits)?;
        }
        if !same() {
            return Err(CHANGED.into());
        }
        let env = given
            .iter()
            .filter(|(name, _)| passes(name))
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
            .collect();
        Ok(Call {
            args,
            env,
            folder,
            merged,
        })
    }

    /// Asks the user unless they answered for the turn. Commands started together wait for one
    /// answer.
    fn allowed(
        &self,
        socket: &Path,
        args: &[String],
        folder: &Path,
        client: &mut UnixStream,
        waits: &crate::proxy::Waits,
    ) -> Result<(), String> {
        let command = shown(args);
        let question = json!({"docker": command, "folder": folder});
        client
            .set_read_timeout(Some(Duration::from_millis(1)))
            .map_err(|error| error.to_string())?;
        let left = &mut || crate::mcp::left(client);
        let settled = Arc::clone(&self.settled.lock().unwrap());
        let asked = crate::proxy::ask(socket, &settled, &question, waits, left, &command);
        let asked = asked.map_err(|error| match error.kind() {
            std::io::ErrorKind::InvalidInput => error.to_string(),
            _ => format!("the user could not be asked ({error})."),
        });
        match asked? {
            (Decision::Allow | Decision::AllowTurn, _) => Ok(()),
            (Decision::Deny, Some(note)) => Err(format!("Docker is refused for this turn: {note}")),
            (Decision::Deny, None) => Err(USER_REFUSED.into()),
            (Decision::Unanswered, _) => Err(UNANSWERED.into()),
        }
    }

    /// `--then`'s next turn: what the user settled for the last one is gone.
    pub fn new_turn(&self) {
        *self.settled.lock().unwrap() = Arc::default();
    }

    /// Runs an admitted command for `client`, until it exits or `client` leaves.
    pub fn run(&self, call: Call, mut client: UnixStream) {
        self.running.fetch_add(1, SeqCst);
        if let Err(error) = self.stream(&call, &mut client) {
            crate::proxy::reply(&mut client, "502 Bad Gateway", &format!("docker: {error}"));
        }
        self.running.fetch_sub(1, SeqCst);
    }

    /// `Err`: Docker did not start.
    fn stream(&self, call: &Call, client: &mut UnixStream) -> std::io::Result<()> {
        // Its command may have left while the user answered: then nothing starts. (macOS
        // refuses a timeout on a socket its peer closed: that one has left.)
        if client
            .set_read_timeout(Some(Duration::from_millis(1)))
            .is_err()
            || crate::mcp::left(client)
        {
            return Ok(());
        }
        client.set_read_timeout(None)?;
        let (output, stdout) = std::io::pipe()?;
        let mut outputs = vec![(STDOUT, output)];
        let stderr = match call.merged {
            true => stdout.try_clone()?,
            false => {
                let (errors, stderr) = std::io::pipe()?;
                outputs.push((STDERR, errors));
                stderr
            }
        };
        let mut command = Command::new(&self.program);
        command
            .args(&call.args)
            .current_dir(&call.folder)
            .env_clear()
            .envs(call.env.iter().map(|(name, value)| (name, value)))
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(if reads_stdin(&call.args) {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(stdout)
            .stderr(stderr);
        let (mut from, to) = (
            client.try_clone()?,
            Arc::new(Mutex::new(client.try_clone()?)),
        );
        // In a session of its own, ended with this process even if it is killed.
        let mut child = os::detach(&mut command).spawn()?;
        // Its ends of the pipes: the outputs then end with Docker's.
        drop(command);
        let gone = Arc::new(AtomicBool::new(
            client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").is_err(),
        ));
        let (closed, ended) = channel();
        let mut open = outputs.len();
        for (kind, mut pipe) in outputs {
            let (to, gone, closed) = (Arc::clone(&to), Arc::clone(&gone), closed.clone());
            std::thread::spawn(move || {
                let mut chunk = vec![0; CHUNK];
                while let Ok(read) = pipe.read(&mut chunk) {
                    if read == 0 {
                        break;
                    }
                    if frame(&to, kind, &chunk[..read]).is_err() {
                        gone.store(true, SeqCst);
                        break;
                    }
                }
                let _ = closed.send(());
            });
        }
        let (typed, input) = channel::<Vec<u8>>();
        if let Some(mut stdin) = child.stdin.take() {
            let to = Arc::clone(&to);
            std::thread::spawn(move || {
                // One frame asked for at a time: the thread below never waits for Docker to
                // read, so it always sees the command leave.
                while frame(&to, WANT, &[]).is_ok() {
                    match input.recv() {
                        Ok(bytes) if !bytes.is_empty() && stdin.write_all(&bytes).is_ok() => {}
                        _ => break,
                    }
                }
            });
        }
        let left = Arc::clone(&gone);
        std::thread::spawn(move || {
            let mut size = [0; 4];
            while from.read_exact(&mut size).is_ok() {
                let size = u32::from_be_bytes(size) as usize;
                let mut bytes = vec![0; size.min(CHUNK)];
                if size > CHUNK || from.read_exact(&mut bytes).is_err() {
                    break;
                }
                let _ = typed.send(bytes);
            }
            left.store(true, SeqCst);
        });

        let code = loop {
            match child.try_wait() {
                Ok(None) if gone.load(SeqCst) => break end(&mut child),
                Ok(None) if open > 0 => {
                    open -= usize::from(ended.recv_timeout(Duration::from_millis(20)).is_ok());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Ok(Some(status)) => break status.code(),
                Err(_) => break end(&mut child),
            }
        };
        let limit = Instant::now() + DRAIN;
        while open > 0 && Instant::now() < limit && !gone.load(SeqCst) {
            open -= usize::from(ended.recv_timeout(Duration::from_millis(20)).is_ok());
        }
        // What Docker left in its group still holding its output (a plugin, a helper) ends
        // with it: at the Stop, or once its output had time to come.
        if open > 0 || gone.load(SeqCst) {
            end_group(child.id());
        }
        // Killed by a signal: the shell's word for it.
        let _ = frame(&to, EXIT, &[code.map_or(137, |code| code as u8)]);
        let _ = client.shutdown(std::net::Shutdown::Both);
        Ok(())
    }

    /// Once the sandbox is gone, waits for what its commands left to end.
    pub fn settle(&self) {
        let limit = Instant::now() + GRACE + Duration::from_secs(1);
        while self.running.load(SeqCst) > 0 && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Ends Docker and what it started in its group (a plugin, a credential helper), those that
/// outlive it too: each gets `GRACE` to end, then is killed.
fn end(child: &mut Child) -> Option<i32> {
    let group = child.id();
    os::terminate(group);
    let limit = Instant::now() + GRACE;
    let mut code = None;
    while Instant::now() < limit {
        if let Ok(Some(status)) = child.try_wait() {
            code = Some(status.code());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if code.is_some() {
        os::terminate_group(group);
        while Instant::now() < limit && os::group_alive(group) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    os::kill_group(group);
    code.unwrap_or_else(|| child.wait().ok().and_then(|status| status.code()))
}

/// Ends what is left of the group of a Docker that exited: `GRACE` to end, then killed. Its
/// id names no other group while one of its processes lives.
fn end_group(group: u32) {
    if !os::group_alive(group) {
        return;
    }
    os::terminate_group(group);
    let limit = Instant::now() + GRACE;
    while Instant::now() < limit && os::group_alive(group) {
        std::thread::sleep(Duration::from_millis(20));
    }
    os::kill_group(group);
}

fn frame(to: &Mutex<UnixStream>, kind: u8, bytes: &[u8]) -> std::io::Result<()> {
    let mut message = Vec::with_capacity(5 + bytes.len());
    message.push(kind);
    message.extend((bytes.len() as u32).to_be_bytes());
    message.extend(bytes);
    to.lock().unwrap().write_all(&message)
}

/// The file `program` leads to, as it is now.
fn fingerprint(program: &Path) -> Option<String> {
    let real = program.canonicalize().ok()?;
    let info = real.metadata().ok()?;
    let changed = info.modified().ok()?;
    let (identity, size) = (os::identity(&info), info.len());
    Some(format!("{} {identity} {size} {changed:?}", real.display()))
}

/// The client's own version: what an agent types to know whether Docker is there.
fn only_prints_a_version(args: &[String]) -> bool {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    matches!(
        args.as_slice(),
        ["--version" | "-v"] | ["compose" | "buildx", "version"]
    )
}

/// Refuses what would take Docker out of the user's own configuration and context.
fn check(args: &[String], env: &Map<String, Value>) -> Result<(), String> {
    let own = "Docker always uses the user's own configuration and context here";
    let mut words = args.iter().map(String::as_str);
    // Docker's own options come before the command; the same letters after it are the command's.
    while let Some(word) = words.next().filter(|word| word.starts_with('-')) {
        match word {
            "-D" | "--debug" | "-v" | "--version" | "-h" | "--help" => {}
            "-l" | "--log-level" => {
                words.next();
            }
            _ if word.starts_with("--log-level=") => {}
            _ => {
                let option = word.split('=').next().unwrap_or(word);
                return Err(format!("the option {option} is refused: {own}."));
            }
        }
    }
    match REDIRECTS.iter().find(|name| env.contains_key(**name)) {
        Some(name) => Err(format!("the variable {name} is refused: {own}. Unset it.")),
        None => Ok(()),
    }
}

/// Whether a variable of the command's shell goes to Docker: Compose reads them in its files,
/// `-e NAME` and `--build-arg NAME` take their value there. Not those that say which program
/// runs, what it loads or where it connects, for Docker, its helpers, Git and the shells; nor
/// the sandbox's own.
fn passes(name: &str) -> bool {
    const WANTED: [&str; 3] = [
        "DOCKER_BUILDKIT",
        "DOCKER_DEFAULT_PLATFORM",
        "BUILDKIT_PROGRESS",
    ];
    const NAMES: [&str; 9] = [
        "ENV",
        "IFS",
        "SHELLOPTS",
        "NODE_OPTIONS",
        "NODE_PATH",
        "JAVA_TOOL_OPTIONS",
        "AWS_CONFIG_FILE",
        "AWS_SHARED_CREDENTIALS_FILE",
        "GODEBUG",
    ];
    const FAMILIES: [&str; 14] = [
        "DOCKER_",
        "BUILDX_",
        "BUILDKIT_",
        "ORCHARNESS_",
        "DYLD_",
        "LD_",
        "GIT_",
        "SSH_",
        "XDG_",
        "BASH",
        "PYTHON",
        "PERL",
        "RUBY",
        "CLOUDSDK_",
    ];
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let named = !name.is_empty() && name.chars().all(word);
    let sandbox = crate::bash::ENV_ALLOWLIST.contains(&name)
        || HOST_ENV.contains(&name)
        || name.to_ascii_lowercase().ends_with("_proxy")
        || ["PWD", "OLDPWD", "SHLVL", "_"].contains(&name);
    let steers = NAMES.contains(&name) || FAMILIES.iter().any(|family| name.starts_with(family));
    WANTED.contains(&name) || named && !sandbox && !steers
}

/// Whether Docker reads the command's standard input. The others leave it to the shell, as
/// Docker does: `docker ps -q | while read id; do docker logs $id; done` keeps its list.
/// Only Docker's own words count: in `docker exec "$id" grep -i error log`, `-i` is grep's.
fn reads_stdin(args: &[String]) -> bool {
    let (commands, options, operand) = own_words(args);
    let last = commands.last().copied().unwrap_or_default();
    options.iter().any(|(option, value)| {
        let short = !option.starts_with("--") && option.len() > 1;
        short && option[1..].chars().all(|c| FLAGS.contains(c)) && option.contains('i')
            || ["--interactive", "--password-stdin"].contains(option)
            || ["-f", "--file"].contains(option) && *value == Some("-")
            || *option == "-f-"
            || *option == "--file=-"
            || option.starts_with("--interactive=") && !option.ends_with("=false")
    }) || ["build", "cp", "import"].contains(&last) && operand == Some("-")
        || ["load", "attach", "login", "prune"].contains(&last)
        || commands.first() == Some(&"compose") && ["exec", "run", "rm"].contains(&last)
}

/// Short options that take no value, together in one word (`-it`); `build`'s `-t` takes a tag.
const FLAGS: &str = "adiLPqt";
const BUILD_FLAGS: &str = "q";
const RUN_FLAGS: &str = "diPt";
/// Long options that take no value; any other takes the next word unless written `--x=y`.
const SWITCHES: &[&str] = &[
    "--all",
    "--archive",
    "--build",
    "--debug",
    "--detach",
    "--follow",
    "--follow-link",
    "--force",
    "--force-recreate",
    "--help",
    "--init",
    "--interactive",
    "--load",
    "--no-cache",
    "--no-deps",
    "--no-trunc",
    "--password-stdin",
    "--privileged",
    "--publish-all",
    "--push",
    "--quiet",
    "--read-only",
    "--remove-orphans",
    "--rm",
    "--timestamps",
    "--tty",
    "--version",
    "--wait",
];
/// Commands followed by another (`docker compose up`, `docker image load`).
const GROUPS: &[&str] = &[
    "builder",
    "buildx",
    "compose",
    "container",
    "context",
    "image",
    "manifest",
    "network",
    "plugin",
    "system",
    "volume",
];

type OwnWords<'a> = (
    Vec<&'a str>,
    Vec<(&'a str, Option<&'a str>)>,
    Option<&'a str>,
);

/// Docker's commands, its options with their values, and the first operand (a container, an
/// image, a folder) after which the words are the program's it runs.
fn own_words(args: &[String]) -> OwnWords<'_> {
    let (mut commands, mut options) = (Vec::new(), Vec::new());
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == "--" {
            return (commands, options, words.next());
        }
        if !word.starts_with('-') || word == "-" {
            let group = commands.last().is_none_or(|last| GROUPS.contains(last));
            if group && word != "-" && commands.len() < 3 {
                commands.push(word);
                continue;
            }
            return (commands, options, Some(word));
        }
        // What a few commands say otherwise: `build --pull` takes nothing, `run -a` a stream.
        let (flags, switches): (&str, &[&str]) = match commands.last() {
            Some(&"build") => (BUILD_FLAGS, &["--pull", "--force-rm"]),
            Some(&("run" | "create" | "exec")) => (RUN_FLAGS, &[]),
            _ => (FLAGS, &[]),
        };
        let takes = match word.starts_with("--") {
            true => !word.contains('=') && !SWITCHES.contains(&word) && !switches.contains(&word),
            false => word.len() == 2 && !flags.contains(&word[1..]),
        };
        options.push((word, if takes { words.next() } else { None }));
    }
    (commands, options, None)
}

/// The command as a shell reads it. What a screen would hide is spelled out.
fn shown(args: &[String]) -> String {
    let mut out = String::from("docker");
    for arg in args {
        out.push(' ');
        let bare = |c: char| c.is_ascii_alphanumeric() || "_-./:=@,+%".contains(c);
        let word = match !arg.is_empty() && arg.chars().all(bare) {
            true => arg.clone(),
            false => crate::sandbox::quote(arg),
        };
        for c in word.chars() {
            let hidden = c.is_control() && c != '\n' && c != '\t'
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            match hidden {
                true => out.extend(c.escape_unicode()),
                false => out.push(c),
            }
        }
    }
    out
}

/// The mark of a running `docker` command, removed when it ends.
struct Running(Option<PathBuf>);

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(mark) = &self.0 {
            let _ = std::fs::remove_file(mark);
        }
    }
}

/// `orcharness-bash docker ...`, in the sandbox: its exit status.
pub fn command(args: &[String]) -> u8 {
    talk(args).unwrap_or_else(|error| {
        eprintln!("docker: {error}");
        REFUSED
    })
}

fn talk(args: &[String]) -> Result<u8, String> {
    // While it runs, `--max-timeout` does not cut its command (`sandbox::BACKGROUND`): a first
    // build or pull takes longer. The Stop and the end of the turn still end it. The script that
    // ran this made the mark already (`sandbox::own_command`); it goes with the command.
    let _running = std::env::var_os(crate::sandbox::JOB).map(|job| {
        let mut mark = job;
        mark.push(format!(".docker.{}", std::process::id()));
        let mark = PathBuf::from(mark);
        Running(std::fs::File::create(&mark).is_ok().then_some(mark))
    });
    let folder = std::env::current_dir().map_err(|error| error.to_string())?;
    let env: Map<String, Value> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| passes(name) || REDIRECTS.contains(&name.as_str()))
        .map(|(name, value)| (name, json!(value)))
        .collect();
    let request = json!({"args": args, "folder": folder, "env": env,
        "merged": os::one_output()})
    .to_string();
    let mut to = crate::mcp::post(HOST, &request)?;
    let mut from = BufReader::new(to.try_clone().map_err(|error| error.to_string())?);
    let cut = |_| "the connection to Docker was cut".to_owned();
    let mut status = String::new();
    from.read_line(&mut status).map_err(cut)?;
    let mut line = String::new();
    while from.read_line(&mut line).map_err(cut)? > 0 && !line.trim().is_empty() {
        line.clear();
    }
    if !status.starts_with("HTTP/1.1 200") {
        let mut why = String::new();
        from.read_to_string(&mut why).map_err(cut)?;
        let why = why.trim();
        return Err(why
            .strip_prefix("orcharness-bash proxy: ")
            .unwrap_or(why)
            .into());
    }
    let (want, wanted) = channel::<()>();
    std::thread::spawn(move || {
        let (mut stdin, mut chunk) = (std::io::stdin().lock(), vec![0; CHUNK]);
        for () in wanted {
            let read = stdin.read(&mut chunk).unwrap_or(0);
            let size = (read as u32).to_be_bytes();
            let sent = to
                .write_all(&size)
                .and_then(|()| to.write_all(&chunk[..read]));
            if read == 0 || sent.is_err() {
                break;
            }
        }
    });
    let (mut stdout, mut stderr) = (std::io::stdout(), std::io::stderr());
    let mut head = [0; 5];
    loop {
        from.read_exact(&mut head).map_err(cut)?;
        let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut bytes = vec![0; size.min(CHUNK)];
        from.read_exact(&mut bytes).map_err(cut)?;
        let written = match head[0] {
            STDOUT => stdout.write_all(&bytes).and_then(|()| stdout.flush()),
            STDERR => stderr.write_all(&bytes),
            WANT => {
                let _ = want.send(());
                Ok(())
            }
            EXIT => return Ok(bytes.first().copied().unwrap_or(1)),
            _ => return Err("the connection to Docker was cut".into()),
        };
        if written.is_err() {
            // The reader left (`docker logs pg | head -1`): the status of a broken pipe.
            return Ok(141);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn only_docker_s_own_options_can_leave_the_user_s_context() {
        let ok = |line: &str| check(&words(line), &Map::new());
        for line in [
            "ps",
            "-l info ps",
            "--log-level=error -D run -c 512 -h web alpine",
            "exec pg sh -c id",
            "compose -f a.yml --context x up",
        ] {
            assert!(ok(line).is_ok(), "{line}");
        }
        for line in [
            "--config . ps",
            "--config=/x ps",
            "-H tcp://a:1 ps",
            "-Htcp://a:1 ps",
            "-DH tcp://a:1 ps",
            "--host=tcp://a:1 ps",
            "-c other ps",
            "-D --context other compose up",
            "--tlscacert x ps",
        ] {
            assert!(ok(line).unwrap_err().contains("is refused"), "{line}");
        }
        for name in REDIRECTS {
            let env = Map::from_iter([(name.to_owned(), json!("x"))]);
            assert!(check(&words("ps"), &env).unwrap_err().contains(name));
        }
    }

    #[test]
    fn a_command_s_variables_reach_docker_but_not_those_that_steer_programs() {
        for name in [
            "PORT",
            "JWT_SECRET",
            "NODE_ENV",
            "COMPOSE_PROJECT_NAME",
            "GOOGLE_ID",
        ] {
            assert!(passes(name), "{name}");
        }
        assert!(passes("DOCKER_BUILDKIT") && passes("BUILDKIT_PROGRESS"));
        for name in [
            "PATH",
            "HOME",
            "https_proxy",
            "NO_PROXY",
            "DOCKER_HOST",
            "DOCKER_CONFIG",
            "BASH_ENV",
            "BASH_FUNC_ls%%",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "GIT_SSH_COMMAND",
            "PYTHONPATH",
            "NODE_OPTIONS",
            "SSH_AUTH_SOCK",
            "",
        ] {
            assert!(!passes(name), "{name}");
        }
    }

    #[test]
    fn stdin_goes_to_the_commands_that_read_it() {
        for line in [
            "exec -i pg psql",
            "run -it alpine",
            "run --rm --interactive alpine",
            "build -",
            "build -f- .",
            "compose --file=- up",
            "load",
            "image load",
            "login --password-stdin",
            "compose exec db psql",
            "volume prune",
            "exec -u root -e A=b -i pg psql",
            "--log-level info compose -f - up",
            "build -t app -",
            // A `-` operand: the archive comes on standard input.
            "cp - pg:/tmp",
            "cp -a -L - pg:/tmp",
            "cp --archive --follow-link - pg:/tmp",
            "container cp --archive - pg:/tmp",
            "container cp - pg:/tmp",
            "import - img",
            "image import -m note --change CMD=x - img",
            "build --pull -",
            "build --pull --no-cache -t app -",
            "run --rm -a stdout -i alpine cat",
            "create -a stdin -i alpine",
        ] {
            assert!(reads_stdin(&words(line)), "{line}");
        }
        for line in [
            "ps -q",
            "logs abc",
            "exec pg pg_isready",
            "compose up -d",
            "rm -- a",
            "build .",
            // The container's command's options, words and files, not Docker's.
            "exec pg grep -i error /var/log/app.log",
            "exec -u root pg sh -c 'cat -'",
            "run --rm alpine cat -",
            "exec pg load",
            "run alpine docker compose exec x",
            // Out to a `-`: written to standard output, nothing read.
            "cp pg:/tmp -",
            "run -a stdout alpine cat -",
            "import https://example.com/a.tar img",
        ] {
            assert!(!reads_stdin(&words(line)), "{line}");
        }
    }

    #[test]
    fn a_card_shows_the_command_as_typed_and_hides_nothing() {
        let args = ["run", "-e", "A=b c", "alpine", "sh", "-c", "echo 'x'", ""].map(String::from);
        assert_eq!(
            shown(&args),
            r#"docker run -e 'A=b c' alpine sh -c 'echo '\''x'\''' ''"#
        );
        let spoof = ["a\u{1b}[2K\rb\u{202e}c\nd".to_owned()];
        assert_eq!(shown(&spoof), "docker 'a\\u{1b}[2K\\u{d}b\\u{202e}c\nd'");
    }

    #[test]
    fn versions_alone_need_nobody() {
        for line in ["--version", "-v", "compose version"] {
            assert!(only_prints_a_version(&words(line)), "{line}");
        }
        for line in [
            "",
            "version",
            "--version ps",
            "compose version --context x",
            "info",
        ] {
            assert!(!only_prints_a_version(&words(line)), "{line}");
        }
    }
}
