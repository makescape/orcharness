//! Where bash runs. `Bwrap` (Linux): one bubblewrap session per run (new user, mount,
//! pid, net, ipc and uts namespaces), system directories read-only, empty
//! tmpfs for `/`, `/tmp` and `$HOME`, the workdir the only host path writable.
//! `Seatbelt` (macOS): one `sandbox-exec` session per run under a profile written
//! for it (`seatbelt.rs`, which states what differs from bwrap). `Backend::native`
//! is the platform's own: a new platform adds its backend here and in `probe`.
//! Inside, this binary runs as `sandbox-init`: it reads one JSON command per
//! line on stdin, runs it with `bash::run` and answers one JSON line, so
//! background processes outlive a call as without sandbox. The bwrap sandbox has
//! no network; init relays its 127.0.0.1 port to the proxy's Unix socket,
//! bound in at `/run/lh/proxy.sock`. Under Seatbelt the runner holds that relay
//! on the host loopback, the one destination the profile allows. `None`: bash
//! runs on the host, with the same relay and tokens (for a harness already inside
//! a task container), but no isolation: bash can read the environment of any
//! process of this user.
//! Host Unix sockets are covered with `/dev/null` under bwrap, so bash cannot reach a host
//! service by its path: every socket under the mounts (workdir included) when
//! the sandbox is created, then those bound later in the host network
//! namespace under the workdir or skills dir (`/proc/self/net/unix`, absolute
//! paths only). Before each command, such a socket not yet covered restarts
//! the session, which covers it; its background processes are lost. A socket
//! the sandbox binds lives in its own namespace and stays usable. A host
//! socket bound later in another namespace (a container), or under a system
//! directory, is not covered. Seatbelt refuses every Unix socket connection.
//! `Docker("[user@]container")`: each command runs in a running container
//! through `docker exec`, as `user` when given, with `timeout` inside
//! (stopping the `docker` client does not stop the process in the container).
//! The container gets the command and `EXEC_MARKER`, no proxy or harness
//! binary. Context files are read there too. Retention sends sanitized bytes
//! on stdin to a private, temporary directory in the same container.

use crate::context::{self, Files};
use crate::{bash, os, proxy};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum Backend {
    Bwrap,
    Seatbelt,
    None,
    Docker(String),
}

impl Backend {
    /// The platform's isolated sandbox: Bubblewrap on Linux, Seatbelt on macOS.
    pub fn native() -> Self {
        if cfg!(target_os = "macos") {
            Backend::Seatbelt
        } else {
            Backend::Bwrap
        }
    }

    /// A sandbox of this machine that confines the files, network and processes.
    pub fn isolated(&self) -> bool {
        matches!(self, Backend::Bwrap | Backend::Seatbelt)
    }

    /// The `--sandbox` value.
    pub fn name(&self) -> &str {
        match self {
            Backend::Bwrap => "bwrap",
            Backend::Seatbelt => "seatbelt",
            Backend::None => "none",
            Backend::Docker(spec) => spec,
        }
    }
}

/// Whether `backend` can start here: `Err` gives the reason, for `harness_status`.
pub fn probe(backend: &Backend) -> Result<(), String> {
    match backend {
        Backend::Bwrap => crate::native::command("bwrap")
            .args(["--unshare-all", "--ro-bind", "/", "/", "/usr/bin/true"])
            .status()
            .is_ok_and(|status| status.success())
            .then_some(())
            .ok_or_else(|| "Bubblewrap or user namespaces unavailable".into()),
        #[cfg(target_os = "macos")]
        Backend::Seatbelt => crate::seatbelt::probe(),
        #[cfg(not(target_os = "macos"))]
        Backend::Seatbelt => Err("Seatbelt is the macOS sandbox".into()),
        Backend::None | Backend::Docker(_) => Ok(()),
    }
}

/// Whether bash, in the platform's sandbox, could read `path` (data the daemon
/// keeps from it): under the system mounts with bwrap, outside the denied
/// roots with Seatbelt.
pub fn exposed(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    if Backend::native() == Backend::Seatbelt {
        return crate::seatbelt::readable(path);
    }
    SYSTEM_DIRS.iter().any(|system| {
        Path::new(system)
            .canonicalize()
            .is_ok_and(|system| path.starts_with(system))
    })
}

/// Set on each `docker exec`: whoever stops the run (bench/orcharness_bash_agent.py)
/// finds the commands still running in the container by it, and kills them.
const EXEC_MARKER: &str = "ORCHARNESS_BASH_EXEC=1";

/// `[user@]container` of `--sandbox docker:...`: the user (name or uid[:gid])
/// commands run as, else the image's.
fn docker_target(spec: &str) -> (Option<&str>, &str) {
    match spec.split_once('@') {
        Some((user, container)) => (Some(user), container),
        None => (None, spec),
    }
}

/// Extra time the host waits for `docker exec` past the in-container timeout.
const DOCKER_GRACE: Duration = Duration::from_secs(10);
/// Host variables the `docker` client may need; the container never sees them.
const DOCKER_ENV: &[&str] = &["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"];

/// PRD 07: `$1` runs with its output in a log under `$TMPDIR`, in the
/// process group of the call (killed by the Stop and at the end of the task),
/// killed with it `$3` seconds after launch; writes past `$4` KiB fail
/// (SIGXFSZ ignored). Over within `$2` seconds: its log is printed and
/// removed, the exit code kept. Still running: the log so far is printed and
/// the job stays in the background, its log ending with its exit code. The
/// last line is always `\x1flh-bg <group> <log>`, log `-` when it is over.
/// Bash 3.2 (macOS) and no GNU tool: no `timeout`, `wait -n` nor `mktemp`
/// suffix; the timers are `sleep` subshells that signal the waiting shell.
const BACKGROUND: &str = r#"d=${TMPDIR:-/tmp}/lh-bg-$(id -u)
mkdir -p "$d" || exit 125
log=
for _ in 1 2 3 4 5; do
  log=$d/$$-$RANDOM$RANDOM.log
  (umask 077; set -C; : >"$log") 2>/dev/null && break
  log=
