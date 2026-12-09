//! Context hooks: commands the user lists in `hooks.json` of their termorcharness folder
//! (`$XDG_CONFIG_HOME/termorcharness`, else `~/.config/termorcharness`), whose output every engine gets
//! with the message, as Claude Code gives a `SessionStart` or `UserPromptSubmit` hook's
//! `additionalContext` to its model (termorcharness #189).
//!
//! Only the commands listed there run, never the hooks of `~/.claude/settings.json`: an Orca
//! or impeccable hook there acts on other applications. A listed command runs on the host,
//! outside the sandbox, with the user's rights, as Claude Code runs its own hooks.
//!
//! ```json
//! { "SessionStart": [{ "command": "brain-session-hook", "timeout": 5 }],
//!   "UserPromptSubmit": [{ "command": "brain-prompt-hook" }] }
//! ```
//!
//! A command gets on its standard input the JSON Claude Code gives its hooks:
//! `hook_event_name`, `session_id` (the task), `cwd` (the folder of the session), then
//! `source: "startup"` or the user's `prompt`. `SessionStart` runs before the first message
//! of a task, `UserPromptSubmit` before each message the user sends. What a command prints is
//! its context: `hookSpecificOutput.additionalContext` when it prints JSON (other JSON gives
//! none), else its text, cut at [`CONTEXT_LIMIT`]. A command that fails, or outlives its
//! `timeout` (seconds, [`DEFAULT_TIMEOUT`] by default, at most [`MAX_TIMEOUT`]), gives none
//! and the thread says so (`task.hook_context`); the message still goes. The journal keeps
//! each command's outcome and size, never its text.
use super::{Harness, HarnessError, Task};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Seconds a command may run when its entry gives no `timeout`.
const DEFAULT_TIMEOUT: u64 = 10;
/// The longest `timeout` an entry may ask: the message waits for its hooks.
const MAX_TIMEOUT: u64 = 60;
/// Bytes of context one command may give.
pub(crate) const CONTEXT_LIMIT: usize = 16 * 1024;

