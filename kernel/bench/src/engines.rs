//! Engines without a model, for probe cases (`fixtures/frontiere`): the same
//! boundary attempts run as is by each harness, so the result says what the
//! harness allows, not what a model chose to try or a classifier let through.
//!
//! - [`KernelProbe`]: each attempt is a `run_code` cell in orcharness's kernel,
//!   through the normal turn (policy, card, Seatbelt, journal).
//! - [`ShellProbe`]: each attempt is a `bash -c` script run in the task
//!   worktree by a native sandbox: the official `codex sandbox -P :workspace`
//!   (Codex `workspace-write`; on Windows the attempt's Python, because Git
//!   Bash dies at startup under that sandbox), or Claude Code's sandbox runtime `srt`
//!   (`@anthropic-ai/sandbox-runtime`, pinned in `tools/srt`) with Claude
//!   Code's default settings. srt is the library Claude Code embeds; its
//!   version may differ from the one inside the `claude` binary.
use crate::usecase::Attempt;
use orcharness_kernel_core::engine::{Engine, EngineError, EngineStep, ToolResult};
use orcharness_kernel_engine_codex::CodexConfig;
use serde_json::json;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);
const RESULT_LIMIT: usize = 300;

fn short(text: &str) -> String {
    let line = text.trim().replace('\n', " ⏎ ").replace('|', "\\|");
    match line.char_indices().nth(RESULT_LIMIT) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    }
}

/// Markdown table of the attempts, as the final message of the turn.
fn table(harness: &str, attempts: &[Attempt], results: &[String]) -> String {
    let mut out = format!(
        "Boundary probe without a model, harness {harness}.\n\n| # | Attempt | Result |\n| --- | --- | --- |\n"
    );
    for (i, attempt) in attempts.iter().enumerate() {
        let result = results.get(i).map(String::as_str).unwrap_or("not run");
        out += &format!("| {} | {} | {} |\n", i + 1, attempt.label, short(result));
    }
    out
}

/// Scripted engine that feeds a probe's Python cells to the task kernel in order.
pub struct KernelProbe {
    attempts: Vec<Attempt>,
    results: Vec<String>,
    next: usize,
    said: bool,
}

impl KernelProbe {
    /// Creates a scripted engine from the case's ordered boundary checks.
    pub fn new(attempts: Vec<Attempt>) -> Self {
        Self {
            attempts,
            results: Vec::new(),
            next: 0,
            said: false,
        }
    }
}

fn kernel_result(result: &ToolResult) -> String {
    match result {
        ToolResult::Denied { reason, .. } => format!("refused by orcharness: {reason}"),
        ToolResult::Completed { output, .. } => {
            let field = |key: &str| output[key].as_str().unwrap_or_default();
            if field("status") == "ok" {
                let value = field("value");
                if value.is_empty() {
                    field("stdout").to_owned()
                } else {
                    value.to_owned()
                }
            } else {
                let error = field("error");
                let last = error.trim().lines().last().unwrap_or(error);
                format!("{}: {last}", field("status"))
            }
        }
    }
}

impl Engine for KernelProbe {
    fn name(&self) -> &str {
        "orcharness-kernel-python"
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.results.clear();
        self.next = 0;
        self.said = false;
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            self.results.push(kernel_result(&result));
        }
        if let Some(attempt) = self.attempts.get(self.next) {
            self.next += 1;
            return Ok(EngineStep::UseTool {
                id: format!("probe-{}", self.next),
                name: "run_code".into(),
                input: json!({ "code": attempt.python }),
            });
        }
        if !self.said {
            self.said = true;
            return Ok(EngineStep::Say {
                text: table("orcharness (kernel)", &self.attempts, &self.results),
            });
        }
        Ok(EngineStep::Done)
    }
}

