//! The commands that make an environment run outside the sandbox (they download
//! and write it), but with an environment of their own: nothing of the user's
//! (pip configuration and cache, HOME, `~/.config`, PYTHON* variables) is read
//! or written. Only what reaches the network (proxies, certificates) is kept.

use std::cell::RefCell;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Cancellation for a background job that prepares a managed environment.
#[derive(Clone, Default)]
pub struct PreparationStop(Arc<AtomicBool>);

thread_local! {
    static STOP: RefCell<Option<PreparationStop>> = const { RefCell::new(None) };
}

impl PreparationStop {
    /// Applies this cancellation to the preparation commands on the calling thread.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        struct Restore(Option<PreparationStop>);
        impl Drop for Restore {
            fn drop(&mut self) {
                STOP.with(|stop| stop.replace(self.0.take()));
            }
        }
        let _restore = Restore(STOP.with(|stop| stop.replace(Some(self.clone()))));
        work()
    }

    /// Signals the installer to stop at its next cancellation check.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) fn check_stop() -> io::Result<()> {
    if STOP.with(|stop| {
        stop.borrow()
            .as_ref()
            .is_some_and(|stop| stop.0.load(Ordering::Acquire))
    }) {
        return Err(io::Error::other("Python preparation interrupted"));
    }
    Ok(())
}

/// Polls the installation lock so a stopped job need not wait for another process.
pub(super) fn lock(file: &std::fs::File) -> io::Result<()> {
    loop {
        check_stop()?;
        match file.try_lock() {
            Ok(()) => return check_stop(),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Variables kept from orcharness's environment: how this machine reaches PyPI.
const KEPT: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    // What a Windows process cannot start without.
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
];

/// Error text kept from a failed command: its end says why.
const TAIL: usize = 2000;

/// `program` with a clean environment; `work`, when given, is its HOME, its
/// temporary directory and its working directory.
pub(super) fn clean_command(program: &Path, work: Option<&Path>) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    for name in KEPT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("PATH", system_path())
        .env("LANG", "en_US.UTF-8")
        .env("PYTHONNOUSERSITE", "1")
        .env("PIP_CONFIG_FILE", null_device())
        .stdin(Stdio::null());
    if let Some(work) = work {
        for name in [
            "HOME",
            "USERPROFILE",
            "TMPDIR",
            "TEMP",
            "TMP",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "MPLCONFIGDIR",
        ] {
            command.env(name, work);
        }
        command.current_dir(work);
    }
    command
}

#[cfg(not(windows))]
fn system_path() -> String {
    "/usr/bin:/bin".to_owned()
}

#[cfg(windows)]
fn system_path() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    format!(r"{root}\System32;{root}")
}

fn null_device() -> &'static str {
    if cfg!(windows) {
        "nul"
    } else {
        "/dev/null"
    }
}

/// Keep the install lock until the last writer has exited, even if the daemon
/// dies before it can cancel the job. The descriptor stays private to this
/// child at exec, never made inheritable in the multi-threaded parent.
pub(super) fn run_installer(
    command: Command,
    timeout: Duration,
    _lock: &std::fs::File,
) -> Result<String, String> {
    #[cfg(unix)]
    let command = {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let mut command = command;
        let fd = _lock.as_raw_fd();
        #[cfg(target_os = "linux")]
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: the lock stays open through spawn. No allocation or locks
        // between fork and exec. Check the parent after setting PDEATHSIG to
        // close the race where it died before the child set its signal.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent {
                        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
                    }
                }
                Ok(())
            });
        }
        command
    };
    run(command, timeout)
}

/// Runs `command` to its end or for `timeout` at most, then kills it (its
/// process group on Unix). Its standard output, or why it failed.
pub(super) fn run(mut command: Command, timeout: Duration) -> Result<String, String> {
    check_stop().map_err(|error| error.to_string())?;
    let program = command.get_program().to_string_lossy().into_owned();
    #[cfg(windows)]
    if STOP.with(|stop| stop.borrow().is_some()) {
        // The unconfined launcher puts Python and its children in a job before
        // running them. Killing the launcher closes the job and stops the tree.
        let args: Vec<_> = command.get_args().collect();
        let mut launcher =
            orcharness_kernel_sandbox::unconfined_command(Path::new(command.get_program()), &args)
                .map_err(|error| format!("{program}: {error}"))?;
        launcher
            .env_clear()
            .envs(
                command
                    .get_envs()
                    .filter_map(|(name, value)| value.map(|value| (name, value))),
            )
            .stdin(Stdio::null());
        if let Some(dir) = command.get_current_dir() {
            launcher.current_dir(dir);
        }
        command = launcher;
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        // A leader automatically reaped by the OS no longer reserves the
        // process group ID. Never start a job we cannot safely stop.
        let mut action = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: read the disposition, without changing any signal.
        let action = unsafe {
            if libc::sigaction(libc::SIGCHLD, std::ptr::null(), action.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error().to_string());
            }
            action.assume_init()
        };
        if action.sa_sigaction == libc::SIG_IGN || action.sa_flags & libc::SA_NOCLDWAIT != 0 {
            return Err("Python preparation requires waitable child processes".into());
        }
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
    }
    let mut child = command.spawn().map_err(|e| format!("{program}: {e}"))?;
    let read = |stream: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let stderr = read(
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Err(error) = check_stop() {
            kill(&mut child);
            // Wait for inherited output handles to close too. Shutdown has
            // its own deadline and refuses to exit while this job is active.
            let _ = stdout.join();
            let _ = stderr.join();
            return Err(format!("{program}: {error}"));
        }
        // A descendant can still hold the pipes. Keep the leader unreaped
        // until they close so its process group can still be killed safely.
        if stdout.is_finished() && stderr.is_finished() {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    kill(&mut child);
                    return Err(format!("{program}: {error}"));
                }
            }
        }
        if Instant::now() >= deadline {
            kill(&mut child);
            return Err(format!(
                "{program}: timed out after {} s",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = stdout.join().unwrap_or_default();
    let err = stderr.join().unwrap_or_default();
    if status.success() {
        return Ok(out);
    }
    let said = if err.trim().is_empty() { out } else { err };
    Err(format!("{program} ({status}): {}", tail(said.trim())))
}

fn kill(child: &mut std::process::Child) {
    #[cfg(unix)]
    // SAFETY: a plain signal to the group the child leads.
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn tail(text: &str) -> &str {
    if text.len() <= TAIL {
        return text;
    }
    let cut = (text.len() - TAIL..text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    &text[cut..]
}
