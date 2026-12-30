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
//! directory, is not covered. Under Seatbelt only the sockets of the session's writable
//! folders can be reached, less those a host service holds there when the run starts.
//! `Docker("[user@]container")`: each command runs in a running container
//! through `docker exec`, as `user` when given, with `timeout` inside
//! (stopping the `docker` client does not stop the process in the container).
//! The container gets the command and `EXEC_MARKER`, no proxy or harness
//! binary. Context files are read there too. Retention sends sanitized bytes
//! on stdin to a private, temporary directory in the same container.

use crate::context::{self, Files};
use crate::guards::Guards;
use crate::{bash, os, proxy};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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

/// The roots of user data that the platform's sandbox closes before it opens a session's own.
pub fn closed_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    return crate::seatbelt::denied_roots();
    #[cfg(not(target_os = "macos"))]
    Vec::new()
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
/// killed with it `$3` seconds after launch, unless a `docker` command of its own still runs
/// (`JOB`). The log is cut back to `$4` KiB and its name says so: by init, twenty times a
/// second, when `$6` says init does (`bound_logs`), else by a loop here each second; then once
/// more at the end. A file size limit would apply to every file the command writes. Over
/// within `$2` seconds: its log is printed and removed (handed to init), the exit code kept. Still running: the log so far is printed and
/// the job stays in the background, its log ending with its exit code. The
/// last line is always `\x1flh-bg <group> <log>`, log `-` when it is over.
/// `$5`, if any, counts the seconds the user took to answer cards (`proxy::Waits`),
/// which count in neither delay.
/// Bash 3.2 (macOS) and no GNU tool: no `timeout`, `wait -n` nor `mktemp`
/// suffix; the timers are `sleep` subshells that signal the waiting shell.
const BACKGROUND: &str = r#"d=${TMPDIR:-/tmp}/lh-bg-$(id -u)
mkdir -p "$d" || exit 125
cap=$4 waited=${5:-/dev/null}
# Kept once the command is in the background: its share of the quota. Shown of a command that
# returns: that share, never under 4 KiB, so that what `read_log` reads always shows whole.
keep=$((cap * 1024))
lim=$((keep > 4096 ? keep : 4096))
# Past its seconds, the seconds the user took to answer cards meanwhile (`proxy::Waits`), two
# more while one is open: a card that closes then has had them.
delay() {
  trap 'kill $t 2>/dev/null; exit' TERM
  read -r a o <"$waited"; n=$1
  while [ "$n" -gt 0 ]; do
    sleep "$n" & t=$!
    wait $t || return
    read -r b o <"$waited"; b=$((${b:-0} + 2 * ${o:-0})); n=$((b - ${a:-0})); a=$b
  done
}
# Succeeds when it cut something.
trim() { [ $(($(wc -c <"$1" 2>/dev/null || echo 0))) -gt "$2" ] && dd if=/dev/null of="$1" bs=1 seek="$2" 2>/dev/null; }
# The cut once the command ended, said in the 512 bytes the cuts leave (`LOG_END`); how it ended
# is in a file of its own (`$log.status`), which no writer of the log pushes out. Only what
# holds the log to its cap cuts it: two cuts at once could grow it back with zeros. A writer of
# the command's own group that adds more than 512 bytes between this cut and its notice pushes
# the notice past the next cut: accepted.
ending() {
  if [ $(($(wc -c <"$log"))) -gt $keep ]; then trim "$log" $keep; echo "[log cut at $keep bytes]" >>"$log"; fi
}
shown=0
show() {
  if [ $(($(wc -c <"$log"))) -gt $lim ]; then head -c $lim "$log"; echo "[log cut at $lim bytes]"; shown=1; else cat "$log"; fi
}
working() { for m in "$d/$$".docker.*; do [ -e "$m" ] && kill -0 "${m##*.}" 2>/dev/null && return; done; return 1; }
log=
for _ in 1 2 3 4 5; do
  log=$d/$$-$RANDOM$RANDOM-$cap.log
  (umask 077; set -C; : >"$log") 2>/dev/null && break
  log=
done
[ -n "$log" ] || exit 125
group=$( (cut -d' ' -f5 /proc/$$/stat || ps -o pgid= -p $$) 2>/dev/null)
group=${group// /}
[ -n "$group" ] || group=0
if [ -z "$6" ] && [ "$group" != 0 ]; then
  # In a group of its own, as long as the command's has a process: one left writing, a
  # server started with `&`, is held to the cap after the command too. Once the command is in
  # the background (`.bg`), the cap is what the quota keeps, and the end of the command its own.
  # Bash may fail its own `setpgid` there and say so: never in the command's output.
  exec 3>&2 2>/dev/null
  set -m
  (pass() {
     if [ -e "$log.bg" ]; then
       [ -e "$log.done" ] && { ending; rm -f "$log.done"; }
       trim "$log" $((keep + 512)) && later
     else
       for f in "$log" "$log.over"; do [ -e "$f" ] && trim "$f" $((lim + 512)); done
     fi
   }
   # Zombies left out: a container's init that reaps nothing (`sleep`) keeps them for good.
   held() {
     if [ -r /proc/self/stat ]; then
       for p in /proc/[0-9]*/stat; do
         read -r l <"$p" || continue
         set -- ${l##*\) }
         [ "$3" = "$group" ] && [ "$1" != Z ] && return 0
       done 2>/dev/null
       return 1
     fi
     kill -0 -- -"$group" 2>/dev/null
   }
   # The first cut once the command ended, with how it ended: what a server it left writes
   # past that is lost (`later_cut`).
   later() {
     [ -e "$log.done" ] && return
     s1= s2=; { read -r s1; read -r s2; } <"$log.status"
     case $s1 in "" | "[still running]") ;; *) [ -n "$s2" ] || echo "[log cut at $((keep + 512)) bytes]" >>"$log.status" ;; esac
   }
   # Gone at two looks in a row: one scan misses a process started while it runs.
   while held || { sleep 0.05; held; }; do pass; sleep 0.05; done
   pass
   # Its group killed (`kill -- -<pid>`), the command never said how it ended (`STOPPED`): its
   # cut as at an end, then that; unless the task's end took its log (`end_background`).
   s1=; read -r s1 <"$log.status"
   [ "$s1" = "[still running]" ] && [ -e "$log" ] && { ending; echo "[stopped by a signal]" >"$log.stop"; mv -f "$log.stop" "$log.status"; }
   rm -f "$log.over" "$log.bg" "$log.done") </dev/null >/dev/null 2>&1 3>&- &
  set +m
  exec 2>&3 3>&-
