//! Confinement without namespaces: the fallback of the product's backend where
//! unprivileged user namespaces are refused (Ubuntu 23.10 and later with
//! `kernel.apparmor_restrict_unprivileged_userns=1`, a container's seccomp
//! profile), and the read-only kernel of the bench container (feature
//! `container`). Landlock needs no privilege once `no_new_privs` is set.
//!
//! The same plan and Landlock rules as with namespaces (`rules`), applied in the
//! caller's namespaces, with what the namespaces held taken over where it can be,
//! and said lost where it cannot ([`LOST`], in the status every client reads):
//!
//! - Files: the rules of `rules::restrict`, every right of ABI 6 required. A
//!   protected path beneath a writable root cannot be bound read-only: the root
//!   is granted around it (`rules::writable_around`), so its folder takes no new
//!   entry and the whole `.git` stays read-only. A denied root is not hidden:
//!   its names and sizes stay visible to `stat`, never its content.
//! - Metadata Landlock leaves to a file it lets read or a denied root it cannot
//!   hide (mode, owner, extended attributes read or written, times): refused by
//!   seccomp (`filter::programs_without_namespaces`), everywhere. So is any new
//!   namespace (`unshare`, `setns`, `clone` with a namespace flag, `clone3`).
//! - Network: Landlock's TCP rules and seccomp's socket families, as with
//!   namespaces. An engine with a server of its own (`EngineLoopback`) is
//!   refused ([`LOOPBACK_REFUSED`]): without a network namespace, Landlock filters
//!   TCP by port, never by address, and cannot keep the server's ephemeral port
//!   to the engine alone.
//! - Processes: the Landlock scopes of ABI 6 (no signal, no abstract Unix socket
//!   outside the domain), Landlock's own ptrace rule, and seccomp against
//!   tracing, another process's memory or limits. No PID namespace: a keeper
//!   between the launcher and the program, a child subreaper in a group of its
//!   own, kills every descendant left when the program ends or the launcher dies
//!   (`run`), `setsid` included; the kernel cannot leave the keeper's group.
//! - Capabilities: all dropped (bounding set when it can be, ambient, then
//!   effective, permitted and inheritable), `no_new_privs`: root in a
//!   container gets none back at `exec`.
//! - Descriptors: only the standard streams and the kernel's channel (3 and 4)
//!   survive into the program.

use super::launcher::{launcher_command, resolve};
use super::plan::{Plan, PROBE_LANDLOCK_ONLY};
use super::rules::{kernel_abi, SCOPED_ABI};
use super::run::{
    end_like, forward_signals, open_fds, quiet, reset_sigchld, restore_sigchld, SETUP_FAILED,
};
use super::{filter, rules};
use crate::{SandboxError, SandboxProfile, Services};
use seccompiler::BpfProgram;
use std::ffi::OsStr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::OnceLock;

/// Descriptors the program keeps: the standard streams, and the two of a
/// kernel's channel (`orcharness-kernel-python` hands them down as 3 and 4).
const KEPT_FDS: libc::c_int = 5;

/// What the fallback loses against the namespaces, as the status says it.
pub(crate) const LOST: &str = "Lost against the full confinement: \
    1) the refused roots (personal folders, /tmp, /run/user) are not hidden, \
    only unreadable: the names, sizes, dates and permissions of their entries stay visible to \
    `stat`, never their content nor their extended attributes; \
    2) the machine's other processes stay visible (`ps`, /proc/<pid>/cmdline); \
    3) a protected path under a writable folder (.env, .git) is held only by taking away \
    direct writes in its folder: at the worktree root and in each folder leading \
    to a protected path, nothing can be created, deleted or renamed, the whole .git is \
    read-only (git add and git commit fail in the kernel), and a root file \
    the host replaces by renaming during the launch is no longer writable there until the \
    next one; \
    4) chmod, chown, utime and extended attributes (read or written) refused everywhere, working \
    folder included; \
    5) an engine with a local server (loopback, OpenCode) refused under the engine sandbox; \
    6) without a PID namespace, a keeper kills all the program's descendants when it \
    ends or its launcher dies, `setsid` included: only a keeper killed itself (by its \
    pid or its group, which orcharness never targets) lets them live";

