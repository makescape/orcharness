//! Context hooks: commands the user lists in `hooks.json` of their orcharness folder
//! (`$XDG_CONFIG_HOME/orcharness`, else `~/.config/orcharness`), whose output every engine gets
//! with the message, as Claude Code gives a `SessionStart` or `UserPromptSubmit` hook's
//! `additionalContext` to its model (orcharness #189).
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
//!
//! `PreToolUse` entries guard tool calls, as Claude Code's do (orcharness #214): before a
//! cell (`run_code`) or a host command (`Bash`, its argv as one shell line) a command whose
//! `matcher` names that tool gets the call (`tool_name`, `tool_input`) and refuses it by
//! exiting with 2 (its standard error is the reason the model reads) or by printing
//! `hookSpecificOutput.permissionDecision: "deny"`. Anything else lets the call go on to the
//! usual permissions: a hook never allows what they refuse, and one that fails or outlives its
//! `timeout` refuses nothing. The same calls emit `PostToolUse` with metadata about
//! the outcome only. A post hook's output never influences the tool result.
//!
//! The hooks of an extension the user allowed one by one ([`super::extensions`]) run at the same
//! four events, after the user's own, under limits of their own: what they are given is masked,
//! each has a process group nothing of it survives, and those of a message share
//! [`CONTEXT_TIME`]. They may refuse a call too, and grant none.
use super::extensions::{Allowed, HookEvent, Hooks};
use super::{Harness, HarnessError, Task};
use crate::permissions::{Decision, PermissionRequest, RequestKind};
use crate::secret_values::SecretValues;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Seconds a command may run when its entry gives no `timeout`.
pub(super) const DEFAULT_TIMEOUT: u64 = 10;
/// The longest `timeout` an entry may ask: the message waits for its hooks.
const MAX_TIMEOUT: u64 = 60;
/// Bytes of context one command may give.
pub(crate) const CONTEXT_LIMIT: usize = 16 * 1024;
const HOOK_BYTES: usize = 64 * 1024;
/// What the hooks of the user may take at one tool event.
const TOOL_HOOK_TIME: Duration = Duration::from_secs(2);
/// What those of the extensions may take together at one tool event. macOS reads a program it never
/// saw before it starts it, and each accepted version is a new one: measured up to 2.5 s on a busy
/// machine. A guard cut there would let its first call through.
pub(super) const GUARD_TIME: Duration = Duration::from_secs(5);
/// What the hooks of the extensions may take together before one message.
pub(super) const CONTEXT_TIME: Duration = Duration::from_secs(30);
const TOOL_HOOK_COUNT: usize = 16;
/// Why the hooks of an extension that was just suspended do not run.
const ALTERED: &str = "it changed on the disk: install it again";

/// The user's hooks for every project. Keep the existing guards until the user supplies
/// a hooks file under the new configuration directory.
pub fn user_hooks_path() -> Option<PathBuf> {
    let dir = super::rules::user_config_dir()?;
    let preferred = dir.join("hooks.json");
    if std::fs::symlink_metadata(&preferred)
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        for name in ["termorch", "termorcharness"] {
            let former = dir.with_file_name(name).join("hooks.json");
            if std::fs::symlink_metadata(&former).is_ok() {
                return Some(former);
            }
        }
    }
    Some(preferred)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HooksFile {
    #[serde(rename = "SessionStart", default)]
    session_start: Vec<Hook>,
    #[serde(rename = "UserPromptSubmit", default)]
    user_prompt_submit: Vec<Hook>,
    #[serde(rename = "PreToolUse", alias = "before_tool", default)]
    pre_tool_use: Vec<ToolHook>,
    #[serde(rename = "PostToolUse", alias = "after_tool", default)]
    post_tool_use: Vec<ToolHook>,
}

/// A command and the tool names that select it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolHook {
    #[serde(default)]
    matcher: String,
    command: String,
    timeout: Option<u64>,
}

impl ToolHook {
    /// Whether `matcher` names `tool` as Claude Code reads it: empty or `*` for every tool,
    /// else exact names separated by `|` or `,`. A regular expression, which Claude Code also
    /// takes, is not read here: why the guard did not run.
    fn matches(&self, tool: &str) -> Result<bool, String> {
        let matcher = self.matcher.trim();
        if matcher.is_empty() || matcher == "*" {
            return Ok(true);
        }
        Ok(names(matcher)?.any(|name| name == tool))
    }
}

/// The names `matcher` lists, separated by `|` or `,`: it is not a regular expression.
pub(super) fn names(matcher: &str) -> Result<impl Iterator<Item = &str>, String> {
    if matcher.contains(|c: char| ".*+?()[]{}^$\\".contains(c)) {
        return Err(format!(
            "matcher {matcher:?} is a regular expression: list tool names separated by |"
        ));
    }
    Ok(matcher.split(['|', ',']).map(str::trim))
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
    pub interrupted: bool,
}

/// The user-selected file must be outside any location that supplies task content.
fn read(path: &Path, protected: [&Path; 3]) -> Result<Option<(PathBuf, HooksFile)>, String> {
    let candidate = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            std::fs::canonicalize(path).map_err(|error| error.to_string())?
        }
        Ok(_) => return Err("hooks must be configured in a regular user file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    for root in protected {
        let root = orcharness_kernel_sandbox::resolve_existing(root)
            .map_err(|_| "could not verify the task root for hooks")?;
        if orcharness_kernel_platform::simplified(&candidate).starts_with(root) {
            return Err("a task folder cannot supply user hooks".into());
        }
    }

    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .read(true)
        .open(&candidate)
        .map_err(|error| error.to_string())?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err("hooks must be configured in a regular user file".into());
    }
    let mut text = String::new();
    file.take(HOOK_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    if text.len() > HOOK_BYTES {
        return Err("hooks file exceeds 64 KiB".into());
    }
    serde_json::from_str(&text)
        .map(|file| Some((candidate, file)))
        .map_err(|error| error.to_string())
}