done
[ -n "$log" ] || exit 125
(
  (ulimit -f "$4"; trap '' XFSZ
   bash -c "$1" &
   c=$!
   (trap 'kill $t 2>/dev/null; exit' TERM; sleep "$3" & t=$!; wait $t && kill -KILL "$c") </dev/null >/dev/null 2>&1 &
   w=$!
   wait "$c"; s=$?; kill "$w" 2>/dev/null; exit "$s")
  s=$?
  [ $(($(wc -c <"$log"))) -ge $(($4 * 1024)) ] && echo "[log cut at $(($4 * 1024)) bytes]"
  kill -0 $$ 2>/dev/null && exit "$s"
  if [ "$s" = 137 ] && [ "$SECONDS" -ge "$3" ]; then echo "[killed after ${3}s: --max-timeout reached]"; kill -KILL 0; fi
  echo "[exit code: $s]"
) </dev/null >"$log" 2>&1 &
job=$!
late=
trap 'late=1' USR1
(trap 'kill $t 2>/dev/null; exit' TERM; sleep "$2" & t=$!; wait $t && kill -USR1 $$) </dev/null >/dev/null 2>&1 &
timer=$!
wait "$job" 2>/dev/null; s=$?; cut=$late
kill "$timer" 2>/dev/null
group=$( (cut -d' ' -f5 /proc/$$/stat || ps -o pgid= -p $$) 2>/dev/null)
group=${group// /}
[ -n "$group" ] || group=0
if kill -0 "$job" 2>/dev/null; then cat "$log"; printf '\n\037lh-bg %s %s\n' "$group" "$log"; exit 0; fi
# A wait the timer cut short did not collect the status; one that ended first did.
if [ -n "$cut" ] && [ "$s" -gt 128 ]; then wait "$job" 2>/dev/null; r=$?; [ "$r" = 127 ] || s=$r; fi
cat "$log"; rm -f "$log"
printf '\n\037lh-bg %s -\n' "$group"
exit "$s""#;

/// Single-quoted for bash.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

const INNER_DIR: &str = "/run/lh";
/// Host-side wait for an answer beyond the command timeout (start-up, drain);
/// past it the session is killed and the next call starts a new one.
const EXCHANGE_GRACE: Duration = Duration::from_secs(30);

/// Host directories visible read-only in the sandbox. Everything else (home
/// directories, /srv, /var, /mnt, host sockets) is absent.
pub const SYSTEM_DIRS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt",
];

/// A local user manager can enforce aggregate limits without giving Bash its socket.
pub fn scoped_resources() -> bool {
    cfg!(target_os = "linux")
        && still_socket(Path::new(&format!("/run/user/{}/bus", os::user_id())))
}

pub struct Sandbox {
    pub read_only: bool,
    /// Gives the session the `mcp` command.
    pub mcp: bool,
    backend: Backend,
    workdir: PathBuf,
    skills_dir: PathBuf,
    socket: PathBuf,
    credential: String,
    names: Vec<String>,
    /// `None` backend: environment added to bash (proxy and tokens).
    env: Vec<(String, String)>,
    /// Host sockets under the read-only mounts, hidden in the sandbox.
    sockets: Vec<PathBuf>,
    session: Option<Session>,
    /// `None` backend: background processes of the run, killed on drop.
    groups: bash::Groups,
    /// `--stop-file`: once it exists, a running bwrap command is killed (the Stop).
    pub stop_file: Option<PathBuf>,
    pub outputs: Option<PathBuf>,
    docker_outputs: Option<DockerOutputs>,
    pub context_file: Option<PathBuf>,
    /// Process groups of the commands run, and logs of those backgrounded.
    jobs: Vec<u32>,
    logs: Vec<String>,
    /// Seatbelt: the proxy relay's port on the host loopback, the run's
    /// private folder (its `tmp` and `home`), and the process group init
    /// reported for the last command (the marker's comes from the sandbox).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    relay: Option<u16>,
    private: Option<PathBuf>,
    last_group: Option<u32>,
}

struct DockerOutputs {
    path: String,
    inode: String,
    files: Vec<(String, String)>,
}

const DOCKER_OUTPUT_PREFIX: &str = "/tmp/orcharness-bash-outputs.";
const DOCKER_OUTPUT_SUFFIX: usize = 12;

fn output_identity(record: &str, prefix: &str) -> Option<(String, String)> {
    let (path, inode) = record.trim_end_matches('\n').split_once(' ')?;
    let suffix = path.strip_prefix(prefix)?;
    let (dev, ino) = inode.split_once(':')?;
    // Docker reports sandbox data. Admit only the shape our fixed scripts emit.
    (suffix.len() == DOCKER_OUTPUT_SUFFIX
        && suffix.bytes().all(|c| c.is_ascii_alphanumeric())
        && dev.parse::<u64>().is_ok()
        && ino.parse::<u64>().is_ok())
    .then(|| (path.to_owned(), inode.to_owned()))
}