/// Why `Services::EngineLoopback` is refused without namespaces.
pub(crate) const LOOPBACK_REFUSED: &str = "Linux: partial confinement, without a network \
    namespace: Landlock filters TCP by port and not by address, it cannot keep the \
    ephemeral port of an engine's local server to that engine without opening it to the whole machine; \
    loopback refused";

/// The status of the fallback: partial, why (the namespaces' own refusal, which
/// names the sysctl or the step that failed), and what is lost.
pub(crate) fn partial(cause: &str) -> String {
    let cause = cause.strip_prefix("Linux: ").unwrap_or(cause);
    format!(
        "Linux: partial confinement (Landlock and seccomp, without namespaces). Cause: \
         {cause}. {LOST}"
    )
}

/// The refusal for the kernel's answer to the Landlock version query.
pub(super) fn refusal(abi: &std::io::Result<i32>) -> Option<String> {
    match abi {
        Ok(abi) if *abi >= SCOPED_ABI => None,
        Ok(abi) => Some(format!(
            "Linux: Landlock ABI {abi}, ABI {SCOPED_ABI} is needed (kernel 6.12 or later) \
             to confine without namespaces: its scopes hold signals and abstract Unix \
             sockets"
        )),
        Err(error) if error.raw_os_error() == Some(libc::EOPNOTSUPP) => Some(
            "Linux: Landlock is built into the kernel but disabled at boot (`lsm=`)"
                .to_owned(),
        ),
        Err(error) => Some(format!(
            "Linux: Landlock unavailable ({error}): kernel without Landlock, or call refused by the \
             container's seccomp profile"
        )),
    }
}

/// Whether this machine confines without namespaces, checked once per process by
/// a real launch of the confinement; otherwise why.
pub(crate) fn status() -> Result<(), &'static str> {
    static STATUS: OnceLock<Result<(), &'static str>> = OnceLock::new();
    *STATUS.get_or_init(|| check().map_err(|reason| &*Box::leak(reason.into_boxed_str())))
}

fn check() -> Result<(), String> {
    if let Some(refusal) = refusal(&kernel_abi()) {
        return Err(refusal);
    }
    let mut probe =
        launcher_command().ok_or("Linux: confinement launcher not found next to the executable")?;
    let output = probe
        .arg(PROBE_LANDLOCK_ONLY)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Linux: launcher unreachable: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    let detail = detail
        .strip_prefix("orcharness-kernel-sandbox-launch: ")
        .unwrap_or(detail);
    Err(if detail.is_empty() {
        format!(
            "Linux: confinement without namespaces refused ({})",
            output.status
        )
    } else {
        format!("Linux: {detail}")
    })
}

/// Builds `program args…` wrapped in the launcher without namespaces. Refused:
/// files written by name (Seatbelt only, as with namespaces) and the loopback of
/// an engine ([`LOOPBACK_REFUSED`]).
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    if profile.services == Services::EngineLoopback {
        return Err(SandboxError::Unsupported(LOOPBACK_REFUSED));
    }
    if !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "files written by name (writable_siblings) under Seatbelt only",
        ));
    }
    status().map_err(SandboxError::Unsupported)?;
    let mut plan = resolve(program, args, profile)?;
    plan.landlock_only = true;
    let mut command =
        launcher_command().ok_or(SandboxError::Unsupported("confinement launcher not found"))?;
    command.args(plan.to_args());
    Ok(command)
}

