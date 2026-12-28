//! Child-process sandbox. macOS: Seatbelt through `sandbox-exec`. Windows: an
//! AppContainer through a launcher (see [`appcontainer`]). Linux: Landlock,
//! seccomp and user, mount and PID namespaces through a launcher too (see
//! `linux`), when the kernel has them; where the namespaces are refused,
//! Landlock and seccomp alone, a partial confinement ([`partial_reason`]).
//! Anywhere else, or on a kernel without Landlock, it fails closed: there is no
//! unsandboxed mode. The one exception is a
//! container made for the run, declared with `ORCHARNESS_KERNEL_SANDBOX=container` (see
//! [`CONTAINER`]), which exists only in the bench build (feature `container`,
//! harness feature `tbench`): the default build ignores it. The other one is an
//! SSH host whose kernel cannot confine, where `orcharness-kernel-server` falls back to
//! `ORCHARNESS_KERNEL_SANDBOX=host` (see [`HOST`], feature `host`): children run with the
//! rights of the user's account. With Landlock there, `orcharness-kernel-server` keeps it.
//! In the bench container, the read-only kernel of an auxiliary session is the
//! one child still confined ([`container_read_only_command`], Linux, feature
//! `container`): Landlock and seccomp without namespaces, or refused.
//! Callers check [`require`] before spawning any process, engines included:
//! a refused sandbox starts nothing. `ORCHARNESS_KERNEL_SANDBOX=none` refuses on every
//! platform, to check exactly that.
#![deny(missing_docs)]

mod backend;
mod linked_git;
mod seatbelt;
/// Test support of the whole workspace: one place says why a test is skipped.
pub mod testing;
#[cfg_attr(not(windows), allow(dead_code))]
mod windows_guard;

#[cfg(feature = "host")]
pub use backend::settle_server_backend;
pub use backend::{
    backend, command, container_read_only, container_read_only_command, host_reason,
    partial_reason, require, unsupported_reason, unwrapped, APPCONTAINER, CONTAINER,
    CONTAINER_BUILD, HOST, HOST_BUILD, LANDLOCK, NONE, SANDBOX_ENV,
};
pub use linked_git::{linked_directories, linked_repository};
pub use seatbelt::{engine_home_paths, seatbelt_policy};
pub use windows_guard::{windows_preconditions, windows_trial_launch};

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
pub mod appcontainer;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::launch;
#[cfg(target_os = "linux")]
pub use linux::mission_scope;

/// A profile could not be resolved or enforced for a child process.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// The backend or a feature required by this profile is unavailable.
    #[error("sandbox unavailable on this platform: {0}")]
    Unsupported(&'static str),
    /// The path does not satisfy the profile's confinement rules.
    #[error("path refused for the sandbox profile: {0}")]
    InvalidPath(String),
    /// A requested path could not be resolved to an existing entry.
    #[error("path not found: {0}")]
    Missing(PathBuf),
    /// A permission change or check failed for the given path.
    #[error("sandbox rights on {0}: {1}")]
    Grant(PathBuf, String),
}

/// What a sandboxed child may touch besides system read-only files.
#[derive(Debug, Clone)]
pub struct SandboxProfile {
    /// Readable and writable: the task worktree and the kernel scratch directory.
    pub writable: Vec<PathBuf>,
    /// Readable and writable, and creatable, by name: each path and its siblings
    /// `<path>.<suffix>` and `<path>-<suffix>` (lock, temporary file of an atomic write,
    /// backup), never what is under them. Of their folder, only that it exists. For a file
    /// saved in a denied folder, such as `~/.claude.json`. Seatbelt only: an AppContainer and Landlock refuse a
    /// profile with any.
    pub writable_siblings: Vec<PathBuf>,
    /// Readable but never writable, even beneath a writable path, whether they
    /// exist yet or not (the protected paths of the task's policy): neither
    /// written, created, removed nor renamed, and neither are their contents.
    /// Seatbelt holds all of it. An AppContainer and Linux only hold the paths
    /// that exist when the child starts: an ACL is on a file, a read-only mount
    /// over a path, not on a name to come.
    pub write_denied: Vec<PathBuf>,
    /// Writable roots (the task's worktree) whose [`GIT_ENTRY`] the child may never
    /// create, replace, rename or remove, and beneath which [`GIT_SETTINGS`] are never
    /// written: fixed names, never resolved through a link nor read from what the
    /// checkout says, so that git run by the user's IDE or shell prompt cannot be
    /// handed code by a cell. The rest of a `.git` directory stays writable (a cell
    /// commits in place). Seatbelt holds all of it whatever exists, and pins the root
    /// and each writable folder above it in place. Linux holds what exists when the
    /// child starts, by mounts over the entries found then, and only while those
    /// entries stay in place (SECURITY.md). An AppContainer holds none of it: its rule
    /// on a protected path also denies deleting children of the folder, here `.git`,
    /// where git renames and removes its lock files.
    pub git_protected: Vec<PathBuf>,
    /// Experimental `sandbox.windows_guard`, off: see `windows_guard.rs`.
    pub windows_guard: bool,
    /// Experimental `sandbox.linux_absent_guard`, off (`None`): on Linux, the folder where
    /// the launcher records the placeholders it makes for absent `write_denied` paths
    /// (`linux/absent.rs`). Means nothing on any other platform.
    pub linux_absent_guard: Option<PathBuf>,
    /// Readable only, even if located under a denied root (the kernel script).
    pub readable: Vec<PathBuf>,
    /// Never readable (the user's home: keys, tokens, shell history).
    pub denied: Vec<PathBuf>,
    /// Network and other system services the process may reach.
    pub services: Services,
    /// Under [`Services::EngineLoopback`] on Linux: the machine's local TCP ports the
    /// child reaches at the same port of its own 127.0.0.1 (a model server of the
    /// user). Empty anywhere else; Seatbelt opens every local port anyway.
    pub loopback_ports: Vec<u16>,
    /// What a task's kernel reaches of the network on top of [`Services::None`]: its own
    /// servers and the host's proxy ([`LocalNetwork`]). Seatbelt only: every other
    /// confining backend refuses a profile with any.
    pub local: Option<LocalNetwork>,
}