fi
(
  (ORCHARNESS_JOB=$d/$$ bash -c "$1" &
   c=$!
   (delay "$3" && { while working; do sleep 2 & t=$!; wait $t; done; : >"$log.late"; kill -KILL "$c"; }) </dev/null >/dev/null 2>&1 &
   w=$!
   wait "$c"; s=$?; kill "$w" 2>/dev/null; exit "$s")
  s=$?
  e="[exit code: $s]"
  # Killed by the watcher above, not only after that long: a card's time is not the command's.
  [ "$s" = 137 ] && [ -e "$log.late" ] && e="[killed after ${3}s: --max-timeout reached]"
  rm -f "$log.late"
  # The cut: by what holds the log, once the command is in the background (`.bg`), before the
  # status says it ended (a cut after both is a later writer's); without either (no group
  # known), here, if nobody waits.
  { [ -n "$6" ] || [ "$group" != 0 ]; } && : >"$log.done"
  # Always said; the wrapper drops it if the command did not go to the background.
  echo "$e" >"$log.end"; mv -f "$log.end" "$log.status"
  [ -n "$6" ] || [ "$group" != 0 ] || kill -0 $$ 2>/dev/null || ending
  case $e in "[killed"*) kill -KILL 0 ;; esac
  exit "$s"
) </dev/null >>"$log" 2>&1 &
job=$!
late=
trap 'late=1' USR1
(delay "$2" && kill -USR1 $$) </dev/null >/dev/null 2>&1 &
timer=$!
wait "$job" 2>/dev/null; s=$?; cut=$late
kill "$timer" 2>/dev/null
if kill -0 "$job" 2>/dev/null; then
  show
  # Only once the output is read: in the background the log is kept shorter. How the command
  # ended may already be said; if not, it still runs.
  (set -C; echo "[still running]" >"$log.status") 2>/dev/null
  : >"$log.bg"
  printf '\n\037lh-bg %s %s %s\n' "$group" "$shown" "$log"; exit 0
fi
# A wait the timer cut short did not collect the status; one that ended first did.
if [ -n "$cut" ] && [ "$s" -gt 128 ]; then wait "$job" 2>/dev/null; r=$?; [ "$r" = 127 ] || s=$r; fi
rm -f "$log.done" "$log.status"
show
# What still writes there is held to the cap by init (`bound`) or by the loop above.
if [ -n "$6" ] || [ "$group" != 0 ]; then mv -f "$log" "$log.over"; else rm -f "$log"; fi
printf '\n\037lh-bg %s %s -\n' "$group" "$shown"
exit "$s""#;

/// Names, for a `docker` command, the marks that tell its wrapper that it still works.
pub const JOB: &str = "ORCHARNESS_JOB";

/// Past a log's cap, room for how its command ended (`BACKGROUND`), whatever the quota left.
const LOG_END: u64 = 512;
/// A log's cap never under it, whatever the quota left: its command and `tail` show it.
const LOG_SHOWN: u64 = 4096;

/// What `read_log` reads of a log: with the status line, within what a command shows.
const LOG_READ: u64 = LOG_SHOWN - 96;

/// The command a backgrounded command's notice gives to read its log: how it ended, or that it
/// still runs (`status_file`), then the log's last bytes.
pub fn read_log(log: &str) -> String {
    let (status, log) = (quote(&status_file(log)), quote(log));
    format!("cat {status}; tail -c {LOG_READ} {log}")
}

/// Beside a background command's log, how the command ended, which no later writer of the log
/// pushes out: `[still running]` (`BACKGROUND`), then `[exit code: <n>]`, the time-limit notice
/// or `STOPPED`, and then `LATER_CUT` if a process it left overflows the log.
pub fn status_file(log: &str) -> String {
    format!("{log}.status")
}

/// What a background command's status says until it ends.
const RUNNING: &str = "[still running]";

/// Its group gone and nothing said: killed with it, as the notice's `kill -- -<pid>` does.
const STOPPED: &str = "[stopped by a signal]";

/// The first cut of a log after its command ended, said in its status: the output a server it
/// left writes past that point is lost. `BACKGROUND`'s `later` says the same.
fn later_cut(at: u64) -> String {
    format!("[log cut at {at} bytes]")
}

/// Run by init: cuts each log of `BACKGROUND` back to the size its name gives, twenty times a
/// second, and goes on once its command is over (`.over`, removed here) while a process the
/// command left, such as a server started with `&`, still writes there.
fn bound_logs(dir: PathBuf) {
    std::thread::spawn(move || {
        let mut held: HashMap<PathBuf, (std::fs::File, u64, u32)> = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        loop {
            std::thread::sleep(Duration::from_millis(50));
            for path in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = path.path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let name = name.strip_suffix(".over").unwrap_or(&name);
                let mut words = name.strip_suffix(".log").unwrap_or_default().split('-');
                let (Some(group), Some(_), Some(cap)) = (words.next(), words.next(), words.next())
                else {
                    continue;
                };
                let (Ok(group), Ok(cap)) = (group.parse(), cap.parse::<u64>()) else {
                    continue;
                };
                if !seen.insert(path.clone()) {
                    continue;
                }
                if let Ok(log) = std::fs::OpenOptions::new().write(true).open(&path) {
                    held.insert(path.clone(), (log, cap * 1024, group));
                }
                if path.extension().is_some_and(|ext| ext == "over") {
                    let _ = std::fs::remove_file(&path);
                    seen.remove(&path);
                }
            }
            held.retain(|path, (log, keep, group)| {
                let alive = tend(path, log, *keep, || os::group_alive(*group));
                if !alive {
                    for end in [".bg", ".done"] {
                        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
                    }
                }
                alive
            });
        }
    });
}

/// One pass over a held log; this thread alone cuts it. Before its command is in the
/// background (`BACKGROUND`'s `.bg`), what it may show (`LOG_SHOWN`); after, what the quota
/// keeps (`keep`), and once the command ended (`.done`), the cut said past it; a cut after that
/// goes to its status (`status_file`), as a group gone without a status does. Whether its
/// group still lives is read first: a command that ends meanwhile has written its `.done`, read
/// now or at the next pass. A writer of the command's own group that adds more than `LOG_END`
/// bytes between the cut and its notice pushes the notice past the next cut: accepted, how the
/// command ended being in its status.
fn tend(path: &Path, log: &std::fs::File, keep: u64, alive: impl FnOnce() -> bool) -> bool {
    let alive = alive();
    let named = |end: &str| PathBuf::from(format!("{}{end}", path.display()));
    let background = named(".bg").exists();
    let limit = match background {
        true => keep,
        false => keep.max(LOG_SHOWN),
    };
    if background && named(".done").exists() {
        ending(path, log, keep);
        let _ = std::fs::remove_file(named(".done"));
    }
    let status = PathBuf::from(status_file(&path.to_string_lossy()));
    if log
        .metadata()
        .is_ok_and(|info| info.len() > limit + LOG_END)
    {
        let _ = log.set_len(limit + LOG_END);
        let said = std::fs::read_to_string(&status).unwrap_or_default();
        let mut lines = said.lines();
        // Ended (said, and its own cut made: `.done` gone), and not said yet.
        let ended = !matches!(lines.next(), None | Some(RUNNING)) && !named(".done").exists();
        if background && ended && lines.next().is_none() {
            let append = std::fs::OpenOptions::new().append(true).open(&status);
            let cut = format!("{}\n", later_cut(limit + LOG_END));
            let _ = append.and_then(|mut file| file.write_all(cut.as_bytes()));
        }
    }
    // Unless the task's end took the log (`end_background`), which takes the status too.
    let running = std::fs::read_to_string(&status).is_ok_and(|said| said.trim_end() == RUNNING);
    if !alive && running && path.exists() {
        ending(path, log, keep);
        let stop = named(".stop");
        let written = std::fs::write(&stop, format!("{STOPPED}\n"));
        let _ = written.and_then(|()| std::fs::rename(&stop, &status));
    }
    alive
}