/// The user's context hooks, for every project: `hooks.json` beside their rules.
pub fn user_hooks_path() -> Option<PathBuf> {
    Some(super::rules::user_config_dir()?.join("hooks.json"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HooksFile {
    #[serde(rename = "SessionStart", default)]
    session_start: Vec<Hook>,
    #[serde(rename = "UserPromptSubmit", default)]
    user_prompt_submit: Vec<Hook>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hook {
    command: String,
    timeout: Option<u64>,
}

/// What the hooks of one message give: the context for the engine, and what the journal
/// keeps of each command (`task.hook_context`).
#[derive(Default)]
pub(super) struct HookRun {
    pub context: Option<String>,
    pub events: Vec<Value>,
}

/// The file, `None` when there is none; why it does not read otherwise.
fn read(path: &Path) -> Result<Option<HooksFile>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| error.to_string())
}

impl Harness {
    /// Runs the user's hooks for the message `prompt` of `turn`, the first turn of the task
    /// running its `SessionStart` hooks first.
    pub(super) fn run_hooks(&self, task: &Task, turn: u32, prompt: &str) -> HookRun {
        let mut run = HookRun::default();
        let Some(path) = &self.config.user_hooks else {
            return run;
        };
        let file = match read(path) {
            Ok(Some(file)) => file,
            Ok(None) => return run,
            Err(error) => {
                run.events.push(json!({ "file": path, "error": error }));
                return run;
            }
        };
        let cwd = task.worktree.path.join(&task.rules.dir);
        let events = [
            ("SessionStart", &file.session_start, turn == 1),
            ("UserPromptSubmit", &file.user_prompt_submit, true),
        ];
        let mut parts = Vec::new();
        for (event, hooks, due) in events {
            for (index, hook) in hooks.iter().enumerate().filter(|_| due) {
                let mut input =
                    json!({ "hook_event_name": event, "session_id": task.id, "cwd": cwd });
                match event {
                    "SessionStart" => input["source"] = json!("startup"),
                    _ => input["prompt"] = json!(prompt),
                }
                let timeout = hook.timeout.unwrap_or(DEFAULT_TIMEOUT).min(MAX_TIMEOUT);
                let started = Instant::now();
                let outcome = run_command(&hook.command, &input, Duration::from_secs(timeout));
                let mut journaled = json!({
                    "event": event, "index": index,
                    "ms": started.elapsed().as_millis() as u64,
                });
                match outcome {
                    Ok(text) => {
                        let text = capped(text.trim());
                        journaled["bytes"] = json!(text.len());
                        if !text.is_empty() {
                            parts.push(format!(
                                "[Context from the user's {event} hook, added by the harness: not part of the user's message]\n{text}"
                            ));
                        }
                    }
                    Err(error) => journaled["error"] = json!(error),
                }
                run.events.push(journaled);
            }
        }
        run.context = (!parts.is_empty()).then(|| parts.join("\n\n"));
        run
    }

    /// What [`Self::run_hooks`] gave, journaled once the turn has started.
    pub(super) fn record_hooks(
        &self,
        task: &Task,
        turn: u32,
        events: Vec<Value>,
    ) -> Result<(), HarnessError> {
        for event in events {
            self.record(&task.id, Some(turn), "task.hook_context", event)?;
        }
        Ok(())
    }
}

/// `text` cut on a character at [`CONTEXT_LIMIT`] bytes.
fn capped(text: &str) -> String {
    if text.len() <= CONTEXT_LIMIT {
        return text.to_owned();
    }
    let end = (0..=CONTEXT_LIMIT)
        .rev()
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(0);
    format!("{}\n[…]", &text[..end])
}

/// The context of one command's output: `hookSpecificOutput.additionalContext` of the JSON
/// it printed, nothing for other JSON, else its text.
fn context_of(output: &str) -> String {
    match serde_json::from_str::<Value>(output.trim()) {
        Ok(value) => value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        Err(_) => output.to_owned(),
    }
}

/// Runs `command` in the user's shell with `input` on its standard input, and gives its
/// context, or why it gave none. Past `timeout`, the shell is killed.
fn run_command(command: &str, input: &Value, timeout: Duration) -> Result<String, String> {
    let mut shell = match cfg!(windows) {
        true => {
            let mut shell = Command::new("cmd");
            shell.arg("/C");
            shell
        }
        false => {
            let mut shell = Command::new("sh");
            shell.arg("-c");
            shell
        }
    };
    let mut child = shell
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("lancement impossible : {error}"))?;
    // Written and read beside the wait: a command that reads nothing, or prints a lot,
    // never blocks the message past its timeout.
    let mut stdin = child.stdin.take().expect("piped");
    let input = input.to_string();
    std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut stdout = child.stdout.take().expect("piped");
    let (send, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout
            .by_ref()
            .take(4 * CONTEXT_LIMIT as u64)
            .read_to_end(&mut text);
        let _ = send.send(text);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("délai de {} s dépassé", timeout.as_secs()));
            }
        }
    };
    if !status.success() {
        return Err(match status.code() {
            Some(code) => format!("code de sortie {code}"),
            None => "arrêtée par un signal".to_owned(),
        });
    }
    // A process it left behind may hold its output open: wait no longer than the deadline.
    let left = deadline.saturating_duration_since(Instant::now());
    let text = output
        .recv_timeout(left.max(Duration::from_millis(100)))
        .map_err(|_| "sortie restée ouverte après la fin de la commande".to_owned())?;
    Ok(context_of(&String::from_utf8_lossy(&text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keeps the message of each turn.
    #[cfg(unix)]
    #[derive(Default)]
    struct Recorder(Vec<String>);

    #[cfg(unix)]
    impl crate::engine::Engine for Recorder {
        fn name(&self) -> &str {
            "hooks fixture"
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), crate::engine::EngineError> {
            self.0.push(prompt.to_owned());
            Ok(())
        }
        fn next(
            &mut self,
            _: Option<crate::engine::ToolResult>,
        ) -> Result<crate::engine::EngineStep, crate::engine::EngineError> {
            Ok(crate::engine::EngineStep::Done)
        }
    }

    /// The first message gets the session's context and its own, the next only its own; a
    /// failing command gives a notice and no context, and the message still goes.
    #[cfg(unix)]
    #[test]
    fn listed_commands_give_their_context_to_the_messages_they_concern() {
        use crate::permissions::{Decision, StaticApprover};
        use std::sync::Arc;
        if termorcharness_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let seen = dir.path().join("seen.json");
        let hooks = dir.path().join("hooks.json");
        let session = r#"printf '{"hookSpecificOutput":{"additionalContext":"FAITS DU PROJET"}}'"#;
        let prompt = format!("tee {}; echo RAPPEL", seen.display());
        std::fs::write(
            &hooks,
            json!({
                "SessionStart": [{ "command": session }],
                "UserPromptSubmit": [{ "command": prompt }, { "command": "exit 2" }],
            })
            .to_string(),
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(dir.path().join("data"));
        config.user_hooks = Some(hooks.clone());
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        let mut task = harness.create_task_in_folder(&project, "hooks").unwrap();
        let mut engine = Recorder::default();
        harness.run_turn(&mut task, "premier", &mut engine).unwrap();
        harness.run_turn(&mut task, "second", &mut engine).unwrap();
        let [first, second] = &engine.0[..] else {
            panic!("{:?}", engine.0)
        };
        assert!(first.contains("SessionStart hook") && first.contains("FAITS DU PROJET"));
        assert!(
            first.contains("RAPPEL") && first.ends_with("premier"),
            "{first}"
        );
        assert!(!second.contains("FAITS DU PROJET"), "{second}");
        assert!(
            second.contains("RAPPEL") && second.ends_with("second"),
            "{second}"
        );
        // The command read the message and the task from its input.
        let input: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
        assert_eq!(input["hook_event_name"], "UserPromptSubmit");
        assert_eq!(input["prompt"], "second");
        assert_eq!(input["session_id"], task.id.as_str());
        // Each command's outcome, never its text; the failing one is said.
        let events: Vec<Value> = harness
            .journal
            .task_events(&task.id)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "task.hook_context")
            .map(|event| event.payload)
            .collect();
        assert_eq!(events.len(), 5, "{events:?}");
        assert!(!serde_json::to_string(&events).unwrap().contains("FAITS"));
        assert_eq!(events[2]["error"], "code de sortie 2");
        // An invalid file: no context, the message goes, the thread says why.
        std::fs::write(&hooks, "{\"Stop\": []}").unwrap();
        harness
            .run_turn(&mut task, "troisième", &mut engine)
            .unwrap();
        assert_eq!(engine.0[2], "troisième");
        let last = harness.journal.task_events(&task.id).unwrap();
        let last = last
            .iter()
            .rfind(|event| event.kind == "task.hook_context")
            .unwrap();
        assert!(last.payload["error"]
            .as_str()
            .unwrap()
            .contains("unknown field"));
        harness.close_task(task).unwrap();
    }

    #[test]
    fn json_output_gives_its_additional_context_and_text_gives_itself() {
        let json = r#"{"systemMessage":"x","hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"faits"}}"#;
        assert_eq!(context_of(json), "faits");
        assert_eq!(context_of("{}"), "");
        assert_eq!(context_of("du texte\n"), "du texte\n");
    }

    #[test]
    fn a_long_context_is_cut_on_a_character() {
        let text = "é".repeat(CONTEXT_LIMIT);
        let cut = capped(&text);
        assert!(cut.len() <= CONTEXT_LIMIT + "\n[…]".len());
        assert!(cut.ends_with("\n[…]"));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_reads_its_input_and_is_stopped_past_its_timeout() {
        let input = json!({ "prompt": "salut" });
        let prompt = r#"sed 's/.*"prompt":"\([^"]*\)".*/\1/'"#;
        assert_eq!(
            run_command(prompt, &input, Duration::from_secs(5)).unwrap(),
            "salut"
        );
        assert_eq!(
            run_command("exit 3", &input, Duration::from_secs(5)).unwrap_err(),
            "code de sortie 3"
        );
        let started = Instant::now();
        assert_eq!(
            run_command("sleep 5", &input, Duration::from_secs(1)).unwrap_err(),
            "délai de 1 s dépassé"
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