/// The network of a task's kernel under Seatbelt: servers of its own on this machine,
/// Unix sockets beneath its writable roots, file events, and one way off the machine,
/// the host's proxy. No name is resolved and no other address is reached.
///
/// A server it opens on every interface (`0.0.0.0`) answers on the machine's LAN
/// address too, as it would from a shell: Seatbelt does not tell them apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalNetwork {
    /// Port of the host's proxy on 127.0.0.1, reached whatever `closed_ports` says.
    pub proxy: Option<u16>,
    /// `Some`: the child listens on TCP ports and reaches them, but for these, which
    /// other programs of the machine were listening on: neither reached, on any address
    /// of the machine, nor bound (`EADDRINUSE`, which is what they are). `None`: which
    /// they are is unknown, so no port opens but the proxy's.
    pub closed_ports: Option<Vec<u16>>,
}

/// System services the child may reach besides files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Services {
    /// None: no network at all, no system daemon. The kernel, but for what
    /// [`SandboxProfile::local`] adds.
    None,
    /// What an engine CLI needs to reach its provider with the user's login:
    /// outbound HTTPS to any host, DNS, network configuration, the keychain
    /// and preferences. No other port, no listening socket, no other daemon.
    Engine,
    /// `Engine`, and a loopback: listening on a local port and connecting to it. For
    /// an engine that talks to a server of its own on 127.0.0.1 (OpenCode's `acp`
    /// starts `serve --port 0`). Seatbelt opens the machine's loopback: every local
    /// service is reached too (a model server such as Ollama, but any other).
    /// Linux gives the child a private network namespace with a loopback of its own:
    /// it binds only ephemeral ports there, reaches HTTPS through a proxy of the
    /// launcher (`HTTPS_PROXY`, port 443 only, never a local address) and, of the
    /// machine's local services, only [`SandboxProfile::loopback_ports`]. Refused on
    /// Windows: an AppContainer reaches the loopback only through an exemption that
    /// needs an administrator and opens every local service. [`loopback_status`]
    /// says which.
    EngineLoopback,
    /// Outbound network for a program the user named and gave the network to: TCP
    /// to any host and port, DNS, certificate checks and the network configuration.
    /// Neither the keychain, nor a listening socket, nor any other daemon. Seatbelt
    /// and Linux only: an AppContainer gives it no network. Made for the stdio MCP
    /// servers declared `stdio+net:`, which run outside the sandbox since the owner's
    /// decision of 08/12/2026: no production profile asks for it any more.
    Network,
}

/// The entry git looks for at a worktree's root (see [`SandboxProfile::git_protected`]).
pub const GIT_ENTRY: &str = ".git";
/// Beneath a `.git` directory, where git reads by default the settings that run code
/// (`core.fsmonitor`, hooks) or that move where it reads them (`commondir`).
pub const GIT_SETTINGS: [&str; 4] = ["config", "config.worktree", "commondir", "hooks"];

/// Paths an engine process may use under `engine.sandbox`, on top of its own
/// binary, account directory and keychain (added by the engine crate).
#[derive(Debug, Clone, Default)]
pub struct EngineSandbox {
    /// Extra paths the engine can read and write, in addition to its task's writable paths.
    pub writable: Vec<PathBuf>,
    /// Extra paths the engine can read, in addition to its installation and home grants.
    pub readable: Vec<PathBuf>,
    /// Never readable, on top of [`default_denied_roots`]: orcharness's data
    /// directory, where the accounts keep their logins, wherever it lies.
    pub denied: Vec<PathBuf>,
}

impl EngineSandbox {
    /// Profile of an engine whose binary lives in `install` (the program itself, or
    /// the folder of its release), writing `writable`. What a package manager
    /// installed beside it is readable too ([`program_support`]).
    pub fn profile(&self, install: &Path, writable: &[PathBuf]) -> SandboxProfile {
        self.profile_with_support(install, writable, program_support(install))
    }

    /// Keep a standalone installation separate from grants the task made itself.
    pub fn native_profile(&self, install: &Path, writable: &[PathBuf]) -> SandboxProfile {
        self.profile_with_support(install, writable, Vec::new())
    }

    fn profile_with_support(
        &self,
        install: &Path,
        writable: &[PathBuf],
        support: Vec<PathBuf>,
    ) -> SandboxProfile {
        let mut readable = vec![install.to_path_buf()];
        readable.extend(support);
        readable.extend(engine_home_paths());
        readable.extend(self.readable.iter().cloned());
        SandboxProfile {
            writable: writable.iter().chain(&self.writable).cloned().collect(),
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            git_protected: Vec::new(),
            windows_guard: false,
            linux_absent_guard: None,
            readable,
            denied: default_denied_roots()
                .into_iter()
                .chain(self.denied.iter().cloned())
                .collect(),
            services: Services::Engine,
            loopback_ports: Vec::new(),
            local: None,
        }
    }
}

/// What a program installed by a package manager reads beside its own file, so
/// that it starts under an engine profile wherever the user installed it (a
/// `node_modules` under the home is denied otherwise):
/// - the outermost `node_modules` folder it lies in (npm, bun, pnpm and yarn put
///   its native binary in a sibling package, such as `@openai/codex-darwin-arm64`,
///   and pnpm links it from its `.pnpm` store);
/// - the packages its `package.json` depends on that lie outside it, and theirs:
///   pnpm's global virtual store (pnpm 11) gives each package a folder of its own
///   and links its dependencies there;
/// - the interpreter its first line names (`#!/usr/bin/env node`), looked up along
///   the PATH of the login shell, as the engines get it;
/// - for a pnpm shim (a shell script in `PNPM_HOME` that runs the package's bin
///   with `node`, or execs it), the same for the program it runs.
///
/// Nothing on Windows: an AppContainer is granted folders by ACL, and the engines
/// there start an `.exe`.
pub fn program_support(program: &Path) -> Vec<PathBuf> {
    if cfg!(windows) {
        return Vec::new();
    }
    let mut found = Vec::new();
    packaged_support(program, &mut found);
    if let Some(shim) = shim_target(program) {
        packaged_support(&shim.target, &mut found);
        add_readable(&mut found, shim.target);
        // The shim reaches it through pnpm's links (`global/v11/<hash>`), and Seatbelt
        // checks each link where it lies: the folders holding them are read too.
        for folder in link_folders(&shim.named) {
            add_readable(&mut found, folder);
        }
    }
    found
}