/// The launcher's probe: the whole confinement on nothing, then a check that a
/// signal to the caller is refused (the scope holds).
pub(crate) fn probe() -> Result<(), String> {
    let plan = Plan {
        writable: Vec::new(),
        readable: Vec::new(),
        protected: Vec::new(),
        git: Vec::new(),
        absent: Vec::new(),
        record: None,
        denied: Vec::new(),
        services: Services::None,
        loopback_ports: Vec::new(),
        program: PathBuf::new(),
        args: Vec::new(),
        landlock_only: true,
        via_bwrap: false,
        status_fd: None,
        sigchld_ignored: false,
    };
    let filters = filter::programs_without_namespaces(Services::None)?;
    // Before the confinement, as the keeper does it: unconfined.
    keeper_signals_a_child()?;
    confine(&plan, &filters)?;
    // SAFETY: plain syscalls; signal 0 only checks the permission.
    let refused = unsafe { libc::kill(libc::getppid(), 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if !refused {
        return Err("Landlock: the signal scope does not hold".into());
    }
    Ok(())
}

/// What the keeper needs to end its program whatever happens: a pidfd of a child
/// (`pidfd_open`) and a signal through it (`pidfd_send_signal`), tried on a child of
/// the probe that waits to be killed. Refused (a seccomp profile, a kernel without
/// them): no fallback, rather than launches that would all fail.
fn keeper_signals_a_child() -> Result<(), String> {
    reset_sigchld();
    // SAFETY: the launcher has a single thread; the child only waits.
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(format!("fork: {}", std::io::Error::last_os_error()));
    }
    if child == 0 {
        loop {
            // SAFETY: waits for the probe's signal.
            unsafe { libc::pause() };
        }
    }
    let pidfd = open_pidfd(child);
    let sent = pidfd.as_ref().map_err(String::clone).and_then(|pidfd| {
        // SAFETY: a pidfd just opened.
        let sent = unsafe { pidfd_kill(*pidfd) };
        if sent == 0 {
            Ok(())
        } else {
            Err(pidfd_refused("pidfd_send_signal"))
        }
    });
    // SAFETY: reset_sigchld keeps this child ours until the explicit wait even
    // when the probe's caller ignored SIGCHLD.
    unsafe {
        if sent.is_err() {
            libc::kill(child, libc::SIGKILL);
        }
        if let Ok(pidfd) = pidfd {
            libc::close(pidfd);
        }
    }
    let waited = super::run::wait_child(child);
    sent.and(waited.map(drop))
}

/// `pidfd_open(pid)`, or why not.
pub(super) fn open_pidfd(pid: libc::pid_t) -> Result<libc::c_int, String> {
    // SAFETY: plain syscall.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as libc::c_int;
    if pidfd < 0 {
        return Err(pidfd_refused("pidfd_open"));
    }
    Ok(pidfd)
}

fn pidfd_refused(call: &str) -> String {
    format!(
        "{call} refused ({}): the keeper of the confinement without namespaces could not \
         stop its program",
        std::io::Error::last_os_error()
    )
}

/// Runs the program confined and ends like it, through a keeper: the launcher (the
/// process the caller holds) forks the keeper and passes its signals to it; the keeper,
/// unconfined, in a process group of its own and a child subreaper, forks the program,
/// passes the signals on and, once the program ends, kills every descendant left
/// (orphans come back to it, `setsid` or not). When the launcher dies first, even by
/// `SIGKILL` (an engine's caller kills that pid alone), the keeper gets [`orphaned`]
/// (`PR_SET_PDEATHSIG`) and kills them all the same. Only a keeper killed itself, by
/// its own pid or group, which nothing of orcharness signals, leaves them.
pub(crate) fn run(plan: &Plan) -> Result<i32, String> {
    if plan.services == Services::EngineLoopback {
        return Err(LOOPBACK_REFUSED.into());
    }
    let filters = filter::programs_without_namespaces(plan.services)?;
    close_inherited()?;
    reset_sigchld();
    // SAFETY: plain syscall.
    let launcher = unsafe { libc::getpid() };
    // SAFETY: no other thread exists in the launcher.
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork: {}", std::io::Error::last_os_error())),
        0 => std::process::exit(keep(plan, &filters, launcher)),
        keeper => {
            // Only the program holds the caller's pipes and the kernel's channel.
            quiet(&open_fds(), &[]);
            forward_signals(keeper);
            wait_program(keeper, || false).map(end_like)
        }
    }
}

