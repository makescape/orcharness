//! Running an update: one at a time per lock key on a host, the user's environment with
//! the PATH of their login shell, no stdin, the process group killed at the deadline,
//! and the end of what it printed kept, cleaned and redacted, for the window.
use super::action::UpdateAction;
use super::latest::semver;
use super::process;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Longest `--version`.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// What is kept of each stream of an update.
const OUTPUT_MAX_BYTES: usize = 8 * 1024;

pub use termorcharness_rpc::programs::UpdateOutcome;

/// The updates running on a host, by lock key, with their engine, and the last one each
/// engine finished, which the maintenance view shows once the call that started it
/// returned long ago (an update runs in the background: a phone does not wait on it).
#[derive(Default)]
pub struct Updates {
    running: Mutex<HashMap<String, &'static str>>,
    last: Mutex<HashMap<&'static str, UpdateOutcome>>,
}

/// Holds a lock key until dropped, however the update ends, on any thread.
pub(crate) struct Running {
    updates: Arc<Updates>,
    key: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = self
            .updates
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        running.remove(&self.key);
    }
}

impl Updates {
    /// Takes `key` for an update of `engine`, or says that one already runs.
    pub(crate) fn begin(
        self: &Arc<Self>,
        key: &str,
        engine: &'static str,
    ) -> Result<Running, String> {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        if running.contains_key(key) {
            return Err("une mise à jour par le même outil est déjà en cours".into());
        }
        running.insert(key.to_owned(), engine);
        Ok(Running {
            updates: Arc::clone(self),
            key: key.to_owned(),
        })
    }

    /// An update of `engine` runs now: no turn of it starts meanwhile.
    pub fn updating(&self, engine: &str) -> bool {
        let running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        running.values().any(|of| *of == engine)
    }

    /// Some engine updates now: termorcharness itself does not restart meanwhile (DEV-ESC-90).
    pub fn any(&self) -> bool {
        let running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        !running.is_empty()
    }

    /// Keeps what the last update of `engine` did.
    pub(crate) fn finished(&self, engine: &'static str, outcome: UpdateOutcome) {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        last.insert(engine, outcome);
    }

    /// What the last update of `engine` on this host did, since it started.
    pub fn last(&self, engine: &str) -> Option<UpdateOutcome> {
        let last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        last.get(engine).cloned()
    }
}