/// The folders, resolved, of the links met on the way to `path` (`..` taken
/// lexically: the shim's folder is resolved already).
fn link_folders(path: &Path) -> Vec<PathBuf> {
    let mut walked = PathBuf::new();
    let mut folders = Vec::new();
    for component in path.components() {
        if component == std::path::Component::ParentDir {
            walked.pop();
            continue;
        }
        walked.push(component);
        if walked.is_symlink() {
            if let Some(folder) = walked
                .parent()
                .and_then(|p| orcharness_kernel_platform::canonicalize(p).ok())
            {
                folders.push(folder);
            }
        }
    }
    folders
}

/// Whether `program` is a script (`#!`): a launcher of another program, never a
/// release folder of its own.
pub fn is_script(program: &Path) -> bool {
    let mut head = [0u8; 2];
    std::fs::File::open(program)
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head))
        .is_ok_and(|()| &head == b"#!")
}

/// Adds `path` unless `found` covers it already. Never a denied root nor a folder
/// above one, wherever a link led (`/var` is a link to `/private/var`, a linked
/// package may be anywhere).
fn add_readable(found: &mut Vec<PathBuf>, path: PathBuf) {
    let above_denied = || default_denied_roots().iter().any(|r| r.starts_with(&path));
    if !found.iter().any(|f| path.starts_with(f)) && !above_denied() {
        found.push(path);
    }
}

fn outermost_node_modules(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .filter(|a| a.file_name().is_some_and(|n| n == "node_modules"))
        .last()
        .map(Path::to_path_buf)
}

/// The `node_modules` tree of `program`, its dependencies outside it, its interpreter.
fn packaged_support(program: &Path, found: &mut Vec<PathBuf>) {
    if let Some(root) = outermost_node_modules(program) {
        add_readable(found, root);
        if let Some(package) = package_of(program) {
            dependencies_outside(&package, found);
        }
    }
    if let Some(interpreter) = interpreter(program) {
        add_readable(found, interpreter);
    }
}

/// The package a file of a `node_modules` tree belongs to: the nearest folder
/// above it with a `package.json`, below the `node_modules` holding it.
fn package_of(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .take_while(|a| a.file_name().is_some_and(|n| n != "node_modules"))
        .find(|a| a.join("package.json").is_file())
        .map(Path::to_path_buf)
}

/// Upper bound on the packages followed: a CLI depends on a few, never thousands.
const MAX_PACKAGES: usize = 512;

/// Adds the `node_modules` tree of each dependency of `package` (and of theirs)
/// that resolves outside what `found` already holds, as Node resolves it: the
/// first `node_modules/<name>` above the package, links followed.
fn dependencies_outside(package: &Path, found: &mut Vec<PathBuf>) {
    let mut queue = vec![package.to_path_buf()];
    let mut followed = 0;
    while let Some(package) = queue.pop() {
        followed += 1;
        if followed > MAX_PACKAGES {
            break;
        }
        for name in dependency_names(&package) {
            let resolved = package
                .ancestors()
                .filter(|a| a.file_name().is_none_or(|n| n != "node_modules"))
                .map(|a| a.join("node_modules").join(&name))
                .find(|candidate| candidate.is_dir())
                .and_then(|candidate| orcharness_kernel_platform::canonicalize(&candidate).ok());
            let Some(dependency) = resolved else {
                continue;
            };
            if found.iter().any(|f| dependency.starts_with(f)) || !safe_manifest(&dependency) {
                continue;
            }
            let root = outermost_node_modules(&dependency).unwrap_or_else(|| dependency.clone());
            add_readable(found, root);
            queue.push(dependency);
        }
    }
}

const MANIFEST_LIMIT: u64 = 1 << 20;

/// As in the pilot, a dependency without a manifest may still be a package.
/// A pipe, an oversized file or a path we cannot check grants nothing.
fn safe_manifest(package: &Path) -> bool {
    match std::fs::metadata(package.join("package.json")) {
        Ok(info) => info.is_file() && info.len() <= MANIFEST_LIMIT,
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// The names under `dependencies` and `optionalDependencies` of a `package.json`.
fn dependency_names(package: &Path) -> Vec<String> {
    if !safe_manifest(package) {
        return Vec::new();
    }
    let Some(manifest) = read_head(&package.join("package.json"), MANIFEST_LIMIT) else {
        return Vec::new();
    };
    let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&manifest) else {
        return Vec::new();
    };
    ["dependencies", "optionalDependencies"]
        .iter()
        .filter_map(|key| manifest.get(key)?.as_object())
        .flat_map(|names| names.keys())
        // A name is `name` or `@scope/name`, never a way out of `node_modules`.
        .filter(|name| {
            let parts: Vec<&str> = name.split('/').collect();
            parts.len() <= 2
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && *p != "." && *p != "..")
        })
        .cloned()
        .collect()
}

fn read_head(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(std::fs::File::open(path).ok()?, limit),
        &mut bytes,
    )
    .ok()?;
    Some(bytes)
}

/// The program a shim runs: as the shim names it, and resolved.
struct ShimTarget {
    named: PathBuf,
    target: PathBuf,
}

