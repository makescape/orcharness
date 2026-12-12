//! A single-use handoff of the service's ACP environment to its user's SSH terminal.
use super::TerminalLogin;
use orcharness_kernel_platform::terminal::shell_quote;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const OFFER_LIFETIME: Duration = Duration::from_secs(300);
const MAX_PAYLOAD: usize = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize)]
struct Login {
    program: String,
    args: Vec<String>,
    dir: PathBuf,
    env: Vec<(String, String)>,
}

fn text(value: &std::ffi::OsStr) -> io::Result<String> {
    value
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("login setting is not UTF-8"))
}

pub(super) fn prepare(command: &Command, helper: &Path) -> io::Result<TerminalLogin> {
    let login = Login {
        program: text(command.get_program())?,
        args: command.get_args().map(text).collect::<io::Result<_>>()?,
        dir: command
            .get_current_dir()
            .ok_or_else(|| io::Error::other("login directory missing"))?
            .to_owned(),
        env: command
            .get_envs()
            .filter_map(|(name, value)| value.map(|value| (name, value)))
            .map(|(name, value)| Ok((text(name)?, text(value)?)))
            .collect::<io::Result<_>>()?,
    };
    let directory = tempfile::Builder::new()
        .prefix("orch-login-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let socket = directory.path().join("socket");
    let script = directory.path().join("login.sh");
    let listener = crate::daemon::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let contents = format!(
        "#!/bin/sh\nexec {} terminal-login {}\n",
        shell_quote(&text(helper.as_os_str())?),
        shell_quote(&text(socket.as_os_str())?)
    );
    std::fs::write(&script, contents)?;
    let path = text(script.as_os_str())?;
    let bytes = serde_json::to_vec(&login)?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(io::Error::other(
            "login environment exceeds the handoff limit",
        ));
    }
    std::thread::Builder::new()
        .name("acp-login".into())
        .spawn(move || {
            let _keep = directory;
            if let Ok(mut stream) = accept(listener, OFFER_LIFETIME) {
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let _ = stream.write_all(&bytes);
            }
        })?;
    Ok(TerminalLogin {
        terminal: None,
        command: format!("sh {}", shell_quote(&path)),
        error: None,
        script: path,
    })
}

fn accept(listener: UnixListener, lifetime: Duration) -> io::Result<UnixStream> {
    let deadline = Instant::now() + lifetime;
    let mut readiness = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let millis = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        let timeout = i32::try_from(millis).unwrap_or(i32::MAX);
        // SAFETY: the listener outlives poll and the single descriptor is writable.
        match unsafe { libc::poll(&mut readiness, 1, timeout) } {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "login was not requested",
                ))
            }
            n if n > 0 => return listener.accept().map(|(stream, _)| stream),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

fn private_socket(path: &Path) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("login socket directory missing"))?;
    let directory = std::fs::symlink_metadata(dir)?;
    let socket = std::fs::symlink_metadata(path)?;
    // SAFETY: this reads the effective uid and changes no process state.
    let uid = unsafe { libc::geteuid() };
    if !directory.is_dir()
        || directory.uid() != uid
        || directory.mode() & 0o077 != 0
        || !socket.file_type().is_socket()
        || socket.uid() != uid
        || socket.mode() & 0o077 != 0
    {
        return Err(io::Error::other("login handoff is not private"));
    }
    Ok(())
}

/// Receives the service's login in the user's terminal, then replaces this helper with it.
pub fn run_terminal_login(socket: &Path) -> io::Result<()> {
    let expired =
        || io::Error::other("the sign-in command expired or was already used; request it again");
    private_socket(socket).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            expired()
        } else {
            error
        }
    })?;
    let stream = UnixStream::connect(socket).map_err(|_| expired())?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    let mut bytes = Vec::new();
    stream
        .take(MAX_PAYLOAD as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(io::Error::other(
            "login environment exceeds the handoff limit",
        ));
    }
    let login: Login = serde_json::from_slice(&bytes).map_err(|_| expired())?;
    let mut command = Command::new(login.program);
    orcharness_kernel_engine_acp::apply_inherited_env(&mut command);
    command
        .args(login.args)
        .current_dir(login.dir)
        .envs(login.env);
    for (name, default) in [
        ("TERM", "xterm-256color"),
        ("COLORTERM", ""),
        ("LANG", "en_US.UTF-8"),
    ] {
        let value = std::env::var_os(name).unwrap_or_else(|| default.into());
        command.env(name, value);
    }
    Err(command.exec())
}
