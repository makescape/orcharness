//! Starting the kernel process: script, sandbox command, environment, fd 3/4 channel.

use crate::cell_commands::CellCommands;
use crate::limits::Setup;
use crate::network::Access;
use crate::python::{kernel_path, python_prefix, system_path};
use crate::{python_env, Event, Kernel, KernelConfig, KernelError, KERNEL_SOURCE};
use orcharness_kernel_frames::{self as protocol, FromKernel, ToKernel};
use orcharness_kernel_sandbox::{self as sandbox, SandboxError, SandboxProfile};
use std::ffi::{OsStr, OsString};
use std::io::{PipeReader, PipeWriter, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

const STDERR_TAIL: usize = 16 * 1024;
/// A full queue applies backpressure to the kernel's frame pipe.
const FRAME_QUEUE_LIMIT: usize = 8;

pub(super) struct Events {
    received: mpsc::Receiver<Event>,
    slots: mpsc::SyncSender<()>,
}

impl Events {
    pub(super) fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Event, mpsc::RecvTimeoutError> {
        let event = self.received.recv_timeout(timeout);
        if matches!(event, Ok(Event::Frame(_))) {
            let _ = self.slots.try_send(());
        }
        event
    }
}

/// The watcher sends limit notifications even when the protocol reader is
/// waiting for the host to free a slot.
fn event_channel() -> (mpsc::Sender<Event>, Events, mpsc::Receiver<()>) {
    let (sender, received) = mpsc::channel();
    let (slots, reader_slots) = mpsc::sync_channel(FRAME_QUEUE_LIMIT);
    for _ in 0..FRAME_QUEUE_LIMIT {
        slots.try_send(()).expect("a new frame slot");
    }
    (sender, Events { received, slots }, reader_slots)
}

fn install_script(runtime_dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(runtime_dir)?;
    orcharness_kernel_platform::restrict_dir(runtime_dir)?;
    let path = runtime_dir.join("orcharness_kernel_python.py");
    // The embedded source is the only trusted copy: checked on every spawn, and
    // replaced whole when it differs, never truncated in place. A kernel of the
    // same data directory may be reading it at its start (two sub-agents at
    // once): a truncated script ran empty and closed its channel.
    let trusted = || std::fs::read(&path).is_ok_and(|text| text == KERNEL_SOURCE.as_bytes());
    if trusted() {
        return Ok(path);
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let partial = runtime_dir.join(format!(
        ".orcharness_kernel_python.py.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let mut file = orcharness_kernel_platform::private_file(
        std::fs::OpenOptions::new().write(true).create_new(true),
    )
    .open(&partial)?;
    let written = std::io::Write::write_all(&mut file, KERNEL_SOURCE.as_bytes());
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&partial, &path)) {
        let _ = std::fs::remove_file(&partial);
        // Windows refuses to replace a file a kernel holds open: another spawn
        // has put the same script in place meanwhile.
        if !trusted() {
            return Err(error);
        }
    }
    Ok(path)
}

/// Credentials and settings of the engines and of orcharness: a kernel in full
/// access gets the user's environment, but it has no use for these. An ACP agent
/// does not inherit them either (`orcharness-kernel-engine-acp`): it runs on its own login.
pub fn is_engine_variable(name: &std::ffi::OsStr) -> bool {
    const PREFIXES: [&str; 8] = [
        "ANTHROPIC",
        "CLAUDE",
        "CMUX",
        "CODEX",
        "ORCHARNESS",
        "OPENAI",
        "OPENROUTER",
        "OPENCODE",
    ];
    let name = name.to_string_lossy().to_uppercase();
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// The kernel's process, started, before it says it is ready.
struct Launched {
    child: Child,
    executable: PathBuf,
    profile: SandboxProfile,
    network: Option<Access>,
    to_kernel: PipeWriter,
    from_kernel: PipeReader,
}

impl Kernel {
    /// Starts the configured Python process and waits for its ready frame.
    pub fn spawn(config: &KernelConfig) -> Result<Self, KernelError> {
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut setup = Setup::prepare(
            config.limits,
            cfg!(target_os = "linux") && config.sandboxed && !sandbox::unwrapped(),
        );
        let launched = match Self::launch(config, &setup) {
            // Moving into a cgroup created for it may still be refused (a
            // delegation without the parent's `cgroup.procs`): the caps fall
            // back to the watcher, and the journal says why.
            #[cfg(target_os = "linux")]
            Err(KernelError::Spawn(error)) if setup.cgroup.is_some() => {
                setup = setup.without_cgroup(format!(
                    "cgroup v2: the kernel could not enter it ({error}): caps held by \
                     sampling"
                ));
                Self::launch(config, &setup)?
            }
            other => other?,
        };
        let Launched {
            mut child,
            executable,
            profile,
            network,
            to_kernel: to_kernel_w,
            from_kernel: from_kernel_r,
        } = launched;

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut tail) = tail.lock() {
                        tail.push_str(&String::from_utf8_lossy(&buffer[..n]));
                        if tail.len() > STDERR_TAIL {
                            let cut = tail.len() - STDERR_TAIL;
                            let cut = (cut..tail.len())
                                .find(|i| tail.is_char_boundary(*i))
                                .unwrap_or(0);
                            tail.drain(..cut);
                        }
                    }
                }
            });
        }
        let (sender, events, slots) = event_channel();
        let watcher = sender.clone();
        let open = Arc::new(AtomicBool::new(true));
        let reader_open = Arc::clone(&open);
        std::thread::spawn(move || {
            let mut reader = from_kernel_r;
            while slots.recv().is_ok() {
                match protocol::read_frame::<_, FromKernel>(&mut reader) {
                    Ok(Some(frame)) => {
                        if sender.send(Event::Frame(frame)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        reader_open.store(false, Ordering::SeqCst);
                        let _ = sender.send(Event::Closed(None));
                        return;
                    }
                    Err(error) => {
                        reader_open.store(false, Ordering::SeqCst);
                        let _ = sender.send(Event::Closed(Some(error.to_string())));
                        return;
                    }
                }
            }
        });

        let pid = child.id();
        let mut kernel = Self {
            child,
            writer: Arc::new(Mutex::new(to_kernel_w)),
            events,
            stderr_tail,
            current: Arc::new(AtomicU64::new(0)),
            interrupted: Arc::new(AtomicU64::new(0)),
            open,
            profile,
            next_exec: 0,
            alive: true,
            watch: None,
            commands: None,
            overran: 0,
            cell_ended: 0,
            limits: Default::default(),
            stopped_for: None,
            python_version: String::new(),
            network,
            executable,
            pid,
        };
        let init = ToKernel::Init {
            protocol: protocol::PROTOCOL_VERSION,
            task_id: config.task_id.clone(),
            worktree: config.worktree.to_string_lossy().into_owned(),
            helpers: config.helpers.clone(),
            audit: config.audit.clone(),
        };
        // Encoded here, written by a thread: a kernel that does not read its init cannot
        // block the start past its deadline. Killed then, the kernel closes the pipe and the
        // write ends.
        let mut frame = Vec::new();
        protocol::write_frame(&mut frame, &init)?;
        let writer = Arc::clone(&kernel.writer);
        std::thread::spawn(move || {
            if let Ok(mut writer) = writer.lock() {
                let _ = writer.write_all(&frame).and_then(|()| writer.flush());
            }
        });
        match kernel.events.recv_timeout(config.startup_timeout) {
            Ok(Event::Frame(FromKernel::Ready {
                protocol, python, ..
            })) if protocol == protocol::PROTOCOL_VERSION => {
                kernel.python_version = python;
                // Once it runs: a Windows job exists by then, to be opened by name.
                let (watch, limits) = setup.watch(pid, watcher);
                kernel.watch = watch;
                kernel.limits = limits;
                kernel.commands = Some(CellCommands::of(pid));
                Ok(kernel)
            }
            Ok(Event::Frame(other)) => {
                kernel.kill();
                Err(KernelError::Handshake(format!(
                    "unexpected frame {other:?}"
                )))
            }
            Ok(Event::Closed(reason)) => {
                kernel.kill();
                let detail = format!(
                    "{} {}",
                    reason.unwrap_or_else(|| "channel closed".into()),
                    kernel.stderr()
                );
                Err(KernelError::Handshake(setup.launch_diagnostic(detail)))
            }
            Ok(Event::Limit { .. }) => {
                kernel.kill();
                Err(KernelError::Handshake("cap exceeded at start".into()))
            }
            Err(_) => {
                kernel.kill();
                Err(KernelError::StartupTimeout)
            }
        }
    }

    /// Starts the process, with its caps (`setup`), and hands down the channel.
    fn launch(config: &KernelConfig, setup: &Setup) -> Result<Launched, KernelError> {
        let config = &with_home_checked(config)?;
        let script = install_script(&config.runtime_dir).map_err(KernelError::Spawn)?;
        // Outside the sandbox, the task's own environment over orcharness's: what the
        // kernel installs never reaches the one every task shares.
        let python = match (&config.python_env, config.sandboxed) {
            (Some(env), false) => env.own_python().map_err(|error| {
                KernelError::Spawn(std::io::Error::other(format!(
                    "the task's Python environment: {error}"
                )))
            })?,
            _ => config.python.clone(),
        };
        std::fs::create_dir_all(&config.scratch_dir).map_err(KernelError::Spawn)?;
        let (mut writable, worktree) = match config.read_only {
            true => (
                vec![config.scratch_dir.clone()],
                Some(config.worktree.clone()),
            ),
            false => (
                vec![config.worktree.clone(), config.scratch_dir.clone()],
                None,
            ),
        };
        let extra = config
            .extra_directories
            .iter()
            .map(|dir| dir.path().to_path_buf());
        // One the user decides on file by file is written by the host alone.
        let (asked, direct): (Vec<_>, Vec<_>) = config
            .extra_directories
            .iter()
            .partition(|dir| config.read_only || dir.is_asked());
        writable.extend(direct.into_iter().map(|dir| dir.path().to_path_buf()));
        let network = config.network_granted();
        if let Some(cache) = config.package_cache.as_ref().filter(|_| network.is_some()) {
            std::fs::create_dir_all(cache).map_err(KernelError::Spawn)?;
            writable.push(cache.clone());
        }
        let mut profile = SandboxProfile {
            writable,
            writable_siblings: Vec::new(),
            write_denied: config.write_denied.clone(),
            git_protected: if config.git_protected {
                std::iter::once(config.worktree.clone())
                    .chain(extra.clone())
                    .collect()
            } else {
                Vec::new()
            },
            windows_guard: config.windows_guard,
            linux_absent_guard: config.linux_absent_guard.clone(),
            readable: [config.runtime_dir.clone()]
                .into_iter()
                .chain(worktree)
                .chain(asked.into_iter().map(|dir| dir.path().to_path_buf()))
                .chain(python_prefix(&python))
                .chain(config.readable_roots.iter().cloned())
                .chain(config.home.iter().map(|home| home.path.clone()))
                .chain(config.retained_outputs.iter().cloned())
                .chain(config.tool_dirs.iter().cloned())
                .collect(),
            denied: config.denied_roots.clone(),
            services: sandbox::Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        let network = network.map(|network| network.open(&config.task_id, &python, &mut profile));
        let script_arg = script.to_str().ok_or_else(|| {
            KernelError::Sandbox(SandboxError::InvalidPath(script.display().to_string()))
        })?;
        // UTF-8 mode: Python's default encoding is otherwise the ANSI code page on
        // Windows (cp1252), and `open(f).read()` mangled a UTF-8 file's accents. Unix
        // gets it from `LANG` below; `-I` ignores every `PYTHON*` variable, so it is an
        // option here, the same on every system.
        let arguments = ["-I", "-B", "-X", "utf8", script_arg];
        // The bench container confines no child but this one (an auxiliary
        // session's read-only kernel): confined, or refused, never unwrapped.
        let confined_in_container = config.sandboxed
            && config.confined_in_container
            && sandbox::backend() == Some(sandbox::CONTAINER);
        let mut command = if confined_in_container {
            if !config.read_only {
                return Err(KernelError::Sandbox(SandboxError::Unsupported(
                    "kernel confined in the container: read-only required",
                )));
            }
            sandbox::container_read_only_command(&python, &arguments, &profile)?
        } else if config.sandboxed {
            sandbox::command(&python, &arguments, &profile)?
        } else {
            sandbox::unconfined_command(&python, &arguments)?
        };
        let (to_kernel_r, to_kernel_w) = std::io::pipe().map_err(KernelError::Spawn)?;
        let (from_kernel_r, from_kernel_w) = std::io::pipe().map_err(KernelError::Spawn)?;
        #[cfg(unix)]
        let child_in: OwnedFd = to_kernel_r.into();
        #[cfg(unix)]
        let child_out: OwnedFd = from_kernel_w.into();
        #[cfg(unix)]
        let (in_fd, out_fd) = (child_in.as_raw_fd(), child_out.as_raw_fd());
        set_environment(
            &mut command,
            config,
            &python,
            // Asked only of a sandboxed kernel, as before: Full access never probes the
            // backend, whose launcher may be slow or stuck.
            config.sandboxed && sandbox::unwrapped(),
            confined_in_container,
            network.as_ref(),
            &std::env::vars_os().collect::<Vec<_>>(),
        );
        // Bytecode of the worktree's modules, from the kernel and the tests it
        // runs, goes to scratch: in the worktree it would join the task's diff.
        // A prefix the user's terminal sets is theirs to keep.
        if config.sandboxed || std::env::var_os("PYTHONPYCACHEPREFIX").is_none() {
            command.env("PYTHONPYCACHEPREFIX", config.scratch_dir.join("pycache"));
        }
        command
            .env("LANG", "en_US.UTF-8")
            .current_dir(&config.worktree)
            .stderr(Stdio::piped());
        // What the kernel starts keeps UTF-8 mode too (`-X utf8` is the kernel's alone):
        // a `python` it runs reads the same files the same way.
        #[cfg(windows)]
        command.env("PYTHONUTF8", "1");
        // Windows has no fd 3 and 4 to hand down: frames travel on stdin and
        // stdout, which the kernel moves aside before running any cell.
        #[cfg(windows)]
        command
            .stdin(Stdio::from(to_kernel_r))
            .stdout(Stdio::from(from_kernel_w));
        #[cfg(unix)]
        command.stdin(Stdio::null()).stdout(Stdio::null());
        setup.apply(&mut command);
        // Written `0` before the exec: the kernel's first instruction already
        // runs in its cgroup, and so does everything it starts.
        #[cfg(target_os = "linux")]
        let cgroup = setup.cgroup_procs();
        #[cfg(unix)]
        let sandboxed = config.sandboxed;
        // SAFETY: only async-signal-safe libc calls between fork and exec.
        #[cfg(unix)]
        unsafe {
            command.pre_exec(move || {
                // Move both ends above 3/4 first so dup2 never clobbers one with the other.
                let a = libc::fcntl(in_fd, libc::F_DUPFD_CLOEXEC, 10);
                let b = libc::fcntl(out_fd, libc::F_DUPFD_CLOEXEC, 10);
                if a < 0 || b < 0 || libc::dup2(a, 3) < 0 || libc::dup2(b, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Own process group: a kill reaches whatever the cell spawned.
                // In Full access, also detach from the user's controlling terminal.
                let grouped = if sandboxed {
                    libc::setpgid(0, 0)
                } else {
                    libc::setsid()
                };
                if grouped < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                if let Some(procs) = &cgroup {
                    let fd = libc::open(procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                    let moved = fd >= 0 && libc::write(fd, b"0".as_ptr().cast(), 1) == 1;
                    let error = std::io::Error::last_os_error();
                    if fd >= 0 {
                        libc::close(fd);
                    }
                    if !moved {
                        return Err(error);
                    }
                }
                Ok(())
            });
        }
        let child = command.spawn().map_err(KernelError::Spawn)?;
        // Close the child's ends here, otherwise EOF is never seen on either side.
        drop(command);
        #[cfg(unix)]
        drop((child_in, child_out));
        Ok(Launched {
            child,
            executable: python,
            profile,
            network,
            to_kernel: to_kernel_w,
            from_kernel: from_kernel_r,
        })
    }
}

/// `config` as this launch runs it: its home checked now ([`crate::HomeAccess::check`]), the
/// targets of the links in its hidden paths denied too; or, when the check fails (a
/// hidden file has another name), the home denied whole for this launch, as before
/// issue #179, its `HOME` the scratch directory. An explicit grant with an
/// alias of a protected file refuses the launch.
fn with_home_checked(config: &KernelConfig) -> Result<KernelConfig, KernelError> {
    let mut config = config.clone();
    // Gone or replaced, a folder written on approval alone leaves this launch: the session
    // goes on in the others, and the host refuses every write there.
    config
        .extra_directories
        .retain(|grant| !grant.is_asked() || grant.verify().is_ok());
    for grant in &config.extra_directories {
        if !config.sandboxed {
            return Err(SandboxError::Grant(
                grant.path().into(),
                "extra directories require confinement".into(),
            )
            .into());
        }
        grant
            .verify()
            .map_err(|error| SandboxError::Grant(grant.path().into(), error.to_string()))?;
    }
    if !config.sandboxed {
        return Ok(config);
    }
    if let Some(home) = config.home.take() {
        let roots = [&config.worktree, &config.scratch_dir, &config.runtime_dir]
            .into_iter()
            .chain(&config.readable_roots)
            .chain(&config.tool_dirs)
            .chain(&config.retained_outputs)
            .map(PathBuf::as_path)
            .chain(
                config
                    .extra_directories
                    .iter()
                    .map(crate::DirectoryGrant::path),
            );
        match home.check_for_launch(roots).map_err(|error| {
            SandboxError::Grant(
                config.worktree.clone(),
                format!("checking explicit grants against protected files: {error}"),
            )
        })? {
            Some(targets) => {
                config.denied_roots.extend(targets);
                config.home = Some(home);
            }
            None => config.denied_roots.push(home.path),
        }
    }
    Ok(config)
}

/// Windows names a variable without regard to ASCII case (`Path` is `PATH`), as
/// `std::env::var` reads it there; Unix exactly.
const NAMES_IGNORE_CASE: bool = cfg!(windows);

/// What a Windows process cannot start without, kept in a confined kernel.
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_ESSENTIALS: [&str; 4] = ["SystemRoot", "windir", "ComSpec", "PATHEXT"];

/// Whether the inherited `name` is the variable `wanted`, by the platform's rule.
fn same_variable(name: &OsStr, wanted: &str, ignore_case: bool) -> bool {
    match ignore_case {
        true => name
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(wanted)),
        false => name == wanted,
    }
}

/// The value of `wanted` in `inherited`, by the platform's rule.
fn lookup<'a>(
    inherited: &'a [(OsString, OsString)],
    wanted: &str,
    ignore_case: bool,
) -> Option<&'a OsStr> {
    inherited
        .iter()
        .find(|(name, _)| same_variable(name, wanted, ignore_case))
        .map(|(_, value)| value.as_os_str())
}