/// Set by [`orphaned`]: the launcher is gone.
static ORPHANED: AtomicBool = AtomicBool::new(false);
/// A pidfd of the keeper's program once forked, -1 before: what [`on_orphaned`] kills
/// at once. A pidfd names that process alone: once it is reaped, a signal through it
/// fails (`ESRCH`) and never reaches another process given the same pid.
static PROGRAM: AtomicI32 = AtomicI32::new(-1);
/// Tests only: a descriptor the keeper writes its program's pid to, then pauses
/// before its wait, so that a test kills the launcher in that window.
#[cfg(test)]
static PAUSE_BEFORE_WAIT: AtomicI32 = AtomicI32::new(-1);

/// The keeper's signal when the launcher dies: one no caller forwards.
fn orphaned() -> libc::c_int {
    libc::SIGRTMIN()
}

/// Kills the program from the handler itself (async-signal-safe), wherever the
/// keeper is: a notice that only set a flag could come while it is not waiting yet,
/// or right after it reaped an orphan, and be lost until the program ends by itself.
/// The program's end then wakes the wait, and every other descendant goes after it.
extern "C" fn on_orphaned(_: libc::c_int) {
    ORPHANED.store(true, Ordering::SeqCst);
    let pidfd = PROGRAM.load(Ordering::SeqCst);
    if pidfd >= 0 {
        // SAFETY: a raw syscall, async-signal-safe, on a pidfd this process owns until
        // it exits; a program reaped already only makes it fail.
        unsafe { pidfd_kill(pidfd) };
    }
}

/// `pidfd_send_signal(pidfd, SIGKILL)`, 0 when sent.
///
/// # Safety
/// `pidfd` is a descriptor the caller owns.
unsafe fn pidfd_kill(pidfd: libc::c_int) -> libc::c_long {
    libc::syscall(
        libc::SYS_pidfd_send_signal,
        pidfd,
        libc::SIGKILL,
        std::ptr::null::<libc::siginfo_t>(),
        0,
    )
}

/// The keeper's side of [`run`]: the program's parent until every descendant is gone.
fn keep(plan: &Plan, filters: &[BpfProgram], launcher: libc::pid_t) -> i32 {
    // SAFETY: a zeroed sigaction with a valid handler and an empty mask, without
    // SA_RESTART: the wait below returns at once.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_orphaned as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(orphaned(), &action, std::ptr::null_mut());
        libc::prctl(libc::PR_SET_PDEATHSIG, orphaned() as Arg, NONE, NONE, NONE);
        // The launcher may have died before PDEATHSIG was set.
        if libc::getppid() != launcher {
            return SETUP_FAILED;
        }
        // Out of the caller's group: a `killpg` of the launcher's reaches the keeper
        // through PDEATHSIG, never before it could clean up.
        libc::setpgid(0, 0);
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, ON, NONE, NONE, NONE) != 0 {
            eprintln!(
                "orcharness-kernel-sandbox-launch: reaping the descendants: {}",
                std::io::Error::last_os_error()
            );
            return SETUP_FAILED;
        }
    }
    // SAFETY: plain syscall.
    let keeper = unsafe { libc::getpid() };
    // SAFETY: the keeper has a single thread.
    let program = match unsafe { libc::fork() } {
        -1 => return SETUP_FAILED,
        0 => std::process::exit(start(plan, filters, keeper)),
        program => program,
    };
    let pidfd = match open_pidfd(program) {
        Ok(pidfd) => pidfd,
        Err(reason) => {
            // SAFETY: plain syscall on our own child, not reaped yet.
            unsafe { libc::kill(program, libc::SIGKILL) };
            end_descendants();
            // Straight to descriptor 2, whoever captures `eprintln!` in this process.
            let line = format!("orcharness-kernel-sandbox-launch: {reason}\n");
            let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
            return SETUP_FAILED;
        }
    };
    PROGRAM.store(pidfd, Ordering::SeqCst);
    // A notice that came before the pidfd was known: the handler could not kill it.
    if ORPHANED.load(Ordering::SeqCst) {
        // SAFETY: our own pidfd.
        unsafe { pidfd_kill(pidfd) };
    }
    forward_signals(program);
    #[cfg(test)]
    let kept = [pidfd, PAUSE_BEFORE_WAIT.load(Ordering::SeqCst)];
    #[cfg(not(test))]
    let kept = [pidfd];
    quiet(&open_fds(), &kept);
    if !kept.contains(&libc::STDERR_FILENO) {
        // SAFETY: setup has finished. The keeper no longer writes diagnostics.
        unsafe { libc::close(libc::STDERR_FILENO) };
    }
    #[cfg(test)]
    paused_before_wait(program);
    let ended = wait_program(program, || ORPHANED.load(Ordering::SeqCst));
    end_descendants();
    match ended {
        Ok(raw) => end_like(raw),
        Err(_) => SETUP_FAILED,
    }
}