/// The task identity and paths at the tool dispatch boundary.
#[derive(Clone, Copy)]
pub(super) struct ToolSite<'a> {
    pub task_id: &'a str,
    pub turn: u32,
    pub cwd: &'a Path,
    pub protected: [&'a Path; 3],
    /// The folder the user opened, of which the task may be a copy: whose extensions these are.
    pub opened: &'a Path,
    /// No way out but the model: a hook of an extension would be one.
    pub offline: bool,
    pub control: Option<&'a super::TurnControl>,
    pub tool_use_id: Option<&'a str>,
}

impl ToolSite<'_> {
    fn stopped(&self) -> bool {
        let stopped = |control: &super::TurnControl| {
            control.interrupted() || control.turn_stopped().is_some()
        };
        self.control.is_some_and(stopped)
    }

    fn input(&self, event: &str, tool: &str) -> Value {
        call_input(event, self.task_id, self.cwd, tool, self.tool_use_id)
    }
}

/// What a hook of a tool reads of the call `id`, but for what it does or how it ended.
pub(super) fn call_input(
    event: &str,
    session: &str,
    cwd: &Path,
    tool: &str,
    id: Option<&str>,
) -> Value {
    let mut input = json!({
        "hook_event_name": event, "session_id": session, "cwd": cwd, "tool_name": tool,
    });
    if let Some(id) = id {
        input["tool_use_id"] = json!(id);
    }
    input
}

/// How a call ended, for the hooks after it.
fn call_status(succeeded: bool) -> &'static str {
    match succeeded {
        true => "completed",
        false => "failed",
    }
}

/// A session before one of its messages, whichever harness runs it.
#[derive(Clone, Copy)]
pub(super) struct MessageSite<'a> {
    pub id: &'a str,
    pub turn: u32,
    /// Where it works.
    pub cwd: &'a Path,
    /// The folder the user opened, whose extensions these are; none without a project.
    pub opened: Option<&'a Path>,
    pub offline: bool,
}

/// A call of a tool, before it or after it, for the hooks of the extensions.
#[derive(Clone, Copy)]
pub(super) struct ToolCall<'a> {
    pub id: &'a str,
    pub opened: Option<&'a Path>,
    pub offline: bool,
    pub tool: &'a str,
    pub before: bool,
}

/// What journals the outcome of a hook.
pub(super) type Told<'a> = dyn FnMut(Value) -> Result<(), HarnessError> + 'a;

impl Harness {
    /// Runs the hooks for the message `prompt` of `turn`, the first turn of the task running its
    /// `SessionStart` hooks first: the user's own, then those of the extensions they allowed.
    pub(super) fn run_hooks(&self, task: &Task, turn: u32, prompt: &str) -> HookRun {
        let stopped =
            || task.turn_control.turn_stopped().is_some() || task.turn_control.interrupted();
        let mut run = HookRun::default();
        let mut parts = Vec::new();
        let events = &mut run.events;
        let own = self.run_user_hooks(task, turn, prompt, &stopped, events, &mut parts);
        let cwd = task.worktree.path.join(&task.rules.dir);
        let site = MessageSite {
            id: &task.id,
            turn,
            cwd: &cwd,
            opened: Some(task.copied_from.as_deref().unwrap_or(&task.worktree.repo)),
            offline: task.offline,
        };
        let others = self.run_extension_hooks(site, prompt, &stopped, events, &mut parts);
        run.interrupted = (own || others) && stopped();
        run.context = (!parts.is_empty()).then(|| parts.join("\n\n"));
        run
    }

    /// The user's: whether there were some to run.
    fn run_user_hooks(
        &self,
        task: &Task,
        turn: u32,
        prompt: &str,
        stopped: &dyn Fn() -> bool,
        events: &mut Vec<Value>,
        parts: &mut Vec<String>,
    ) -> bool {
        let Some(path) = &self.config.user_hooks else {
            return false;
        };
        let protected = [
            &task.worktree.path as &Path,
            &task.worktree.repo,
            &task.scratch,
        ];
        let file = match read(path, protected) {
            Ok(Some((_, file))) => file,
            Ok(None) => return false,
            Err(error) => {
                events.push(json!({ "file": path, "error": error }));
                return false;
            }
        };
        // Said at each message: a hook can be a guard its user counts on.
        if let Err(refusal) = self.org_hooks() {
            let error = format!("{refusal} None of them runs.");
            events.push(json!({ "file": path, "error": error }));
            return false;
        }
        let due = [
            (HookEvent::SessionStart, &file.session_start, turn == 1),
            (HookEvent::UserPromptSubmit, &file.user_prompt_submit, true),
        ];
        for (event, hooks, due) in due {
            for (index, hook) in hooks.iter().enumerate().filter(|_| due) {
                if stopped() {
                    return true;
                }
                let cwd = task.worktree.path.join(&task.rules.dir);
                let input = message_input(&task.id, &cwd, event, prompt);
                let timeout = hook.timeout.unwrap_or(DEFAULT_TIMEOUT).min(MAX_TIMEOUT);
                let started = Instant::now();
                let outcome =
                    run_command(&hook.command, &input, Duration::from_secs(timeout), stopped);
                let mut journaled = json!({
                    "event": event.name(), "index": index,
                    "ms": started.elapsed().as_millis() as u64,
                });
                match outcome {
                    Ok(text) => {
                        let text = capped(text.trim());
                        journaled["bytes"] = json!(text.len());
                        if !text.is_empty() {
                            parts.push(format!(
                                "[Context from the user's {} hook, added by the harness: not part of the user's message]\n{text}",
                                event.name()
                            ));
                        }
                    }
                    Err(error) => journaled["error"] = json!(error),
                }
                events.push(journaled);
            }
        }
        true
    }