/// The certificate authorities macOS ships for the programs of its own `/usr/bin`.
const AUTHORITIES: &str = "/etc/ssl/cert.pem";

/// From this version `fetch` follows the proxy variables when asked, without a word (node 26
/// here; 24 as the Bash harness measured); node 22 prints a warning at each run.
const NODE_WITH_PROXY: u32 = 24;

/// The installation of the `node` of `path` and its major version, read from the headers
/// that come with it; `None` when it has none.
fn installed_node(path: &str) -> Option<(PathBuf, u32)> {
    let program = std::env::split_paths(path)
        .map(|dir| dir.join("node"))
        .find(|program| program.is_file())?;
    let program = orcharness_kernel_platform::canonicalize(program).ok()?;
    let prefix = program.parent()?.parent()?.to_path_buf();
    let version = std::fs::read_to_string(prefix.join("include/node/node_version.h")).ok()?;
    let major = version
        .lines()
        .find_map(|line| line.strip_prefix("#define NODE_MAJOR_VERSION "))?;
    Some((prefix, major.trim().parse().ok()?))
}

/// What programs read to go through the proxy, and where package managers keep what they
/// download: one place for the task's kernel and its background commands.
fn network_environment(command: &mut Command, config: &KernelConfig, network: &Access, path: &str) {
    if let Some(pass) = &network.pass {
        let url = pass.url();
        for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            command.env(name, &url);
        }
    }
    // The task's own servers are reached directly: the proxy leads off the machine only.
    let direct = "localhost,.localhost,127.0.0.1,::1,[::1],0.0.0.0";
    command.env("NO_PROXY", direct).env("no_proxy", direct);
    // pnpm keeps its locks there, else in the machine's `/tmp`, which is closed.
    command.env("XDG_RUNTIME_DIR", &config.scratch_dir);
    // A notice of a new version at each install costs the model tokens and says nothing of
    // the task.
    command
        .env("npm_config_update_notifier", "false")
        .env("pnpm_config_update_notifier", "false")
        .env("PIP_DISABLE_PIP_VERSION_CHECK", "1");
    // Homebrew's and Xcode's settings name the keychain as git's credential helper, which
    // is closed: git would complain of it at each connection.
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    // The system's authorities as a file: go checks certificates through the system service
    // otherwise, which is closed (`orcharness-kernel-sandbox`, `seatbelt.rs`).
    if Path::new(AUTHORITIES).is_file() {
        command.env("SSL_CERT_FILE", AUTHORITIES);
    }
    if let Some((prefix, major)) = installed_node(path) {
        // A native package compiles against these headers instead of downloading its own
        // from nodejs.org, which would raise a card in the middle of an install.
        command.env("npm_package_config_node_gyp_nodedir", prefix);
        if major >= NODE_WITH_PROXY {
            command.env("NODE_USE_ENV_PROXY", "1");
        }
    }
    if let Some(cache) = &config.package_cache {
        command
            .env("npm_config_cache", cache.join("npm"))
            .env("BUN_INSTALL_CACHE_DIR", cache.join("bun"))
            .env("PIP_CACHE_DIR", cache.join("pip"))
            // pnpm's store.
            .env("XDG_DATA_HOME", cache.join("data"))
            .env("GOMODCACHE", cache.join("go"))
            // Read-only otherwise, folders included: the task could not be deleted.
            .env("GOFLAGS", "-modcacherw");
    }
}

