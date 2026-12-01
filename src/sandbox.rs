//! Where bash runs. `Bwrap`: one bubblewrap session per run (new user, mount,
//! pid, net, ipc and uts namespaces), system directories read-only, empty
//! tmpfs for `/`, `/tmp` and `$HOME`, the workdir the only host path writable.
//! Inside, this binary runs as `sandbox-init`: it reads one JSON command per
//! line on stdin, runs it with `bash::run` and answers one JSON line, so
//! background processes outlive a call as without sandbox. The sandbox has
//! no network; init relays its 127.0.0.1 port to the proxy's Unix socket,
//! bound in at `/run/lh/proxy.sock`. `None`: bash runs on the host, with the
//! same relay and tokens (for a harness already inside a task container), but
//! no isolation: bash can read the environment of any process of this user.

use crate::{bash, proxy};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Backend {
    Bwrap,
    None,
}

const INNER_DIR: &str = "/run/lh";

/// Host directories visible read-only in the sandbox. Everything else (home
/// directories, /srv, /var, /mnt, host sockets) is absent.
const SYSTEM_DIRS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt",
];

pub struct Sandbox {
    backend: Backend,
    workdir: PathBuf,
    skills_dir: PathBuf,
    socket: PathBuf,
    credential: String,
    names: Vec<String>,
    /// `None` backend: environment added to bash (proxy and tokens).
    env: Vec<(String, String)>,
    session: Option<Session>,
}

struct Session {
    child: Child,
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
                if let Ok(unix) = UnixStream::connect(&socket) {
                    proxy::splice(unix, tcp);
                }
            });
        }
    });
    Ok(port)
}

/// Environment given to bash on top of the allowlist: the proxy, with the
/// per-run credential the proxy requires, and one placeholder token per secret.
fn extra_env(port: u16, credential: &str, names: &[String]) -> Vec<(String, String)> {
    let url = format!("http://{}:{credential}@127.0.0.1:{port}", proxy::USER);
    let mut env: Vec<(String, String)> = ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]
        .iter()
        .map(|k| (k.to_string(), url.clone()))
        .collect();
    env.extend(names.iter().map(|n| (n.clone(), proxy::token(n))));
    env
}

fn output_json(out: &bash::Output) -> Value {
    json!({
        "text": out.text,
        "exit_code": out.exit_code,
        "timed_out": out.timed_out,
        "duration_ms": out.duration.as_millis() as u64,
    })
}

/// `leanharness sandbox-init <proxy socket> <workdir> <credential> [secret names...]`.
pub fn init(args: &[String]) -> Result<(), String> {
    let [socket, workdir, credential, names @ ..] = args else {
        return Err("usage: sandbox-init <socket> <workdir> <credential> [names...]".into());
    };
    let port = start_relay(PathBuf::from(socket)).map_err(|e| format!("relay: {e}"))?;
    let env = extra_env(port, credential, names);
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line.map_err(|e| e.to_string())?)
            .map_err(|e| format!("bad request: {e}"))?;
        let command = req["command"].as_str().unwrap_or_default();
        let timeout = Duration::from_millis(req["timeout_ms"].as_u64().unwrap_or(0));
        let reply = match bash::run(command, Path::new(workdir), timeout, &env) {
            Ok(out) => output_json(&out),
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
        names: Vec<String>,
    ) -> std::io::Result<Self> {
        let env = match backend {
            Backend::None => extra_env(start_relay(socket.to_path_buf())?, credential, &names),
            Backend::Bwrap => Vec::new(),
        };
        Ok(Sandbox {
            backend,
            workdir: workdir.to_path_buf(),
            skills_dir: skills_dir.to_path_buf(),
            socket: socket.to_path_buf(),
            credential: credential.to_string(),
            names,
            env,
            session: None,
        })
    }

    fn spawn(&self) -> std::io::Result<Session> {
        let exe = std::env::current_exe()?;
        let inner_exe = format!("{INNER_DIR}/leanharness");
        let inner_socket = format!("{INNER_DIR}/proxy.sock");
        let mut cmd = Command::new("bwrap");
        let (w, s) = (&self.workdir, &self.skills_dir);
        cmd.args(["--die-with-parent", "--unshare-all", "--new-session"]);
        // The root is an empty tmpfs: only system directories come from the host.
        for dir in SYSTEM_DIRS {
            match std::fs::read_link(dir) {
                Ok(target) => cmd.arg("--symlink").arg(target).arg(dir),
                Err(_) => cmd.args(["--ro-bind-try", dir, dir]),
            };
        }
        cmd.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
        // An empty $HOME, mounted after the workdir when the workdir contains it.
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute() && h != Path::new("/") && h != w);
        match home {
            Some(h) if h.starts_with(w) => {
                cmd.arg("--bind").args([w, w]).arg("--tmpfs").arg(h);
            }
            Some(h) => {
                cmd.arg("--tmpfs").arg(h).arg("--bind").args([w, w]);
            }
            None => {
                cmd.arg("--bind").args([w, w]);
            }
        }
        if !s.starts_with(w) {
            cmd.arg("--ro-bind-try").args([s, s]);
        }
        cmd.arg("--ro-bind").arg(&exe).arg(&inner_exe);
        cmd.arg("--bind").arg(&self.socket).arg(&inner_socket);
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Session {
            child,
            stdin,
            stdout,
        })
    }

    pub fn exec(&mut self, command: &str, timeout: Duration) -> std::io::Result<bash::Output> {
        if self.backend == Backend::None {
            return bash::run(command, &self.workdir, timeout, &self.env);
        }
        // A command may have killed init: start a fresh session.
        if self
            .session
            .as_mut()
            .is_none_or(|s| !matches!(s.child.try_wait(), Ok(None)))
        {
            self.session = Some(self.spawn()?);
        }
        let s = self.session.as_mut().expect("session");
        let req = json!({"command": command, "timeout_ms": timeout.as_millis() as u64});
        let mut line = String::new();
        let sent = writeln!(s.stdin, "{req}").and_then(|_| s.stdin.flush());
        if sent.is_err() || s.stdout.read_line(&mut line)? == 0 {
            self.session = None;
            return Err(std::io::Error::other("the sandbox exited"));
        }
        let v: Value = serde_json::from_str(&line).map_err(std::io::Error::other)?;
        if let Some(e) = v["error"].as_str() {
            return Err(std::io::Error::other(e.to_string()));
        }
        Ok(bash::Output {
            text: v["text"].as_str().unwrap_or_default().to_string(),
            exit_code: v["exit_code"].as_i64().map(|c| c as i32),
            timed_out: v["timed_out"].as_bool().unwrap_or(false),
            duration: Duration::from_millis(v["duration_ms"].as_u64().unwrap_or(0)),
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(s) = self.session.as_mut() {
            let _ = s.child.kill();
            let _ = s.child.wait();
        }
    }
}
