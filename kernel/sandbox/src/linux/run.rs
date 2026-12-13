//! The launcher itself. Three processes, so that nothing a child starts
//! outlives it and nothing it does reaches the launcher:
//!
//! - the launcher, the process the caller holds, enters new user, mount and
//!   PID namespaces, prepares the mounts (see [`ns`]), starts the init and
//!   passes its signals on, then dies the way the program died;
//! - the init, PID 1 of the namespace, starts the program, reaps the orphans
//!   and exits with it: the kernel then kills whatever is left in the
//!   namespace, `setsid` and double forks included. It dies with the launcher;
//! - the program, confined by Landlock and seccomp just before its exec.
//!
//! An engine with a server of its own (`EngineLoopback`) also gets a network
//! namespace, and two processes more per lane (`egress::Lane`): the egress
//! helper, forked by the launcher before the namespaces, and the forwarder, forked
//! by the init before the program, which reaches the outside through its helper
//! alone.
//!
//! The launcher runs at the top of `main`, before any thread: it may fork,
//! allocate and enter a user namespace (refused to a threaded process), which a
//! `pre_exec` hook in the threaded harness could not.

use super::absent::Placeholders;
use super::bwrap;
use super::egress;
use super::filter;
use super::ns;
use super::plan::{parse, Plan, Request};
use super::rules;
use crate::Services;
use seccompiler::BpfProgram;
use std::ffi::OsString;
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// Exit code of a launch that failed before the program ran.
pub(super) const SETUP_FAILED: i32 = 125;
/// Exit code of the probe's init when the bind by descriptor is refused.
const MOUNT_REFUSED: i32 = 124;
/// Signals passed on to the program, as if the caller had sent them to it.
pub(super) const FORWARDED: [libc::c_int; 7] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGWINCH,
];

/// Runs the launcher with the arguments after its flag; returns its exit code.
pub fn launch(args: impl IntoIterator<Item = OsString>) -> i32 {
    let outcome = match parse(args) {
        Ok(Request::Probe) => probe().map(|()| 0),
        Ok(Request::ProbeLoopback) => probe_loopback().map(|()| 0),
        Ok(Request::ProbeLandlockOnly) => super::landlock_only::probe().map(|()| 0),
        Ok(Request::Run(plan)) if plan.landlock_only => super::landlock_only::run(&plan),
        Ok(Request::Run(plan)) => run(&plan),
        Ok(Request::ViaBwrap(inner)) => bwrap::run(inner),
        Err(error) => Err(error),
    };
    outcome.unwrap_or_else(|reason| {
        eprintln!("orcharness-kernel-sandbox-launch: {reason}");
        SETUP_FAILED
    })
}

/// Everything a launch needs from the machine, on nothing: the namespaces, a
/// /proc of their own, Landlock and seccomp. The parent runs it once before
/// trusting the backend.
fn probe() -> Result<(), String> {
    reset_sigchld();
    let filter = filter::program(Services::None)?;
    ns::enter(false)?;
    let (mut refusal_r, mut refusal_w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    // SAFETY: no other thread exists in the launcher.
    match unsafe { libc::fork() } {
        -1 => return Err(format!("fork: {}", std::io::Error::last_os_error())),
        // The PID 1 of the namespace, which alone may mount its /proc; then what a
        // `.git` beneath a writable root needs at each launch (`ns::protect_git`).
        // Here and not in the launcher: after `unshare(CLONE_NEWPID)` the launcher
        // can start no thread, which the diagnosis of a refusal reads on.
        0 => {
            drop(refusal_r);
            let code = match ns::mount_proc() {
                Err(_) => SETUP_FAILED,
                Ok(()) => match ns::probe_bind() {
                    Ok(()) => 0,
                    Err(refusal) => {
                        let _ = refusal_w.write_all(refusal.as_bytes());
                        MOUNT_REFUSED
                    }
                },
            };
            std::process::exit(code)
        }
        pid => {
            drop(refusal_w);
            match code(wait_child(pid)?) {
                0 => {}
                MOUNT_REFUSED => {
                    let mut refusal = String::new();
                    let _ = refusal_r.read_to_string(&mut refusal);
                    return Err(refusal);
                }
                _ => return Err(ns::PROC_HELP.into()),
            }
        }
    }
    confine(&Plan::nothing(Services::None), &filter)
}

/// What `EngineLoopback` needs besides [`probe`]: a network namespace whose loopback
/// the launcher brings up, and, under its confinement, an ephemeral port bound and
/// reached while a fixed one is refused (Landlock's rule on port 0).
fn probe_loopback() -> Result<(), String> {
    let filter = filter::program(Services::EngineLoopback)?;
    ns::enter(true)?;
    ns::loopback_up()?;
    confine(&Plan::nothing(Services::EngineLoopback), &filter)?;
    let error =
        |e: std::io::Error| format!("ephemeral port in the sandbox's network namespace: {e}");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(error)?;
    TcpStream::connect(listener.local_addr().map_err(error)?).map_err(error)?;
    listener.accept().map_err(error)?;
    match TcpListener::bind((Ipv4Addr::LOCALHOST, 1)) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
        _ => Err("Landlock: a fixed port stays open in the sandbox's network namespace".into()),
    }
}