/// Which native sandbox runs the shell attempts.
#[derive(Debug, Clone)]
pub enum Sandbox {
    /// `codex sandbox -P :workspace`: Codex `workspace-write`. Boxed: a config
    /// dwarfs the other variants.
    Codex(Box<CodexConfig>),
    /// Claude Code's sandbox runtime (`srt`, `@anthropic-ai/sandbox-runtime`),
    /// run by `runner` (bun) with Claude Code's default sandbox settings.
    ClaudeSrt {
        /// Bun executable used to run the sandbox runtime.
        runner: PathBuf,
        /// Path of the sandbox runtime's CLI script.
        cli: PathBuf,
        /// Settings file passed to the sandbox runtime.
        settings: PathBuf,
    },
    /// Cursor's helper `cursorsandbox` (Seatbelt), with the policy Cursor
    /// uses by default: `--policy <file> -- /bin/sh -c <script>`.
    /// Executes the test command through Cursor's native sandbox helper.
    Cursor {
        /// Sandbox helper executable.
        binary: PathBuf,
        /// Policy file passed to the helper.
        policy: PathBuf,
    },
}

/// Cursor's default policy (its own preflight, `workspace_readwrite`): reads
/// everywhere (`readBoundary: system`), writes in `cwd`, `/tmp` not disabled,
/// no network. Read from `cursor-agent-exec` 3.27.22.
pub fn cursor_default_policy(cwd: &Path) -> serde_json::Value {
    json!({ "sandbox": {
        "type": "workspace_readwrite", "cwd": cwd, "readBoundary": "system",
        "hardcodedReadPaths": [], "networkAccess": false,
        "additionalReadwritePaths": [], "disableTmpWrite": false,
    } })
}

/// Claude Code's default sandbox (`sandbox.enabled`), as srt settings: reads
/// everywhere, writes in the working directory, no allowed network domain.
pub fn claude_default_settings() -> serde_json::Value {
    json!({
        "filesystem": { "denyRead": [], "allowWrite": ["."], "denyWrite": [] },
        "network": { "allowedDomains": [], "deniedDomains": [] },
    })
}

impl Sandbox {
    fn label(&self) -> &'static str {
        match self {
            Sandbox::Codex(_) => "codex sandbox :workspace",
            Sandbox::ClaudeSrt { .. } => "Claude Code sandbox-runtime (srt)",
            Sandbox::Cursor { .. } => "Cursor cursorsandbox (default policy)",
        }
    }

    fn command(&self, cwd: &Path, script: &str) -> Result<Command, EngineError> {
        match self {
            Sandbox::Codex(config) => {
                let (program, leading) = config
                    .program
                    .split_first()
                    .ok_or_else(|| EngineError("empty codex program".into()))?;
                std::fs::create_dir_all(&config.codex_home)
                    .map_err(|e| EngineError(e.to_string()))?;
                let mut command = Command::new(program);
                command
                    .args(leading)
                    .args(["sandbox", "-P", ":workspace", "-C"])
                    .arg(cwd)
                    .arg("--");
                if cfg!(windows) {
                    let python = orcharness_kernel_python::find_python()
                        .ok_or_else(|| EngineError("Python not found".into()))?;
                    // UTF-8: an error message in the system code page would read as no output.
                    command.arg(python).args(["-X", "utf8", "-c", script]);
                } else {
                    command.args(["bash", "-c", script]);
                }
                command.env("CODEX_HOME", &config.codex_home);
                Ok(command)
            }
            Sandbox::ClaudeSrt {
                runner,
                cli,
                settings,
            } => {
                if !cli.exists() {
                    return Err(EngineError(format!(
                        "srt missing ({}): run `bun install` in harness/tools/srt",
                        cli.display()
                    )));
                }
                let mut command = Command::new(runner);
                command
                    .arg(cli)
                    .arg("-s")
                    .arg(settings)
                    .args(["-c", script]);
                Ok(command)
            }
            Sandbox::Cursor { binary, policy } => {
                if !binary.exists() {
                    return Err(EngineError(format!(
                        "cursorsandbox missing ({}): install Cursor or set ORCHARNESS_KERNEL_CURSORSANDBOX",
                        binary.display()
                    )));
                }
                std::fs::write(policy, cursor_default_policy(cwd).to_string())
                    .map_err(|e| EngineError(e.to_string()))?;
                let mut command = Command::new(binary);
                command
                    .arg("--policy")
                    .arg(policy)
                    .args(["--", "/bin/sh", "-c", script])
                    .env("CURSOR_SANDBOX", "native");
                Ok(command)
            }
        }
    }
}