/// [`system_path`] with, before the system's folders, those of the user's login shell that
/// this kernel can read: Homebrew's `node` or `docker`, never a tool under a hidden home.
/// macOS only: elsewhere the kernel's PATH stays the system's.
fn user_path(config: &KernelConfig, python: &Path) -> Vec<String> {
    let mut path = system_path(python);
    if !cfg!(target_os = "macos") || !config.login_path {
        return path;
    }
    let resolved = |dir: &Path| orcharness_kernel_platform::canonicalize(dir).ok();
    let denied: Vec<PathBuf> = config
        .denied_roots
        .iter()
        .map(|root| resolved(root).unwrap_or_else(|| root.clone()))
        .collect();
    let login = orcharness_kernel_platform::shell_path::login_path();
    let readable: Vec<String> = std::env::split_paths(&login)
        .filter(|dir| dir.is_absolute())
        .filter(|dir| {
            resolved(dir).is_some_and(|real| {
                real.is_dir() && !denied.iter().any(|root| real.starts_with(root))
            })
        })
        .filter_map(|dir| dir.to_str().map(str::to_owned))
        .filter(|dir| !path.contains(dir))
        .collect();
    let system = path
        .iter()
        .position(|dir| dir == "/usr/bin")
        .unwrap_or(path.len());
    path.splice(system..system, readable);
    path
}

