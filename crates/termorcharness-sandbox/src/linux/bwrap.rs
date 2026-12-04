//! Full confinement through `/usr/bin/bwrap`, where the launcher may not make its
//! own user namespace but bubblewrap may (Ubuntu 23.10 and later with
//! `kernel.apparmor_restrict_unprivileged_userns = 1` and an AppArmor profile that
//! grants `userns` to `/usr/bin/bwrap` alone, as Flatpak, Codex CLI and Claude Code
//! ask for). bwrap makes nothing but a user and a mount namespace that see the whole
//! machine (`--dev-bind / /`); inside, the same launcher does everything it does
//! elsewhere (`run`), its own namespaces nested in bwrap's. Where the profile
//! confines what bwrap runs (`bwrap-userns-restrict`, which denies capabilities to
//! its children), the probe through bwrap fails and the backend falls back to
//! `landlock_only`.
//!
//! Two launchers: the outer one, the process the caller holds, runs bwrap in a
//! process group of its own, which runs the inner one. bwrap passes no signal on
//! and turns a death by a signal into an exit code, so the inner launcher writes
//! its pid and then the program's wait status on a pipe: the outer one passes its
//! signals to that pid (through a pidfd) and ends the way the program ended. When
//! the outer launcher dies, even by `SIGKILL`, bwrap kills the inner one
//! (`--die-with-parent`), whose init dies with it, and the kernel then ends its
//! PID namespace.

use super::landlock_only::open_pidfd;
use super::plan::{SIGCHLD_IGNORED, STATUS_FD};
use super::run::{code, end_like, open_fds, quiet, reset_sigchld};
use std::ffi::OsString;
use std::io::{PipeReader, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};

/// The only bubblewrap trusted: the one an AppArmor profile is attached to.
const BWRAP: &str = "/usr/bin/bwrap";

/// `BWRAP` when it and every folder above it belong to root and nobody else may
/// write them; otherwise why not, for the refusal.
pub(super) fn trusted() -> Result<&'static Path, String> {
    let path = Path::new(BWRAP);
    let untrusted = |why: String| format!("bubblewrap ({BWRAP}) non utilisable : {why}");
    for entry in path.ancestors() {
        let meta = std::fs::symlink_metadata(entry)
            .map_err(|e| untrusted(format!("{} : {e}", entry.display())))?;
        if entry == path && !meta.is_file() {
            return Err(untrusted("pas un fichier ordinaire".into()));
        }
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(untrusted(format!(
                "{} n'appartient pas à root ou est modifiable par d'autres",
                entry.display()
            )));
        }
    }
    Ok(path)
}

/// `launcher` run inside bwrap, which sees the whole machine and dies with its caller.
pub(super) fn wrap(bwrap: &Path, launcher: &Command) -> Command {
    let mut command = Command::new(bwrap);
    command
        .args(["--dev-bind", "/", "/", "--die-with-parent", "--"])
        .arg(launcher.get_program())
        .args(launcher.get_args());
    command
}

/// The outer launcher: runs `inner` (a plan's arguments) through bwrap and ends like
/// its program. Called with no other thread, at the top of `main`.
pub(super) fn run(inner: Vec<OsString>) -> Result<i32, String> {
    let bwrap = trusted()?;
    reset_sigchld();
    let open = open_fds();
    let (status_r, status_w) = std::io::pipe().map_err(|e| format!("tube : {e}"))?;
    // Inherited by bwrap and the inner launcher, which sets it close-on-exec again.
    // SAFETY: plain syscall on an open descriptor.
    if unsafe { libc::fcntl(status_w.as_raw_fd(), libc::F_SETFD, 0) } != 0 {
        return Err(format!("tube : {}", std::io::Error::last_os_error()));
    }
    let mut launcher = this_launcher()?;
    launcher
        .arg(STATUS_FD)
        .arg(status_w.as_raw_fd().to_string());
    if super::run::CALLER_IGNORES_SIGCHLD.load(Ordering::Relaxed) {
        launcher.arg(SIGCHLD_IGNORED);
    }
    launcher.args(inner);
    forward_signals();
    // Out of the caller's group: a terminal's ^C reaches the outer launcher only,
    // which passes it on once.
    let mut child = wrap(bwrap, &launcher)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{BWRAP} : {e}"))?;
    drop(status_w);
    // `open` may hold the pipe's number: the listing's own descriptor, closed since.
    quiet(&open, &[status_r.as_raw_fd()]);
    let status = Status(status_r);
    if let Some(pid) = status.read() {
        follow(pid, &status);
    }
    let bwrap_raw = child
        .wait()
        .map_err(|e| format!("attente de {BWRAP} : {e}"))?
        .into_raw();
    // Read once bwrap ended: whatever the inner launcher wrote is there by now,
    // and a process left holding the pipe cannot keep the launcher waiting.
    status.nonblocking();
    match status.read() {
        Some(raw) => Ok(end_like(raw)),
        // The inner launcher failed before its program ended (its code, 125 for a
        // setup that failed), or bwrap itself did.
        None if libc::WIFSIGNALED(bwrap_raw) => Ok(end_like(bwrap_raw)),
        None => Ok(code(bwrap_raw)),
    }
}