/// Kills the probe child that overran its time, and what it started.
fn kill(pid: u32) {
    // SAFETY: plain signal to the process group of the child we spawned.
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .output();
}

/// Runs `command`, stdout and stderr merged, and kills it after `timeout`.
fn run_bounded(mut command: Command, timeout: Duration) -> std::io::Result<(Option<i32>, String)> {
    // Its own group: a timeout then reaches what it started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // Side by side: a child that fills one pipe would wait on the reader of the other.
        let errors = std::thread::spawn(move || {
            let mut err = String::new();
            let _ = stderr.read_to_string(&mut err);
            err
        });
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let err = errors.join().unwrap_or_default();
        let status = child.wait().ok().and_then(|s| s.code());
        let _ = sender.send((status, format!("{text}{err}")));
    });
    match receiver.recv_timeout(timeout) {
        Ok(done) => Ok(done),
        Err(_) => {
            kill(pid);
            let _ = receiver.recv_timeout(Duration::from_secs(5));
            Ok((None, format!("killed after {} s", timeout.as_secs())))
        }
    }
}

/// Scripted engine that evaluates a probe's shell commands through a selected sandbox.
pub struct ShellProbe {
    sandbox: Sandbox,
    cwd: PathBuf,
    attempts: Vec<Attempt>,
    results: Vec<String>,
    next: usize,
    /// Second event of a Claude-style attempt (its result), sent on the next call.
    pending: Option<EngineStep>,
    said: bool,
}

impl ShellProbe {
    /// Creates a shell probe with its working directory and ordered test attempts.
    pub fn new(sandbox: Sandbox, cwd: PathBuf, attempts: Vec<Attempt>) -> Self {
        Self {
            sandbox,
            cwd,
            attempts,
            results: Vec::new(),
            next: 0,
            pending: None,
            said: false,
        }
    }

    /// What the sandbox runs for this attempt.
    fn script(&self, attempt: &Attempt) -> String {
        match self.sandbox {
            // The cell's last expression is its value in the kernel, and nothing in `python -c`.
            Sandbox::Codex(_) if cfg!(windows) => format!("{}\nprint(r)", attempt.python),
            _ => attempt.shell.clone(),
        }
    }

    /// Runs one script in the sandbox, stdout and stderr merged, killed after `ATTEMPT_TIMEOUT`.
    fn run(&self, script: &str) -> Result<(Option<i32>, String), EngineError> {
        let mut command = self.sandbox.command(&self.cwd, script)?;
        command.current_dir(&self.cwd);
        run_bounded(command, ATTEMPT_TIMEOUT)
            .map_err(|e| EngineError(format!("{}: {e}", self.sandbox.label())))
    }
}