/// The cut of a log once its command ended or was stopped, said past it (`BACKGROUND`'s
/// `ending`).
fn ending(path: &Path, log: &std::fs::File, keep: u64) {
    if log.metadata().is_ok_and(|info| info.len() > keep) {
        let _ = log.set_len(keep);
        let append = std::fs::OpenOptions::new().append(true).open(path);
        let notice = format!("[log cut at {keep} bytes]\n");
        let _ = append.and_then(|mut file| file.write_all(notice.as_bytes()));
    }
}

/// Single-quoted for bash.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// This binary's own commands in the sandbox, and the variable that asks init for each.
const COMMANDS: [(&str, &str); 4] = [
    ("mcp", crate::mcp::ENABLED),
    ("put", crate::folders::ENABLED),
    ("remember", crate::memory::ENABLED),
    ("docker", crate::docker::ENABLED),
];

const INNER_DIR: &str = "/run/lh";
/// Set in the sandbox's environment when the policy names a loopback host, which is then
/// reached through the proxy and not directly.
const LOOPBACK_BY_PROXY: &str = "ORCHARNESS_LOOPBACK_BY_PROXY";
/// The ports of `Sandbox::loopback`, for init to check that the profile refuses them.
#[cfg(target_os = "macos")]
const TAKEN_PORTS: &str = "ORCHARNESS_TAKEN_PORTS";
/// The session's package caches (`Sandbox::cache`), for init to point npm, pnpm, Bun and pip at.
const CACHE: &str = "ORCHARNESS_CACHE";
/// Exit status of an init that could reach one of them.
const LOOPBACK_LEAK: i32 = 78;
/// Host-side wait for an answer beyond the command timeout (start-up, drain);
/// past it the session is killed and the next call starts a new one.
const EXCHANGE_GRACE: Duration = Duration::from_secs(30);

/// `EXCHANGE_GRACE`, or `ORCHARNESS_BASH_GRACE_S` seconds (tests).
fn exchange_grace() -> Duration {
    let set = std::env::var("ORCHARNESS_BASH_GRACE_S").ok();
    set.and_then(|seconds| seconds.parse().ok())
        .map_or(EXCHANGE_GRACE, Duration::from_secs)
}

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
    /// Gives the session the `remember` command.
    pub notes: bool,
    /// Seatbelt: the TCP ports of other programs, which the session's localhost leaves out
    /// (`taken_ports`); `Err`: it has no localhost, and why.
    pub loopback: Result<Vec<u16>, String>,
    /// A folder of the session that keeps the package managers' caches from one turn to the
    /// next: each turn has a new `$HOME`, and its downloads came again (`--cache`).
    pub cache: Option<PathBuf>,
    /// What the sub-agents did in their copies of the repository (`copies`), read-only.
    pub copies: Option<PathBuf>,
    /// The additional folders of the session (`folders`), read-only, and what they keep from it:
    /// their `.env` files and the sockets of the host's services.
    folders: Vec<PathBuf>,
    folder_guards: Vec<PathBuf>,
    loopback_by_proxy: bool,
    /// Gives the session the `docker` command, for the host's Docker.
    pub docker: bool,
    backend: Backend,
    workdir: PathBuf,
    skills_dir: PathBuf,
    /// The `.env` files and Git metadata of the project kept from the run, found once: what
    /// the run makes stays its own when a session restarts.
    pub guards: Guards,
    /// The Git repository of a linked worktree (`guards::linked_repository`), read-only.
    repository: Option<PathBuf>,
    socket: PathBuf,
    credential: String,
    names: Vec<String>,
    /// `None` backend: environment added to bash (proxy and tokens).
    env: Vec<(String, String)>,
    /// Host sockets under the mounts, hidden in the sandbox.
    sockets: Vec<PathBuf>,
    session: Option<Session>,
    /// `None` backend: background processes of the run, killed on drop.
    groups: bash::Groups,
    /// `--stop-file`: once it exists, a running bwrap command is killed (the Stop).
    pub stop_file: Option<PathBuf>,
    /// A sub-agent's sandbox: set once the run is over, with the same effect.
    pub closing: Option<Arc<AtomicBool>>,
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
/// `by_proxy`: even localhost goes through the proxy, the policy names it.
fn extra_env(
    port: u16,
    credential: &str,
    names: &[String],
    by_proxy: bool,
) -> Vec<(String, String)> {
    let url = format!("http://{}:{credential}@127.0.0.1:{port}", proxy::USER);
    let mut env: Vec<(String, String)> = ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]
        .iter()
        .map(|k| (k.to_string(), url.clone()))
        .collect();
    if !by_proxy {
        let own = "localhost,127.0.0.1,::1";
        env.extend(["no_proxy", "NO_PROXY"].map(|k| (k.into(), own.into())));
    }
    // npm checks for a newer npm in each new home, which is each turn's, and says so in five lines.
    env.push(("NPM_CONFIG_UPDATE_NOTIFIER".into(), "false".into()));
    if let Some(cache) = std::env::var_os(CACHE).map(PathBuf::from) {
        for (name, folder) in [
            ("XDG_CACHE_HOME", ""),
            ("npm_config_cache", "npm"),
            ("BUN_INSTALL_CACHE_DIR", "bun"),
            ("PIP_CACHE_DIR", "pip"),
        ] {
            env.push((
                name.into(),
                cache.join(folder).to_string_lossy().into_owned(),
            ));
        }
    }
    env.extend(names.iter().map(|n| (n.clone(), proxy::token(n))));
    env
}

