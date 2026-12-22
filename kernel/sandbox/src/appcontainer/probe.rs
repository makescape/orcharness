//! Experimental `sandbox.windows_trial_launch`, off by default, written without a Windows
//! machine and never run: a trial launch, a smoke test of the launcher at host start.
//! `hostname.exe` is started through it as a kernel is, and the outcome is only written to
//! the host's log. `available()` stays what it was, so a trial that fails on a working
//! machine refuses nothing (windows.md, "Availability"). Withdrawn after two reviews, then
//! merged off with the findings it still has as known defects (windows.md, "Behind
//! `sandbox.windows_trial_launch` (never run)"): the parent folder is trusted by name, a
//! deadline that kills the launcher can strand a child created suspended and not yet in its
//! job, and the read of a failed launcher's stderr is not bounded.
//!
//! Its folder is `<scratch>\.sandbox-probe\trial-<pid>-<time>`: no task id can name
//! `.sandbox-probe` (`validate_task_id` allows `a-z`, `0-9` and `-` only), the trial
//! folder is created exclusively, and only it is removed. Left behind by a host that dies
//! during the trial: that folder, and the AppContainer profile named after it
//! (`orcharness.kernel.<fingerprint>`: a key under `HKCU\Software\Classes\Local
//! Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings` and
//! `%LOCALAPPDATA%\Packages\orcharness.kernel.<fingerprint>`). Neither runs nor grants
//! anything, and no later trial reuses them. The program dies with the launcher's job,
//! and the launcher with its parent.

use crate::appcontainer::launch::{command, set_home};
use crate::appcontainer::profile::{container_name, delete_within};
use crate::{SandboxError, SandboxProfile, Services};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The whole trial, folder, grants, launch, wait and cleanup, ends within this.
const DEADLINE: Duration = Duration::from_secs(30);
/// The launch must end within what a kernel is given to start (`startup_timeout` of a
/// task, 15 s): slower predicts a kernel that would not start either.
const LAUNCH: Duration = Duration::from_secs(15);
/// Kept for the cleanup, whatever the launch took.
const CLEANUP: Duration = Duration::from_secs(10);
const PARENT: &str = ".sandbox-probe";
/// Readable by every AppContainer, writes nothing, needs no network.
const PROGRAM: &str = r"System32\hostname.exe";
/// What a Windows process cannot start without: the kernel's list (`spawn.rs`).
const ESSENTIALS: [&str; 4] = ["SystemRoot", "windir", "ComSpec", "PATHEXT"];
const ADVICE: &str = "nothing is refused for all that, tasks start as before; if their \
                      kernel fails to start too, install orcharness and Python outside \
                      C:\\Users (an AppContainer reads nothing there) or switch the task to full access";

/// What the trial launch came to ([`windows_diagnosis`]).
#[derive(Debug, Clone)]
pub struct WindowsDiagnosis {
    /// One English sentence for the host's log: the outcome, and what cleanup left.
    pub sentence: String,
    /// The throwaway AppContainer profile the trial used, once it was named; deleted by
    /// the trial unless the sentence says otherwise.
    pub container: Option<String>,
}

enum Outcome {
    Ran(Duration),
    NotTried(String),
    Failed(String),
    TimedOut,
    Cancelled,
}

/// Experimental `sandbox.windows_trial_launch`, never run: starts `hostname.exe` through
/// the AppContainer launcher as a kernel is started, in a throwaway folder under
/// `scratch` that no task id can name, and says what came of it. It decides nothing:
/// [`crate::backend`] and every launch are the same whatever it says. Bounded by one
/// deadline; it also stops early once `cancelled` says so (the host passes its background
/// threads' stop, which nothing sets on Windows: factory reset is refused there first).
pub fn windows_diagnosis(scratch: &Path, cancelled: &dyn Fn() -> bool) -> WindowsDiagnosis {
    let deadline = Instant::now() + DEADLINE;
    let (outcome, container, cleanup) = trial(scratch, deadline, cancelled);
    let sentence = match outcome {
        Outcome::Ran(took) => format!(
            "AppContainer: launcher test passed in {} ms",
            took.as_millis()
        ),
        Outcome::NotTried(why) => {
            format!("the AppContainer launcher test could not be tried: {why}; {ADVICE}")
        }
        Outcome::Failed(why) => {
            format!("the AppContainer launcher test failed: {why}; {ADVICE}")
        }
        Outcome::TimedOut => format!(
            "the AppContainer launcher test did not finish in {} s and was stopped; {ADVICE}",
            LAUNCH.as_secs()
        ),
        Outcome::Cancelled => {
            "the AppContainer launcher test was interrupted by the host's stop or \
             reset"
                .to_owned()
        }
    };
    let sentence = match cleanup.is_empty() {
        true => sentence,
        false => format!("{sentence}; incomplete cleanup: {}", cleanup.join("; ")),
    };
    WindowsDiagnosis {
        sentence,
        container,
    }
}