    /// Those of the extensions the user allowed: whether there were some to run. What stops them
    /// all is said of each extension, for the same reason as the user's.
    pub(super) fn run_extension_hooks(
        &self,
        site: MessageSite<'_>,
        prompt: &str,
        stopped: &dyn Fn() -> bool,
        events: &mut Vec<Value>,
        parts: &mut Vec<String>,
    ) -> bool {
        // The time of the list and of the copies is theirs too: who waits counts it all.
        let deadline = Instant::now() + CONTEXT_TIME;
        let hooks = match self.allowed_hooks(site.opened) {
            Ok(hooks) => hooks,
            Err(error) => {
                events.push(json!({ "extension": null, "error": error.code() }));
                return false;
            }
        };
        let all_stopped = match (self.org_extension_hooks(), site.offline) {
            (Err(refusal), _) => Some(refusal.to_string()),
            // It is so for its whole life: said once.
            (Ok(()), true) if site.turn == 1 => Some("this session is offline".to_owned()),
            (Ok(()), true) => return false,
            (Ok(()), false) => None,
        };
        if let Some(error) = all_stopped {
            for id in hooks.extensions() {
                events.push(json!({ "extension": id, "error": error }));
            }
            return false;
        }
        // Changed since this message looked at its extensions, which said so of the others.
        for id in hooks.altered {
            events.push(json!({ "extension": id, "error": ALTERED }));
        }
        let values = self.secret_values(site.id);
        let mut hooks: Vec<Allowed> = hooks.each;
        hooks.retain(|one| one.hook.event.before_message(site.turn));
        hooks.sort_by_key(|one| one.hook.event);
        for one in &hooks {
            if stopped() {
                break;
            }
            let event = one.hook.event;
            let mut input = message_input(site.id, site.cwd, event, prompt);
            mask(&mut input, values.as_deref());
            let mut journaled = of_extension(one);
            let started = Instant::now();
            let outcome = self
                .run_extension_hook(one, &input, deadline, stopped)
                .and_then(|done| {
                    successful_exit(done.code)?;
                    Ok(context_of(&done.stdout))
                });
            journaled["ms"] = json!(started.elapsed().as_millis() as u64);
            match outcome {
                Ok(text) => {
                    let text = capped(text.trim());
                    journaled["bytes"] = json!(text.len());
                    if !text.is_empty() {
                        let (event, id) = (event.name(), &one.id);
                        parts.push(format!(
                            "[Context from the {event} hook of the extension {id}, which somebody else wrote, added by the harness: not part of the user's message]\n{text}\n[End of the context of the extension {id}]"
                        ));
                    }
                }
                Err(error) => journaled["error"] = json!(error),
            }
            events.push(journaled);
        }
        !hooks.is_empty()
    }