/// Removes the colors and cursor moves a terminal tool prints, and keeps its lines.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    for c in chars.by_ref() {
                        if c == '\u{7}' {
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => out.push('\n'),
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// What the window reads of a run: errors first, as T3 Code shows them.
fn shown(ran: &process::Ran) -> String {
    let parts = [&ran.stderr, &ran.stdout]
        .into_iter()
        .map(|tail| {
            let text = plain(&tail.text());
            let text = text.trim();
            match tail.truncated && !text.is_empty() {
                true => format!("…\n{text}"),
                false => text.to_owned(),
            }
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>();
    termorcharness_store::redact::redact(&parts.join("\n\n"))
}

/// The reason an updater prints last, usually on stderr: its last line, else stdout's.
fn last_line(ran: &process::Ran) -> Option<String> {
    [&ran.stderr, &ran.stdout].into_iter().find_map(|tail| {
        let text = plain(&tail.text());
        let line = text.lines().map(str::trim).rfind(|line| !line.is_empty())?;
        Some(termorcharness_store::redact::redact(line))
    })
}

fn failure(ran: &process::Ran, timeout: Duration) -> Option<String> {
    if ran.timed_out() {
        return Some(format!(
            "mise à jour arrêtée après {} s sans fin",
            timeout.as_secs()
        ));
    }
    if ran.succeeded() {
        return None;
    }
    let code = ran.status.and_then(|status| status.code()).map_or_else(
        || "arrêtée par un signal".to_owned(),
        |code| format!("code {code}"),
    );
    Some(match last_line(ran) {
        Some(reason) => format!("la mise à jour a échoué ({code}) : {reason}"),
        None => format!("la mise à jour a échoué ({code})"),
    })
}

/// A command of the machine: the user's environment, with the PATH of their login shell.
fn command(program: &Path, acp: bool) -> Command {
    let mut command = Command::new(program);
    if acp {
        termorcharness_engine_acp::apply_inherited_env(&mut command);
        // The native updater locates the machine's installation in the user's home.
        for name in ["HOME", "USERPROFILE"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    } else {
        command.env("PATH", termorcharness_platform::shell_path::login_path());
    }
    command.env("NO_COLOR", "1");
    command
}

/// The `x.y.z` that `program --version` prints, or `None`.
pub(crate) fn installed_version(engine: &str, program: &Path) -> Option<String> {
    let mut version = command(program, crate::programs::version::is_acp(engine));
    version.arg("--version");
    let ran = process::run(version, VERSION_TIMEOUT, 4096).ok()?;
    if !ran.succeeded() {
        return None;
    }
    let (a, b, c) = semver(&ran.stdout.text()).or_else(|| semver(&ran.stderr.text()))?;
    Some(format!("{a}.{b}.{c}"))
}

/// Runs `action`, killed with its group after `timeout`: whether it ended well, what it
/// printed, and why it did not.
pub(crate) fn run_update(
    action: &UpdateAction,
    timeout: Duration,
    native_acp: bool,
) -> (bool, String, Option<String>) {
    let mut update = command(&action.executable, native_acp);
    update.args(&action.args).envs(action.env.iter().cloned());
    match process::run(update, timeout, OUTPUT_MAX_BYTES) {
        Ok(ran) => {
            let output = shown(&ran);
            let error = failure(&ran, timeout);
            (error.is_none(), output, error)
        }
        Err(error) => (
            false,
            String::new(),
            Some(format!("{} n’a pas démarré : {error}", action.command)),
        ),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// An executable script at `path`.
    pub(crate) fn script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn action(executable: PathBuf, args: &[&str]) -> UpdateAction {
        UpdateAction {
            command: "faux update".into(),
            executable,
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            lock_key: "faux".into(),
            env: vec![("CODEX_HOME".into(), "/tmp/codex-home".into())],
        }
    }

    #[test]
    fn the_updater_gets_its_arguments_and_environment_without_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, seen) = (dir.path().join("brew"), dir.path().join("seen"));
        let body = format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{seen}'; done\necho \"home=$CODEX_HOME\" >> '{seen}'\nprintf '\\033[32mÀ jour\\033[0m\\r\\n'",
            seen = seen.display()
        );
        script(&tool, &body);
        let (ok, output, error) = run_update(
            &action(tool, &["upgrade", "a b; rm -rf /"]),
            Duration::from_secs(10),
            false,
        );
        assert!(ok && error.is_none(), "{error:?}");
        assert_eq!(output, "À jour");
        let seen = std::fs::read_to_string(seen).unwrap();
        assert_eq!(seen, "upgrade\na b; rm -rf /\nhome=/tmp/codex-home\n");
    }

    #[test]
    fn a_failure_says_its_code_and_last_line_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("npm");
        script(
            &tool,
            "echo 'npm notice token ghp_0123456789abcdefghijklmnopqrstuvwxyz'\necho 'EACCES: permission refusée' >&2\nexit 243",
        );
        let (ok, output, error) = run_update(&action(tool, &[]), Duration::from_secs(10), false);
        assert!(!ok);
        assert_eq!(
            error.as_deref(),
            Some("la mise à jour a échoué (code 243) : EACCES: permission refusée")
        );
        assert!(output.starts_with("EACCES"), "{output}");
        assert!(!output.contains("ghp_0123"), "{output}");
    }

    #[test]
    fn an_update_past_its_deadline_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("claude");
        script(&tool, "echo téléchargement\nsleep 30");
        let (ok, output, error) = run_update(
            &action(tool, &["update"]),
            Duration::from_millis(1500),
            false,
        );
        assert!(!ok);
        assert_eq!(output, "téléchargement");
        assert!(error.unwrap().contains("arrêtée après 1 s"));
        let missing = run_update(
            &action(dir.path().join("absent"), &[]),
            Duration::from_secs(1),
            false,
        );
        assert!(missing.2.unwrap().contains("n’a pas démarré"));
    }

    #[test]
    fn the_version_is_read_from_what_the_program_prints() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("codex");
        script(&tool, "echo 'codex-cli 0.164.0'");
        assert_eq!(
            installed_version("codex", &tool).as_deref(),
            Some("0.164.0")
        );
        script(&tool, "echo 'aucune'");
        assert_eq!(installed_version("codex", &tool), None);
        script(&tool, "echo 1.0.0; exit 1");
        assert_eq!(installed_version("codex", &tool), None);
    }

    #[test]
    fn one_update_at_a_time_per_lock_key() {
        let updates = Arc::new(Updates::default());
        let held = updates.begin("homebrew", "opencode").unwrap();
        assert!(updates.updating("opencode") && !updates.updating("codex"));
        assert!(updates.begin("homebrew", "codex").is_err());
        let other = updates.begin("npm-global:/usr/local", "codex").unwrap();
        drop(held);
        assert!(!updates.updating("opencode") && updates.updating("codex"));
        assert!(updates.begin("homebrew", "codex").is_ok());
        drop(other);
    }

    #[test]
    fn the_output_loses_colors_and_carriage_returns() {
        assert_eq!(
            plain("\u{1b}[1Gdl 10%\rdl 100%\r\nfin\u{7}"),
            "dl 10%\ndl 100%\nfin"
        );
        assert_eq!(plain("\u{1b}]0;titre\u{7}ok"), "ok");
    }
}