/// The trial in a folder of its own, then the cleanup of what it created: the
/// AppContainer profile first (named after the folder's resolved path), then the folder
/// and the entries granted on it. Returns what the cleanup could not remove.
fn trial(
    scratch: &Path,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> (Outcome, Option<String>, Vec<String>) {
    let system = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let program = system.join(PROGRAM);
    if !program.is_file() {
        let missing = format!("{} not found", program.display());
        return (Outcome::NotTried(missing), None, Vec::new());
    }
    let parent = scratch.join(PARENT);
    let prepared = std::fs::create_dir_all(&parent)
        .and_then(|()| orcharness_kernel_platform::restrict_dir(&parent));
    if let Err(error) = prepared {
        let error = format!("folder {}: {error}", parent.display());
        return (Outcome::NotTried(error), None, Vec::new());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let folder = parent.join(format!("trial-{}-{nanos:x}", std::process::id()));
    // Exclusive: an existing folder of that name is not ours to use or remove.
    if let Err(error) = std::fs::create_dir(&folder) {
        let error = format!("folder {}: {error}", folder.display());
        return (Outcome::NotTried(error), None, Vec::new());
    }
    let container = orcharness_kernel_platform::canonicalize(&folder)
        .ok()
        .map(|resolved| container_name(&[resolved], Services::None));
    let outcome = match cancelled() {
        true => Outcome::Cancelled,
        false => run(&program, &folder, deadline - CLEANUP, cancelled),
    };
    let mut cleanup = Vec::new();
    if let Some(name) = &container {
        let left = deadline.saturating_duration_since(Instant::now());
        let milliseconds = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
        if let Err(error) = delete_within(name, milliseconds) {
            cleanup.push(format!("AppContainer profile {name} not deleted ({error})"));
        }
    }
    if let Err(error) = std::fs::remove_dir_all(&folder) {
        cleanup.push(format!("folder {} not deleted ({error})", folder.display()));
    }
    (outcome, container, cleanup)
}

fn run(program: &Path, folder: &Path, by: Instant, cancelled: &dyn Fn() -> bool) -> Outcome {
    let profile = SandboxProfile {
        writable: vec![folder.to_path_buf()],
        writable_siblings: Vec::new(),
        write_denied: Vec::new(),
        git_protected: Vec::new(),
        windows_guard: false,
        linux_absent_guard: None,
        readable: Vec::new(),
        denied: Vec::new(),
        services: Services::None,
        loopback_ports: Vec::new(),
        local: None,
    };
    let mut command = match command(program, &[] as &[&str], &profile) {
        Ok(command) => command,
        // The launcher is missing: what `available()` already says.
        Err(SandboxError::Unsupported(why)) => return Outcome::NotTried(why.into()),
        // The grants are part of what a kernel's launch does.
        Err(error) => return Outcome::Failed(error.to_string()),
    };
    // Never the host's environment, which may hold provider keys: a kernel's essentials.
    command.env_clear();
    for name in ESSENTIALS {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    set_home(&mut command, folder, folder);
    command
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let by = by.min(Instant::now() + LAUNCH);
    let started = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Outcome::Failed(format!("launcher not started{}", win32(&error))),
    };
    // Read aside, and never copied to the log: only a Win32 error code is taken from it.
    let stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(stderr) = stderr {
            let _ = stderr.take(64 * 1024).read_to_end(&mut bytes);
        }
        bytes
    });
    let status = loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancelled() => Outcome::Cancelled,
            Ok(None) if Instant::now() >= by => Outcome::TimedOut,
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(error) => Outcome::Failed(format!("waiting for the launcher{}", win32(&error))),
        };
        // Killing the launcher closes its job, and the program with it. The reader is
        // left to end with the pipe, never waited for.
        let _ = child.kill();
        let _ = child.wait();
        return stop;
    };
    if status.success() {
        return Outcome::Ran(started.elapsed());
    }
    let bytes = reader.join().unwrap_or_default();
    let code = status
        .code()
        .map_or_else(|| "no code".to_owned(), |code| format!("code {code}"));
    let error = os_error(&String::from_utf8_lossy(&bytes))
        .map(|code| format!(", Win32 error {code}"))
        .unwrap_or_default();
    Outcome::Failed(format!("the launcher exited with {code}{error}"))
}

fn win32(error: &std::io::Error) -> String {
    error
        .raw_os_error()
        .map(|code| format!(" (Win32 error {code})"))
        .unwrap_or_default()
}

/// The number of the first `os error N` the launcher wrote (`io::Error`'s form), and
/// nothing else of its text.
fn os_error(text: &str) -> Option<i64> {
    let (_, after) = text.split_once("os error ")?;
    let digits: String = after
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}