fn run(plan: &Plan) -> Result<i32, String> {
    // Run by bwrap: the outer launcher learns the pid first (`bwrap`).
    let report = plan.status_fd.map(bwrap::Report::open).transpose()?;
    reset_sigchld();
    if plan.sigchld_ignored {
        CALLER_IGNORES_SIGCHLD.store(true, Ordering::Relaxed);
    }
    let filter = filter::program(plan.services)?;
    let loopback = plan.services == Services::EngineLoopback;
    // In the user's network namespace, before the launcher leaves it.
    // One helper per lane (`egress::Lane`), the forwarded ports' only when there are.
    let mut helpers = Vec::new();
    let mut egress = None;
    if loopback {
        let (channel, pid) = egress::start_helper(plan, egress::Lane::Hosts)?;
        helpers.push(Helper(pid));
        let hosts = egress::HelperEnd::new(channel, pid)?;
        let mut forwarded = None;
        if !plan.loopback_ports.is_empty() {
            let (channel, pid) = egress::start_helper(plan, egress::Lane::Loopback)?;
            helpers.push(Helper(pid));
            forwarded = Some(egress::HelperEnd::new(channel, pid)?);
        }
        egress = Some((hosts, forwarded));
    }
    // Experimental `sandbox.linux_absent_guard`: no registry, nothing made (the flag off).
    // Made before the namespaces, on the real file system; removed when dropped, on any
    // return below, and by `supervise` before the launcher ends like its program.
    let placeholders = match &plan.record {
        None => None,
        Some(registry) => Some(Placeholders::make(registry, &plan.absent, &plan.protected)?),
    };
    ns::enter(loopback)?;
    if loopback {
        ns::loopback_up()?;
    }
    let mut shown: Vec<PathBuf> = plan
        .writable
        .iter()
        .chain(&plan.readable)
        .cloned()
        .collect();
    // The program itself, wherever it is installed: the file a link leads to
    // (a link cannot be bound), the link coming back with its own folder.
    shown.push(
        orcharness_kernel_platform::canonicalize(&plan.program).unwrap_or(plan.program.clone()),
    );
    ns::hide(&plan.denied, &shown)?;
    for path in &plan.protected {
        ns::protect(path)?;
    }
    for path in placeholders.iter().flat_map(Placeholders::to_bind) {
        ns::protect(path)?;
    }
    for path in &plan.git {
        ns::protect_git(path)?;
    }
    let (alive_r, alive_w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let (status_r, status_w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    // Listed now: once the init mounts its /proc, the launcher's own is gone.
    let open = open_fds();
    // SAFETY: no other thread exists in the launcher.
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork: {}", std::io::Error::last_os_error())),
        // The init leaves by `exit`, never dropping the placeholders: the launcher's.
        0 => {
            drop((alive_w, status_r));
            init(plan, &filter, alive_r, status_w, egress)
        }
        pid => {
            let mut gone = vec![alive_r.as_raw_fd(), status_w.as_raw_fd()];
            if let Some((hosts, forwarded)) = &egress {
                gone.extend(hosts.fds());
                gone.extend(forwarded.iter().flat_map(egress::HelperEnd::fds));
            }
            drop((alive_r, status_w, egress));
            let open: Vec<RawFd> = open.into_iter().filter(|fd| !gone.contains(fd)).collect();
            let mut keep = vec![status_r.as_raw_fd(), alive_w.as_raw_fd()];
            keep.extend(placeholders.iter().flat_map(Placeholders::fds));
            keep.extend(report.iter().map(bwrap::Report::fd));
            quiet(&open, &keep);
            Ok(supervise(
                pid,
                helpers,
                status_r,
                alive_w,
                placeholders,
                report,
            ))
        }
    }
}

/// PID 1 of the namespace. Never returns.
fn init(
    plan: &Plan,
    filter: &BpfProgram,
    alive: PipeReader,
    status: PipeWriter,
    egress: Option<(egress::HelperEnd, Option<egress::HelperEnd>)>,
) -> ! {
    // SAFETY: plain syscalls.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        // Out of the caller's process group: a terminal's ^C reaches the
        // launcher only, which passes it on once.
        libc::setpgid(0, 0);
    }
    // The launcher may have died before PDEATHSIG was set: its end is closed then.
    if launcher_gone(&alive) {
        std::process::exit(SETUP_FAILED);
    }
    drop(alive);
    // Before anything waits (the egress lanes): a stop received from now on ends the
    // launch before the program, never lost on a PID 1 without a handler.
    forward_signals(0);
    if let Err(reason) = ns::mount_proc() {
        eprintln!("orcharness-kernel-sandbox-launch: {reason}");
        std::process::exit(SETUP_FAILED);
    }
    let proxy = egress.map(|(hosts, forwarded)| {
        let started = egress::start_forwarders(hosts, forwarded, &plan.loopback_ports);
        stopped_before_the_program(&status);
        started.unwrap_or_else(|reason| {
            eprintln!("orcharness-kernel-sandbox-launch: {reason}");
            std::process::exit(SETUP_FAILED)
        })
    });
    // The forwarded signals held across the fork: none lost between the last check
    // and the program's pid known, none run by the child's copy of the handler.
    let forwarded = signal_set(&FORWARDED);
    // SAFETY: plain syscall on a valid set.
    unsafe { libc::sigprocmask(libc::SIG_BLOCK, &forwarded, std::ptr::null_mut()) };
    stopped_before_the_program(&status);
    // SAFETY: the init has a single thread.
    let program = match unsafe { libc::fork() } {
        -1 => std::process::exit(SETUP_FAILED),
        0 => {
            drop(status);
            // SAFETY: plain syscalls: the program's signals as before the init's.
            unsafe {
                for signal in FORWARDED {
                    libc::signal(signal, libc::SIG_DFL);
                }
                libc::sigprocmask(libc::SIG_UNBLOCK, &forwarded, std::ptr::null_mut());
            }
            std::process::exit(start(plan, filter, proxy));
        }
        program => program,
    };
    FORWARD_TO.store(program, Ordering::Relaxed);
    // SAFETY: plain syscall; a signal held meanwhile now reaches the program.
    unsafe { libc::sigprocmask(libc::SIG_UNBLOCK, &forwarded, std::ptr::null_mut()) };
    quiet(&open_fds(), &[status.as_raw_fd()]);
    std::process::exit(reap(program, status))
}