/// Tests only: [`PAUSE_BEFORE_WAIT`].
#[cfg(test)]
fn paused_before_wait(program: libc::pid_t) {
    let fd = PAUSE_BEFORE_WAIT.load(Ordering::SeqCst);
    if fd >= 0 {
        let pid = program.to_ne_bytes();
        // SAFETY: a write of a local buffer to a descriptor the test opened.
        unsafe { libc::write(fd, pid.as_ptr().cast(), pid.len()) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ORPHANED.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the launcher did not exit"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// The program's side of [`run`]: confined, then executed. Returns only on failure.
fn start(plan: &Plan, filters: &[BpfProgram], keeper: libc::pid_t) -> i32 {
    // SAFETY: plain syscalls.
    unsafe {
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL as Arg,
            NONE,
            NONE,
            NONE,
        )
    };
    // The keeper may have died before PDEATHSIG was set.
    if unsafe { libc::getppid() } != keeper {
        return SETUP_FAILED;
    }
    if let Err(reason) = confine(plan, filters) {
        eprintln!("orcharness-kernel-sandbox-launch: {reason}");
        return SETUP_FAILED;
    }
    restore_sigchld();
    let error = Command::new(&plan.program).args(&plan.args).exec();
    eprintln!(
        "orcharness-kernel-sandbox-launch: {}: {error}",
        plan.program.display()
    );
    match error.kind() {
        std::io::ErrorKind::NotFound => 127,
        _ => 126,
    }
}

/// The wait status of the program, reaping the orphans that come back meanwhile;
/// an error once `stop` says so after a signal.
fn wait_program(program: libc::pid_t, stop: impl Fn() -> bool) -> Result<libc::c_int, String> {
    loop {
        match super::run::wait_and_disarm() {
            Ok((pid, raw)) if pid == program => return Ok(raw),
            Err(error) if error.kind() != std::io::ErrorKind::Interrupted => {
                return Err(format!("waiting for the program: {error}"));
            }
            _ => {}
        }
        if stop() {
            return Err("launcher gone".into());
        }
    }
}

/// Kills and reaps every child of the keeper until none is left: what the
/// program left behind comes back to the subreaper as its parents die.
fn end_descendants() {
    loop {
        let children = children();
        for pid in &children {
            // SAFETY: plain syscall on our own child, not reaped yet.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        // Blocks only on children just killed: one that cannot be listed is left.
        let flags = if children.is_empty() {
            libc::WNOHANG
        } else {
            0
        };
        // SAFETY: plain syscall.
        let reaped = unsafe { libc::waitpid(-1, std::ptr::null_mut(), flags) };
        let interrupted = std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
        if reaped == 0 || (reaped < 0 && !interrupted) {
            return;
        }
    }
}

/// The keeper's children, from each of its threads' `children` file.
fn children() -> Vec<libc::pid_t> {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
        .flat_map(|text| {
            text.split_whitespace()
                .filter_map(|pid| pid.parse().ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Descriptors, capabilities, `no_new_privs`, Landlock, then seccomp, in that
/// order: dropping capabilities needs the syscalls seccomp refuses afterwards.
fn confine(plan: &Plan, filters: &[BpfProgram]) -> Result<(), String> {
    close_inherited()?;
    drop_capabilities()?;
    // SAFETY: plain syscall.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, ON, NONE, NONE, NONE) } != 0 {
        return Err(format!("no_new_privs: {}", std::io::Error::last_os_error()));
    }
    rules::restrict(plan)?;
    filters.iter().try_for_each(filter::apply)
}

/// Closes every descriptor above the kept ones: a writable file of the task
/// opened by the caller without close-on-exec would bypass Landlock, which
/// checks at `open`. `close_range` (Linux 5.9), else the list in /proc; an error
/// when neither can be done.
fn close_inherited() -> Result<(), String> {
    let first = KEPT_FDS as libc::c_uint;
    // SAFETY: plain syscall on descriptors no Rust value owns.
    if unsafe { libc::syscall(libc::SYS_close_range, first, libc::c_uint::MAX, 0) } == 0 {
        return Ok(());
    }
    let open: Vec<libc::c_int> = std::fs::read_dir("/proc/self/fd")
        .map_err(|e| format!("inherited descriptors: {e}"))?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    for fd in open.into_iter().filter(|fd| *fd >= KEPT_FDS) {
        // SAFETY: closing a descriptor no Rust value owns (the listing's own is closed).
        unsafe { libc::close(fd) };
    }
    Ok(())
}

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: libc::c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

const CAPABILITY_VERSION_3: u32 = 0x2008_0522;
/// The kernel reads every prctl argument as an `unsigned long`: never an `int`
/// through the variadic call.
type Arg = libc::c_ulong;
const NONE: Arg = 0;
const ON: Arg = 1;

/// Every capability gone, for this process and what it executes: the ambient
/// set, then effective, permitted and inheritable. With `no_new_privs`, an
/// `exec` gives back nothing the old permitted set lacks (`commoncap.c`), root
/// included. The bounding set is emptied too when this process may (root in a
/// container holds CAP_SETPCAP by default), as a second lock.
fn drop_capabilities() -> Result<(), String> {
    let error = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    // SAFETY: plain prctl calls with integer arguments.
    unsafe {
        if libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as Arg,
            NONE,
            NONE,
            NONE,
        ) != 0
        {
            return Err(error("ambient capabilities"));
        }
        // PR_CAPBSET_READ fails (EINVAL) past the last capability of this kernel.
        for cap in 0..=Arg::from(u8::MAX) {
            match libc::prctl(libc::PR_CAPBSET_READ, cap, NONE, NONE, NONE) {
                held if held < 0 => break,
                1 => {
                    // Refused without CAP_SETPCAP: the permitted set below still goes.
                    libc::prctl(libc::PR_CAPBSET_DROP, cap, NONE, NONE, NONE);
                }
                _ => {}
            }
        }
    }
    let header = CapHeader {
        version: CAPABILITY_VERSION_3,
        pid: 0,
    };
    let none = [CapData {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];
    // SAFETY: a v3 header and the two data words it reads.
    if unsafe { libc::syscall(libc::SYS_capset, &header, none.as_ptr()) } != 0 {
        return Err(error("capabilities"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refuses one syscall to this isolated process and what it starts.
    fn refuse_pidfd_call(syscall: libc::c_long, all_threads: bool) {
        use seccompiler::{SeccompAction, SeccompFilter};
        let rules = [(syscall, Vec::new())].into_iter().collect();
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            std::env::consts::ARCH.try_into().unwrap(),
        )
        .unwrap();
        let program: BpfProgram = filter.try_into().unwrap();
        if all_threads {
            seccompiler::apply_filter_all_threads(&program).unwrap();
        } else {
            seccompiler::apply_filter(&program).unwrap();
        }
    }

    /// Set in the child of the test below, which runs alone without `pidfd_open`.
    const PIDFD_REFUSED_CHILD: &str = "ORCHARNESS_KERNEL_TEST_PIDFD_REFUSED";

    /// Without `pidfd_open` the keeper could not end its program: the probe of the
    /// mode without namespaces refuses it, with the call named, so the status never
    /// says the fallback works while every launch would fail. Run in a child of its
    /// own: the filter stays on the process.
    #[test]
    fn without_pidfd_open_the_mode_without_namespaces_is_refused_by_its_probe() {
        const NAME: &str = "linux::landlock_only::tests::without_pidfd_open_the_mode_without_namespaces_is_refused_by_its_probe";
        if std::env::var_os(PIDFD_REFUSED_CHILD).is_none() {
            if let Err(reason) = status() {
                crate::testing::skip(reason);
                return;
            }
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(PIDFD_REFUSED_CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{stdout}");
            assert!(stdout.contains("1 passed"), "{stdout}");
            return;
        }
        refuse_pidfd_call(libc::SYS_pidfd_open, true);
        let refused = check().unwrap_err();
        println!("{refused}");
        assert!(refused.contains("pidfd_open refused"), "{refused}");
    }

    #[test]
    fn without_pidfd_send_signal_the_partial_probe_names_the_refusal() {
        const NAME: &str = "linux::landlock_only::tests::without_pidfd_send_signal_the_partial_probe_names_the_refusal";
        if std::env::var_os(PIDFD_REFUSED_CHILD).is_none() {
            if let Err(reason) = status() {
                crate::testing::skip(reason);
                return;
            }
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(PIDFD_REFUSED_CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}"
            );
            return;
        }
        refuse_pidfd_call(libc::SYS_pidfd_send_signal, true);
        let refused = keeper_signals_a_child().unwrap_err();
        assert!(refused.contains("pidfd_send_signal refused"), "{refused}");
    }

    /// The keeper's own branch: `pidfd_open` refused after the program was forked. The
    /// program is killed with whatever it started, the launch fails, and stderr says why.
    #[test]
    fn a_keeper_without_pidfd_kills_its_program_and_says_why() {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        if let Err(reason) = status() {
            crate::testing::skip(reason);
            return;
        }
        let marker = format!("9{}.71", std::process::id());
        let (mut err_r, err_w) = std::io::pipe().unwrap();
        // SAFETY: plain query.
        let me = unsafe { libc::getpid() };
        let keeper = super::super::run::fork_for_test();
        if keeper == 0 {
            // SAFETY: plain syscall in the child: its stderr is the pipe.
            unsafe { libc::dup2(err_w.as_raw_fd(), 2) };
            refuse_pidfd_call(libc::SYS_pidfd_open, false);
            let mut plan = Plan::nothing(Services::None);
            plan.program = PathBuf::from("/bin/sleep");
            plan.args = vec![marker.clone().into()];
            plan.landlock_only = true;
            let filters = filter::programs_without_namespaces(Services::None).unwrap();
            std::process::exit(keep(&plan, &filters, me));
        }
        drop(err_w);
        let raw = super::super::run::wait_child(keeper).unwrap();
        let mut said = String::new();
        err_r.read_to_string(&mut said).unwrap();
        assert_eq!(super::super::run::code(raw), SETUP_FAILED, "{said}");
        assert!(said.contains("pidfd_open refused"), "{said}");
        let left = Command::new("pgrep")
            .args(["-f", &format!("^/bin/sleep {marker}$")])
            .output()
            .unwrap();
        assert!(
            left.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&left.stdout)
        );
    }

    /// The launcher killed while its keeper has forked the program but does not wait
    /// yet: the notice kills the program anyway, never left until it ends by itself.
    /// In forked children standing for the launcher and its keeper.
    #[test]
    fn a_launcher_killed_before_its_keeper_waits_still_ends_the_program() {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        if let Err(reason) = status() {
            crate::testing::skip(reason);
            return;
        }
        let (mut pid_r, pid_w) = std::io::pipe().unwrap();
        let launcher = super::super::run::fork_for_test();
        if launcher == 0 {
            PAUSE_BEFORE_WAIT.store(pid_w.as_raw_fd(), Ordering::SeqCst);
            // SAFETY: plain syscalls in the child.
            let me = unsafe { libc::getpid() };
            if unsafe { libc::fork() } == 0 {
                let mut plan = Plan::nothing(Services::None);
                plan.program = PathBuf::from("/bin/sleep");
                plan.args = vec!["30".into()];
                plan.landlock_only = true;
                let filters = filter::programs_without_namespaces(Services::None).unwrap();
                std::process::exit(keep(&plan, &filters, me));
            }
            loop {
                // SAFETY: waits for the test's SIGKILL.
                unsafe { libc::pause() };
            }
        }
        drop(pid_w);
        let mut pid = [0u8; 4];
        pid_r.read_exact(&mut pid).unwrap();
        let program = libc::pid_t::from_ne_bytes(pid);
        // SAFETY: a signal to our own child, then its reaping.
        unsafe { libc::kill(launcher, libc::SIGKILL) };
        super::super::run::wait_child(launcher).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // SAFETY: signal 0 only checks that the pid exists (the keeper reaps it).
        while unsafe { libc::kill(program, 0) } == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_ne!(
            unsafe { libc::kill(program, 0) },
            0,
            "program {program} outlives its launcher"
        );
    }

    #[test]
    fn a_kernel_without_scopes_is_refused_with_what_to_expect() {
        let says = |abi| refusal(&abi).unwrap_or_default();
        let old = says(Ok(5));
        assert!(old.contains("ABI 5") && old.contains("6.12"), "{old}");
        let disabled = says(Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)));
        assert!(disabled.contains("lsm="), "{disabled}");
        // ENOSYS, or EPERM from a container's seccomp profile: refused, never run.
        for errno in [libc::ENOSYS, libc::EPERM] {
            let missing = says(Err(std::io::Error::from_raw_os_error(errno)));
            assert!(missing.contains("unavailable"), "{missing}");
        }
        assert!(refusal(&Ok(SCOPED_ABI)).is_none());
        assert!(refusal(&Ok(10)).is_none());
    }

    #[test]
    fn the_loopback_of_an_engine_and_files_by_name_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let profile = SandboxProfile {
            writable: vec![dir.path().to_path_buf()],
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            git_protected: Vec::new(),
            windows_guard: false,
            linux_absent_guard: None,
            readable: Vec::new(),
            denied: Vec::new(),
            services: Services::EngineLoopback,
            loopback_ports: Vec::new(),
            local: None,
        };
        let refused = command(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap_err();
        assert!(refused.to_string().contains("loopback"), "{refused}");
        let by_name = SandboxProfile {
            services: Services::Engine,
            writable_siblings: vec![dir.path().join("x.json")],
            ..profile
        };
        let refused = command(Path::new("/bin/true"), &[] as &[&str], &by_name).unwrap_err();
        assert!(
            refused.to_string().contains("writable_siblings"),
            "{refused}"
        );
    }

    #[test]
    fn the_partial_status_says_its_cause_and_what_is_lost() {
        let said = partial("Linux: /proc/self/uid_map: Operation not permitted (os error 1)");
        assert!(said.starts_with("Linux: partial confinement"), "{said}");
        assert!(said.contains("Cause: /proc/self/uid_map"), "{said}");
        for lost in ["stat", ".git", "chmod", "loopback", "setsid"] {
            assert!(said.contains(lost), "{lost}: {said}");
        }
    }
}