fn docker_output_command(
    spec: &str,
    env: &[(String, String)],
    script: &str,
    args: &[&str],
    input: bash::Input<'_>,
) -> std::io::Result<bash::Output> {
    let (user, container) = docker_target(spec);
    let user = user.map_or(String::new(), |u| format!("-u {} ", quote(u)));
    let args = args
        .iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let command = format!(
        "docker exec -i -e {EXEC_MARKER} {user}-- {} timeout -s KILL 10 bash -c {} bash {args}",
        quote(container),
        quote(script),
    );
    let mut groups = bash::Groups::default();
    let output = bash::run_io(
        &command,
        &std::env::temp_dir(),
        Duration::from_secs(10) + DOCKER_GRACE,
        env,
        &mut groups,
        input,
    );
    groups.forget();
    output
}

impl DockerOutputs {
    fn create(spec: &str, env: &[(String, String)]) -> Option<Self> {
        let out = docker_output_command(
            spec,
            env,
            r#"set -e
umask 077
dir=$(mktemp -d -- "$1")
printf '%s %s\n' "$dir" "$(stat -c '%d:%i' -- "$dir")""#,
            &[&format!(
                "{DOCKER_OUTPUT_PREFIX}{}",
                "X".repeat(DOCKER_OUTPUT_SUFFIX)
            )],
            bash::Input::Closed,
        )
        .ok()?;
        if out.exit_code != Some(0) || !out.complete || out.dropped > 0 {
            return None;
        }
        let (path, inode) = output_identity(&out.text, DOCKER_OUTPUT_PREFIX)?;
        Some(Self {
            path,
            inode,
            files: Vec::new(),
        })
    }

    fn store(&mut self, spec: &str, env: &[(String, String)], text: String) -> Option<PathBuf> {
        let size = text.len().to_string();
        let out = docker_output_command(
            spec,
            env,
            r#"set -eC
[[ ! -L $1 ]]
cd -P -- "$1"
[[ $(stat -c '%d:%i' -- .) == "$2" ]]
umask 077
file=$(mktemp -u -- 'output.XXXXXXXXXXXX')
[[ ! -e $file && ! -L $file ]]
# noclobber makes creation exclusive. Keep the opened file for the upload.
exec 3> "$file"
id=$(stat -Lc '%d:%i' -- /proc/self/fd/3)
printf '%s %s\n' "$file" "$id"
cat >&3
[[ $(stat -Lc '%s' -- /proc/self/fd/3) == "$3" ]]
[[ $(stat -c '%d:%i' -- "$file") == "$id" ]]
[[ $(stat -c '%d:%i' -- "$1") == "$2" ]]"#,
            &[&self.path, &self.inode, &size],
            bash::Input::Bytes(text.into_bytes()),
        )
        .ok()?;
        let (name, inode) = output_identity(out.text.lines().next()?, "output.")?;
        let path = Path::new(&self.path).join(&name);
        // Track the file even if the bounded transfer stopped after its creation.
        self.files.push((name, inode));
        (out.exit_code == Some(0) && out.complete && out.dropped == 0).then_some(path)
    }

    fn clean(&self, spec: &str, env: &[(String, String)]) {
        let names = self
            .files
            .iter()
            .fold(String::new(), |mut list, (file, inode)| {
                use std::fmt::Write as _;
                let _ = writeln!(list, "{file} {inode}");
                list
            });
        let _ = docker_output_command(
            spec,
            env,
            r#"[[ ! -L $1 ]] && cd -P -- "$1" && [[ $(stat -c '%d:%i' -- .) == "$2" ]] || exit 0
while read -r file id; do
    [[ -f $file && ! -L $file && $(stat -c '%d:%i' -- "$file") == "$id" ]] && rm -f -- "$file"
done
[[ $(stat -c '%d:%i' -- "$1") == "$2" ]] && rmdir -- "$1" 2>/dev/null"#,
            &[&self.path, &self.inode],
            bash::Input::Bytes(names.into_bytes()),
        );
    }
}

struct Session {
    child: Arc<Mutex<Child>>,
    /// Host sockets covered in this session.
    masked: Vec<PathBuf>,
    /// The commands' process groups die with the session only if killed (Seatbelt).
    groups: bool,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Bind 127.0.0.1 on a free port and relay each connection to the proxy.
fn start_relay(socket: PathBuf) -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let socket = socket.clone();
            std::thread::spawn(move || {
                if let Ok(unix) = os::Stream::connect(&socket) {
                    proxy::splice(unix, tcp);
                }
            });
        }
    });
    Ok(port)
}

/// Environment given to bash on top of the allowlist: the proxy, with the
/// per-run credential the proxy requires, and one placeholder token per secret.
fn extra_env(port: u16, credential: &str, names: &[String]) -> Vec<(String, String)> {
    let url = format!("http://{}:{credential}@127.0.0.1:{port}", proxy::USER);
    let mut env: Vec<(String, String)> = ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]
        .iter()
        .map(|k| (k.to_string(), url.clone()))
        .collect();
    env.extend(names.iter().map(|n| (n.clone(), proxy::token(n))));
    env
}

/// Unix sockets under `dir`, symlinks not followed.
fn find_sockets(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        match entry.file_type() {
            Ok(t) if t.is_dir() => find_sockets(&entry.path(), out),
            Ok(t) if os::is_socket(&t) => out.push(entry.path()),
            _ => {}
        }
    }
}

fn project_guards(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, bool)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        let private = name == ".env"
            || name.starts_with(".env.")
                && !matches!(
                    name.as_ref(),
                    ".env.example" | ".env.sample" | ".env.template"
                );
        if private || name == ".git" {
            if let Ok(real) = path.canonicalize()
                && real.starts_with(root)
                && real != root
                && (!private || real.is_file())
            {
                out.push((real, private));
            }
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            project_guards(root, &path, out);
        }
    }
}