/// The program a pnpm shim runs, as the shim runs it: `"$basedir/<path>"`
/// relative to its folder, beside `"$basedir/node"`; else the path pnpm 11
/// writes in `# cmd-shim-target=<path>`.
fn shim_target(shim: &Path) -> Option<ShimTarget> {
    let head = read_head(shim, 64 * 1024)?;
    if !head.starts_with(b"#!") {
        return None;
    }
    let text = String::from_utf8_lossy(&head);
    // As the first line names it: `/bin/sh` may resolve to `busybox`.
    let mut words = text.strip_prefix("#!")?.lines().next()?.split_whitespace();
    let mut name = words.next()?;
    if name.rsplit('/').next() == Some("env") {
        name = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
    }
    if !matches!(
        name.rsplit('/').next(),
        Some("sh" | "bash" | "dash" | "zsh")
    ) {
        return None;
    }
    let folder = shim.parent()?;
    let marked = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("# cmd-shim-target="))
        .map(|path| PathBuf::from(path.trim()));
    let relative = || {
        text.split("\"$basedir/")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .filter(|path| !matches!(*path, "node" | "node.exe"))
            .map(|path| folder.join(path))
            .find(|path| path.is_file())
    };
    let named = relative().or_else(|| marked.filter(|p| p.is_absolute()))?;
    let target = orcharness_kernel_platform::canonicalize(&named).ok()?;
    (target.is_file() && target != shim).then_some(ShimTarget { named, target })
}

/// The interpreter of a script, resolved: `#!/path/to/node`, or the program
/// `#!/usr/bin/env [-S] node` names, along the login shell's PATH.
fn interpreter(program: &Path) -> Option<PathBuf> {
    let head = read_head(program, 256)?;
    let line = String::from_utf8_lossy(head.strip_prefix(b"#!")?);
    let mut words = line.lines().next()?.split_whitespace();
    let first = Path::new(words.next()?);
    let found = if first.file_name().is_some_and(|n| n == "env") {
        let name = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
        if name.contains('/') {
            PathBuf::from(name)
        } else {
            let path = orcharness_kernel_platform::shell_path::login_path();
            orcharness_kernel_platform::shell_path::find_all(name, &path)
                .into_iter()
                .next()?
        }
    } else {
        first.to_path_buf()
    };
    orcharness_kernel_platform::canonicalize(&found)
        .ok()
        .filter(|p| p.is_file())
}

/// Whether this machine confines [`Services::EngineLoopback`], probed once per
/// process; otherwise why not, in the user's language. Seatbelt does; the Linux
/// backend does when the launcher can give a child a network namespace of its own
/// with its loopback up and an ephemeral port to bind (`--probe-loopback`); an
/// AppContainer never does. Without a wrapper (the bench's container, the SSH host
/// fallback) the child runs unconfined anyway.
pub fn loopback_status() -> Result<(), &'static str> {
    match backend() {
        Some("seatbelt" | CONTAINER | HOST) => Ok(()),
        #[cfg(target_os = "linux")]
        Some(LANDLOCK) => linux::loopback_status(),
        Some(APPCONTAINER) => Err(WINDOWS_LOOPBACK),
        _ => Err(unsupported_reason()),
    }
}

/// Why an AppContainer refuses [`Services::EngineLoopback`].
const WINDOWS_LOOPBACK: &str = "Windows: an engine's loopback refused, the AppContainer \
    exemption needs an administrator and opens every local service";

/// Runs the launcher and exits when this process was started as one; otherwise
/// makes it the launcher of its own children. First line of `main` of every
/// executable that spawns sandboxed children, before any thread is started.
/// Does nothing outside Windows and Linux.
pub fn run_launcher_if_asked() {
    #[cfg(windows)]
    {
        let mut arguments = std::env::args_os().skip(1);
        if arguments.next().as_deref() == Some(OsStr::new(appcontainer::LAUNCH_FLAG)) {
            std::process::exit(appcontainer::launch(arguments) as i32);
        }
        appcontainer::use_self_as_launcher();
    }
    #[cfg(target_os = "linux")]
    {
        let mut arguments = std::env::args_os().skip(1);
        if arguments.next().as_deref() == Some(OsStr::new(linux::LAUNCH_FLAG)) {
            std::process::exit(linux::launch(arguments));
        }
        linux::use_self_as_launcher();
    }
}

/// Forgets what `profile` left in the system once its children are gone: the
/// AppContainer profile on Windows, nothing elsewhere.
pub fn release(profile: &SandboxProfile) {
    #[cfg(windows)]
    appcontainer::release(profile);
    #[cfg(not(windows))]
    let _ = profile;
}

/// `program args…` outside any sandbox, with the user's rights. Only for a task
/// whose owner chose full access: everything else goes through [`command`].
pub fn unconfined_command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
) -> Result<Command, SandboxError> {
    #[cfg(windows)]
    return appcontainer::unconfined_command(program, args);
    #[cfg(not(windows))]
    {
        let mut command = Command::new(program);
        command.args(args);
        Ok(command)
    }
}

/// Points `command` at `home` for its user data and at `temporary` for its
/// temporary files, on top of what the child reads itself. On Windows, the
/// profile they default to is out of reach. Does nothing elsewhere.
pub fn set_home(command: &mut Command, home: &Path, temporary: &Path) {
    #[cfg(windows)]
    appcontainer::set_home(command, home, temporary);
    #[cfg(not(windows))]
    let _ = (command, home, temporary);
}

/// Absolute, resolved path of `program`: as given when it contains a `/`,
/// otherwise the first match in the PATH. Seatbelt needs the real file.
pub fn resolve_program(program: &OsStr) -> Option<PathBuf> {
    find_program(program).and_then(|found| orcharness_kernel_platform::canonicalize(&found).ok())
}