/// This executable as a launcher, as the caller started it: with the launch flag
/// when it is not the launcher binary itself.
fn this_launcher() -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(|e| format!("lanceur introuvable : {e}"))?;
    let mut command = Command::new(exe);
    if let Some(flag) = std::env::args_os()
        .nth(1)
        .filter(|flag| flag == super::LAUNCH_FLAG)
    {
        command.arg(flag);
    }
    Ok(command)
}

/// The pipe the inner launcher writes its pid, then its program's wait status on.
struct Status(PipeReader);

impl Status {
    fn read(&self) -> Option<libc::c_int> {
        let mut bytes = [0u8; 4];
        (&self.0)
            .read_exact(&mut bytes)
            .ok()
            .map(|()| libc::c_int::from_ne_bytes(bytes))
    }

    /// Whether the status is there, or every writer gone: the inner launcher ended.
    fn ready(&self) -> bool {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: plain syscall on one valid pollfd.
        unsafe { libc::poll(&mut poll, 1, 0) != 0 }
    }

    fn nonblocking(&self) {
        // SAFETY: plain syscall on an open descriptor.
        unsafe { libc::fcntl(self.0.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    }
}

/// The inner launcher's pidfd, -1 until known; a stop received before, 0 for none.
static PIDFD: AtomicI32 = AtomicI32::new(-1);
static PENDING: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward(signal: libc::c_int) {
    let pidfd = PIDFD.load(Ordering::Relaxed);
    if pidfd >= 0 {
        // SAFETY: a plain syscall, async-signal-safe.
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, pidfd, signal, 0, 0) };
    } else {
        PENDING.store(signal, Ordering::Relaxed);
    }
}

fn forward_signals() {
    for signal in super::run::FORWARDED {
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

/// Passes signals to the inner launcher `pid` from now on, and the one received
/// before. Its pidfd is trusted only when, once opened, the inner launcher had not
/// ended yet (its status not written, the pipe still held): the pid was still its own.
fn follow(pid: libc::pid_t, status: &Status) {
    let Ok(pidfd) = open_pidfd(pid) else { return };
    // SAFETY: the pidfd is ours from here.
    let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
    if status.ready() {
        return;
    }
    PIDFD.store(pidfd.as_raw_fd(), Ordering::Relaxed);
    // Kept open until the launcher ends.
    std::mem::forget(pidfd);
    let pending = PENDING.swap(0, Ordering::Relaxed);
    if pending != 0 {
        forward(pending);
    }
}

/// The inner launcher's end: its pid now, the program's wait status at the end.
/// Close-on-exec again, so that no program inherits it.
pub(super) struct Report(std::fs::File);

impl Report {
    pub(super) fn open(fd: libc::c_int) -> Result<Self, String> {
        // SAFETY: plain syscall; the descriptor came from the outer launcher.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(format!(
                "{STATUS_FD} {fd} : {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: the descriptor is the inner launcher's alone from here.
        let mut report = Report(unsafe { std::fs::File::from_raw_fd(fd) });
        // SAFETY: plain syscall.
        report.write(unsafe { libc::getpid() });
        Ok(report)
    }

    pub(super) fn fd(&self) -> libc::c_int {
        self.0.as_raw_fd()
    }

    pub(super) fn write(&mut self, value: libc::c_int) {
        use std::io::Write;
        let _ = self.0.write_all(&value.to_ne_bytes());
    }
}