/// Absolute paths of the Unix sockets bound in this process's network
/// namespace. Sockets bound in the sandbox, in its own namespace, are absent.
fn host_bound_sockets() -> Vec<PathBuf> {
    let table = std::fs::read_to_string("/proc/self/net/unix").unwrap_or_default();
    table
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().nth(7))
        .filter(|p| p.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

fn still_socket(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| os::is_socket(&m.file_type()))
}

fn output_json(out: &bash::Output) -> Value {
    json!({
        "text": out.text,
        "dropped": out.dropped,
        "gap": out.gap,
        "complete": out.complete,
        "exit_code": out.exit_code,
        "timed_out": out.timed_out,
        "duration_ms": out.duration.as_millis() as u64,
    })
}

/// `orcharness-bash sandbox-init <proxy> <workdir> <credential> [secret names...]`:
/// `<proxy>` is the proxy's Unix socket, relayed from the sandbox's own
/// loopback (bwrap), or `127.0.0.1:<port>`, the relay the runner already holds
/// on the host (Seatbelt). Each answer carries the command's process group.
pub fn init(args: &[String]) -> Result<(), String> {
    let [proxy, workdir, credential, names @ ..] = args else {
        return Err("usage: sandbox-init <proxy> <workdir> <credential> [names...]".into());
    };
    let port = match proxy.strip_prefix("127.0.0.1:") {
        Some(port) => port.parse().map_err(|_| "relay: bad port".to_string())?,
        None => start_relay(PathBuf::from(proxy)).map_err(|e| format!("relay: {e}"))?,
    };
    let mut env = extra_env(port, credential, names);
    if std::env::var_os(crate::mcp::ENABLED).is_some() {
        env.extend(crate::mcp::install().map_err(|e| format!("mcp command: {e}"))?);
    }
    #[cfg(target_os = "macos")]
    crate::seatbelt::command_env(&mut env)?;
    // The session is killed with its pid namespace at the end of the run;
    // this also kills the groups when init exits on its own.
    let mut groups = bash::Groups::default();
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line.map_err(|e| e.to_string())?)
            .map_err(|e| format!("bad request: {e}"))?;
        let command = req["command"].as_str().unwrap_or_default();
        let timeout = Duration::from_millis(req["timeout_ms"].as_u64().unwrap_or(0));
        let reply = match bash::run(command, Path::new(workdir), timeout, &env, &mut groups) {
            Ok(out) => {
                let mut reply = output_json(&out);
                reply["group"] = json!(groups.last());
                reply
            }
            Err(e) => json!({"error": e.to_string()}),
        };
        writeln!(stdout, "{reply}")
            .and_then(|_| stdout.flush())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Sandbox {
    pub fn new(
        backend: Backend,
        workdir: &Path,
        skills_dir: &Path,
        socket: &Path,
        credential: &str,
        names: Vec<String>,
    ) -> std::io::Result<Self> {
        let mut relay = None;
        let mut private = None;
        let env = match backend {
            Backend::None => extra_env(start_relay(socket.to_path_buf())?, credential, &names),
            Backend::Bwrap => Vec::new(),
            Backend::Seatbelt => {
                relay = Some(start_relay(socket.to_path_buf())?);
                // The run's private directory, removed with it: `tmp` and `home`.
                let dir = socket.parent().unwrap_or(Path::new(".")).to_path_buf();
                for name in ["tmp", "home"] {
                    os::private_dir(&mut std::fs::DirBuilder::new()).create(dir.join(name))?;
                }
                #[cfg(target_os = "macos")]
                crate::seatbelt::prepare_pnpm(&dir.join("home"))?;
                private = Some(dir);
                Vec::new()
            }
            Backend::Docker(_) => DOCKER_ENV
                .iter()
                .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
                .collect(),
        };
        let mut sockets = Vec::new();
        if backend == Backend::Bwrap {
            // Symlinked dirs (/bin -> usr/bin) are scanned through their target.
            for dir in SYSTEM_DIRS
                .iter()
                .map(Path::new)
                .filter(|d| !d.is_symlink())
            {
                find_sockets(dir, &mut sockets);
            }
            if !skills_dir.starts_with(workdir) {
                find_sockets(skills_dir, &mut sockets);
            }
            // No session ran yet: a socket in the workdir is the host's, or a
            // leftover of an earlier run (then covered too, so not rebindable).
            find_sockets(workdir, &mut sockets);
        }
        Ok(Sandbox {
            read_only: false,
            mcp: false,
            backend,
            workdir: workdir.to_path_buf(),
            skills_dir: skills_dir.to_path_buf(),
            socket: socket.to_path_buf(),
            credential: credential.to_string(),
            names,
            env,
            sockets,
            session: None,
            groups: bash::Groups::default(),
            stop_file: None,
            outputs: None,
            docker_outputs: None,
            context_file: None,
            jobs: Vec::new(),
            logs: Vec::new(),
            relay,
            private,
            last_group: None,
        })
    }

    /// `command` through `BACKGROUND`: its output without the marker, and
    /// `(group, log)` when it still runs after `after` seconds.
    pub fn exec_background(
        &mut self,
        command: &str,
        after: u64,
        max: u64,
        cap_kib: usize,
    ) -> std::io::Result<(bash::Output, Option<(u32, String)>)> {
        let line = format!(
            "bash -c {} lh {} {after} {max} {cap_kib}",
            quote(BACKGROUND),
            quote(command)
        );
        let mut out = self.exec(&line, Duration::from_secs(after + 5))?;
        let Some(at) = out.text.rfind("\n\x1flh-bg ") else {
            return Ok((out, None));
        };
        let marker = out.text.split_off(at);
        let (group, log) = marker[8..].trim_end().split_once(' ').unwrap_or(("0", "-"));
        let group = if self.backend == Backend::Seatbelt {
            // Groups the host kills: only those init reported, never the sandbox's text.
            self.last_group.take()
        } else {
            group.parse().ok()
        }
        .filter(|&g: &u32| g > 1);
        self.jobs.extend(group);
        let log = (log != "-").then(|| log.to_string());
        self.logs.extend(log.clone());
        Ok((out, group.zip(log)))
    }

    /// Kill the process groups left running (the Stop, end of task);
    /// `remove_logs` also deletes the background logs.
    pub fn end_background(&mut self, remove_logs: bool) {
        if self.backend == Backend::Seatbelt {
            // From the host: a new session could not signal a former one's processes.
            self.forget_jobs(remove_logs);
            return;
        }
        let mut script: String = self.jobs.drain(..).map(|g| format!(" -{g}")).collect();
        if !script.is_empty() {
            script = format!("kill -KILL --{script} 2>/dev/null;");
        }
        if remove_logs {
            for log in self.logs.drain(..) {
                script.push_str(&format!(" rm -f -- {};", quote(&log)));
            }
        }
        if !script.is_empty() {
            let _ = self.exec(&format!("{script} true"), Duration::from_secs(10));
        }
    }

    /// Seatbelt: kill the recorded groups from the host and, with `remove_logs`,
    /// delete the logs that lie in the run's private `tmp`.
    fn forget_jobs(&mut self, remove_logs: bool) {
        for group in self.jobs.drain(..) {
            os::kill_group(group);
        }
        let tmp = self
            .private
            .as_ref()
            .and_then(|dir| dir.join("tmp").canonicalize().ok());
        for log in self.logs.drain(..) {
            let log = Path::new(&log);
            let inside = log
                .parent()
                .and_then(|dir| dir.canonicalize().ok())
                .is_some_and(|dir| tmp.as_ref().is_some_and(|tmp| dir.starts_with(tmp)));
            if remove_logs && inside && log.symlink_metadata().is_ok_and(|m| m.is_file()) {
                let _ = std::fs::remove_file(log);
            }
        }
    }

    pub fn keep_docker_output(&mut self, text: String) -> Option<PathBuf> {
        let Backend::Docker(spec) = &self.backend else {
            return None;
        };
        if self.docker_outputs.is_none() {
            self.docker_outputs = DockerOutputs::create(spec, &self.env);
        }
        self.docker_outputs.as_mut()?.store(spec, &self.env, text)
    }

    /// Host-namespace sockets under the workdir or the skills dir.
    fn host_bound_inside(&self) -> impl Iterator<Item = PathBuf> + '_ {
        host_bound_sockets()
            .into_iter()
            .filter(|p| p.starts_with(&self.workdir) || p.starts_with(&self.skills_dir))
    }

    fn spawn(&self) -> std::io::Result<Session> {
        if self.backend == Backend::Seatbelt {
            return self.spawn_seatbelt();
        }
        let exe = std::env::current_exe()?;
        let inner_exe = format!("{INNER_DIR}/orcharness-bash");
        let inner_socket = format!("{INNER_DIR}/proxy.sock");
        let scoped = self.stop_file.is_some() && scoped_resources();
        let mut cmd = if scoped {
            let mut command = Command::new("systemd-run");
            command.args([
                "--user",
                "--scope",
                "--quiet",
                "-p",
                "MemoryMax=6G",
                "-p",
                "TasksMax=256",
                "-p",
                "CPUQuota=400%",
                "--",
                "bwrap",
            ]);
            command
        } else {
            Command::new("bwrap")
        };
        let (w, s) = (&self.workdir, &self.skills_dir);
        let mount = if self.read_only {
            "--ro-bind"
        } else {
            "--bind"
        };
        cmd.args(["--die-with-parent", "--unshare-all", "--new-session"]);
        // The root is an empty tmpfs: only system directories come from the host.
        for dir in SYSTEM_DIRS {
            match std::fs::read_link(dir) {
                Ok(target) => cmd.arg("--symlink").arg(target).arg(dir),
                Err(_) => cmd.args(["--ro-bind-try", dir, dir]),
            };
        }
        cmd.args(["--dev", "/dev", "--proc", "/proc"]);
        if scoped {
            cmd.args(["--size", "1073741824"]);
        }
        cmd.args(["--tmpfs", "/tmp"]);
        // An empty $HOME, mounted after the workdir when the workdir contains it.
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute() && h != Path::new("/") && h != w);
        match home {
            Some(h) if h.starts_with(w) => {
                cmd.arg(mount).args([w, w]).arg("--tmpfs").arg(h);
            }
            Some(h) => {
                cmd.arg("--tmpfs").arg(h).arg(mount).args([w, w]);
            }
            None => {
                cmd.arg(mount).args([w, w]);
            }
        }
        if !s.starts_with(w) {
            cmd.arg("--ro-bind-try").args([s, s]);
        }
        let mut protected = Vec::new();
        project_guards(w, w, &mut protected);
        for (path, secret) in &protected {
            let source = if *secret {
                Path::new("/dev/null")
            } else {
                path
            };
            cmd.arg("--ro-bind").args([source, path]);
        }
        // Plus host sockets bound there since; a socket a previous session
        // bound stays usable (it is not in the host namespace).
        let mut masked = self.sockets.clone();
        masked.extend(
            self.host_bound_inside()
                .filter(|p| !self.sockets.contains(p)),
        );
        // A socket gone or replaced since the scan would make bwrap fail: skip it.
        masked.retain(|p| still_socket(p));
        for socket in &masked {
            cmd.args(["--ro-bind", "/dev/null"]).arg(socket);
        }
        cmd.arg("--ro-bind").arg(&exe).arg(&inner_exe);
        cmd.arg("--bind").arg(&self.socket).arg(&inner_socket);
        if let Some(dir) = &self.outputs {
            cmd.arg("--ro-bind").arg(dir).arg("/run/lh/outputs");
        }
        if let Some(file) = &self.context_file {
            cmd.arg("--bind").arg(file).arg("/run/lh/context.json");
        }
        cmd.arg("--chdir").arg(w).arg(&inner_exe);
        cmd.arg("sandbox-init")
            .arg(&inner_socket)
            .arg(w)
            .arg(&self.credential)
            .args(&self.names);
        cmd.env_clear()
            .envs(
                bash::ENV_ALLOWLIST
                    .iter()
                    .filter_map(|k| Some((k, std::env::var_os(k)?))),
            )
            // The host TMPDIR may not exist in the sandbox.
            .env("TMPDIR", "/tmp")
            .envs(self.mcp.then_some((crate::mcp::ENABLED, "1")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if scoped {
            cmd.env("XDG_RUNTIME_DIR", format!("/run/user/{}", os::user_id()));
        }
        Session::start(cmd, masked, false)
    }

    #[cfg(not(target_os = "macos"))]
    fn spawn_seatbelt(&self) -> std::io::Result<Session> {
        Err(std::io::Error::other("Seatbelt is the macOS sandbox"))
    }

    /// `sandbox-exec` running init under the profile of `seatbelt.rs`.
    #[cfg(target_os = "macos")]
    fn spawn_seatbelt(&self) -> std::io::Result<Session> {
        let exe = std::env::current_exe()?;
        let private = self.private.as_ref().expect("Seatbelt private directory");
        let (tmp, home) = (private.join("tmp"), private.join("home"));
        let mut guards = Vec::new();
        project_guards(&self.workdir, &self.workdir, &mut guards);
        let profile = crate::seatbelt::profile(&crate::seatbelt::Grants {
            workdir: &self.workdir,
            skills: &self.skills_dir,
            read_only: self.read_only,
            tmp: &tmp,
            home: &home,
            outputs: self.outputs.as_deref(),
            exe: &exe,
            port: self.relay.expect("Seatbelt relay"),
            guards: &guards,
        })
        .map_err(std::io::Error::other)?;
        let mut cmd = crate::seatbelt::command(&profile, &exe);
        cmd.arg("sandbox-init")
            .arg(format!("127.0.0.1:{}", self.relay.unwrap_or_default()))
            .arg(&self.workdir)
            .arg(&self.credential)
            .args(&self.names)
            .current_dir(&self.workdir)
            .env_clear()
            .envs(
                bash::ENV_ALLOWLIST
                    .iter()
                    .filter_map(|k| Some((k, std::env::var_os(k)?))),
            )
            .env("TMPDIR", &tmp)
            .envs(self.mcp.then_some((crate::mcp::ENABLED, "1")))
            .env("HOME", &home);
        Session::start(cmd, Vec::new(), true)
    }

    pub fn exec(&mut self, command: &str, timeout: Duration) -> std::io::Result<bash::Output> {
        if let Backend::Docker(spec) = &self.backend {
            let secs = timeout.as_secs().max(1);
            let (user, container) = docker_target(spec);
            let user = user.map_or(String::new(), |u| format!("-u {} ", quote(u)));
            let invocation = if self.stop_file.is_some() {
                // Job control gives the command its own process group. Only the
                // watcher reads fd 3; user code cannot read the control pipe.
                let supervisor = r#"set -m
exec 3<&0
timeout --foreground -s KILL "$1" bash -c "$2" </dev/null 3<&- &
job=$!
( IFS= read -r _ <&3; kill -KILL -- "-$job" 2>/dev/null ) &
watcher=$!
wait "$job"
status=$?
kill "$watcher" 2>/dev/null
wait "$watcher" 2>/dev/null
if [ "$status" = 137 ] || [ "$status" = 124 ]; then kill -KILL -- "-$job" 2>/dev/null; fi
exit "$status""#;
                format!(
                    "bash -c {} bash {secs} {}",
                    quote(supervisor),
                    quote(command)
                )
            } else {
                format!("timeout -s KILL {secs} bash -c {}", quote(command))
            };
            let line = format!(
                "docker exec -i -e {EXEC_MARKER} {user}-w {} {} {invocation}",
                quote(&self.workdir.to_string_lossy()),
                quote(container)
            );
            // The host directory is irrelevant: the command runs in the container.
            let host_dir = std::env::temp_dir();
            // The `docker` client is over (or killed on timeout) when `run` returns:
            // its group id is not kept, the container's processes have their own stop.
            let mut client = bash::Groups::default();
            let out = bash::run_io(
                &line,
                &host_dir,
                timeout + DOCKER_GRACE,
                &self.env,
                &mut client,
                self.stop_file
                    .as_deref()
                    .map_or(bash::Input::Closed, bash::Input::Stop),
            );
            client.forget();
            let mut out = out?;
            if self.stop_file.as_ref().is_some_and(|p| p.exists()) && out.exit_code == Some(137) {
                out.text = "[stopped by the user]".into();
                out.dropped = 0;
                out.gap = 0;
                out.complete = true;
            } else if out.exit_code == Some(137) && out.duration >= timeout {
                out.timed_out = true;
            }
            return Ok(out);
        }
        if self.backend == Backend::None {
            return bash::run(command, &self.workdir, timeout, &self.env, &mut self.groups);
        }
        // A command may have killed init, or a host service bound a socket
        // the session does not cover: start a fresh session.
        let exposed = |s: &Session| {
            self.host_bound_inside()
                .any(|p| !s.masked.contains(&p) && still_socket(&p))
        };
        if self
            .session
            .as_ref()
            .is_none_or(|s| !matches!(s.child.lock().unwrap().try_wait(), Ok(None)) || exposed(s))
        {
            // Background jobs died with the previous session, if any; under
            // Seatbelt, which has no pid namespace, they are killed here.
            self.forget_jobs(false);
            self.session = Some(self.spawn()?);
        }
        let s = self.session.as_mut().expect("session");
        // Kill a session that does not answer in time: its pipes close and
        // the write or read below returns.
        let limit = timeout + EXCHANGE_GRACE;
        let (done, wait) = mpsc::channel::<()>();
        let child = Arc::clone(&s.child);
        let groups = s.groups;
        let stop_file = self.stop_file.clone();
        let started = Instant::now();
        // Some(true): out of time; Some(false): stopped by the stop file. Both kill the session.
        let watchdog = std::thread::spawn(move || {
            let why = loop {
                let tick = Duration::from_millis(20).min(limit.saturating_sub(started.elapsed()));
                match wait.recv_timeout(tick) {
                    Err(mpsc::RecvTimeoutError::Timeout) if started.elapsed() >= limit => {
                        break Some(true);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if stop_file.as_ref().is_some_and(|f| f.exists()) =>
                    {
                        break Some(false);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break None,
                }
            };
            if why.is_some() {
                end(&child, groups);
            }
            why
        });
        let req = json!({"command": command, "timeout_ms": timeout.as_millis() as u64});
        let mut line = String::new();
        let sent = writeln!(s.stdin, "{req}").and_then(|_| s.stdin.flush());
        let read = sent.and_then(|_| s.stdout.read_line(&mut line));
        drop(done);
        let why = watchdog.join().unwrap_or(Some(true));
        if why == Some(false) {
            self.session = None;
            return Ok(bash::Output {
                text: "[stopped by the user]".into(),
                dropped: 0,
                gap: 0,
                complete: true,
                exit_code: None,
                timed_out: false,
                duration: started.elapsed(),
            });
        }
        if why == Some(true) {
            self.session = None;
            let msg = format!(
                "the sandbox did not answer within {} s: session restarted",
                limit.as_secs()
            );
            return Err(std::io::Error::other(msg));
        }
        if !matches!(read, Ok(n) if n > 0) {
            self.session = None;
            return Err(std::io::Error::other("the sandbox exited"));
        }
        let v: Value = serde_json::from_str(&line).map_err(std::io::Error::other)?;
        self.last_group = v["group"].as_u64().and_then(|g| u32::try_from(g).ok());
        if let Some(e) = v["error"].as_str() {
            return Err(std::io::Error::other(e.to_string()));
        }
        Ok(bash::Output {
            text: v["text"].as_str().unwrap_or_default().to_string(),
            dropped: v["dropped"].as_u64().unwrap_or(0) as usize,
            gap: v["gap"].as_u64().unwrap_or(0) as usize,
            complete: v["complete"].as_bool().unwrap_or(false),
            exit_code: v["exit_code"].as_i64().map(|c| c as i32),
            timed_out: v["timed_out"].as_bool().unwrap_or(false),
            duration: Duration::from_millis(v["duration_ms"].as_u64().unwrap_or(0)),
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // A bwrap session takes its processes and its /tmp with it. Under
        // Seatbelt the run's directory goes with the run.
        if self.backend != Backend::Bwrap {
            self.end_background(true);
        }
        if let (Backend::Docker(spec), Some(outputs)) = (&self.backend, self.docker_outputs.take())
        {
            outputs.clean(spec, &self.env);
        }
    }
}

/// Bash that prints `path` if it is a file under `root`, links resolved. The
/// root gets one trailing slash: under `/`, the pattern is `/*`, not `//*`.
/// No `realpath -e` (GNU): both paths must exist, checked after resolution.
fn confined_cat(path: &Path, root: &Path) -> String {
    format!(
        "p=$(realpath -- {}) && r=$(realpath -- {}) && [ -d \"$r\" ] && r=${{r%/}}/ && [ -f \"$p\" ] && \
         case \"$p\" in \"$r\"*) cat -- \"$p\" ;; *) exit 3 ;; esac",
        quote(&path.to_string_lossy()),
        quote(&root.to_string_lossy())
    )
}

/// Context files: on the host, except with `docker`, where bash runs.
impl Files for Sandbox {
    fn read_confined(&mut self, path: &Path, root: &Path) -> Option<String> {
        if !matches!(self.backend, Backend::Docker(_)) {
            return context::Host.read_confined(path, root);
        }
        let out = self
            .exec(&confined_cat(path, root), Duration::from_secs(30))
            .ok()?;
        (out.exit_code == Some(0) && out.dropped == 0).then_some(out.text)
    }

    fn entries(&mut self, dir: &Path) -> Vec<String> {
        if !matches!(self.backend, Backend::Docker(_)) {
            return context::Host.entries(dir);
        }
        let script = format!(
            "cd -- {} 2>/dev/null && for e in *; do [ -e \"$e\" ] && printf '%s\\n' \"$e\"; done; true",
            quote(&dir.to_string_lossy())
        );
        match self.exec(&script, Duration::from_secs(30)) {
            Ok(out) if out.exit_code == Some(0) => out.text.lines().map(String::from).collect(),
            _ => Vec::new(),
        }
    }

    /// With docker, one command in the container: its kernel, then the repository.
    fn system_and_repository(&mut self, workdir: &Path) -> (String, Option<PathBuf>) {
        if !matches!(self.backend, Backend::Docker(_)) {
            return context::Host.system_and_repository(workdir);
        }
        let script = format!(
            "uname -sr; d={}; while :; do [ -e \"$d/.git\" ] && {{ printf '%s\\n' \"$d\"; break; }}; \
             [ \"$d\" = / ] && break; d=$(dirname -- \"$d\"); done",
            quote(&workdir.to_string_lossy())
        );
        let text = match self.exec(&script, Duration::from_secs(30)) {
            Ok(out) if out.exit_code == Some(0) && out.dropped == 0 => out.text,
            _ => String::new(),
        };
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let system = lines.next().unwrap_or("unknown").to_owned();
        (system, lines.next().map(PathBuf::from))
    }
}

impl Session {
    /// `groups`: the session shares the host's pid space (Seatbelt), and its
    /// commands' process groups are killed with it.
    fn start(mut cmd: Command, masked: Vec<PathBuf>, groups: bool) -> std::io::Result<Self> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Session {
            child: Arc::new(Mutex::new(child)),
            masked,
            groups,
            stdin,
            stdout,
        })
    }
}

/// Kill a session: bwrap takes its pid namespace with it; under Seatbelt, the
/// groups its init leads the commands in go first.
fn end(child: &Mutex<Child>, groups: bool) {
    let mut child = child.lock().unwrap();
    #[cfg(target_os = "macos")]
    if groups && matches!(child.try_wait(), Ok(None)) {
        for group in os::child_groups(child.id()) {
            os::kill_group(group);
        }
    }
    let _ = groups;
    let _ = child.kill();
}

/// Every session dropped (end of run, timeout, crash) is killed and reaped.
impl Drop for Session {
    fn drop(&mut self) {
        end(&self.child, self.groups);
        let _ = self.child.lock().unwrap().wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_context_file_is_read_under_the_root_directory_too() {
        let dir = std::env::temp_dir().join(format!("lh-cat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("AGENTS.md");
        std::fs::write(&file, "rules").unwrap();
        let cat = |root: &Path| {
            let out = Command::new("bash")
                .args(["-c", &confined_cat(&file, root)])
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stdout).unwrap())
        };
        assert_eq!(cat(Path::new("/")), (Some(0), "rules".into()));
        assert_eq!(cat(&dir), (Some(0), "rules".into()));
        assert_eq!(cat(&dir.join("sub")).0, Some(1));
        assert_eq!(cat(Path::new("/nonexistent-root")).0, Some(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn socket_gone_or_replaced_is_not_masked() {
        let dir = std::env::temp_dir().join(format!("lh-sock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("svc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut found = Vec::new();
        find_sockets(&dir, &mut found);
        assert_eq!(found, std::slice::from_ref(&path));
        assert!(still_socket(&path));
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        assert!(!still_socket(&path));
        std::fs::create_dir(&path).unwrap();
        assert!(!still_socket(&path));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn host() -> Sandbox {
        let tmp = std::env::temp_dir();
        Sandbox::new(
            Backend::None,
            &tmp,
            &tmp,
            &tmp.join("none.sock"),
            "c",
            vec![],
        )
        .unwrap()
    }

    fn alive(group: u32) -> bool {
        Command::new("kill")
            .args(["-0", "--", &format!("-{group}")])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn a_command_over_in_time_returns_as_without_background() {
        let mut sb = host();
        let cmd = "printf 'out\\n'; echo err >&2; exit 3";
        let (out, job) = sb.exec_background(cmd, 5, 10, 1024).unwrap();
        assert_eq!(
            (out.text.as_str(), out.exit_code, job),
            ("out\nerr\n", Some(3), None)
        );
        assert!(sb.logs.is_empty());
    }

    #[test]
    fn background_jobs_die_at_the_stop_and_their_logs_at_the_end_of_the_task() {
        let mut sb = host();
        let (_, job) = sb.exec_background("sleep 300", 1, 600, 1024).unwrap();
        let (group, log) = job.unwrap();
        // A process left by a command over in time is tracked too.
        let (out, job) = sb
            .exec_background("sleep 300 & echo hi", 5, 600, 1024)
            .unwrap();
        assert_eq!((out.text.as_str(), job), ("hi\n", None));
        let left = sb.jobs[1];
        assert!(alive(group) && alive(left));
        sb.end_background(false);
        assert!(!alive(group) && !alive(left) && Path::new(&log).exists());
        drop(sb);
        assert!(!Path::new(&log).exists());
    }

    #[test]
    fn a_background_job_is_killed_at_max_timeout_and_its_log_says_so() {
        let mut sb = host();
        let (out, job) = sb.exec_background("echo go; sleep 30", 1, 2, 1024).unwrap();
        let (group, log) = job.unwrap();
        assert_eq!(out.text, "go\n");
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!alive(group));
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.ends_with("[killed after 2s: --max-timeout reached]\n"),
            "{text}"
        );
    }

    #[test]
    fn a_log_is_cut_at_its_quota() {
        let mut sb = host();
        let cmd = "head -c 5000 /dev/zero | tr '\\0' x; echo; echo after";
        let (out, _) = sb.exec_background(cmd, 5, 10, 1).unwrap();
        let expected = format!("{}[log cut at 1024 bytes]\n", "x".repeat(1024));
        assert_eq!(out.text, expected);
    }
}