/// Where `program` is, links not followed: as given when it contains a `/`,
/// otherwise the first match in the PATH. A link from a `bin` folder to the
/// real file elsewhere (`npx`, a version manager) says where it is installed.
pub fn find_program(program: &OsStr) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    let names: Vec<std::ffi::OsString> = if cfg!(windows) {
        let mut exe = program.to_owned();
        exe.push(".exe");
        vec![exe, program.to_owned()]
    } else {
        vec![program.to_owned()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

/// `path` as every comparison here takes it: links resolved as far as it exists, the
/// rest appended as is (a folder not made yet is judged where it will be), in its
/// [`plain`] form. An access error on the way is not an absence: it fails closed.
pub fn resolve_existing(path: &Path) -> Result<PathBuf, SandboxError> {
    resolve_through(path, LINK_HOPS)
}

/// Links a path not made yet may go through before [`resolve_existing`] refuses it.
const LINK_HOPS: u32 = 40;

fn resolve_through(path: &Path, hops: u32) -> Result<PathBuf, SandboxError> {
    let refused = |reason: String| SandboxError::Grant(path.to_path_buf(), reason);
    // Relative, it is judged from the current folder, as the granted roots it is
    // compared with are: never left relative when its first folder is missing.
    let path = &std::path::absolute(path).map_err(|e| refused(e.to_string()))?;
    for folder in path.ancestors() {
        let rest = path.strip_prefix(folder).unwrap_or(path);
        let below = |base: PathBuf| match rest.as_os_str().is_empty() {
            true => base,
            false => base.join(rest),
        };
        // A `..` after a folder not made yet leads where that folder will lead, a link
        // perhaps: unknown now, so refused rather than judged in the wrong place.
        let ambiguous = || {
            rest.components()
                .any(|part| part == std::path::Component::ParentDir)
        };
        match orcharness_kernel_platform::canonicalize(folder) {
            Ok(_) if ambiguous() => {
                return Err(refused(
                    "\"..\" after a missing folder: unknown destination".into(),
                ))
            }
            Ok(resolved) => return Ok(plain(below(resolved))),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                // A link whose destination is not made yet: judged where it leads,
                // never under the link's own name, whose folder may be granted.
                if std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_symlink()) {
                    let destination =
                        std::fs::read_link(folder).map_err(|e| refused(e.to_string()))?;
                    if hops == 0 {
                        return Err(refused("too many links to follow".into()));
                    }
                    let destination = match folder.parent() {
                        Some(parent) => parent.join(destination),
                        None => destination,
                    };
                    return resolve_through(&below(destination), hops - 1);
                }
            }
            Err(e) => return Err(SandboxError::Grant(path.to_path_buf(), e.to_string())),
        }
    }
    if path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(refused(
            "\"..\" after a missing folder: unknown destination".into(),
        ));
    }
    Ok(plain(path.to_path_buf()))
}

/// One form for one place: Windows' verbatim prefix (`\\?\`, which the path resolution
/// keeps on long paths only) taken off, so that a long denied root and its short
/// granted parent compare as the same drive. Unchanged anywhere else.
pub fn plain(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(local) => PathBuf::from(local),
        None => path,
    }
}

/// Refuses `root` when it is one of `denied` or holds one, both sides resolved
/// ([`resolve_existing`]), a denied root not made yet included: granted, it would
/// hand the child what the denied root will hold.
pub fn refuse_around(root: &Path, denied: &[PathBuf]) -> Result<(), SandboxError> {
    let resolved = resolve_existing(root)?;
    for held in denied {
        let held = resolve_existing(held)?;
        if held.starts_with(&resolved) {
            return Err(SandboxError::InvalidPath(format!(
                "{} holds {}, which the sandbox must refuse (orcharness account data, personal folders...): launch refused, choose a folder that does not hold it",
                resolved.display(),
                held.display()
            )));
        }
    }
    Ok(())
}

/// Every root `profile` grants against every root it denies ([`refuse_around`]), since
/// no rule takes back part of a granted folder everywhere (Landlock adds grants up, an
/// AppContainer has no deny). Checked for every confined launch ([`command`],
/// [`container_read_only_command`]): a kernel, a sub-agent, a reviewer, an engine, its
/// web search, an MCP server, whatever built it.
pub fn check_profile(profile: &SandboxProfile) -> Result<(), SandboxError> {
    let own = required_roots()?;
    for root in profile.writable.iter().chain(&profile.writable_siblings) {
        refuse_around(root, &profile.denied)?;
        refuse_around(root, &own)?;
    }
    // The user's home alone may hold denied paths (its secret stores, orcharness's
    // data): Landlock grants it around them (`linux::rules::readable_around`). Any other
    // readable root around a denied one stays a mistake, refused.
    let home = cfg!(target_os = "linux")
        .then(orcharness_kernel_platform::home_dir)
        .flatten()
        .and_then(|home| resolve_existing(&home).ok());
    for root in &profile.readable {
        if home.is_some() && resolve_existing(root).ok() == home {
            refuse_denied_root(root, &profile.denied)?;
        } else {
            refuse_around(root, &profile.denied)?;
        }
        refuse_around(root, &own)?;
    }
    Ok(())
}

/// Refuses `root` when it is one of `denied`, links resolved.
fn refuse_denied_root(root: &Path, denied: &[PathBuf]) -> Result<(), SandboxError> {
    let resolved = resolve_existing(root)?;
    for held in denied {
        if resolve_existing(held)? == resolved {
            return refuse_around(root, std::slice::from_ref(held));
        }
    }
    Ok(())
}

/// The roots no confined grant may be or hold whatever the caller denied: on Windows
/// the user's profile as the system knows it, whatever `USERPROFILE` says, and an
/// error when the system cannot tell it, so that no launch, and no task checked
/// before its first write, goes on without it. None elsewhere.
pub fn required_roots() -> Result<Vec<PathBuf>, SandboxError> {
    #[cfg(windows)]
    return profile_roots(user_profile());
    #[cfg(not(windows))]
    Ok(Vec::new())
}

/// The required roots from what the profile lookup gave: the profile, or the refusal
/// when Windows could not tell it.
#[cfg(any(windows, test))]
fn profile_roots(profile: Option<PathBuf>) -> Result<Vec<PathBuf>, SandboxError> {
    profile.map(|profile| vec![profile]).ok_or_else(|| {
        SandboxError::InvalidPath(
            "the user's Windows profile was not found: no confined launch without it".into(),
        )
    })
}