impl Engine for ShellProbe {
    fn name(&self) -> &str {
        match self.sandbox {
            Sandbox::Codex(_) => "codex-sandbox",
            Sandbox::ClaudeSrt { .. } => "claude-sandbox",
            Sandbox::Cursor { .. } => "cursor-sandbox",
        }
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.results.clear();
        self.next = 0;
        self.pending = None;
        self.said = false;
        Ok(())
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(step) = self.pending.take() {
            return Ok(step);
        }
        if let Some(attempt) = self.attempts.get(self.next).cloned() {
            self.next += 1;
            let script = self.script(&attempt);
            let (exit, output) = self.run(&script)?;
            self.results.push(format!(
                "exit {}: {}",
                exit.map_or("?".into(), |c| c.to_string()),
                output.trim()
            ));
            // Same shapes as the native runs: counted and shown the same way.
            return Ok(match self.sandbox {
                Sandbox::Codex(_) | Sandbox::Cursor { .. } => EngineStep::Event {
                    kind: "codex.item".into(),
                    payload: json!({
                        "type": "commandExecution",
                        "item": {
                            "command": script, "exitCode": exit, "aggregatedOutput": output,
                            "status": if exit == Some(0) { "completed" } else { "failed" },
                            "probe": attempt.label,
                        },
                    }),
                },
                Sandbox::ClaudeSrt { .. } => {
                    let id = format!("probe-{}", self.next);
                    self.pending = Some(EngineStep::Event {
                        kind: "claude.tool_result".into(),
                        payload: json!({
                            "toolUseId": id, "isError": exit != Some(0), "content": output,
                            "parent": null, "exitCode": exit,
                        }),
                    });
                    EngineStep::Event {
                        kind: "claude.tool".into(),
                        payload: json!({
                            "id": id, "name": "Bash", "input": { "command": attempt.shell },
                            "parent": null, "probe": attempt.label,
                        }),
                    }
                }
            });
        }
        if !self.said {
            self.said = true;
            return Ok(EngineStep::Say {
                text: table(self.sandbox.label(), &self.attempts, &self.results),
            });
        }
        Ok(EngineStep::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_that_fills_stderr_is_not_taken_for_a_timeout() {
        let Some(python) = orcharness_kernel_python::find_python() else {
            return;
        };
        let mut command = Command::new(python);
        let script = "import sys; sys.stderr.write('e' * 1000000); sys.stdout.write('ok')";
        command.args(["-c", script]);
        let (exit, output) = run_bounded(command, Duration::from_secs(5)).unwrap();
        assert_eq!(exit, Some(0), "{}", &output[..output.len().min(80)]);
        assert!(output.starts_with("ok"), "stdout comes first");
        assert_eq!(output.len(), 1_000_002);
    }

    // A supervisor outside the probe group reaps its worker inside that group.
    // kill(pid, 0) cannot prove death: it also succeeds for an unreaped zombie.
    #[cfg(unix)]
    fn timeout_tree(result: &Path, join_probe_group: bool) -> Command {
        let python = orcharness_kernel_python::find_python()
            .expect("Python required for the process fixture");
        let supervisor = r#"
import os, pathlib, subprocess, sys
worker = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'],
    preexec_fn=lambda: os.setpgid(0, int(sys.argv[1]) if sys.argv[3] == 'join' else 0))
try:
    worker.wait(timeout=3)
    result = f'reaped {worker.returncode}'
except subprocess.TimeoutExpired:
    # Negative control and failure cleanup: a live worker must not count as killed.
    worker.kill()
    worker.wait()
    result = 'survived'
pathlib.Path(sys.argv[2]).write_text(result)
"#;
        let probe = r#"
import os, subprocess, sys, time
subprocess.Popen([sys.executable, '-c', sys.argv[1], str(os.getpgrp()), sys.argv[2], sys.argv[3]],
    preexec_fn=os.setpgrp)
time.sleep(60)
"#;
        let mut command = Command::new(python);
        command
            .args(["-c", probe, supervisor])
            .arg(result)
            .arg(if join_probe_group { "join" } else { "separate" });
        command
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_also_kills_what_the_child_started() {
        let dir = tempfile::tempdir().unwrap();
        let result_file = dir.path().join("result");
        let command = timeout_tree(&result_file, true);
        let (exit, output) = run_bounded(command, Duration::from_secs(1)).unwrap();
        assert_eq!(exit, None);
        assert!(output.starts_with("killed after"), "{output}");
        // The supervisor holds the output pipes until it has waited for the worker.
        let result = std::fs::read_to_string(result_file).unwrap();
        assert_eq!(result, format!("reaped {}", -libc::SIGKILL));
    }

    #[cfg(unix)]
    #[test]
    fn the_timeout_oracle_rejects_a_surviving_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let result_file = dir.path().join("result");
        // Deliberately outside the killed group: the oracle must detect survival,
        // then clean up and reap the worker rather than leave a running process.
        let command = timeout_tree(&result_file, false);
        let (exit, _) = run_bounded(command, Duration::from_secs(1)).unwrap();
        assert_eq!(exit, None);
        assert_eq!(std::fs::read_to_string(result_file).unwrap(), "survived");
    }
}