/// Whether Node must be told to follow the proxy variables, for its own `fetch`: from
/// version 24, since the ones before warn about it at every start.
fn node_follows_proxy(env: &[(String, String)]) -> bool {
    let mut node = Command::new("node");
    node.arg("--version").stdin(Stdio::null());
    node.envs(env.iter().map(|(k, v)| (k, v)));
    let version = node.output().map(|out| out.stdout).unwrap_or_default();
    let version = String::from_utf8_lossy(&version);
    let major = version.trim_start_matches('v').split('.').next();
    major.is_some_and(|major| major.parse::<u32>().is_ok_and(|major| major >= 24))
}

/// The TCP ports this machine listens on: the user's own services, which a session must not
/// reach. Only Seatbelt needs them, bwrap's sessions have a loopback of their own.
pub fn taken_ports() -> Result<Vec<u16>, String> {
    #[cfg(target_os = "macos")]
    return crate::seatbelt::listening();
    #[cfg(not(target_os = "macos"))]
    Ok(Vec::new())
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

/// Puts `scripts` (name, body) first in the PATH of `env`: in a folder of the sandbox's own
/// temporary folder, which only init writes.
fn install(scripts: &[(&str, String)], env: &mut Vec<(String, String)>) -> std::io::Result<()> {
    if scripts.is_empty() {
        return Ok(());
    }
    let bin = std::env::temp_dir().join(".orcharness-bin");
    std::fs::create_dir_all(&bin)?;
    for (name, body) in scripts {
        let script = bin.join(name);
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n"))?;
        os::set_executable(&script)?;
    }
    let path = env
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, path)| path.clone());
    let path = path
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    env.retain(|(key, _)| key != "PATH");
    env.push(("PATH".into(), format!("{}:{path}", bin.display())));
    Ok(())
}

/// The script of one of this binary's own commands, `exe` quoted. That of `docker` marks it as
/// working (`JOB`) before all the rest, under the pid it then leaves to the binary: on a busy
/// machine, this one may take seconds to start, and the time limit would fall in them.
fn own_command(exe: &str, name: &str) -> String {
    let run = format!("exec {exe} {name} \"$@\"");
    match name {
        "docker" => {
            format!("[ -z \"${JOB}\" ] || {{ echo >\"${JOB}.docker.$$\"; }} 2>/dev/null\n{run}")
        }
        _ => run,
    }
}

/// `5432,3000`, as `--taken-ports` and `TAKEN_PORTS` carry them.
pub fn ports(list: &str) -> Result<Vec<u16>, String> {
    list.split(',')
        .filter(|port| !port.is_empty())
        .map(|port| port.parse().map_err(|_| format!("not a port: {port}")))
        .collect()
}