/// The user's profile folder as Windows gives it for this process's token, not as
/// `USERPROFILE` says (unset, wrong, or a profile moved to another drive): `None` when
/// Windows cannot tell.
#[cfg(windows)]
fn user_profile() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handle of this process; `token` is written on success only.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the size, written to `size`.
    unsafe { GetUserProfileDirectoryW(token, std::ptr::null_mut(), &mut size) };
    let mut buffer = vec![0u16; size as usize];
    // SAFETY: `buffer` holds `size` characters, as `size` says.
    let found =
        size > 0 && unsafe { GetUserProfileDirectoryW(token, buffer.as_mut_ptr(), &mut size) } != 0;
    // SAFETY: the token opened above, closed once.
    unsafe { CloseHandle(token) };
    let length = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
    (found && path.is_absolute()).then_some(path)
}

/// Refuses a task folder that holds `data_dir`, orcharness's data and the accounts'
/// logins in it (`codex-home/auth.json`…): granted whole, it would hand them to the
/// sandboxed child, since no rule takes back part of a granted folder everywhere.
/// Before anything of a task is written; [`check_profile`] holds it again at launch.
pub fn refuse_enclosing(folder: &Path, data_dir: &Path) -> Result<(), SandboxError> {
    let folder = resolve_existing(folder)?;
    let data = resolve_existing(data_dir)?;
    if data.starts_with(&folder) {
        return Err(SandboxError::InvalidPath(format!(
            "{} holds orcharness's data ({}), including the accounts' logins: choose a folder that does not hold it",
            folder.display(),
            data.display()
        )));
    }
    Ok(())
}

/// Roots a sandboxed child may never read: every user's files, per-user
/// temporary directories (other apps' caches, clipboard images, the sockets of
/// the session's agents and secret stores), shared /tmp and mounted volumes.
/// Task paths are re-allowed after these rules.
pub fn default_denied_roots() -> Vec<PathBuf> {
    // An AppContainer reads nothing that is not granted to it, but a grant is inherited
    // by all it holds: the user's profile is listed so that no grant holds it whole,
    // as Windows gives it (`check_profile` refuses a launch when it cannot), and as
    // `USERPROFILE` says. The folder of every user's profile is denied too.
    #[cfg(windows)]
    {
        let drive = std::env::var_os("SystemDrive").unwrap_or_else(|| "C:".into());
        let mut users = PathBuf::from(drive);
        users.push("\\Users");
        let mut roots: Vec<PathBuf> = user_profile()
            .into_iter()
            .chain(
                std::env::var_os("USERPROFILE")
                    .filter(|p| !p.is_empty())
                    .map(PathBuf::from),
            )
            .chain([users])
            .collect();
        roots.dedup();
        roots
    }
    #[cfg(not(windows))]
    {
        let system: &[&str] = if cfg!(target_os = "linux") {
            &[
                "/home",
                "/root",
                "/tmp",
                "/var/tmp",
                "/dev/shm",
                "/run/user",
                "/run/media",
                "/media",
                "/mnt",
            ]
        } else {
            &["/Users", "/private/var/folders", "/private/tmp", "/Volumes"]
        };
        let mut roots: Vec<PathBuf> = system.iter().map(PathBuf::from).collect();
        roots.extend(std::env::var_os("HOME").map(PathBuf::from));
        kept_roots(roots)
    }
}