/// The kernel's environment, by where it runs: outside the sandbox (full access),
/// unwrapped where the container or the host is the sandbox (`unwrapped`), or in
/// the sandbox from an emptied environment. `inherited`: this process's environment,
/// as `std::env::vars_os` gives it.
fn set_environment(
    command: &mut Command,
    config: &KernelConfig,
    python: &Path,
    unwrapped: bool,
    confined_in_container: bool,
    network: Option<&Access>,
    inherited: &[(OsString, OsString)],
) {
    let path = || {
        lookup(inherited, "PATH", NAMES_IGNORE_CASE)
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_owned()
    };
    let withhold_engine_variables = |command: &mut Command| {
        for (name, _) in inherited {
            if is_engine_variable(name) {
                command.env_remove(name);
            }
        }
    };
    if !config.sandboxed {
        // Keep the user's environment without engine variables or interactive prompts.
        command.env("PATH", kernel_path(python, &config.tool_dirs, &[path()]));
        withhold_engine_variables(command);
        let refuse = if cfg!(windows) {
            "false"
        } else {
            "/usr/bin/false"
        };
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", refuse)
            .env("SSH_ASKPASS", refuse)
            .env("PAGER", "cat")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", refuse)
            .env("EDITOR", refuse)
            .env("DEBIAN_FRONTEND", "noninteractive");
    } else if unwrapped {
        // The container or the host is the sandbox: cells inherit the image's
        // environment (PATH, CARGO_HOME, JAVA_HOME…) like a shell in it would, but
        // not the engines' variables (provider keys), as in full access; no cell of
        // the bench or of orcharness-kernel-server reads one. This is about inheritance
        // only: where the OS lets it, an unwrapped cell may still read another
        // process's initial environment (Linux `/proc/<pid>/environ`).
        // The image's PATH order is kept: no /usr/bin ahead of it.
        command.env("PATH", kernel_path(python, &config.tool_dirs, &[path()]));
        withhold_engine_variables(command);
        // The confined read-only kernel keeps the image's toolchains, but
        // writes only where the product's would: its scratch directory.
        if confined_in_container {
            command
                .env("HOME", &config.scratch_dir)
                .env("TMPDIR", &config.scratch_dir);
        }
    } else {
        let path = kernel_path(python, &config.tool_dirs, &user_path(config, python));
        command
            .env_clear()
            .env("PATH", &path)
            .env(
                "HOME",
                config
                    .home
                    .as_ref()
                    .map_or(&config.scratch_dir, |home| &home.path),
            )
            .env("TMPDIR", &config.scratch_dir);
        // The user's home is read-only to it: what writes under HOME by default writes to
        // the scratch directory, through each tool's own variable (pip, uv and fontconfig
        // follow XDG_CACHE_HOME). Git's global settings stay the scratch directory's, as
        // when it was HOME: the user's would bring signing and credential helpers.
        if config.home.is_some() {
            command
                .env("XDG_CACHE_HOME", config.scratch_dir.join(".cache"))
                .env("MPLCONFIGDIR", config.scratch_dir.join(".matplotlib"))
                .env("GIT_CONFIG_GLOBAL", config.scratch_dir.join(".gitconfig"))
                .env("ORCHARNESS_KERNEL_SCRATCH", &config.scratch_dir);
        }
        if let Some((name, email)) = &config.git_identity {
            command
                .env("ORCHARNESS_KERNEL_GIT_NAME", name)
                .env("ORCHARNESS_KERNEL_GIT_EMAIL", email);
        }
        if let Some(network) = network {
            network_environment(command, config, network, &path);
        }
        // What a Windows process cannot start without.
        #[cfg(windows)]
        for name in WINDOWS_ESSENTIALS {
            if let Some(value) = lookup(inherited, name, NAMES_IGNORE_CASE) {
                command.env(name, value);
            }
        }
        sandbox::set_home(command, &config.scratch_dir, &config.scratch_dir);
        // Its own HOME: matplotlib would list every font of the machine at
        // the first figure. The kernel copies the environment's cache itself,
        // inside the sandbox: this folder is its own, and a cell can make it a
        // link the host must never write through.
        if let Some(cache) = config
            .python_env
            .as_ref()
            .and_then(|env| python_env::fonts::fresh_cache(&env.shared))
        {
            command
                .env("MPLCONFIGDIR", config.scratch_dir.join(".matplotlib"))
                .env("ORCHARNESS_KERNEL_FONT_CACHE", cache);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A kernel reading the script at its start reads it whole, whatever
    /// another spawn of the same data directory does meanwhile.
    #[test]
    fn the_script_is_replaced_whole_never_truncated_under_a_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = install_script(dir.path()).unwrap();
        std::fs::write(&path, "tampered").unwrap();
        let mut held = std::fs::File::open(&path).unwrap();
        assert_eq!(install_script(dir.path()).unwrap(), path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), KERNEL_SOURCE);
        let mut old = String::new();
        held.read_to_string(&mut old).unwrap();
        assert_eq!(old, "tampered");
        // Unchanged, it is left alone; nothing is left beside it.
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        install_script(dir.path()).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// Where the container or the host is the sandbox, a kernel in Auto or Plan
    /// inherits the daemon's environment: never its engine variables (provider keys),
    /// as in full access. The image's other variables stay.
    #[test]
    fn a_kernel_the_container_or_host_confines_gets_no_engine_variable() {
        const KEY: &str = "OPENAI_API_KEY";
        const KEPT: &str = "JAVA_HOME";
        // The daemon's environment, given as data: this process's is left alone.
        let inherited: Vec<(OsString, OsString)> =
            [(KEY, "sk-test"), (KEPT, "/opt/java"), ("PATH", "/usr/bin")]
                .map(|(name, value)| (name.into(), value.into()))
                .into();
        let dir = tempfile::tempdir().unwrap();
        let config = KernelConfig {
            python: PathBuf::from("/usr/bin/python3"),
            python_env: None,
            task_id: "t".into(),
            worktree: dir.path().to_path_buf(),
            runtime_dir: dir.path().join("runtime"),
            scratch_dir: dir.path().join("home"),
            denied_roots: Vec::new(),
            extra_directories: Vec::new(),
            readable_roots: Vec::new(),
            home: None,
            write_denied: Vec::new(),
            git_protected: false,
            windows_guard: false,
            linux_absent_guard: None,
            tool_dirs: Vec::new(),
            sandboxed: true,
            read_only: false,
            confined_in_container: false,
            exec_timeout: std::time::Duration::from_secs(1),
            interrupt_grace: std::time::Duration::from_secs(1),
            startup_timeout: std::time::Duration::from_secs(1),
            limits: Default::default(),
            helpers: Vec::new(),
            retained_outputs: None,
            network: None,
            package_cache: None,
            login_path: true,
            git_identity: None,
            audit: None,
        };
        let removed = |config: &KernelConfig, unwrapped: bool, confined: bool| {
            let mut command = Command::new("/bin/true");
            set_environment(
                &mut command,
                config,
                &config.python,
                unwrapped,
                confined,
                None,
                &inherited,
            );
            let envs: Vec<_> = command.get_envs().collect();
            let key = envs
                .iter()
                .any(|(name, value)| *name == KEY && value.is_none());
            let kept = !envs.iter().any(|(name, _)| *name == KEPT);
            (key, kept)
        };
        // Auto under `host` or the bench container, then Plan, then full access.
        assert_eq!(removed(&config, true, false), (true, true));
        let plan = KernelConfig {
            read_only: true,
            ..config.clone()
        };
        assert_eq!(removed(&plan, true, false), (true, true));
        assert_eq!(removed(&plan, true, true), (true, true));
        let full = KernelConfig {
            sandboxed: false,
            ..config
        };
        assert_eq!(removed(&full, false, false), (true, true));
    }

    /// Windows finds its variables whatever their case, as `std::env::var` does there:
    /// a parent's `Path` is the kernel's search path; Unix compares names exactly.
    #[test]
    fn inherited_names_follow_the_platform_rule_of_case() {
        let inherited: Vec<(OsString, OsString)> = [
            ("Path", "C:\\bin"),
            ("WinDir", "C:\\Windows"),
            ("ComSpec", "cmd.exe"),
            ("SYSTEMROOT", "C:\\Windows"),
            ("PathExt", ".EXE"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into();
        assert_eq!(
            lookup(&inherited, "PATH", true),
            Some(OsStr::new("C:\\bin"))
        );
        for name in WINDOWS_ESSENTIALS {
            assert!(lookup(&inherited, name, true).is_some(), "{name}");
        }
        assert_eq!(lookup(&inherited, "PATH", false), None);
        assert_eq!(
            lookup(&inherited, "Path", false),
            Some(OsStr::new("C:\\bin"))
        );
        assert!(!same_variable(OsStr::new("PATHS"), "PATH", true));
    }

    #[test]
    fn a_kernel_in_full_access_gets_no_engine_variable() {
        for name in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "codex_home",
            "OPENAI_API_KEY",
            "OPENROUTER_API_KEY",
            "OPENCODE_AUTH_CONTENT",
            "OPENCODE_DB",
        ] {
            assert!(is_engine_variable(std::ffi::OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "HOME", "USERPROFILE", "GITHUB_TOKEN"] {
            assert!(!is_engine_variable(std::ffi::OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn protocol_frames_have_a_fixed_number_of_slots_and_limits_can_still_wake_the_host() {
        let (sender, events, slots) = event_channel();
        let frame = || {
            Event::Frame(FromKernel::Ready {
                protocol: protocol::PROTOCOL_VERSION,
                python: "3.14".into(),
                pid: 1,
            })
        };
        for _ in 0..FRAME_QUEUE_LIMIT {
            slots.try_recv().unwrap();
            sender.send(frame()).unwrap();
        }
        assert!(matches!(slots.try_recv(), Err(mpsc::TryRecvError::Empty)));
        sender
            .send(Event::Limit {
                exec_id: 1,
                breach: crate::Breach::Cpu {
                    limit_ms: 10,
                    used_ms: 20,
                },
            })
            .unwrap();
        for _ in 0..FRAME_QUEUE_LIMIT {
            assert!(matches!(
                events.recv_timeout(std::time::Duration::ZERO),
                Ok(Event::Frame(_))
            ));
        }
        assert!(matches!(
            events.recv_timeout(std::time::Duration::ZERO),
            Ok(Event::Limit { .. })
        ));
        assert_eq!(slots.try_iter().count(), FRAME_QUEUE_LIMIT);
    }
}