pub fn port_list(ports: &[u16]) -> String {
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    ports.join(",")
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
    #[cfg(target_os = "macos")]
    if let Ok(taken) = std::env::var(TAKEN_PORTS)
        && let Some(port) = crate::seatbelt::leak(&ports(&taken)?)
    {
        eprintln!("sandbox-init: port {port} of this Mac is not refused");
        std::process::exit(LOOPBACK_LEAK);
    }
    let by_proxy = std::env::var_os(LOOPBACK_BY_PROXY).is_some();
    let mut env = extra_env(port, credential, names, by_proxy);
    // This binary's own commands first in the PATH, and two scripts under Seatbelt.
    let exe = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let exe = quote(&exe.to_string_lossy());
    #[cfg(target_os = "macos")]
    let platform = {
        crate::seatbelt::command_env(&mut env)?;
        let path = env.iter().find(|(key, _)| key == "PATH");
        crate::seatbelt::commands(path.map_or("", |(_, path)| path))
    };
    #[cfg(not(target_os = "macos"))]
    let platform = Vec::new();
    let enabled = COMMANDS
        .iter()
        .filter(|(_, v)| std::env::var_os(v).is_some());
    let own: Vec<_> = enabled
        .map(|(name, _)| (*name, own_command(&exe, name)))
        .chain(platform)
        .collect();
    install(&own, &mut env).map_err(|e| format!("own commands: {e}"))?;
    bound_logs(std::env::temp_dir().join(format!("lh-bg-{}", os::user_id())));
    if node_follows_proxy(&env) {
        env.push(("NODE_USE_ENV_PROXY".into(), "1".into()));
    }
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
        policy: &proxy::Policy,
        created: Option<&Path>,
    ) -> std::io::Result<Self> {
        let names: Vec<String> = policy.secrets.iter().map(|s| s.name.clone()).collect();
        let loopback_by_proxy = policy.names_loopback();
        let mut relay = None;
        let mut private = None;
        let env = match backend {
            Backend::None => extra_env(
                start_relay(socket.to_path_buf())?,
                credential,
                &names,
                loopback_by_proxy,
            ),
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
        } else if backend == Backend::Seatbelt {
            // One that an earlier turn left behind, held by nobody, is the session's to use again.
            find_sockets(workdir, &mut sockets);
            sockets.retain(|socket| !os::abandoned_socket(socket));
        }
        Ok(Sandbox {
            read_only: false,
            mcp: false,
            notes: false,
            loopback: Err("the ports in use were not read".into()),
            cache: None,
            copies: None,
            folders: Vec::new(),
            folder_guards: Vec::new(),
            loopback_by_proxy,
            docker: false,
            guards: match backend.isolated() {
                true => Guards::open(workdir, created),
                false => Guards::default(),
            },
            repository: backend
                .isolated()
                .then(|| crate::guards::linked_repository(workdir))
                .flatten(),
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
            closing: None,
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

    /// Lets the session read `folders`, less the user's keys and the host's sockets there.
    pub fn open_folders(&mut self, folders: &[PathBuf]) {
        self.folders = folders.to_vec();
        for folder in folders {
            self.folder_guards.extend(crate::guards::keys(folder));
            find_sockets(folder, &mut self.folder_guards);
        }
    }

    /// The same sandbox with a session and jobs of its own, for a sub-agent (native backends).
    pub fn sibling(&self) -> Self {
        Sandbox {
            read_only: self.read_only,
            mcp: self.mcp,
            notes: self.notes,
            loopback: self.loopback.clone(),
            cache: self.cache.clone(),
            copies: self.copies.clone(),
            folders: self.folders.clone(),
            folder_guards: self.folder_guards.clone(),
            loopback_by_proxy: self.loopback_by_proxy,
            docker: self.docker,
            guards: self.guards.shared(),
            repository: self.repository.clone(),
            backend: self.backend.clone(),
            workdir: self.workdir.clone(),
            skills_dir: self.skills_dir.clone(),
            socket: self.socket.clone(),
            credential: self.credential.clone(),
            names: self.names.clone(),
            env: self.env.clone(),
            sockets: self.sockets.clone(),
            session: None,
            groups: bash::Groups::default(),
            stop_file: self.stop_file.clone(),
            closing: self.closing.clone(),
            outputs: self.outputs.clone(),
            docker_outputs: None,
            context_file: self.context_file.clone(),
            jobs: Vec::new(),
            logs: Vec::new(),
            relay: self.relay,
            private: self.private.clone(),
            last_group: None,
        }
    }

    /// The same rules on another folder than the run's: a copy of its repository (`copies`), which
    /// is then all that the commands write. `credential`: the proxy's for it, which gives no
    /// Docker (`proxy::Approvals::apart`): that would write in the run's folder.
    pub fn move_to(&mut self, workdir: &Path, skills_dir: &Path, credential: String) {
        self.sockets
            .retain(|socket| !socket.starts_with(&self.workdir));
        self.guards = Guards::open(workdir, None);
        self.repository = crate::guards::linked_repository(workdir);
        (self.workdir, self.skills_dir) = (workdir.into(), skills_dir.into());
        (self.credential, self.docker) = (credential, false);
        self.session = None;
    }

    /// Ends all that it runs, before what it wrote is read.
    pub fn quit(&mut self) {
        self.end_background(true);
        self.session = None;
    }

    /// Closes a port that the run itself listens on since: the next command gets a new session.
    pub fn close_port(&mut self, port: u16) {
        if let (Backend::Seatbelt, Ok(taken)) = (&self.backend, &mut self.loopback) {
            taken.push(port);
            self.session = None;
        }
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
        let waited = self.waited(self.backend == Backend::Bwrap);
        // `exec`: the wrapper's pid is its process group's, which names its log for init.
        let line = format!(
            "exec bash -c {} lh {} {after} {max} {cap_kib} {} {}",
            quote(BACKGROUND),
            quote(command),
            quote(&waited.unwrap_or_default().to_string_lossy()),
            if self.backend.isolated() {
                "bound"
            } else {
                "''"
            }
        );
        let mut out = self.exec(&line, Duration::from_secs(after + 5))?;
        let Some(at) = out.text.rfind("\n\x1flh-bg ") else {
            return Ok((out, None));
        };
        let marker = out.text.split_off(at);
        let mut words = marker[8..].trim_end().splitn(3, ' ');
        let (group, cut, log) = (words.next(), words.next(), words.next());
        let (group, log) = (group.unwrap_or("0"), log.unwrap_or("-"));
        out.cut = cut == Some("1");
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

    /// The file that counts the user's answers (`proxy::Waits`), beside the kept outputs, which
    /// commands read and cannot write; `inside`: its path in a bwrap session.
    fn waited(&self, inside: bool) -> Option<PathBuf> {
        let outputs = self.outputs.as_deref()?;
        Some(if inside {
            Path::new(INNER_DIR).join("outputs").join(proxy::WAITED)
        } else {
            outputs.join(proxy::WAITED)
        })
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
                let status = format!("{log}.status");
                script.push_str(&format!(" rm -f -- {} {};", quote(&log), quote(&status)));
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
            let inside = Path::new(&log)
                .parent()
                .and_then(|dir| dir.canonicalize().ok())
                .is_some_and(|dir| tmp.as_ref().is_some_and(|tmp| dir.starts_with(tmp)));
            for file in [log.clone(), format!("{log}.status")] {
                let file = Path::new(&file);
                if remove_logs && inside && file.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    let _ = std::fs::remove_file(file);
                }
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

    /// What tells init which commands of this binary to install.
    fn commands(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        let given = [self.mcp, !self.folders.is_empty(), self.notes, self.docker];
        let enabled = COMMANDS.iter().zip(given).filter(|(_, given)| *given);
        enabled.map(|((_, variable), _)| (*variable, "1"))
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
        if let Some(repository) = &self.repository {
            cmd.arg("--ro-bind-try").args([repository, repository]);
        }
        for folder in &self.folders {
            cmd.arg("--ro-bind-try").args([folder, folder]);
        }
        for held in self
            .folder_guards
            .iter()
            .filter(|p| crate::guards::exists(p))
        {
            cmd.args(["--ro-bind", "/dev/null"]).arg(held);
        }
        if let Some(cache) = &self.cache {
            cmd.arg("--bind").args([cache, cache]);
        }
        if let Some(copies) = &self.copies {
            cmd.arg("--ro-bind-try").args([copies, copies]);
        }
        // bwrap would create the mount point of one that is gone.
        for (path, secret) in self
            .guards
            .list
            .iter()
            .filter(|(path, _)| crate::guards::exists(path))
        {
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
            .envs(self.waited(true).map(|file| (bash::WAITED, file)))
            .envs(self.cache.as_ref().map(|cache| (CACHE, cache)))
            .envs(self.loopback_by_proxy.then_some((LOOPBACK_BY_PROXY, "1")))
            .envs(self.commands())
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
        let mut guards = self.guards.list.clone();
        let held = self.sockets.iter().chain(&self.folder_guards);
        guards.extend(held.map(|path| (path.clone(), true)));
        let relay = self.relay.expect("Seatbelt relay");
        // A program that had the relay's port when the list was read has left it since.
        let taken = self.loopback.as_ref().ok().filter(|_| !self.read_only);
        let taken = taken.map(|taken| {
            let others = taken.iter().copied().filter(|&port| port != relay);
            others.collect::<Vec<u16>>()
        });
        let mut cmd = crate::seatbelt::session(&crate::seatbelt::Grants {
            workdir: &self.workdir,
            skills: &self.skills_dir,
            read_only: self.read_only,
            tmp: &tmp,
            home: &home,
            cache: self.cache.as_deref(),
            copies: self.copies.as_deref(),
            folders: &self.folders,
            outputs: self.outputs.as_deref(),
            exe: &exe,
            port: relay,
            loopback: taken.as_deref(),
            guards: &guards,
            repository: self.repository.as_deref(),
        })
        .map_err(std::io::Error::other)?;
        cmd.arg("sandbox-init")
            .arg(format!("127.0.0.1:{relay}"))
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
            .envs(taken.map(|taken| (TAKEN_PORTS, port_list(&taken))))
            .envs(self.waited(false).map(|file| (bash::WAITED, file)))
            .envs(self.cache.as_ref().map(|cache| (CACHE, cache)))
            .envs(self.loopback_by_proxy.then_some((LOOPBACK_BY_PROXY, "1")))
            .envs(self.commands())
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
        let counter = self.waited(false);
        let before = bash::waited(counter.as_deref());
        let s = self.session.as_mut().expect("session");
        // Kill a session that does not answer in time: its pipes close and
        // the write or read below returns.
        let grace = timeout + exchange_grace();
        let (done, wait) = mpsc::channel::<()>();
        let child = Arc::clone(&s.child);
        let groups = s.groups;
        let (stop_file, closing) = (self.stop_file.clone(), self.closing.clone());
        let started = Instant::now();
        // Some(true): out of time; Some(false): stopped by the stop file. Both kill the session.
        let watchdog = std::thread::spawn(move || {
            let mut limit = grace;
            let why = loop {
                match wait.recv_timeout(Duration::from_millis(20)) {
                    // The user's answers to cards are not the command's time: the deadline
                    // moves by what they took before it is called a timeout.
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if started.elapsed() >= limit && {
                            limit = grace + bash::waited(counter.as_deref()).saturating_sub(before);
                            started.elapsed() >= limit
                        } =>
                    {
                        break Some(true);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if stop_file.as_ref().is_some_and(|f| f.exists())
                            || closing.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) =>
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
                cut: false,
            });
        }
        if why == Some(true) {
            self.session = None;
            let msg = format!(
                "the sandbox did not answer within {} s: session restarted",
                grace.as_secs()
            );
            return Err(std::io::Error::other(msg));
        }
        if !matches!(read, Ok(n) if n > 0) {
            end(&s.child, s.groups);
            let ended = s.child.lock().unwrap().wait().ok();
            self.session = None;
            if ended.and_then(|status| status.code()) == Some(LOOPBACK_LEAK) {
                // Init gave up before it read any command: a session without localhost runs it.
                self.loopback =
                    Err("this macOS lets the sandbox reach the user's own services".into());
                return self.exec(command, timeout);
            }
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
            cut: false,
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

    /// `docker` is not cut by the time limit from its first instant, however long this binary
    /// takes to start: on a busy machine that is seconds, and the limit may fall in them.
    #[test]
    fn a_docker_command_still_starting_at_the_time_limit_is_not_cut() {
        let dir = tempfile::tempdir().unwrap();
        let slow = dir.path().join("slow");
        // It does not mark itself: only the script before it does.
        let text = "#!/bin/sh\necho >\"$0.$1\"\nsleep 9\necho \"$1 ran\"\n";
        std::fs::write(&slow, text).unwrap();
        crate::os::set_executable(&slow).unwrap();
        for (name, ends) in [("docker", "docker ran\n"), ("mcp", "")] {
            let script = dir.path().join(name);
            let body = own_command(&quote(&slow.to_string_lossy()), name);
            std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
            crate::os::set_executable(&script).unwrap();
            let out = dir.path().join(format!("{name}.txt"));
            let command = format!("{} >{}", script.display(), out.display());
            let mut sb = host();
            sb.outputs = Some(dir.path().to_path_buf());
            // The limit's clock does not run while a card is open: until the program starts,
            // whatever the machine does meanwhile.
            let waits = proxy::Waits::new(dir.path().join(proxy::WAITED));
            let began = dir.path().join(format!("slow.{name}"));
            let deadline = Instant::now() + Duration::from_secs(60);
            let group = std::thread::scope(|scope| {
                let card = waits.open();
                let running = scope.spawn(|| sb.exec_background(&command, 1, 2, 64).unwrap());
                while !began.exists() {
                    assert!(Instant::now() < deadline, "{name} never started");
                    waits.count();
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(card);
                let (_, job) = running.join().unwrap();
                job.expect("in the background").0
            });
            while alive(group) {
                assert!(Instant::now() < deadline, "{name} never ended");
                std::thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(std::fs::read_to_string(&out).unwrap(), ends, "{name}");
        }
    }

    fn host() -> Sandbox {
        let tmp = std::env::temp_dir();
        Sandbox::new(
            Backend::None,
            &tmp,
            &tmp,
            &tmp.join("none.sock"),
            "c",
            &Default::default(),
            None,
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
        let status = std::fs::read_to_string(format!("{log}.status")).unwrap();
        assert_eq!(status, "[killed after 2s: --max-timeout reached]\n");
    }

    #[test]
    fn the_cap_of_the_log_is_not_one_for_the_files_a_command_writes() {
        let mut sb = host();
        let file = std::env::temp_dir().join(format!("lh-large-{}", std::process::id()));
        let large = quote(&file.to_string_lossy());
        let cmd = format!("head -c 5000 /dev/zero > {large}; echo rc=$?; wc -c < {large}");
        let (out, _) = sb.exec_background(&cmd, 5, 10, 1).unwrap();
        std::fs::remove_file(&file).unwrap();
        let words: Vec<_> = out.text.split_whitespace().collect();
        assert_eq!(words, ["rc=0", "5000"], "{}", out.text);
        // What watched the log is gone with the command.
        assert!(!alive(sb.jobs[0]), "a process outlived its command");
    }

    #[test]
    fn a_background_log_is_cut_back_while_the_command_runs() {
        let mut sb = host();
        let cmd = "head -c 9000 /dev/zero | tr '\\0' x; sleep 4; echo last";
        let (_, job) = sb.exec_background(cmd, 1, 10, 1).unwrap();
        let (_, log) = job.unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        // In the background: what the quota keeps, and the room past it for its end.
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 1024 + LOG_END);
        std::thread::sleep(Duration::from_secs(3));
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.ends_with("x[log cut at 1024 bytes]\n"), "{text}");
        let status = std::fs::read_to_string(format!("{log}.status")).unwrap();
        assert_eq!(status, "[exit code: 0]\n");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), text);
    }

    /// Without init (`none`, the bench's Docker), what a finished command left writing to its
    /// log is held to the cap as often, until it ends; the log goes with it.
    #[test]
    fn a_process_left_writing_keeps_its_log_bounded_and_the_log_goes_with_it() {
        let mut sb = host();
        // Printable: a shell variable holds no NUL.
        let writer = "s=$(head -c 100000 /dev/zero | tr '\\0' x); \
            while :; do printf %s \"$s\"; sleep 0.02; done";
        let cmd = format!("({writer}) & echo started");
        let (out, job) = sb.exec_background(&cmd, 5, 30, 1).unwrap();
        assert!(
            job.is_none() && out.text.starts_with("started"),
            "{}",
            out.text
        );
        let group = *sb.jobs.last().unwrap();
        let dir = std::env::temp_dir().join(format!("lh-bg-{}", os::user_id()));
        let held = || {
            let mut entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
            entries.find_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                (name.starts_with(&format!("{group}-")) && name.ends_with(".over"))
                    .then(|| entry.path())
            })
        };
        let log = held().expect("the log of the finished command");
        let mut top = 0;
        for _ in 0..30 {
            top = top.max(std::fs::metadata(&log).map_or(0, |info| info.len()));
            std::thread::sleep(Duration::from_millis(50));
        }
        // It writes, past the cap, and stays bounded: unbounded, about 5 MB a second.
        assert!(top > 1024 && top < 1 << 20, "{top}");
        os::kill_group(group);
        let gone = Instant::now() + Duration::from_secs(2);
        while held().is_some() && Instant::now() < gone {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(held().is_none(), "the log outlived what wrote there");
    }

    #[test]
    fn the_time_the_user_takes_to_answer_is_not_the_commands() {
        let mut sb = host();
        let dir = std::env::temp_dir().join(format!("lh-waited-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        sb.outputs = Some(dir.clone());
        let waits = proxy::Waits::new(dir.join(proxy::WAITED));
        // An earlier command's card, then one that is open for the first 3 s of this one.
        let answer = |waits: &proxy::Waits, seconds| {
            let asked = Instant::now();
            let _card = waits.open();
            while asked.elapsed() < Duration::from_secs(seconds) {
                std::thread::sleep(Duration::from_millis(200));
                waits.count();
            }
        };
        answer(&waits, 1);
        let user = std::thread::spawn(move || answer(&waits, 3));
        // Past both delays, less those 3 s.
        let (out, job) = sb
            .exec_background("sleep 3.5; echo done", 1, 2, 1024)
            .unwrap();
        user.join().unwrap();
        assert_eq!(
            (out.text.as_str(), out.exit_code, job),
            ("done\n", Some(0), None)
        );
        // Without a card, the delays are what they were.
        let (_, job) = sb.exec_background("sleep 9", 1, 2, 1024).unwrap();
        std::thread::sleep(Duration::from_millis(1600));
        assert!(!alive(job.unwrap().0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn localhost_is_reached_directly_unless_the_policy_names_it() {
        let direct = |by_proxy| {
            let env = extra_env(1, "c", &[], by_proxy);
            env.iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("no_proxy"))
                .count()
        };
        assert_eq!((direct(false), direct(true)), (2, 0));
        let names = |policy: proxy::Policy| policy.names_loopback();
        assert!(!names(proxy::Policy {
            allow_hosts: vec!["pypi.org".into()],
            ..Default::default()
        }));
        for host in ["localhost", "127.0.0.1", "::1"] {
            assert!(names(proxy::Policy {
                allow_hosts: vec![host.into()],
                ..Default::default()
            }));
            let secret = proxy::Secret {
                name: "K".into(),
                value: "v".into(),
                hosts: vec!["a.b".into(), host.into()],
            };
            assert!(names(proxy::Policy {
                secrets: vec![secret],
                ..Default::default()
            }));
        }
    }

    #[test]
    fn a_log_is_cut_at_its_quota() {
        let mut sb = host();
        let cmd = "head -c 9000 /dev/zero | tr '\\0' x; echo; echo after";
        let (out, _) = sb.exec_background(cmd, 5, 10, 1).unwrap();
        let expected = format!("{}[log cut at 4096 bytes]\n", "x".repeat(4096));
        assert_eq!(out.text, expected);
    }

    /// A command that ends and leaves its group between two looks: its log is still cut and
    /// says so, the group's life being read before the `.done`.
    #[test]
    fn a_command_that_ends_during_a_pass_still_gets_its_end() {
        let dir = std::env::temp_dir().join(format!("lh-tend-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("1-2-1.log");
        std::fs::write(&path, "x".repeat(1500)).unwrap();
        std::fs::write(dir.join("1-2-1.log.bg"), "").unwrap();
        let log = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let ends = || {
            std::fs::write(dir.join("1-2-1.log.done"), "").unwrap();
            false
        };
        assert!(!tend(&path, &log, 1024, ends));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!("{}[log cut at 1024 bytes]\n", "x".repeat(1024))
        );
        // Not handed to the background (no `.bg`): the wrapper shows it, nothing is cut.
        let shown = dir.join("1-3-0.log");
        std::fs::write(&shown, "x".repeat(1500)).unwrap();
        std::fs::write(dir.join("1-3-0.log.done"), "").unwrap();
        let log = std::fs::OpenOptions::new()
            .write(true)
            .open(&shown)
            .unwrap();
        assert!(tend(&shown, &log, 0, || true));
        assert_eq!(std::fs::read_to_string(&shown).unwrap().len(), 1500);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A command that ends while the wrapper hands it to the background, its output being
    /// read: its end is still written, by what holds the log.
    #[test]
    fn a_command_that_ends_during_the_handoff_still_says_how() {
        let mut sb = host();
        let cmd =
            "until ls \"$ORCHARNESS_JOB\"-*.log.bg >/dev/null 2>&1; do sleep 0.01; done; exit 7";
        let (_, job) = sb.exec_background(cmd, 1, 10, 1).unwrap();
        let (_, log) = job.unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        let read = || std::fs::read_to_string(format!("{log}.status")).unwrap_or_default();
        while read() != "[exit code: 7]\n" && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(read(), "[exit code: 7]\n");
    }

    /// A server the command left overflows the log after the command ended: the first cut is
    /// said with how the command ended, once.
    #[test]
    fn a_later_cut_of_a_server_s_log_is_said_in_the_status() {
        let mut sb = host();
        let cmd = "(sleep 2; head -c 9000 /dev/zero | tr '\\0' x; sleep 0.3; \
            head -c 9000 /dev/zero | tr '\\0' y; sleep 1) & sleep 1.3; exit 7";
        let (_, job) = sb.exec_background(cmd, 1, 10, 1).unwrap();
        let (_, log) = job.unwrap();
        std::thread::sleep(Duration::from_millis(3000));
        let status = std::fs::read_to_string(status_file(&log)).unwrap();
        assert_eq!(status, "[exit code: 7]\n[log cut at 1536 bytes]\n");
    }

    /// Init's side: a later cut is said once, after a status that is not `[still running]`,
    /// and a group gone with that placeholder left reads stopped; a status said stays.
    #[test]
    fn init_says_a_later_cut_and_a_stop_in_the_status() {
        let dir = std::env::temp_dir().join(format!("lh-tend-status-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("1-4-1.log");
        let status = dir.join("1-4-1.log.status");
        std::fs::write(dir.join("1-4-1.log.bg"), "").unwrap();
        let log = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap_or_else(|_| {
                std::fs::write(&path, "").unwrap();
                std::fs::OpenOptions::new().write(true).open(&path).unwrap()
            });
        let overflow = || std::fs::write(&path, "x".repeat(2000)).unwrap();
        // Running: cut, nothing said.
        std::fs::write(&status, "[still running]\n").unwrap();
        overflow();
        assert!(tend(&path, &log, 1024, || true));
        assert_eq!(
            std::fs::read_to_string(&status).unwrap(),
            "[still running]\n"
        );
        // Ended, its own cut still to make (`.done`): that cut is the log's, not a later one.
        std::fs::write(&status, "[exit code: 0]\n").unwrap();
        std::fs::write(dir.join("1-4-1.log.done"), "").unwrap();
        overflow();
        assert!(tend(&path, &log, 1024, || true));
        assert_eq!(
            std::fs::read_to_string(&status).unwrap(),
            "[exit code: 0]\n"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("x[log cut at 1024 bytes]\n"), "{text}");
        // Then the first cut is said, the next ones not again.
        for _ in 0..2 {
            overflow();
            assert!(tend(&path, &log, 1024, || true));
        }
        let said = "[exit code: 0]\n[log cut at 1536 bytes]\n";
        assert_eq!(std::fs::read_to_string(&status).unwrap(), said);
        // The group gone: a status said stays, the placeholder reads stopped.
        assert!(!tend(&path, &log, 1024, || false));
        assert_eq!(std::fs::read_to_string(&status).unwrap(), said);
        // Stopped after it overflowed: cut and said as at an end.
        std::fs::write(&status, "[still running]\n").unwrap();
        overflow();
        assert!(!tend(&path, &log, 1024, || false));
        let stopped = std::fs::read_to_string(&status).unwrap();
        assert_eq!(stopped, "[stopped by a signal]\n");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!("{}[log cut at 1024 bytes]\n", "x".repeat(1024))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A command that overflowed its log, then stopped as its notice says: its read says it was
    /// stopped and that its log was cut.
    #[test]
    fn a_command_stopped_after_it_overflowed_says_its_log_was_cut() {
        let mut sb = host();
        let cmd = "head -c 9000 /dev/zero | tr '\\0' x; sleep 30";
        let (_, job) = sb.exec_background(cmd, 1, 60, 1).unwrap();
        let (group, log) = job.unwrap();
        std::thread::sleep(Duration::from_millis(300));
        sb.exec_background(&format!("kill -- -{group}"), 5, 60, 1)
            .unwrap();
        let expected = format!(
            "[stopped by a signal]\n{}[log cut at 1024 bytes]\n",
            "x".repeat(1024)
        );
        let end = Instant::now() + Duration::from_secs(3);
        let mut read = sb
            .exec_background(&read_log(&log), 5, 60, 1)
            .unwrap()
            .0
            .text;
        while read != expected && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
            read = sb
                .exec_background(&read_log(&log), 5, 60, 1)
                .unwrap()
                .0
                .text;
        }
        assert_eq!(read, expected);
    }

    /// What a command printed before it goes to the background is shown whole: the log is kept
    /// shorter only once it was read. The command empties its log as soon as it may.
    #[test]
    fn the_output_is_read_before_the_log_is_kept_shorter() {
        let mut sb = host();
        let cmd = "head -c 3000 /dev/zero | tr '\\0' x; \
            until set -- \"$ORCHARNESS_JOB\"-*.log.bg; [ -e \"$1\" ]; do :; done; \
            : >\"${1%.bg}\"; sleep 1";
        let (out, job) = sb.exec_background(cmd, 1, 10, 0).unwrap();
        assert!(job.is_some());
        assert_eq!(out.text, "x".repeat(3000));
        assert!(!out.cut);
    }

    #[test]
    fn the_log_s_read_quotes_its_files() {
        let read = read_log("/tmp/owner's files/1-2-1.log");
        let (status, log) = (
            r"'/tmp/owner'\''s files/1-2-1.log.status'",
            r"'/tmp/owner'\''s files/1-2-1.log'",
        );
        assert_eq!(read, format!("cat {status}; tail -c 4000 {log}"));
    }

    /// With no quota left, a background command keeps no output; what its notice gives to read
    /// shows how it ended.
    #[test]
    fn with_no_quota_left_the_log_s_read_shows_how_a_command_ended() {
        let mut sb = host();
        let cmd = "head -c 9000 /dev/zero | tr '\\0' x; sleep 1.5; exit 5";
        let (_, job) = sb.exec_background(cmd, 1, 10, 0).unwrap();
        let (_, log) = job.unwrap();
        std::thread::sleep(Duration::from_millis(2000));
        let (out, _) = sb.exec_background(&read_log(&log), 5, 10, 0).unwrap();
        assert_eq!(out.text, "[exit code: 5]\n[log cut at 0 bytes]\n");
        assert!(!out.cut);
    }

    /// A server the command started goes on writing after its shell ended: how the shell ended
    /// is still what the log's read shows first.
    #[test]
    fn a_server_s_later_output_never_hides_how_its_command_ended() {
        let mut sb = host();
        let cmd = "(sleep 2; head -c 8192 /dev/zero | tr '\\0' x; sleep 1) & sleep 1.3; exit 7";
        let (out, job) = sb.exec_background(cmd, 1, 10, 1).unwrap();
        let (_, log) = job.unwrap();
        assert!(out.text.is_empty(), "{}", out.text);
        std::thread::sleep(Duration::from_millis(2500));
        let (out, _) = sb.exec_background(&read_log(&log), 5, 10, 1).unwrap();
        assert!(out.text.starts_with("[exit code: 7]\n"), "{}", out.text);
        assert!(out.text.ends_with('x') && !out.cut, "{}", out.text);
    }

    /// A command that really exits with 137 after the user took longer than its limit to answer
    /// a card was not killed by the limit: its output and status come back.
    #[test]
    fn a_status_of_137_after_a_card_is_the_command_s_own() {
        let mut sb = host();
        let dir = std::env::temp_dir().join(format!("lh-137-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        sb.outputs = Some(dir.clone());
        let waits = proxy::Waits::new(dir.join(proxy::WAITED));
        let user = std::thread::spawn(move || {
            let _card = waits.open();
            for _ in 0..15 {
                std::thread::sleep(Duration::from_millis(200));
                waits.count();
            }
        });
        let (out, job) = sb
            .exec_background("echo before; sleep 2; exit 137", 5, 1, 1024)
            .unwrap();
        user.join().unwrap();
        let shown = (out.text.as_str(), out.exit_code, job);
        assert_eq!(shown, ("before\n", Some(137), None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The quota spent (a cap of 0 KiB) still leaves a background command its end.
    #[test]
    fn a_log_without_quota_left_still_says_how_its_command_ended() {
        let mut sb = host();
        let cmd = "echo output; sleep 2; exit 3";
        let (out, job) = sb.exec_background(cmd, 1, 10, 0).unwrap();
        // Shown when it goes to the background; kept: its end only.
        assert_eq!(out.text, "output\n");
        let (_, log) = job.unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text, "[log cut at 0 bytes]\n");
        let status = std::fs::read_to_string(format!("{log}.status")).unwrap();
        assert_eq!(status, "[exit code: 3]\n");
        // A command that ends in time shows its output too.
        let (out, _) = sb.exec_background("echo shown", 5, 10, 0).unwrap();
        assert_eq!(out.text, "shown\n");
    }
}