/// Linux keeps a denied root not made yet (`/run/user` before the first login,
/// `/run/media`): its launcher judges it where it will be, so `/run` is never granted
/// whole to a child that outlives its making. Seatbelt resolves each root it denies:
/// only those that exist there.
#[cfg(not(windows))]
fn kept_roots(mut roots: Vec<PathBuf>) -> Vec<PathBuf> {
    if !cfg!(target_os = "linux") {
        roots.retain(|p| p.is_dir());
    }
    roots.dedup();
    roots
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_packaged_program_reads_its_whole_node_modules_tree_and_its_interpreter() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        // pnpm's layout: the package in its store, nested in the global `node_modules`.
        let global = root.join("global/node_modules");
        let package = global.join(".pnpm/tool@1/node_modules/@scope/tool");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        let script = package.join("bin/tool.js");
        std::fs::write(&script, "#!/usr/bin/env -S sh -e\nexit 0\n").unwrap();
        let support = program_support(&script);
        assert_eq!(support[0], global);
        let path = orcharness_kernel_platform::shell_path::login_path();
        let sh = orcharness_kernel_platform::shell_path::find_all("sh", &path)[0].clone();
        assert_eq!(
            support[1..],
            [orcharness_kernel_platform::canonicalize(&sh).unwrap()]
        );

        // An interpreter named by its path; a native binary has none.
        let direct = root.join("direct");
        std::fs::write(&direct, "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            program_support(&direct),
            [orcharness_kernel_platform::canonicalize(Path::new("/bin/sh")).unwrap()]
        );
        let native = root.join("native");
        std::fs::write(&native, b"\xcf\xfa\xed\xfe binary").unwrap();
        assert!(program_support(&native).is_empty());
        // A release folder (Codex's `releases/<version>`) is read as it is.
        assert!(program_support(&root).is_empty());

        let profile = EngineSandbox::default().profile(&script, &[]);
        assert!(profile.readable.contains(&global), "{:?}", profile.readable);
    }

    /// A native program a package manager put in a `node_modules` (Claude Code's platform
    /// package, an ACP agent's binary) reads its tree there too: a tool shipped beside
    /// it (a vendored `rg`) is in it.
    #[test]
    fn a_native_program_inside_node_modules_reads_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let global = root.join("global/node_modules");
        let native = global.join("@scope/tool-linux-x64/bin/tool");
        write(&native, "\x7fELF native");
        write(&global.join("@scope/tool-linux-x64/vendor/rg"), "rg");
        assert_eq!(program_support(&native), [global]);
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_linked_dependency_needs_a_safe_manifest_before_granting_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let cli = root.join("node_modules/cli");
        write(&cli.join("package.json"), r#"{"dependencies":{"dep":"1"}}"#);
        let program = cli.join("tool");
        write(&program, "binary");
        let dependency = root.join("external");
        std::fs::create_dir(&dependency).unwrap();
        std::os::unix::fs::symlink(&dependency, root.join("node_modules/dep")).unwrap();
        assert!(program_support(&program).contains(&dependency));
        let manifest = dependency.join("package.json");
        std::os::unix::fs::symlink("package.json", &manifest).unwrap();
        assert!(!program_support(&program).contains(&dependency));
        std::fs::remove_file(&manifest).unwrap();
        let file = std::fs::File::create(&manifest).unwrap();
        file.set_len((1 << 20) + 1).unwrap();
        assert!(!program_support(&program).contains(&dependency));
        drop(file);
        std::fs::remove_file(&manifest).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&manifest)
            .status()
            .unwrap()
            .success());
        assert!(!program_support(&program).contains(&dependency));
    }

    #[test]
    fn a_pnpm_shim_reads_what_it_runs_its_dependencies_and_the_links_on_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        // pnpm 11's global virtual store: one folder per package, its dependencies
        // linked beside it, the native one an alias of another version.
        let links = root.join("store/links/@scope/tool");
        let tool = links.join("1/h1/node_modules/@scope/tool");
        let native = links.join("1-native/h2/node_modules/@scope/tool");
        write(
            &tool.join("package.json"),
            r#"{"optionalDependencies": {"@scope/tool-native": "npm:@scope/tool@1-native",
                "@scope/tool-other": "1", "../../orcharness": "1", "@scope/root": "1"}}"#,
        );
        // A link out to `/` opens nothing: it is above every denied root.
        std::os::unix::fs::symlink("/", links.join("1/h1/node_modules/@scope/root")).unwrap();
        write(&tool.join("bin/tool.js"), "#!/bin/sh\nexit 0\n");
        write(&native.join("package.json"), "{}");
        write(&native.join("bin/tool"), "native");
        std::os::unix::fs::symlink(
            "../../../../1-native/h2/node_modules/@scope/tool",
            links.join("1/h1/node_modules/@scope/tool-native"),
        )
        .unwrap();
        // PNPM_HOME: the project of the global install, reached through a link.
        let global = root.join("home/global/v11");
        std::fs::create_dir_all(global.join("h1/node_modules/@scope")).unwrap();
        std::os::unix::fs::symlink(&tool, global.join("h1/node_modules/@scope/tool")).unwrap();
        std::os::unix::fs::symlink("h1", global.join("hash")).unwrap();
        let shim = root.join("home/bin/tool");
        let named = "$basedir/../global/v11/hash/node_modules/@scope/tool/bin/tool.js";
        write(
            &shim,
            &format!(
                "#!/bin/sh\nif [ -x \"$basedir/node\" ]; then\n  exec \"$basedir/node\" \"{named}\" \"$@\"\nfi\n\
                 exec node \"{named}\" \"$@\"\n# cmd-shim-target=/elsewhere/tool.js\n"
            ),
        );
        let sh = orcharness_kernel_platform::canonicalize(Path::new("/bin/sh")).unwrap();
        let expected = [
            sh.clone(),
            links.join("1/h1/node_modules"),
            links.join("1-native/h2/node_modules"),
            global.clone(),
        ];
        assert_eq!(program_support(&shim), expected);
        assert!(is_script(&shim) && !is_script(&native.join("bin/tool")));

        // pnpm 11 also writes the target in a comment, which an unknown layout falls back on.
        let marked = root.join("home/bin/marked");
        write(
            &marked,
            &format!(
                "#!/bin/sh\nexec \"$0.real\" \"$@\"\n# cmd-shim-target={}\n",
                native.join("bin/tool").display()
            ),
        );
        assert_eq!(
            program_support(&marked),
            [sh, links.join("1-native/h2/node_modules")]
        );
    }
}

#[cfg(test)]
mod enclosing {
    use super::*;