fn launcher_gone(alive: &PipeReader) -> bool {
    let mut poll = libc::pollfd {
        fd: alive.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd, no wait.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready != 0 && poll.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

/// The program: confined, then executed, reaching HTTPS through the forwarder's
/// `proxy` port when it has one. Returns only on failure.
/// The wait status of our child `pid`; an error if it was not ours to reap any more
/// (`ECHILD`: reaped behind our back, its end unknown), never a status of zero.
pub(super) fn wait_child(pid: libc::pid_t) -> Result<libc::c_int, String> {
    loop {
        let mut raw = 0;
        // SAFETY: plain syscall on our own child.
        if unsafe { libc::waitpid(pid, &mut raw, 0) } == pid {
            return Ok(raw);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("waiting for process {pid}: {error}"));
        }
    }
}

/// Whether the caller ignored SIGCHLD ([`reset_sigchld`]): the program gets it so again.
pub(super) static CALLER_IGNORES_SIGCHLD: AtomicBool = AtomicBool::new(false);

/// An ignored SIGCHLD, inherited from the caller, would have the kernel reap the
/// launcher's and the init's children on its own: `waitpid` would never see them
/// end, and the pid of a child reaped so could be another process's by the time the
/// launcher signals it. Reset to its default before any child, the caller's choice
/// kept for the program ([`start`]). A handler never survives an `exec`: only an
/// ignored SIGCHLD can come in.
pub(super) fn reset_sigchld() {
    // SAFETY: plain syscall, before any child.
    let before = unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    CALLER_IGNORES_SIGCHLD.store(before == libc::SIG_IGN, Ordering::Relaxed);
}

/// Gives the program the caller's SIGCHLD back ([`reset_sigchld`]), right before its exec.
pub(super) fn restore_sigchld() {
    if CALLER_IGNORES_SIGCHLD.load(Ordering::Relaxed) {
        // SAFETY: plain syscall, right before the exec: the caller's disposition back.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    }
}

fn start(plan: &Plan, filter: &BpfProgram, proxy: Option<u16>) -> i32 {
    // SAFETY: plain syscall.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    if let Err(reason) = confine(plan, filter) {
        eprintln!("orcharness-kernel-sandbox-launch: {reason}");
        return SETUP_FAILED;
    }
    let mut command = std::process::Command::new(&plan.program);
    command.args(&plan.args);
    if let Some(port) = proxy {
        let url = format!("http://127.0.0.1:{port}");
        command.env("HTTPS_PROXY", &url).env("https_proxy", &url);
        command
            .env("NO_PROXY", egress::NO_PROXY)
            .env("no_proxy", egress::NO_PROXY);
    }
    restore_sigchld();
    let error = command.exec();
    eprintln!(
        "orcharness-kernel-sandbox-launch: {}: {error}",
        plan.program.display()
    );
    match error.kind() {
        std::io::ErrorKind::NotFound => 127,
        _ => 126,
    }
}

/// Landlock then seccomp, on the calling process and what it executes.
fn confine(plan: &Plan, filter: &BpfProgram) -> Result<(), String> {
    // Root of the namespace (orcharness-kernel run as root) gets no capability back from
    // the exec: any other uid has none after it already.
    let bits = libc::SECBIT_NOROOT | libc::SECBIT_NOROOT_LOCKED;
    // SAFETY: plain syscall.
    if unsafe { libc::prctl(libc::PR_SET_SECUREBITS, bits as libc::c_ulong) } != 0 {
        return Err(format!("securebits: {}", std::io::Error::last_os_error()));
    }
    rules::restrict(plan)?;
    filter::apply(filter)
}

/// Observes an exited child without releasing its PID, disarms forwarding to it
/// and only then reaps it. Only the single-threaded supervisor waits on children.
pub(super) fn wait_and_disarm() -> std::io::Result<(libc::pid_t, libc::c_int)> {
    // SAFETY: a valid siginfo buffer; WNOWAIT leaves the exited child waitable.
    let mut exited: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::waitid(libc::P_ALL, 0, &mut exited, libc::WEXITED | libc::WNOWAIT) };
    if found < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid retrieved a child exit record.
    let pid = unsafe { exited.si_pid() };
    let _ = FORWARD_TO.compare_exchange(pid, 0, Ordering::Relaxed, Ordering::Relaxed);
    let mut raw = 0;
    // SAFETY: waitpid on the exited direct child still owned by this supervisor.
    if unsafe { libc::waitpid(pid, &mut raw, 0) } == pid {
        Ok((pid, raw))
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Reaps every child until the program exits, and passes its wait status on.
fn reap(program: libc::pid_t, mut status: PipeWriter) -> i32 {
    loop {
        match wait_and_disarm() {
            Ok((pid, raw)) if pid == program => {
                let _ = status.write_all(&raw.to_ne_bytes());
                return code(raw);
            }
            Err(error) if error.kind() != std::io::ErrorKind::Interrupted => return SETUP_FAILED,
            _ => {}
        }
    }
}

/// The egress helper, killed and reaped once dropped: on every return of the
/// launcher after its fork, a setup that failed before the init included.
struct Helper(libc::pid_t);

impl Helper {
    /// Reaped already: nothing left to do.
    fn reaped(self) {
        std::mem::forget(self);
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // SAFETY: plain syscalls on our own child. SIGCHLD is not ignored (`run`), so
        // its pid stays its own until reaped here: signalled only while still running.
        unsafe {
            if libc::waitpid(self.0, std::ptr::null_mut(), libc::WNOHANG) == 0 {
                libc::kill(self.0, libc::SIGKILL);
                libc::waitpid(self.0, std::ptr::null_mut(), 0);
            }
        }
    }
}

/// The launcher, once the init is started: passes signals on, waits, reaping the
/// egress `helper` if it ends first, then ends the way the program ended.
fn supervise(
    init: libc::pid_t,
    mut helpers: Vec<Helper>,
    mut status: PipeReader,
    _alive: PipeWriter,
    placeholders: Option<Placeholders>,
    report: Option<bwrap::Report>,
) -> i32 {
    forward_signals(init);
    let own = loop {
        match wait_and_disarm() {
            Ok((pid, raw)) if pid == init => break raw,
            Ok((pid, _)) => {
                if let Some(ended) = helpers.iter().position(|helper| helper.0 == pid) {
                    helpers.swap_remove(ended).reaped();
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return SETUP_FAILED,
        }
    };
    drop(helpers);
    let mut bytes = [0u8; 4];
    let raw = match status.read_exact(&mut bytes) {
        Ok(()) => libc::c_int::from_ne_bytes(bytes),
        // The init died first (killed with the launcher's group, or crashed).
        Err(_) => own,
    };
    // Nothing runs in the namespace any more: before the signal below ends the launcher.
    drop(placeholders);
    if let Some(mut report) = report {
        report.write(raw);
    }
    end_like(raw)
}

/// Ends the launcher the way the program ended: by its signal, else with its code.
pub(super) fn end_like(raw: libc::c_int) -> i32 {
    if libc::WIFSIGNALED(raw) {
        let signal = libc::WTERMSIG(raw);
        // SAFETY: plain syscalls; the caller then sees the program's signal.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::kill(libc::getpid(), signal);
        }
    }
    code(raw)
}

pub(super) fn code(raw: libc::c_int) -> i32 {
    if libc::WIFEXITED(raw) {
        libc::WEXITSTATUS(raw)
    } else if libc::WIFSIGNALED(raw) {
        128 + libc::WTERMSIG(raw)
    } else {
        SETUP_FAILED
    }
}

/// Only the program holds the caller's pipes: an end left open in the
/// launcher or the init would hold back the EOF the caller waits for.
/// Standard error stays, for the launcher's own messages.
pub(super) fn quiet(open: &[RawFd], keep: &[RawFd]) {
    for fd in open {
        if *fd > 2 && !keep.contains(fd) {
            // SAFETY: closing a descriptor no Rust value owns any more.
            unsafe { libc::close(*fd) };
        }
    }
    // Opened after the closing, so that its number is in no list.
    if let Ok(null) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
    {
        // SAFETY: plain syscalls on open descriptors.
        unsafe {
            for fd in [0, 1] {
                if !keep.contains(&fd) {
                    libc::dup2(null.as_raw_fd(), fd);
                }
            }
        }
    }
}

pub(super) fn open_fds() -> Vec<RawFd> {
    std::fs::read_dir("/proc/self/fd")
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

static FORWARD_TO: AtomicI32 = AtomicI32::new(0);
/// A stop the init got before its program ran ([`STOPS`]), 0 for none.
static STOP: AtomicI32 = AtomicI32::new(0);
/// The forwarded signals that end a launch not started yet.
const STOPS: [libc::c_int; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];

extern "C" fn forward(signal: libc::c_int) {
    let pid = FORWARD_TO.load(Ordering::Relaxed);
    if pid > 0 {
        // SAFETY: kill is async-signal-safe.
        unsafe { libc::kill(pid, signal) };
    } else if STOPS.contains(&signal) {
        STOP.store(signal, Ordering::Relaxed);
    }
}

/// The stop the init got before its program ran, if any: what it waits on gives up.
pub(super) fn stop_requested() -> Option<libc::c_int> {
    let signal = STOP.load(Ordering::Relaxed);
    (signal != 0).then_some(signal)
}

/// Ends the init, its program never started, when a stop came: the launcher then
/// ends as if the program had been killed by it.
fn stopped_before_the_program(status: &PipeWriter) {
    if let Some(signal) = stop_requested() {
        // A wait status of a process killed by `signal`.
        let _ = (&*status).write_all(&signal.to_ne_bytes());
        std::process::exit(128 + signal);
    }
}

fn signal_set(signals: &[libc::c_int]) -> libc::sigset_t {
    // SAFETY: an empty set filled with valid signal numbers.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in signals {
            libc::sigaddset(&mut set, *signal);
        }
        set
    }
}

pub(super) fn forward_signals(pid: libc::pid_t) {
    FORWARD_TO.store(pid, Ordering::Relaxed);
    for signal in FORWARDED {
        // SAFETY: a zeroed sigaction with a valid handler and an empty mask.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = forward as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// `fork(2)` for a test: the child's pid, 0 in the child; panics when it fails, so that
/// no test ever signals the `-1` a failed fork returns (every process of the user).
#[cfg(test)]
pub(super) fn fork_for_test() -> libc::pid_t {
    // SAFETY: the caller's child only runs what its test gives it.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    pid
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child the kernel reaped on its own (SIGCHLD ignored) is an error, never the
    /// status of zero a probe would read as a success. In a forked child: the
    /// disposition is per process.
    #[test]
    fn a_child_reaped_behind_our_back_is_an_error() {
        let child = fork_for_test();
        if child == 0 {
            // SAFETY: plain syscalls in the child.
            unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
            let grandchild = unsafe { libc::fork() };
            if grandchild < 0 {
                unsafe { libc::_exit(2) };
            }
            if grandchild == 0 {
                unsafe { libc::_exit(7) };
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            let code = match wait_child(grandchild) {
                Err(reason) if reason.contains("waiting for process") => 0,
                _ => 1,
            };
            unsafe { libc::_exit(code) };
        }
        assert_eq!(code(wait_child(child).unwrap()), 0);
        let ordinary = fork_for_test();
        if ordinary == 0 {
            unsafe { libc::_exit(7) };
        }
        assert_eq!(code(wait_child(ordinary).unwrap()), 7);
    }

    #[test]
    fn reaping_the_forwarded_child_disarms_the_signal_target() {
        let supervisor = fork_for_test();
        if supervisor == 0 {
            reset_sigchld();
            let child = fork_for_test();
            if child == 0 {
                // SAFETY: exit only this test subprocess.
                unsafe { libc::_exit(0) };
            }
            forward_signals(child);
            let waited = wait_and_disarm();
            let disarmed = FORWARD_TO.load(Ordering::Relaxed) == 0;
            let good = waited.is_ok_and(|(pid, raw)| pid == child && code(raw) == 0) && disarmed;
            // SAFETY: exit only the fake supervisor.
            unsafe { libc::_exit(i32::from(!good)) };
        }
        assert_eq!(code(wait_child(supervisor).unwrap()), 0);
    }

    /// A stop sent to the init while it waits for its egress lanes is not lost: the
    /// wait gives up at once and the stop is there to end the launch. In a forked
    /// child, standing for the init: the handlers are per process.
    #[test]
    fn a_stop_during_the_lanes_wait_ends_it_at_once() {
        let child = fork_for_test();
        if child == 0 {
            forward_signals(0);
            // SAFETY: plain syscalls in the child.
            let init = unsafe { libc::getpid() };
            let sender = unsafe { libc::fork() };
            if sender < 0 {
                unsafe { libc::_exit(2) };
            }
            if sender == 0 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                unsafe {
                    libc::kill(init, libc::SIGTERM);
                    libc::_exit(0);
                }
            }
            // A lane that never answers.
            let (never, _kept) = std::io::pipe().unwrap();
            let started = std::time::Instant::now();
            let ready = super::super::egress::readable_for_test(never.as_raw_fd());
            let quick = started.elapsed() < std::time::Duration::from_secs(3);
            let code = match (ready, quick, stop_requested()) {
                (false, true, Some(libc::SIGTERM)) => 0,
                _ => 1,
            };
            unsafe { libc::_exit(code) };
        }
        let raw = wait_child(child).unwrap();
        assert!(libc::WIFEXITED(raw), "killed by its stop: {raw}");
        assert_eq!(libc::WEXITSTATUS(raw), 0);
    }
}
