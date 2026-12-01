//! The commands that make an environment run outside the sandbox (they download
//! and write it), but with an environment of their own: nothing of the user's
//! (pip configuration and cache, HOME, `~/.config`, PYTHON* variables) is read
//! or written. Only what reaches the network (proxies, certificates) is kept.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Variables kept from termorcharness's environment: how this machine reaches PyPI.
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

/// Runs `command` to its end or for `timeout` at most, then kills it (its
/// process group on Unix). Its standard output, or why it failed.
pub(super) fn run(mut command: Command, timeout: Duration) -> Result<String, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command.spawn().map_err(|e| format!("{program} : {e}"))?;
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
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                kill(&mut child);
                return Err(format!(
                    "{program} : délai de {} s dépassé",
                    timeout.as_secs()
                ));
            }
            Err(error) => {
                kill(&mut child);
                return Err(format!("{program} : {error}"));
            }
        }
    };
    let out = stdout.join().unwrap_or_default();
    let err = stderr.join().unwrap_or_default();
    if status.success() {
        return Ok(out);
    }
    let said = if err.trim().is_empty() { out } else { err };
    Err(format!("{program} ({status}) : {}", tail(said.trim())))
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