    /// A task folder that holds the data directory, or is it, is refused; one
    /// beside it or inside it is not.
    #[test]
    fn a_task_folder_holding_the_data_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("var/orcharness");
        let inside = data.join("sessions/a");
        let beside = dir.path().join("var/projet");
        for path in [&inside, &beside] {
            std::fs::create_dir_all(path).unwrap();
        }
        for folder in [dir.path(), &dir.path().join("var"), &data] {
            let error = refuse_enclosing(folder, &data).unwrap_err().to_string();
            assert!(error.contains("orcharness's data"), "{error}");
        }
        for folder in [&inside, &beside] {
            assert!(refuse_enclosing(folder, &data).is_ok(), "{folder:?}");
        }
    }

    /// A denied root not made yet still holds: granting the folder it will be made in
    /// is refused at launch. One whose way cannot be read refuses the launch, never
    /// read as absent.
    #[cfg(unix)]
    #[test]
    fn a_denied_root_to_come_holds_and_an_unreadable_one_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        if crate::testing::backend_or_skip().is_none() || unwrapped() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let granted = dir.path().join("var");
        std::fs::create_dir_all(&granted).unwrap();
        let launch = |denied: PathBuf| {
            let profile = SandboxProfile {
                readable: vec![granted.clone()],
                denied: vec![denied],
                ..EngineSandbox::default().profile(Path::new("/usr"), &[])
            };
            crate::command(Path::new("/bin/true"), &[] as &[&str], &profile).map(drop)
        };
        let error = launch(granted.join("lib/orcharness"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("launch refused"), "{error}");
        let locked = dir.path().join("locked");
        std::fs::create_dir_all(locked.join("inner")).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&locked).is_err();
        let refused = launch(locked.join("inner/data"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root reads through a mode of 000: nothing to tell apart then.
        if unreadable {
            let error = refused.unwrap_err().to_string();
            assert!(error.contains("sandbox rights"), "{error}");
        }
    }

    /// A denied root not made yet stays listed on Linux, so that nothing above it is
    /// granted whole; a relative one is judged from the current folder, never left
    /// relative when its first folder is missing.
    #[test]
    fn future_and_relative_denied_roots_are_kept_and_absolute() {
        #[cfg(target_os = "linux")]
        {
            let absent = PathBuf::from("/run/orcharness-absent-root");
            assert!(kept_roots(vec![absent.clone()]).contains(&absent));
        }
        let relative = resolve_existing(Path::new("orcharness-absent-first/x")).unwrap();
        assert!(relative.is_absolute(), "{relative:?}");
        assert!(relative.ends_with("orcharness-absent-first/x"));
    }

    /// A denied root to come behind a link that leads nowhere yet is judged where the link
    /// leads: a grant of that folder is refused, as it would hold the root once made.
    #[cfg(unix)]
    #[test]
    fn a_future_denied_root_behind_a_dangling_link_is_judged_where_it_leads() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let link = root.join("future");
        std::os::unix::fs::symlink("elsewhere/target/inner", &link).unwrap();
        assert_eq!(
            resolve_existing(&link.join("data")).unwrap(),
            elsewhere.join("target/inner/data")
        );
        assert!(refuse_around(&elsewhere, &[link.join("data")]).is_err());
        // A `..` after a folder not made yet: where it leads is unknown, refused.
        std::os::unix::fs::symlink("elsewhere/missing/../target", root.join("ambiguous")).unwrap();
        assert!(resolve_existing(&root.join("ambiguous/data")).is_err());
        assert!(refuse_around(&elsewhere, &[root.join("ambiguous/data")]).is_err());
        // Links that lead to each other fail closed.
        std::os::unix::fs::symlink(root.join("b"), root.join("a")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("b")).unwrap();
        assert!(resolve_existing(&root.join("a/x")).is_err());
    }

    /// One form for both sides on Windows: the verbatim prefix kept on long paths only
    /// is taken off, a share's included; any other path is left as it is.
    #[test]
    fn a_verbatim_path_compares_as_its_plain_form() {
        let plain = |text: &str| super::plain(PathBuf::from(text));
        assert_eq!(plain(r"\\?\C:\Users\a"), PathBuf::from(r"C:\Users\a"));
        assert_eq!(
            plain(r"\\?\UNC\srv\share\x"),
            PathBuf::from(r"\\srv\share\x")
        );
        assert_eq!(plain("/home/a"), PathBuf::from("/home/a"));
        #[cfg(windows)]
        assert!(plain(r"\\?\C:\Users\a\very\long").starts_with(plain(r"C:\Users\a")));
    }

    /// The profile Windows gives for this process is refused whole and around, even to a
    /// launch that denies nothing itself, whatever `USERPROFILE` says. Not run on Linux.
    #[cfg(windows)]
    #[test]
    fn a_grant_of_or_around_the_system_s_user_profile_is_refused() {
        let profile = user_profile().expect("profile given by Windows");
        let granting = |root: PathBuf| SandboxProfile {
            readable: vec![root],
            denied: Vec::new(),
            ..EngineSandbox::default().profile(Path::new(r"C:\Windows"), &[])
        };
        assert!(check_profile(&granting(profile.clone())).is_err());
        assert!(check_profile(&granting(profile.parent().unwrap().to_path_buf())).is_err());
        assert!(check_profile(&granting(profile.join("projet"))).is_ok());
        assert!(default_denied_roots().contains(&profile));
    }

    /// The roots a task checks before its first write (`required_roots`, also
    /// `check_profile`'s) are the profile the system gives. Not run on Linux.
    #[cfg(windows)]
    #[test]
    fn the_required_roots_are_the_system_s_profile() {
        assert_eq!(
            required_roots().unwrap(),
            [user_profile().expect("profile given by Windows")]
        );
    }

    /// A profile the lookup cannot tell is a refusal, on every platform: what
    /// `required_roots` gives on Windows from `user_profile`'s result. What it proves, no
    /// more: that a task then writes nothing rests on `check_grants` running before its
    /// scratch, which no test here brings about with this refusal (the lookup cannot be
    /// made to fail without a hook in the product code).
    #[test]
    fn a_profile_the_system_cannot_tell_is_a_refusal() {
        let error = profile_roots(None).unwrap_err().to_string();
        assert!(
            error.contains("the user's Windows profile was not found"),
            "{error}"
        );
        let profile = PathBuf::from(r"C:\Users\a");
        assert_eq!(profile_roots(Some(profile.clone())).unwrap(), [profile]);
    }

    /// The user's profile is a denied root on Windows: no grant may hold it whole.
    #[cfg(windows)]
    #[test]
    fn the_user_profile_is_denied_on_windows() {
        // `USERPROFILE` when it is set: the system's profile is denied in any case.
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|p| !p.is_empty()) {
            assert!(default_denied_roots().contains(&PathBuf::from(profile)));
        }
        // Every user's profile too, whatever `USERPROFILE` says.
        assert!(default_denied_roots()
            .iter()
            .any(|root| root.ends_with("Users")));
    }

    /// Every confined launch checks what its profile grants, links resolved: a root
    /// that holds a denied one (a Python prefix around the data, a skills folder whose
    /// link leads around it) is refused, one beneath it is not.
    #[cfg(unix)]
    #[test]
    fn a_launch_granting_a_root_around_a_denied_one_is_refused() {
        if crate::testing::backend_or_skip().is_none() || unwrapped() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("usr-local");
        let data = prefix.join("var/orcharness");
        let account = data.join("codex-home");
        std::fs::create_dir_all(&account).unwrap();
        let skills = dir.path().join("skills");
        std::os::unix::fs::symlink(&prefix, &skills).unwrap();
        let launch = |readable: &Path| {
            let profile = SandboxProfile {
                readable: vec![readable.to_path_buf()],
                denied: vec![data.clone()],
                ..EngineSandbox::default().profile(Path::new("/usr"), &[])
            };
            crate::command(Path::new("/bin/true"), &[] as &[&str], &profile).map(drop)
        };
        for around in [&prefix, &skills, &data] {
            let error = launch(around).unwrap_err().to_string();
            assert!(error.contains("launch refused"), "{around:?}: {error}");
        }
        assert!(launch(&account).is_ok());
    }
}