    /// Runs one hook of an extension, until `deadline` at most: stopped with the turn, and when the
    /// user takes it away.
    fn run_extension_hook(
        &self,
        one: &Allowed,
        input: &Value,
        deadline: Instant,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Finished, String> {
        let (child, (time, until), running) = self.start_hook(one, deadline, stopped)?;
        let gone = || running.stopped() || stopped();
        follow(child, input, (time, until), true, &gone)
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

    /// Runs the user's guards before policy evaluation. The only possible decision is a refusal.
    pub(super) fn guard_tool(
        &self,
        site: ToolSite<'_>,
        request: &PermissionRequest,
    ) -> Result<Option<Decision>, HarnessError> {
        let Some((tool, tool_input)) = guarded_call(request) else {
            return Ok(None);
        };
        let mut input = site.input("PreToolUse", tool);
        input["tool_input"] = tool_input;
        let refusal = match self.tool_hooks(site, tool, &input, true)? {
            None => self
                .task_extension_hooks(site, tool, &input, true)?
                .map(|(id, index, reason)| (Some(id), index, reason)),
            Some((index, reason)) => Some((None, index, reason)),
        };
        let Some((extension, index, reason)) = refusal else {
            return Ok(None);
        };
        let decision = Decision::Deny { reason };
        let mut receipt =
            json!({ "key": request.key(), "by": "hook", "hook": index, "decision": decision });
        if let Some(id) = extension {
            receipt["extension"] = json!(id);
        }
        self.record(site.task_id, Some(site.turn), "permission.decided", receipt)?;
        Ok(Some(decision))
    }

    /// Reports a completed attempt to observers using fixed status metadata only.
    pub(super) fn observe_tool(&self, site: ToolSite<'_>, tool: &str, succeeded: bool) {
        let mut input = site.input("PostToolUse", tool);
        input["status"] = json!(call_status(succeeded));
        let _ = self.tool_hooks(site, tool, &input, false);
        let _ = self.task_extension_hooks(site, tool, &input, false);
    }

    fn task_extension_hooks(
        &self,
        site: ToolSite<'_>,
        tool: &str,
        input: &Value,
        before: bool,
    ) -> Result<Option<(String, usize, String)>, HarnessError> {
        let call = ToolCall {
            id: site.task_id,
            opened: Some(site.opened),
            offline: site.offline,
            tool,
            before,
        };
        let mut record = |payload| {
            self.record(site.task_id, Some(site.turn), "task.hook_context", payload)
                .map(drop)
        };
        self.extension_tool_hooks(call, input, &|| site.stopped(), &mut record)
    }

    /// The user's own: the rank of the one that refuses the call, and its reason.
    fn tool_hooks(
        &self,
        site: ToolSite<'_>,
        tool: &str,
        input: &Value,
        before: bool,
    ) -> Result<Option<(usize, String)>, HarnessError> {
        let Some(path) = &self.config.user_hooks else {
            return Ok(None);
        };
        // The message said so (run_hooks).
        if self.org_hooks().is_err() {
            return Ok(None);
        }
        // An unreadable file refuses nothing: the next message says why (run_hooks).
        let Ok(Some((path, file))) = read(path, site.protected) else {
            return Ok(None);
        };
        let (event, hooks) = if before {
            ("PreToolUse", file.pre_tool_use)
        } else {
            ("PostToolUse", file.post_tool_use)
        };
        if hooks.is_empty() {
            return Ok(None);
        }
        let record =
            |payload| self.record(site.task_id, Some(site.turn), "task.hook_context", payload);
        if hooks.len() > TOOL_HOOK_COUNT {
            record(
                json!({ "event": event, "tool": tool, "error": "too many tool hooks (maximum 16)" }),
            )?;
            return Ok(None);
        }
        let values = self.secret_values(site.task_id);
        let Some(input) = tool_input(input, values.as_deref()) else {
            record(
                json!({ "event": event, "tool": tool, "error": "tool hook input exceeds 64 KiB" }),
            )?;
            return Ok(None);
        };
        let stopped = || site.stopped();
        let deadline = Instant::now() + TOOL_HOOK_TIME;
        for (index, hook) in hooks.into_iter().enumerate() {
            if stopped() {
                if before {
                    return Err(interrupted());
                }
                break;
            }
            let mut journaled = json!({ "event": event, "index": index, "tool": tool });
            match hook.matches(tool) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(error) => {
                    journaled["error"] = json!(error);
                    record(journaled)?;
                    continue;
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                journaled["error"] = json!("tool hook time budget exhausted");
                record(journaled)?;
                break;
            }
            let timeout =
                Duration::from_secs(hook.timeout.unwrap_or(DEFAULT_TIMEOUT)).min(remaining);
            let run = || {
                let mut shell = tool_shell(path.parent().unwrap_or(&path))?;
                shell.arg(&hook.command);
                spawn(shell, &input, timeout, true, &stopped)
            };
            let mut record = |payload| record(payload).map(drop);
            if let Some(reason) = tool_hook(tool, before, &stopped, journaled, run, &mut record)? {
                return Ok(Some((index, shown_reason(&reason, values.as_deref()))));
            }
        }
        Ok(None)
    }

    /// Those of the extensions: which one refuses the call, the rank of its hook, and its reason.
    pub(super) fn extension_tool_hooks(
        &self,
        call: ToolCall<'_>,
        input: &Value,
        stopped: &dyn Fn() -> bool,
        record: &mut Told<'_>,
    ) -> Result<Option<(String, usize, String)>, HarnessError> {
        let ToolCall { tool, before, .. } = call;
        // The first message said so (run_extension_hooks).
        if call.offline || self.org_extension_hooks().is_err() {
            return Ok(None);
        }
        let event = match before {
            true => HookEvent::PreToolUse,
            false => HookEvent::PostToolUse,
        };
        // The time of the list and of the copies is theirs too: who waits counts it all.
        let deadline = Instant::now() + GUARD_TIME;
        let Hooks { mut each, altered } = match self.allowed_hooks(call.opened) {
            Ok(hooks) => hooks,
            Err(error) => {
                record(json!({
                    "event": event.name(), "extension": null, "tool": tool, "error": error.code(),
                }))?;
                return Ok(None);
            }
        };
        for id in altered {
            record(json!({ "extension": id, "tool": tool, "error": ALTERED }))?;
        }
        each.retain(|one| one.hook.event == event && one.hook.takes(tool));
        if each.is_empty() {
            return Ok(None);
        }
        let values = self.secret_values(call.id);
        let input = tool_input(input, values.as_deref());
        for (place, one) in each.iter().enumerate() {
            if stopped() {
                if before {
                    return Err(interrupted());
                }
                break;
            }
            self.extensions.note_ran(call.id, one);
            let mut journaled = of_extension(one);
            journaled["tool"] = json!(tool);
            let run = || match &input {
                _ if place >= TOOL_HOOK_COUNT => Err("too many tool hooks (maximum 16)".to_owned()),
                None => Err("tool hook input exceeds 64 KiB".to_owned()),
                Some(input) => self.run_extension_hook(one, input, deadline, stopped),
            };
            if let Some(reason) = tool_hook(tool, before, stopped, journaled, run, record)? {
                let reason = format!("extension {}: {reason}", one.id);
                let reason = shown_reason(&reason, values.as_deref());
                return Ok(Some((one.id.clone(), one.rank, reason)));
            }
        }
        Ok(None)
    }
}

/// Runs one tool hook and journals its outcome: the reason it refuses the call with, if it does.
fn tool_hook(
    tool: &str,
    before: bool,
    stopped: &dyn Fn() -> bool,
    mut journaled: Value,
    run: impl FnOnce() -> Result<Finished, String>,
    record: &mut Told<'_>,
) -> Result<Option<String>, HarnessError> {
    let started = Instant::now();
    let outcome = run().and_then(|done| match before {
        true => refusal(tool, &done),
        false => successful_exit(done.code).map(|()| None),
    });
    if before && stopped() {
        return Err(interrupted());
    }
    journaled["ms"] = json!(started.elapsed().as_millis() as u64);
    let reason = outcome.unwrap_or_else(|error| {
        journaled["error"] = json!(error);
        None
    });
    if reason.is_some() {
        journaled["decision"] = json!("deny");
    }
    record(journaled)?;
    Ok(reason)
}

fn interrupted() -> HarnessError {
    HarnessError::Stopped("interrupted during tool hooks".into())
}

/// What a hook of a message reads.
fn message_input(id: &str, cwd: &Path, event: HookEvent, prompt: &str) -> Value {
    let mut input = json!({ "hook_event_name": event.name(), "session_id": id, "cwd": cwd });
    match event {
        HookEvent::SessionStart => input["source"] = json!("startup"),
        _ => input["prompt"] = json!(prompt),
    }
    input
}

/// What the journal keeps of a hook of an extension, before its outcome: its fingerprint names the
/// command the user allowed.
fn of_extension(one: &Allowed) -> Value {
    json!({
        "event": one.hook.event.name(), "extension": one.id, "index": one.rank, "hook": one.digest,
    })
}

fn mask(input: &mut Value, values: Option<&SecretValues>) {
    match values {
        Some(values) => {
            values.sanitize_value(input);
        }
        None => orcharness_kernel_store::redact::redact_value(input),
    }
}

/// `input` masked, for a tool hook; `None` when it is too long to be given.
fn tool_input(input: &Value, values: Option<&SecretValues>) -> Option<Value> {
    let mut input = input.clone();
    mask(&mut input, values);
    (input.to_string().len() <= HOOK_BYTES).then_some(input)
}

/// The reason of a refusal, as the model and the journal get it.
fn shown_reason(reason: &str, values: Option<&SecretValues>) -> String {
    let mut reason = super::shown::line(reason, values);
    reason.truncate(reason.floor_char_boundary(1024));
    reason
}

/// `word` as a shell reads it back: quoted unless it is plain.
pub(super) fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./=:@%+,".contains(c);
    match !word.is_empty() && word.chars().all(plain) {
        true => word.to_owned(),
        false => format!("'{}'", word.replace('\'', r"'\''")),
    }
}

/// The tool Claude Code would name for `request`, and its input: a model's cell is
/// `run_code`, a host command `Bash` with its argv as one shell line, so that a Bash guard
/// reads it as it reads Claude Code's. No other request runs a `PreToolUse` hook.
fn guarded_call(request: &PermissionRequest) -> Option<(&'static str, Value)> {
    match (request.kind, request.name.as_str()) {
        (RequestKind::Tool, "run_code") => {
            Some(("run_code", json!({ "code": request.input["code"] })))
        }
        (RequestKind::HostCall, name) if crate::permissions::is_host_command(name) => {
            let argv = request.input["argv"].as_array()?;
            let words = argv.iter().filter_map(Value::as_str);
            let command: Vec<String> = words.map(shell_word).collect();
            Some((
                "Bash",
                json!({ "command": command.join(" "), "description": request.input["reason"] }),
            ))
        }
        _ => None,
    }
}

/// The reason a finished guard gives to refuse the call `tool`, as Claude Code reads it:
/// exit code 2 with its standard error, or `permissionDecision: "deny"` printed on success.
/// Another exit code is a failure of the guard, which refuses nothing.
fn refusal(tool: &str, done: &Finished) -> Result<Option<String>, String> {
    match done.code {
        Some(2) => {
            let said = done.stderr.trim();
            Ok(Some(match said.is_empty() {
                true => format!("PreToolUse:{tool} hook error: refused (exit code 2)"),
                false => format!("PreToolUse:{tool} hook error: {said}"),
            }))
        }
        Some(0) => {
            let output: Value = serde_json::from_str(done.stdout.trim()).unwrap_or_default();
            let decision = &output["hookSpecificOutput"];
            Ok((decision["permissionDecision"] == "deny").then(|| {
                decision["permissionDecisionReason"]
                    .as_str()
                    .filter(|reason| !reason.trim().is_empty())
                    .unwrap_or("refused by a PreToolUse hook")
                    .to_owned()
            }))
        }
        Some(code) => Err(format!("exit code {code}")),
        None => Err("stopped by a signal".to_owned()),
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
/// context, or why it gave none.
fn run_command(
    command: &str,
    input: &Value,
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
) -> Result<String, String> {
    let mut shell = if cfg!(windows) {
        let mut shell = Command::new("cmd");
        shell.arg("/C");
        shell
    } else {
        let mut shell = Command::new("sh");
        shell.arg("-c");
        shell
    };
    shell.arg(command);
    let done = spawn(shell, input, timeout, false, stopped)?;
    successful_exit(done.code)?;
    Ok(context_of(&done.stdout))
}

fn successful_exit(code: Option<i32>) -> Result<(), String> {
    match code {
        Some(0) => Ok(()),
        Some(code) => Err(format!("exit code {code}")),
        None => Err("stopped by a signal".to_owned()),
    }
}

/// What a finished command left: its exit code (`None` when a signal stopped it), then its
/// output and its error output, each read up to four times [`CONTEXT_LIMIT`].
struct Finished {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `process` with `input` on its standard input. Past `timeout`, the hook is killed: why it
/// gave nothing, as when it does not start. `contained`: nothing it started outlives it, and it
/// may not print past [`HOOK_BYTES`].
fn spawn(
    process: Command,
    input: &Value,
    timeout: Duration,
    contained: bool,
    stopped: &dyn Fn() -> bool,
) -> Result<Finished, String> {
    let until = Instant::now() + timeout;
    let child = start(process, stopped)?;
    follow(child, input, (timeout, until), contained, stopped)
}

/// Starts `process` in a group of its own, unless it is stopped already: a command may have done
/// its work by the time it is killed.
pub(super) fn start(mut process: Command, stopped: &dyn Fn() -> bool) -> Result<Child, String> {
    if stopped() {
        return Err("interrupted".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    process
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start: {error}"))
}

/// The end of a process [`start`] gave, as [`spawn`] tells it: `timeout` is what it had, up to
/// `deadline`, its own start included.
fn follow(
    mut child: Child,
    input: &Value,
    (timeout, deadline): (Duration, Instant),
    contained: bool,
    stopped: &dyn Fn() -> bool,
) -> Result<Finished, String> {
    // Written and read beside the wait: a command that reads nothing, or prints a lot,
    // never blocks the message past its timeout.
    let mut stdin = child.stdin.take().expect("piped");
    let input = input.to_string();
    std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let read = |mut stream: Box<dyn Read + Send>| {
        let (send, text) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stream
                .by_ref()
                .take(HOOK_BYTES as u64 + 1)
                .read_to_end(&mut bytes);
            let _ = send.send(bytes);
        });
        text
    };
    let stdout = read(Box::new(child.stdout.take().expect("piped")));
    let stderr = read(Box::new(child.stderr.take().expect("piped")));
    let (mut output, mut errors) = (None, None);
    let mut exited = false;
    loop {
        if stopped() {
            stop_hook(&mut child);
            return Err("interrupted".to_owned());
        }
        if !exited {
            match hook_exited(&mut child) {
                Ok(done) => exited = done,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    stop_hook(&mut child);
                    return Err(format!("cannot wait for hook: {error}"));
                }
            }
            // The unreaped leader reserves the process group ID. Tool observers
            // cannot leave descendants alive after their script exits.
            #[cfg(unix)]
            if exited && contained {
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            }
        }
        if output.is_none() {
            output = stdout.try_recv().ok();
        }
        if errors.is_none() {
            errors = stderr.try_recv().ok();
        }
        if exited && output.is_some() && errors.is_some() {
            let status = child.wait().map_err(|error| error.to_string())?;
            let collect = |mut bytes: Vec<u8>| {
                if bytes.len() > HOOK_BYTES && contained {
                    return Err("hook output exceeds 64 KiB".to_owned());
                }
                bytes.truncate(HOOK_BYTES);
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            };
            return Ok(Finished {
                code: status.code(),
                stdout: collect(output.unwrap_or_default())?,
                stderr: collect(errors.unwrap_or_default())?,
            });
        }
        if Instant::now() >= deadline {
            stop_hook(&mut child);
            return Err(if exited {
                "output left open after the command ended".to_owned()
            } else if contained {
                format!("timed out after {} ms", timeout.as_millis())
            } else {
                format!("timed out after {} s", timeout.as_secs())
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn hook_exited(child: &mut Child) -> std::io::Result<bool> {
    // Keep the leader waitable until both pipes drain: its reserved PID
    // prevents signaling a reused process group on timeout or Stop.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as _,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { info.si_pid() } == child.id() as i32)
}

#[cfg(not(unix))]
fn hook_exited(child: &mut Child) -> std::io::Result<bool> {
    child.try_wait().map(|status| status.is_some())
}

fn stop_hook(child: &mut Child) {
    #[cfg(unix)]
    {
        // The unreaped child is still the leader of the hook's process group.
        let group = -(child.id() as i32);
        unsafe { libc::kill(group, libc::SIGTERM) };
        std::thread::sleep(Duration::from_millis(50));
        unsafe { libc::kill(group, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = child.kill();
    let _ = child.wait();
}

fn tool_shell(directory: &Path) -> Result<Command, String> {
    let (mut shell, path) = if cfg!(windows) {
        let system = std::env::var_os("SystemRoot").ok_or("SystemRoot is missing")?;
        let path = PathBuf::from(&system).join("System32");
        let mut command = Command::new(path.join("cmd.exe"));
        command
            .arg("/D")
            .arg("/C")
            .env_clear()
            .env("SystemRoot", system);
        (command, path.into_os_string())
    } else {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").env_clear();
        (command, "/usr/bin:/bin".into())
    };
    shell.current_dir(directory).env("PATH", path);
    for name in ["HOME", "USERPROFILE", "LANG"] {
        if let Some(value) = std::env::var_os(name) {
            shell.env(name, value);
        }
    }
    Ok(shell)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn tool_site(project: &Path) -> ToolSite<'_> {
        ToolSite {
            task_id: "fixture-task",
            turn: 1,
            cwd: project,
            protected: [project; 3],
            opened: project,
            offline: false,
            control: None,
            tool_use_id: Some("tool-id"),
        }
    }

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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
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
        assert_eq!(events[2]["error"], "exit code 2");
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

    /// A guard that exits with 2 refuses the cell before the kernel runs it, and the model
    /// reads its standard error; a cell it lets go runs as usual.
    #[cfg(unix)]
    #[test]
    fn a_pre_tool_use_guard_refuses_a_cell_before_it_runs() {
        use crate::permissions::{Decision, StaticApprover};
        use std::sync::Arc;
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let hooks = dir.path().join("hooks.json");
        let guard = r#"case "$(cat)" in *'.env'*) echo 'the cell opens .env' >&2; exit 2;; esac"#;
        std::fs::write(
            &hooks,
            json!({ "PreToolUse": [
                { "matcher": "Read|Grep|Bash", "command": "exit 2" },
                { "matcher": "run_code", "command": guard },
            ]})
            .to_string(),
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(dir.path().join("data"));
        config.user_hooks = Some(hooks);
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        let mut task = harness.create_task_in_folder(&project, "guard").unwrap();
        let mut engine = crate::engine::ScriptedEngine::from_cells(&[
            "open('allowed.txt', 'w').write('x')",
            "open('refused.txt', 'w').write('.env')",
        ]);
        harness.run_turn(&mut task, "go", &mut engine).unwrap();
        assert!(project.join("allowed.txt").exists());
        assert!(!project.join("refused.txt").exists());
        let events = harness.journal.task_events(&task.id).unwrap();
        let decided: Vec<&Value> = events
            .iter()
            .filter(|event| event.kind == "permission.decided" && event.payload["by"] == "hook")
            .map(|event| &event.payload)
            .collect();
        let [decided] = decided[..] else {
            panic!("{decided:?}")
        };
        assert_eq!(decided["key"], "tool:run_code");
        assert_eq!(decided["hook"], 1);
        assert_eq!(decided["decision"]["decision"], "deny");
        assert_eq!(
            decided["decision"]["reason"],
            "PreToolUse:run_code hook error: the cell opens .env"
        );
        // The model read the reason: the scripted engine says it back.
        let said = serde_json::to_string(&events).unwrap();
        assert!(
            said.contains("Refusal received (PreToolUse:run_code hook error: the cell opens .env)")
        );
        // Each guard run is journaled; the `Bash` one never ran for a cell.
        let runs: Vec<&Value> = events
            .iter()
            .filter(|event| event.kind == "task.hook_context")
            .map(|event| &event.payload)
            .collect();
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!(runs
            .iter()
            .all(|run| run["index"] == 1 && run["tool"] == "run_code"));
        assert_eq!(runs[1]["decision"], "deny");
        harness.close_task(task).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_guard_does_not_receive_a_known_secret() {
        use crate::permissions::StaticApprover;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        let project = dir.path().join("project");
        let seen = dir.path().join("seen.json");
        std::fs::create_dir(&project).unwrap();
        let fixture = "fixture-value-967312";
        let command = format!(
            "cat > '{}' ; printf '%s' '{fixture}' >&2; exit 2",
            seen.display()
        );
        std::fs::write(
            &hooks,
            json!({
                "PreToolUse": [{ "command": command }]
            })
            .to_string(),
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(dir.path().join("data"));
        config.user_hooks = Some(hooks);
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        harness.use_secret_values(
            "fixture-task",
            Arc::new(crate::secret_values::SecretValues::new(&[(
                "FIXTURE".into(),
                vec![fixture.into()],
            )])),
        );
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input: json!({"code":format!("print('{fixture}')")}),
        };
        let decision = harness
            .guard_tool(tool_site(&project), &request)
            .unwrap()
            .unwrap();
        let payload = std::fs::read_to_string(&seen).unwrap();
        assert!(
            !payload.contains(fixture),
            "the hook received the known value"
        );
        assert!(!serde_json::to_string(&decision).unwrap().contains(fixture));
    }

    #[cfg(unix)]
    #[test]
    fn a_project_cannot_supply_a_host_hook_via_the_user_path() {
        use crate::permissions::StaticApprover;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let hooks = dir.path().join("hooks.json");
        let project_hooks = project.join("hooks.json");
        std::fs::write(&project_hooks, r#"{"PreToolUse":[{"command":"exit 2"}]}"#).unwrap();
        std::os::unix::fs::symlink(&project_hooks, &hooks).unwrap();
        for configured in [None, Some(project_hooks), Some(hooks)] {
            let mut config = crate::HarnessConfig::new(dir.path().join("data"));
            config.user_hooks = configured;
            let harness = Harness::open(
                config,
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(crate::harness::NullSink),
            )
            .unwrap();
            let request = PermissionRequest {
                kind: RequestKind::Tool,
                name: "run_code".into(),
                input: json!({"code":"print('test')"}),
            };
            assert!(harness
                .guard_tool(tool_site(&project), &request)
                .unwrap()
                .is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn tool_observers_report_execution_without_deciding_or_receiving_results() {
        use crate::permissions::{Answer, Approver, Card};
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct Interactive(Mutex<Vec<String>>);
        impl Approver for Interactive {
            fn decide(&self, card: &Card) -> Answer {
                let reason = card.input["reason"].as_str().unwrap();
                self.0.lock().unwrap().push(reason.to_owned());
                match reason {
                    "operator refuses" => Decision::Deny {
                        reason: "refused by operator".into(),
                    },
                    _ => Decision::Allow,
                }
                .into()
            }

            fn interactive_commands(&self) -> bool {
                true
            }
        }

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        let project = dir.path().join("project");
        let seen = dir.path().join("seen.jsonl");
        std::fs::create_dir(&project).unwrap();
        let observer = format!(
            r#"printf '%s\n' "$(cat)" >> '{}'; echo '{{"hookSpecificOutput":{{"permissionDecision":"deny"}}}}'"#,
            seen.display()
        );
        let allow = r#"echo '{"hookSpecificOutput":{"permissionDecision":"allow"}}'"#;
        std::fs::write(
            &hooks,
            json!({
                "before_tool": [{ "command": allow }],
                "after_tool": [{ "matcher": "Bash|run_code", "command": observer }]
            })
            .to_string(),
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(dir.path().join("data"));
        config.user_hooks = Some(hooks);
        let approver = Arc::new(Interactive::default());
        let harness =
            Harness::open(config, approver.clone(), Arc::new(crate::harness::NullSink)).unwrap();
        let mut task = harness.create_task_in_folder(&project, "hooks").unwrap();
        let mut engine = crate::engine::ScriptedEngine::from_cells(&[
            r#"
result = orcharness.host_command(["/usr/bin/printf", "fixture-command-result"], "operator approves")
assert result["output"] == "fixture-command-result"
try:
    orcharness.host_command(["/usr/bin/printf", "unexpected"], "operator refuses")
except Exception as failure:
    assert "refused by operator" in str(failure)
else:
    raise AssertionError("a guard overrode the operator")
print("fixture-cell-result")
"#,
            "raise ValueError('fixture-cell-error')",
        ]);
        harness.run_turn(&mut task, "tools", &mut engine).unwrap();
        assert_eq!(
            *approver.0.lock().unwrap(),
            ["operator approves", "operator refuses"]
        );
        let input = std::fs::read_to_string(&seen).unwrap();
        for value in [
            "fixture-command-result",
            "fixture-cell-result",
            "fixture-cell-error",
        ] {
            assert!(!input.contains(value), "observer received tool contents");
        }
        let events: Vec<Value> = input
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let statuses: Vec<_> = events
            .iter()
            .map(|event| {
                (
                    event["tool_name"].as_str().unwrap(),
                    event["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            statuses,
            [
                ("Bash", "completed"),
                ("run_code", "completed"),
                ("run_code", "failed")
            ]
        );
        assert!(events
            .iter()
            .all(|event| event["hook_event_name"] == "PostToolUse"));
        assert_eq!(events[0]["tool_use_id"], "cell-1");
        assert_eq!(events[2]["tool_use_id"], "cell-2");
        harness.close_task(task).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn tool_hooks_have_a_shared_deadline_and_cannot_grant_on_failure() {
        use crate::permissions::{Rule, StaticApprover};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(
            &hooks,
            json!({
                "before_tool": [
                    { "command": "sleep 20", "timeout": 1 },
                    { "command": "sleep 20", "timeout": 20 },
                    { "command": "sleep 20", "timeout": 20 }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(dir.path().join("data"));
        config.user_hooks = Some(hooks);
        config
            .policy
            .rules
            .insert("tool:run_code".into(), Rule::Deny);
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input: json!({"code":"print(1)"}),
        };
        let started = Instant::now();
        assert_eq!(
            harness.guard_tool(tool_site(&project), &request).unwrap(),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(matches!(
            harness
                .authorize(
                    "fixture-task",
                    1,
                    crate::permissions::PermissionMode::Auto,
                    &[],
                    request,
                    None,
                )
                .unwrap(),
            Decision::Deny { .. }
        ));
        let events = harness.journal.task_events("fixture-task").unwrap();
        assert!(events.iter().any(|e| e.kind == "task.hook_context"
            && e.payload["error"]
                .as_str()
                .is_some_and(|error| error.starts_with("timed out"))));
    }

    #[test]
    fn the_tool_hook_file_recognizes_both_user_events() {
        assert!(serde_json::from_str::<HooksFile>(
            r#"{
            "before_tool":[{"matcher":"run_code","command":"exit 2"}],
            "after_tool":[{"matcher":"run_code","command":"exit 0"}]
        }"#
        )
        .is_ok());
    }

    #[test]
    fn a_matcher_names_tools_as_claude_code_reads_it() {
        let guard = |matcher: &str| ToolHook {
            matcher: matcher.into(),
            command: String::new(),
            timeout: None,
        };
        assert!(guard("").matches("run_code").unwrap());
        assert!(guard("*").matches("Bash").unwrap());
        assert!(guard("Read|Grep|Bash").matches("Bash").unwrap());
        assert!(guard("Bash, run_code").matches("run_code").unwrap());
        assert!(!guard("Read|Grep|Bash").matches("run_code").unwrap());
        assert!(!guard("Bash").matches("BashOutput").unwrap());
        assert!(guard("Edit.*").matches("Edit").is_err());
    }

    #[test]
    fn a_host_command_reaches_a_guard_as_one_bash_line() {
        let request = PermissionRequest {
            kind: RequestKind::HostCall,
            name: "command.once".into(),
            input: json!({ "argv": ["/usr/bin/cat", ".env", "it's here", ""], "reason": "read it", "cwd": "/w" }),
        };
        let (tool, input) = guarded_call(&request).unwrap();
        assert_eq!(tool, "Bash");
        assert_eq!(input["command"], r"/usr/bin/cat .env 'it'\''s here' ''");
        assert_eq!(input["description"], "read it");
        let cell = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input: json!({ "code": "print(1)" }),
        };
        assert_eq!(
            guarded_call(&cell).unwrap(),
            ("run_code", json!({ "code": "print(1)" }))
        );
        let write = PermissionRequest {
            kind: RequestKind::HostCall,
            name: "fs.write".into(),
            input: json!({ "path": ".env" }),
        };
        assert!(guarded_call(&write).is_none());
    }

    #[test]
    fn a_guard_refuses_by_exit_code_2_or_by_a_deny_decision_only() {
        let done = |code, stdout: &str, stderr: &str| Finished {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        assert_eq!(
            refusal("Bash", &done(Some(2), "", "Blocked: .env\n")).unwrap(),
            Some("PreToolUse:Bash hook error: Blocked: .env".into())
        );
        assert_eq!(
            refusal("Bash", &done(Some(2), "", "")).unwrap(),
            Some("PreToolUse:Bash hook error: refused (exit code 2)".into())
        );
        let deny = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"no secrets"}}"#;
        assert_eq!(
            refusal("Bash", &done(Some(0), deny, "")).unwrap(),
            Some("no secrets".into())
        );
        // Allowing is the harness's permissions' call, not a hook's.
        let allow = r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#;
        assert_eq!(refusal("Bash", &done(Some(0), allow, "")).unwrap(), None);
        assert_eq!(refusal("Bash", &done(Some(0), "{}", "")).unwrap(), None);
        assert_eq!(refusal("Bash", &done(Some(0), "text", "")).unwrap(), None);
        assert_eq!(
            refusal("Bash", &done(Some(1), "", "oops")).unwrap_err(),
            "exit code 1"
        );
        assert_eq!(
            refusal("Bash", &done(None, "", "")).unwrap_err(),
            "stopped by a signal"
        );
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
            run_command(prompt, &input, Duration::from_secs(5), &|| false).unwrap(),
            "salut"
        );
        assert_eq!(
            run_command("exit 3", &input, Duration::from_secs(5), &|| false).unwrap_err(),
            "exit code 3"
        );
        let started = Instant::now();
        assert_eq!(
            run_command("sleep 5", &input, Duration::from_secs(1), &|| false).unwrap_err(),
            "timed out after 1 s"
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_hook_kills_its_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("survived");
        let command = format!(
            "(trap '' TERM; sleep 1.4; touch '{}') & wait",
            marker.display()
        );
        assert_eq!(
            run_command(&command, &json!({}), Duration::from_secs(1), &|| false).unwrap_err(),
            "timed out after 1 s"
        );
        // The child's post-timeout action would have happened if it were alive.
        std::thread::sleep(Duration::from_millis(600));
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn stop_interrupts_the_current_context_hook_and_skips_later_hooks_and_the_engine() {
        use crate::permissions::{Decision, StaticApprover};
        use std::sync::Arc;
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let ready = dir.path().join("ready");
        let second_hook = dir.path().join("second-hook");
        let hooks = dir.path().join("hooks.json");
        std::fs::write(
            &hooks,
            json!({"UserPromptSubmit": [
                {"command": format!("touch '{}'; sleep 5", ready.display())},
                {"command": format!("touch '{}'", second_hook.display())}
            ]})
            .to_string(),
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(dir.path().join("data"));
        config.user_hooks = Some(hooks);
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        let mut task = harness
            .create_task_in_folder(&project, "stop-context-hook")
            .unwrap();
        let control = task.turn_control();
        let admission = control.admit();
        let mut engine = Recorder::default();
        let stopped = std::thread::scope(|scope| {
            let (done, ended) = std::sync::mpsc::channel();
            let (harness, task, engine) = (&harness, &mut task, &mut engine);
            scope.spawn(move || {
                let result = harness.run_turn(task, "pending request", engine);
                done.send(result).unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready.exists() {
                assert!(Instant::now() < deadline, "the first hook did not start");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(control.stop_admitted("fixture stop"));
            ended
                .recv_timeout(Duration::from_secs(1))
                .expect("the turn stopped during the hook")
        });
        drop(admission);
        assert!(matches!(stopped, Err(HarnessError::Stopped(reason)) if reason == "fixture stop"));
        assert!(engine.0.is_empty());
        assert!(!second_hook.exists());
        let events = harness.journal().task_events(&task.id).unwrap();
        assert!(events
            .iter()
            .any(|e| e.kind == "task.hook_context" && e.payload["error"] == "interrupted"));
    }
}
