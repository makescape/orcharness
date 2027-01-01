//! The hooks of an extension: commands its author wants run at an event of a session, on the
//! host, with the user's rights. Installing the extension runs none of them. Each waits for a
//! word of its own, which holds for one fingerprint: that of the command, of when it runs and of
//! every file of the copy it runs from. Another byte in any of them, and the user is asked again.
//!
//! What the user decided is in the entry of the extension ([`super::index`]), told to the journal
//! before it is written: it holds after a restart as the rest of the list does, a list changed from
//! outside suspends every extension and its hooks with it, and a removal leaves nothing of it.
//!
//! `hooks/hooks.json` of Claude Code is read, and what [`crate::harness::hooks`] can give: four
//! events, matchers that name tools. A field that would change when a command runs, or how it is
//! waited for, leaves it out: it would not be the hook its author wrote. The `hooks.json` of Agent
//! Plugins is not read: its commands get and answer a form of their own (§7.3), with an event
//! (`Stop`) nothing gives here.
use super::format::{Why, CLIENT_VALUES, DATAS, ROOTS};
use super::index::{copy_of, step, verified, Entry, Index, State};
use super::servers::{Places, Server, Unpinned};
use super::{now_ms, ExtensionError, ExtensionView};
use crate::harness::hooks::{names, shell_word, start, CONTEXT_TIME, DEFAULT_TIMEOUT, GUARD_TIME};
use crate::harness::shown;
use crate::harness::systems::Snapshot;
use crate::harness::trust::sha256;
use crate::harness::Harness;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) const FILE: &str = "hooks/hooks.json";
/// Hooks of one extension that may run: each asks for a decision.
const HOOKS_MAX: usize = 32;
/// The tools a hook is told of (`harness::hooks`).
const TOOLS: [&str; 2] = ["Bash", "run_code"];
/// The tool of a session of Bash: it has no cell.
pub(super) const BASH: &str = "Bash";
/// Why a session of Bash never runs one that waits for a cell.
const NOT_WITH_BASH: &str = "it waits for a run_code cell, and a session of Bash has none";
/// Why one that comes after the time of its event does not start.
const LATE: &str = "no time was left to start it";
/// How long a hook that is stopped has to end: its two signals, and a margin.
const STOPPING: Duration = Duration::from_secs(2);

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HookEvent {
    /// Before the first message of a session.
    SessionStart,
    /// Before each message the user sends.
    UserPromptSubmit,
    /// Before a cell or a command of the host, which it may refuse.
    PreToolUse,
    /// After it.
    PostToolUse,
}

impl HookEvent {
    /// Whether it comes before the message of `turn`.
    pub(in crate::harness) fn before_message(self, turn: u32) -> bool {
        match self {
            Self::SessionStart => turn == 1,
            event => event == Self::UserPromptSubmit,
        }
    }

    pub(super) fn of_a_tool(self) -> bool {
        matches!(self, Self::PreToolUse | Self::PostToolUse)
    }

    const ALL: [Self; 4] = [
        Self::SessionStart,
        Self::UserPromptSubmit,
        Self::PreToolUse,
        Self::PostToolUse,
    ];

    /// Its name, as Claude Code writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
        }
    }

    fn of_tool(self) -> bool {
        matches!(self, Self::PreToolUse | Self::PostToolUse)
    }
}

/// A command an extension wants run, checked against the files of its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::harness) struct Hook {
    pub event: HookEvent,
    /// The names it was written for; none for each occurrence of its event.
    pub matcher: Option<String>,
    /// A line for the shell, or the program itself when it has `args`.
    command: String,
    args: Option<Vec<String>>,
    /// In seconds, as written.
    timeout: Option<u64>,
    /// The same command as a server's, which holds it within the package.
    program: Server,
}

/// What the user decided of one hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::harness) struct HookDecision {
    /// [`Hook::digest`]: what the decision holds for, and nothing else.
    pub digest: String,
    /// [`Hook::said`]: finds the same command in another version, where nothing is decided yet.
    pub said: String,
    /// Once the hook is gone its fingerprint alone cannot tell which harness could run it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kernel_only: bool,
    pub allowed: bool,
    pub at: i64,
}

/// Where a hook stands. Only an allowed one ever runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookState {
    /// The user said nothing of it as it is now.
    Undecided,
    /// It runs at its event.
    Allowed,
    /// The user does not want it.
    Refused,
}

/// A hook, as the user reads it before they decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookView {
    /// The fingerprint a decision names: the command, when it runs, and every file of the copy.
    pub digest: String,
    /// When it runs.
    pub event: HookEvent,
    /// The names it was written for.
    pub matcher: Option<String>,
    /// The whole command, on one line, as a shell reads it. A token it holds is masked.
    pub command: String,
    /// It is stopped past this.
    pub timeout: Duration,
    /// Where it stands.
    pub state: HookState,
    /// For an undecided one: what the user had decided of the same command in another version.
    pub before: Option<bool>,
    /// Why it does not run even when it is allowed: a rule of the organization.
    pub blocked: Option<String>,
    /// Why the fingerprint does not cover all it runs.
    pub unpinned: Vec<Unpinned>,
    /// Why no session of Bash runs it.
    pub kernel_only: Option<&'static str>,
}

/// What a hooks file holds: those that may run, then `(which one, why, the reason)` of the others.
pub(super) type Read = (Vec<Hook>, Vec<(String, Why, String)>);

/// The hooks of `fields`, the content of [`FILE`].
pub(super) fn read(fields: &Map<String, Value>, snapshot: &Snapshot) -> Result<Read, String> {
    let events = match fields.get("hooks") {
        Some(Value::Object(events)) => events,
        Some(_) => return Err("hooks is not an object".into()),
        None => return Ok(Read::default()),
    };
    let (mut hooks, mut left): Read = Read::default();
    for (name, groups) in events {
        let place = format!("{FILE} {}", shown::text(name));
        let Some(event) = HookEvent::ALL.into_iter().find(|one| one.name() == name) else {
            let reason = format!("Orcharness has no event named {}", shown::text(name));
            left.push((place, Why::Unsupported, reason));
            continue;
        };
        let Some(groups) = groups.as_array() else {
            left.push((place, Why::Declaration, "an array is expected".into()));
            continue;
        };
        let mut rank = 0;
        for group in groups {
            for handler in group["hooks"].as_array().into_iter().flatten() {
                rank += 1;
                let place = format!("{place} #{rank}");
                match Hook::read(event, &group["matcher"], handler, snapshot) {
                    // The same one twice is one decision, and one run.
                    Ok(hook) if hooks.contains(&hook) => {}
                    Ok(_) if hooks.len() >= HOOKS_MAX => {
                        let reason = format!("only {HOOKS_MAX} hooks of an extension are read");
                        left.push((place, Why::Declaration, reason));
                    }
                    Ok(hook) => hooks.push(hook),
                    Err((why, reason)) => left.push((place, why, reason)),
                }
            }
        }
    }
    hooks.sort_by_key(|hook| hook.event);
    Ok((hooks, left))
}

/// `$NAME` or `${NAME}` at the start of `text`, for a folder of the extension: the name, and what
/// follows. `braced`: the second form alone.
fn folder_at(text: &str, braced: bool) -> Option<(&'static str, &str)> {
    ROOTS.into_iter().chain(DATAS).find_map(|name| {
        let whole = |rest: &str| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        let rest = text.strip_prefix('$')?;
        let in_braces = rest
            .strip_prefix('{')
            .and_then(|rest| rest.strip_prefix(name)?.strip_prefix('}'));
        let bare = || {
            rest.strip_prefix(name)
                .filter(|rest| !braced && whole(rest))
        };
        in_braces.or_else(bare).map(|rest| (name, rest))
    })
}

/// The variables `text` reads, by name.
fn variables(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('$').map(|(at, _)| {
        let rest = text[at + 1..].trim_start_matches('{');
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        &rest[..end]
    })
}

/// Whether what starts `rest` has quotes of its own, or none: the text of a command (`$(…)`, a
/// backquote), of a value (`${NAME:-…}`), of a document (`<<`) or of a comment.
fn nested(rest: &str, quote: Option<char>, word_starts: bool) -> bool {
    let value = || {
        rest.strip_prefix("${").is_some_and(|inner| {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
            !inner.trim_start_matches(plain).starts_with('}')
        })
    };
    match quote {
        Some('\'') => false,
        Some(_) => rest.starts_with("$(") || rest.starts_with('`') || value(),
        None => {
            ["$(", "`", "<<", "$'"]
                .iter()
                .any(|start| rest.starts_with(start))
                || value()
                || (word_starts && rest.starts_with('#'))
        }
    }
}

/// `line` with each folder of the extension kept as one word wherever its author did not quote it:
/// here its path may hold a space (`Application Support`). Within single quotes too, where Claude
/// Code writes the path all the same. `None` when one is named where the quotes around it are not
/// known without reading the line as a shell does ([`nested`]). With it, whether the data folder is
/// one of them.
fn whole_folders(line: &str) -> Option<(String, bool)> {
    let mut out = String::with_capacity(line.len() + 8);
    let mut quote = None;
    let mut data = false;
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if let Some((name, after)) = folder_at(rest, quote == Some('\'')) {
            data |= DATAS.contains(&name);
            out.push_str(&match quote {
                None => format!("\"${{{name}}}\""),
                Some('\'') => format!("'\"${{{name}}}\"'"),
                Some(_) => format!("${{{name}}}"),
            });
            rest = after;
            continue;
        }
        let word_starts = out.ends_with(|c: char| c.is_whitespace() || ";&|()".contains(c));
        if nested(rest, quote, word_starts || out.is_empty()) {
            let folder = |name: &str| ROOTS.contains(&name) || DATAS.contains(&name);
            if variables(rest).any(folder) {
                return None;
            }
            out.push_str(rest);
            break;
        }
        let mut taken = c.len_utf8();
        match (c, quote) {
            ('\\', None | Some('"')) => {
                taken += rest[taken..].chars().next().map_or(0, char::len_utf8);
            }
            ('\'' | '"', None) => quote = Some(c),
            (c, Some(open)) if c == open => quote = None,
            _ => {}
        }
        out.push_str(&rest[..taken]);
        rest = &rest[taken..];
    }
    Some((out, data))
}

/// A value only Claude Code gives that `text` reads, but for the folders of the extension.
fn client_value(text: &str) -> Option<String> {
    let own = |name: &str| ROOTS.contains(&name) || DATAS.contains(&name);
    let theirs = |name: &str| name.starts_with("CLAUDE_") || CLIENT_VALUES.contains(&name);
    let found = variables(text).find(|name| !own(name) && theirs(name));
    found.map(str::to_owned)
}

impl Hook {
    fn read(
        event: HookEvent,
        matcher: &Value,
        handler: &Value,
        snapshot: &Snapshot,
    ) -> Result<Self, (Why, String)> {
        let bad = |reason: &str| (Why::Declaration, reason.to_owned());
        let unsupported = |reason: String| (Why::Unsupported, reason);
        let fields = handler
            .as_object()
            .ok_or_else(|| bad("an object is expected"))?;
        match fields.get("type").and_then(Value::as_str) {
            Some("command") => {}
            Some(other) => {
                let other = shown::text(other);
                let reason = format!("a hook of type {other}: only a command is run");
                return Err(unsupported(reason));
            }
            None => return Err(bad("type is missing")),
        }
        for (field, value) in fields {
            let plain = match field.as_str() {
                "type" | "command" | "args" | "timeout" | "statusMessage" => true,
                "async" | "asyncRewake" | "once" => *value == json!(false),
                "onFailure" => value == "continue",
                _ => false,
            };
            if !plain {
                let field = shown::text(field);
                return Err(unsupported(format!(
                    "its field \"{field}\" says when or how it runs, and is not followed here"
                )));
            }
        }
        let command = fields
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.trim().is_empty())
            .ok_or_else(|| bad("command is missing"))?;
        let args = match fields.get("args") {
            None | Some(Value::Null) => None,
            Some(Value::Array(args)) => Some(
                args.iter()
                    .map(|arg| arg.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| bad("args expects strings"))?,
            ),
            Some(_) => return Err(bad("args expects an array of strings")),
        };
        if cfg!(windows) && args.is_none() {
            let reason =
                "it is a line for a shell Windows does not have: with args, it is a program";
            return Err(unsupported(reason.into()));
        }
        let timeout = match fields.get("timeout") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| bad("timeout expects a number of seconds"))?,
            ),
        };
        let matcher = match matcher {
            Value::Null => None,
            Value::String(matcher) => Some(matcher.trim()).filter(|m| !m.is_empty() && *m != "*"),
            _ => return Err(bad("matcher expects a string")),
        };
        // Claude Code reads none for a message.
        let matcher = matcher.filter(|_| event != HookEvent::UserPromptSubmit);
        if let Some(matcher) = matcher {
            let no = |reason: String| (Why::Matcher, shown::text(&reason));
            let mut named = names(matcher).map_err(no)?;
            if event == HookEvent::SessionStart && !named.any(|name| name == "startup") {
                return Err(no(format!(
                    "it waits for {matcher}: only a session that begins (startup) runs one here"
                )));
            }
            if event.of_tool() && !named.any(|name| TOOLS.contains(&name)) {
                return Err(no(format!(
                    "it waits for {matcher}: a hook is told of {} alone here",
                    TOOLS.join(" and ")
                )));
            }
        }
        let texts = || std::iter::once(command).chain(args.iter().flatten().map(String::as_str));
        if let Some(value) = texts().find_map(client_value) {
            let reason = format!("it reads {value}, which only Claude Code gives");
            return Err((Why::ClientValue, reason));
        }
        let program = match &args {
            Some(args) => json!({ "command": command, "args": args }),
            None => json!({ "command": "sh", "args": ["-c", command] }),
        };
        let program =
            Server::read("hook", &program, false, snapshot).map_err(|(why, reason)| {
                match (why, &args) {
                    // Of a line for the shell, there is no telling the program from its arguments.
                    (Why::Outside, None) => {
                        (why, "a path of its command leaves the extension".into())
                    }
                    _ => (why, reason),
                }
            })?;
        if args.is_none() && whole_folders(command).is_none() {
            return Err(unsupported(
                "it names a folder of the extension within or after $(…), `…`, ${…:-…}, << or a \
                 comment, where its path may be cut at a space"
                    .into(),
            ));
        }
        Ok(Self {
            event,
            matcher: matcher.map(str::to_owned),
            command: command.to_owned(),
            args,
            timeout,
            program,
        })
    }

    /// Whether it was written for the tool `name`.
    pub fn takes(&self, name: &str) -> bool {
        match &self.matcher {
            None => true,
            Some(matcher) => names(matcher).is_ok_and(|mut names| names.any(|one| one == name)),
        }
    }

    /// Whether its event may come in a session of Bash.
    pub(super) fn with_bash(&self) -> bool {
        !self.event.of_a_tool() || self.takes(BASH)
    }

    /// What its author wrote of it.
    pub(super) fn said(&self) -> String {
        let said = json!([
            self.event.name(),
            self.matcher,
            self.command,
            self.args,
            self.timeout
        ]);
        sha256(said.to_string().as_bytes())
    }

    /// The fingerprint a decision holds for, in the copy whose own is `copy`. All of its files
    /// count, not those the command names alone: what it starts may read any of them.
    pub fn digest(&self, copy: &str) -> String {
        sha256(
            json!(["orcharness hook 1", copy, self.said()])
                .to_string()
                .as_bytes(),
        )
    }

    /// How long it may run, alone: those of one event share as much.
    pub fn time(&self) -> Duration {
        let most = match self.event.of_tool() {
            true => GUARD_TIME,
            false => CONTEXT_TIME,
        };
        Duration::from_secs(self.timeout.unwrap_or(DEFAULT_TIMEOUT)).min(most)
    }

    /// Why its fingerprint does not cover all it runs. A shell reads the data folder without the
    /// braces a server needs.
    fn unpinned(&self) -> Vec<Unpinned> {
        let mut found = self.program.unpinned();
        let data = || whole_folders(&self.command).is_some_and(|(_, data)| data);
        if self.args.is_none() && !found.contains(&Unpinned::Data) && data() {
            found.push(Unpinned::Data);
            found.sort();
        }
        found
    }

    pub(super) fn stands(&self, copy: &str, decided: &[HookDecision]) -> (HookState, Option<bool>) {
        let digest = self.digest(copy);
        if let Some(one) = decided.iter().find(|one| one.digest == digest) {
            return match one.allowed {
                true => (HookState::Allowed, None),
                false => (HookState::Refused, None),
            };
        }
        let said = self.said();
        let before = decided.iter().find(|one| one.said == said);
        (HookState::Undecided, before.map(|one| one.allowed))
    }

    pub(super) fn view(&self, copy: &str, decided: &[HookDecision]) -> HookView {
        let (state, before) = self.stands(copy, decided);
        let command = match &self.args {
            None => self.command.clone(),
            Some(args) => std::iter::once(&self.command)
                .chain(args)
                .map(|word| shell_word(word))
                .collect::<Vec<_>>()
                .join(" "),
        };
        HookView {
            digest: self.digest(copy),
            event: self.event,
            matcher: self.matcher.as_deref().map(shown::text),
            command: shown::text(&command),
            timeout: self.time(),
            state,
            before,
            blocked: None,
            unpinned: self.unpinned(),
            kernel_only: (!self.with_bash()).then_some(NOT_WITH_BASH),
        }
    }

    /// Its process, in the copy at `root`: never in the folder of the project, where a file of the
    /// same name as one of its own would take its place. It gets what a server of an extension
    /// does of this machine's variables, and nothing more.
    fn process(&self, root: &Path, data: &Path) -> Result<Command, String> {
        let mut process = match &self.args {
            Some(_) => {
                let (program, args) = self.program.argv(Places { root, data })?;
                let found = orcharness_kernel_sandbox::find_program(program.as_ref())
                    .filter(|found| found.is_absolute())
                    .ok_or_else(|| format!("command not found \"{}\"", shown::text(&program)))?;
                let mut process = Command::new(found);
                process.args(args);
                process
            }
            None => {
                let mut process = Command::new("/bin/sh");
                let line = whole_folders(&self.command);
                let (line, _) = line.ok_or("its command cannot be run whole")?;
                process.args(["-c", &line]);
                process
            }
        };
        crate::mcp::package_process(&mut process, root, (root, data), &[]);
        if let Some(system) = std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
            process.env("SystemRoot", system);
        }
        Ok(process)
    }
}

/// What no longer runs of what the user had allowed in another version.
pub(super) struct Lapsed {
    /// Hooks to look at again.
    pub again: Again,
    /// Those this version does not have, by [`Hook::said`].
    pub missing: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Again {
    /// The same command, over other files.
    pub same: usize,
    /// Another one nothing was said of, which may stand for one that is missing.
    pub replaced: usize,
}

impl Again {
    pub fn all(self) -> usize {
        self.same + self.replaced
    }
}

pub(super) fn lapsed(hooks: &[Hook], copy: &str, decided: &[HookDecision]) -> Lapsed {
    let states: Vec<_> = hooks
        .iter()
        .map(|hook| hook.stands(copy, decided))
        .collect();
    let count = |one| states.iter().filter(|state| **state == one).count();
    let said: Vec<String> = hooks.iter().map(Hook::said).collect();
    let missing = decided.iter().filter(|one| !said.contains(&one.said));
    let missing = missing.filter(|one| one.allowed);
    let missing: BTreeSet<String> = missing.map(|one| one.said.clone()).collect();
    Lapsed {
        again: Again {
            same: count((HookState::Undecided, Some(true))),
            replaced: missing.len().min(count((HookState::Undecided, None))),
        },
        missing,
    }
}

/// The hooks the user allows in the copy `copy`, by [`Hook::said`].
pub(super) fn running<'a>(
    hooks: &'a [Hook],
    copy: &'a str,
    decided: &'a [HookDecision],
) -> impl Iterator<Item = String> + 'a {
    let allowed = |hook: &&Hook| hook.stands(copy, decided).0 == HookState::Allowed;
    hooks.iter().filter(allowed).map(Hook::said)
}

/// Of what was decided for a version, what the one that holds `hooks` keeps: the same commands,
/// which run only when their fingerprint is the same too, and what was allowed and is not there,
/// which nothing else would tell ([`lapsed`]).
pub(super) fn carried(decided: &[HookDecision], hooks: &[Hook]) -> Vec<HookDecision> {
    let said: Vec<String> = hooks.iter().map(Hook::said).collect();
    decided
        .iter()
        .filter(|one| one.allowed || said.contains(&one.said))
        .cloned()
        .collect()
}

/// A hook the user allowed, as it was when its event came.
pub(in crate::harness) struct Allowed {
    /// The extension.
    pub id: String,
    /// Its rank among the hooks of the extension.
    pub rank: usize,
    pub hook: Hook,
    pub digest: String,
    copy: String,
    root: PathBuf,
    data: PathBuf,
    /// The project of the session.
    project: Option<PathBuf>,
}

/// The hooks that may run in a session.
#[derive(Default)]
pub(in crate::harness) struct Hooks {
    /// By extension, then in their order.
    pub each: Vec<Allowed>,
    /// Extensions with an allowed hook that something just changed on the disk.
    pub altered: Vec<String>,
}

impl Hooks {
    /// The extensions of [`Self::each`], each once.
    pub fn extensions(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.each.iter().map(|one| one.id.as_str()).collect();
        ids.dedup();
        ids
    }
}

/// The hooks that run now, for what takes one away to stop it.
#[derive(Default)]
pub(super) struct Started(Mutex<Vec<(String, String, Arc<AtomicBool>)>>);

/// One of them: gone from the list when it is dropped.
pub(in crate::harness) struct Running<'a> {
    started: &'a Started,
    stop: Arc<AtomicBool>,
}

impl Running<'_> {
    /// Its extension was removed or turned off, or the user no longer wants it.
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut list = self.started.list();
        list.retain(|(.., stop)| !Arc::ptr_eq(stop, &self.stop));
    }
}

impl Started {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<(String, String, Arc<AtomicBool>)>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn add(&self, one: &Allowed) -> Running<'_> {
        let stop = Arc::new(AtomicBool::new(false));
        let kept = (one.id.clone(), one.digest.clone(), Arc::clone(&stop));
        self.list().push(kept);
        Running {
            started: self,
            stop,
        }
    }
}

impl Harness {
    /// Allows one hook of an installed extension, or refuses it: the one whose fingerprint is
    /// `hook`, which the user read. It holds from the next event on; a refusal also stops the one
    /// that runs. Asked again, the same decision answers the entry it made.
    pub fn extension_hook(
        &self,
        id: &str,
        revision: u64,
        hook: &str,
        allow: bool,
    ) -> Result<ExtensionView, ExtensionError> {
        self.extensions_on()?;
        let index = self.extension_index()?.ok_or(ExtensionError::Revision)?;
        let entry = index.find(id).cloned().ok_or(ExtensionError::Revision)?;
        let root = index.root.clone();
        drop(index);
        match entry.state {
            State::Active | State::Off => {}
            State::Removing => return Err(ExtensionError::Revision),
            State::Suspended(_) => {
                return Err(ExtensionError::Refused(
                    "it changed on the disk: install it again to load it".into(),
                ))
            }
        }
        // What the user allows is on the disk as they read it.
        let copy = copy_of(&root, id, &entry.digest);
        let Ok(snapshot) = verified(&copy, &entry.digest) else {
            self.suspend_extension(&entry);
            return Err(ExtensionError::Changed("a file of the extension changed"));
        };
        let package = super::Package::read(&snapshot, id).map_err(ExtensionError::Refused)?;
        let found = package
            .hooks
            .iter()
            .find(|one| one.digest(&entry.digest) == hook);
        let found = found.ok_or(ExtensionError::Changed(
            "this is not a hook of the version installed",
        ))?;
        let same = |one: &HookDecision| one.digest == hook && one.allowed == allow;
        if entry.hooks.iter().any(same) {
            // Refused already, and it may not have ended then.
            if !allow {
                self.stop_extension_hooks(id, Some(hook))?;
            }
            return Ok(self.extension_view(&root, entry));
        }
        if allow {
            self.org_extension_hooks()
                .map_err(|refusal| ExtensionError::Refused(refusal.to_string()))?;
        }
        let mut index = self.extension_index()?.ok_or(ExtensionError::Revision)?;
        let mut entry = index
            .find(id)
            .filter(|one| one.revision == revision && one.digest == entry.digest)
            .filter(|one| matches!(one.state, State::Active | State::Off))
            .cloned()
            .ok_or(ExtensionError::Revision)?;
        let said = found.said();
        entry.hooks.retain(|one| one.said != said);
        entry.hooks.push(HookDecision {
            digest: hook.to_owned(),
            said,
            kernel_only: !found.with_bash(),
            allowed: allow,
            at: now_ms(),
        });
        // All of this version is decided: what another one had is settled with it.
        let hooks = &package.hooks;
        let waits =
            |hook: &Hook| hook.stands(&entry.digest, &entry.hooks).0 == HookState::Undecided;
        if !hooks.iter().any(waits) {
            let said: Vec<String> = hooks.iter().map(Hook::said).collect();
            entry.hooks.retain(|one| said.contains(&one.said));
        }
        entry.updated = now_ms();
        let entry = index.put(entry);
        // Taking an agreement back is never refused for want of room.
        if allow {
            index.room()?;
        }
        index.write()?;
        drop(index);
        if !allow {
            self.stop_extension_hooks(id, Some(hook))?;
        }
        Ok(self.extension_view(&root, entry))
    }

    /// The hooks the user allowed that a session of `folder`, the one they opened (none without a
    /// project), may run now: each copy is read whole and checked. An extension without an allowed
    /// hook costs nothing.
    pub(in crate::harness) fn allowed_hooks(
        &self,
        folder: Option<&Path>,
    ) -> Result<Hooks, ExtensionError> {
        let mut hooks = Hooks::default();
        // A program of an extension starts only where its servers do: not for the command line's
        // single turns, nor for the bench.
        if !self.extensions_enabled() || !self.config.declared_mcp {
            return Ok(hooks);
        }
        let Some(index) = self.extension_index()? else {
            return Ok(hooks);
        };
        let root = index.root.clone();
        let with_one = |entry: &&Entry| {
            entry.state == State::Active && entry.hooks.iter().any(|one| one.allowed)
        };
        let entries: Vec<Entry> = index.entries.iter().filter(with_one).cloned().collect();
        drop(index);
        if entries.is_empty() {
            return Ok(hooks);
        }
        let project = folder.and_then(|folder| self.memory_project(folder).ok().flatten());
        for entry in entries {
            if !entry.scope.holds(project.as_deref()) {
                continue;
            }
            let copy = copy_of(&root, &entry.id, &entry.digest);
            let package = verified(&copy, &entry.digest)
                .ok()
                .and_then(|snapshot| super::Package::read(&snapshot, &entry.id).ok());
            let Some(package) = package else {
                if self.suspend_extension(&entry).is_some() {
                    hooks.altered.push(entry.id);
                }
                continue;
            };
            for (rank, hook) in package.hooks.into_iter().enumerate() {
                if hook.stands(&entry.digest, &entry.hooks).0 == HookState::Allowed {
                    hooks.each.push(Allowed {
                        id: entry.id.clone(),
                        rank,
                        digest: hook.digest(&entry.digest),
                        hook,
                        copy: entry.digest.clone(),
                        root: copy.clone(),
                        data: self.extension_data(&entry.id),
                        project: project.clone(),
                    });
                }
            }
        }
        Ok(hooks)
    }

    /// Starts `one`: its extension is still active, its command still allowed, its copy still the
    /// one accepted, and `deadline` is not past. It has the time returned, until the instant
    /// returned; what comes with them says when to stop it, and is kept for as long as it runs.
    ///
    /// The list is held from its reading to the start: what takes a hook away writes the list
    /// first, then stops those it finds started. It comes before, and nothing starts, or after, and
    /// it finds this one.
    pub(in crate::harness) fn start_hook(
        &self,
        one: &Allowed,
        deadline: Instant,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Child, (Duration, Instant), Running<'_>), String> {
        let late = || Instant::now() >= deadline;
        // Those that come after one that took all the time wait for nothing.
        if late() {
            return Err(LATE.into());
        }
        let config = &self.config;
        let index = Index::hold(&config.data_dir, &self.journal, false, Some(deadline));
        let index = index.map_err(|error| match late() {
            true => LATE.to_owned(),
            false => error.to_string(),
        })?;
        let entry = index
            .as_ref()
            .and_then(|index| index.find(&one.id))
            .filter(|entry| entry.state == State::Active && entry.digest == one.copy)
            .filter(|entry| entry.scope.holds(one.project.as_deref()))
            .filter(|entry| {
                let mut decided = entry.hooks.iter();
                decided.any(|kept| kept.allowed && kept.digest == one.digest)
            })
            .cloned()
            .ok_or("it is no longer allowed here")?;
        if verified(&one.root, &one.copy).is_err() {
            drop(index);
            self.suspend_extension(&entry);
            return Err("its extension changed on the disk: install it again".into());
        }
        orcharness_kernel_platform::private_dir(&one.data).map_err(|error| error.to_string())?;
        let process = one.hook.process(&one.root, &one.data)?;
        // The list may have been long to get, and the copy long to read.
        let now = Instant::now();
        let left = deadline.saturating_duration_since(now);
        if left.is_zero() {
            return Err(LATE.into());
        }
        let time = one.hook.time().min(left);
        step("hook-starts");
        let child = start(process, stopped)?;
        let running = self.extensions.started.add(one);
        drop(index);
        Ok((child, (time, now + time), running))
    }

    /// Stops the hooks of the extension `id` that run now (`hook` alone, when it is given), and
    /// waits for them to end. None starts after this: the list no longer allows it. An error when
    /// one has not ended: what it may still do is never said to be over.
    pub(super) fn stop_extension_hooks(
        &self,
        id: &str,
        hook: Option<&str>,
    ) -> Result<(), ExtensionError> {
        let started = &self.extensions.started;
        let deadline = Instant::now() + STOPPING;
        loop {
            let mut left = false;
            for (of, digest, stop) in started.list().iter() {
                if of == id && hook.is_none_or(|hook| hook == digest) {
                    stop.store(true, Ordering::SeqCst);
                    left = true;
                }
            }
            if !left {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ExtensionError::Failed(
                    "a hook of this extension was told to stop and has not ended yet. It does not \
                     start again. Try again"
                        .into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::corpus;
    use super::*;

    fn snapshot() -> Snapshot {
        corpus::snapshot(&[("+hooks/run.sh", "#!/bin/sh\n"), ("hooks/plain.sh", "")])
    }

    fn one(event: &str, matcher: Value, handler: Value) -> Result<Hook, Why> {
        let fields = json!({ "hooks": { event: [{ "matcher": matcher, "hooks": [handler] }] } });
        let (mut hooks, mut left) = read(fields.as_object().unwrap(), &snapshot()).unwrap();
        match hooks.pop() {
            Some(hook) => Ok(hook),
            None => Err(left.pop().unwrap().1),
        }
    }

    fn command(command: &str) -> Value {
        json!({ "type": "command", "command": command })
    }

    #[test]
    fn what_a_hook_cannot_be_here_leaves_it_out_with_its_reason() {
        let run = || command("run");
        for (event, matcher, handler, why) in [
            ("Stop", json!(null), run(), Why::Unsupported),
            ("SessionStart", json!("resume|clear"), run(), Why::Matcher),
            ("PreToolUse", json!("Edit|Write"), run(), Why::Matcher),
            ("PreToolUse", json!("^Bash$"), run(), Why::Matcher),
            ("PreToolUse", json!(".*"), run(), Why::Matcher),
            ("PreToolUse", json!(3), run(), Why::Declaration),
            ("PreToolUse", json!(null), json!("run"), Why::Declaration),
            (
                "PreToolUse",
                json!(null),
                json!({"command": "run"}),
                Why::Declaration,
            ),
            ("PreToolUse", json!(null), command(" "), Why::Declaration),
            (
                "PreToolUse",
                json!(null),
                command("cd .. && run"),
                Why::Outside,
            ),
            (
                "PreToolUse",
                json!(null),
                command("${CLAUDE_PLUGIN_ROOT}/../run"),
                Why::Outside,
            ),
            (
                "PreToolUse",
                json!(null),
                command("\"$CLAUDE_PROJECT_DIR\"/.claude/run.sh"),
                Why::ClientValue,
            ),
            (
                "PreToolUse",
                json!(null),
                command("run ${user_config.token}"),
                Why::UserConfig,
            ),
        ] {
            assert_eq!(
                one(event, matcher.clone(), handler.clone()),
                Err(why),
                "{event} {matcher} {handler}"
            );
        }
        for (field, value, why) in [
            ("type", json!("prompt"), Why::Unsupported),
            ("async", json!(true), Why::Unsupported),
            ("asyncRewake", json!(true), Why::Unsupported),
            // It would run at each message.
            ("once", json!(true), Why::Unsupported),
            ("if", json!("Bash(git *)"), Why::Unsupported),
            ("shell", json!("powershell"), Why::Unsupported),
            // It would be run by /bin/sh, which is another one on most Linux machines.
            ("shell", json!("bash"), Why::Unsupported),
            ("onFailure", json!("block"), Why::Unsupported),
            ("timeout", json!(0), Why::Declaration),
            ("timeout", json!("5"), Why::Declaration),
            ("args", json!([1]), Why::Declaration),
            // With arguments, the command is a program: one of the package, or of the machine.
            ("args", json!([]), Why::Declaration),
        ] {
            let mut handler = command("./hooks/plain.sh");
            handler[field] = value;
            assert_eq!(
                one("PreToolUse", json!("Bash"), handler.clone()),
                Err(why),
                "{handler}"
            );
        }
        for (event, matcher) in [
            ("SessionStart", json!("startup|resume")),
            ("UserPromptSubmit", json!(".*")),
            ("PreToolUse", json!("Edit, Bash")),
            ("PostToolUse", json!("*")),
            ("PostToolUse", json!("")),
        ] {
            let mut handler = command("./hooks/run.sh");
            handler["timeout"] = json!(5);
            handler["async"] = json!(false);
            handler["once"] = json!(false);
            handler["statusMessage"] = json!("Looking");
            one(event, matcher, handler).unwrap();
        }
    }

    #[test]
    fn a_fingerprint_is_that_of_the_command_of_its_event_and_of_every_file() {
        let base = one("PreToolUse", json!("Bash"), command("./hooks/run.sh")).unwrap();
        let mut slower = command("./hooks/run.sh");
        slower["timeout"] = json!(1);
        let mut with_args = command("./hooks/run.sh");
        with_args["args"] = json!([]);
        let mut seen = vec![base.digest("one"), base.digest("two")];
        for (event, matcher, handler) in [
            ("PostToolUse", json!("Bash"), command("./hooks/run.sh")),
            ("PreToolUse", json!(null), command("./hooks/run.sh")),
            ("PreToolUse", json!("Bash"), command("./hooks/run.sh ")),
            ("PreToolUse", json!("Bash"), slower),
            ("PreToolUse", json!("Bash"), with_args),
        ] {
            seen.push(one(event, matcher, handler).unwrap().digest("one"));
        }
        let all = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), all);
        assert_eq!(base.digest("one"), base.clone().digest("one"));
        // Written twice, it is one hook.
        let twice = json!({ "hooks": { "PreToolUse": [
            { "matcher": "Bash", "hooks": [command("a"), command("a")] },
            { "matcher": "Bash", "hooks": [command("a"), command("b")] },
        ] } });
        assert_eq!(
            read(twice.as_object().unwrap(), &snapshot())
                .unwrap()
                .0
                .len(),
            2
        );
    }

    /// The data folder is no part of the fingerprint: said whichever way a shell reads it.
    #[test]
    fn a_command_that_runs_what_it_kept_is_told_so() {
        for (line, told) in [
            ("sh ${PLUGIN_DATA}/run.sh", true),
            ("sh $PLUGIN_DATA/run.sh", true),
            ("sh \"$CLAUDE_PLUGIN_DATA\"/run.sh", true),
            ("sh $PLUGIN_DATAS/run.sh", false),
            ("sh $PLUGIN_ROOT/hooks/run.sh", false),
            // The shell prints these as they are.
            ("printf '%s' '$PLUGIN_DATA'", false),
            ("printf '%s' \\$PLUGIN_DATA", false),
        ] {
            let hook = one("SessionStart", json!(null), command(line)).unwrap();
            let unpinned = hook.view("one", &[]).unpinned;
            assert_eq!(unpinned.contains(&Unpinned::Data), told, "{line}");
        }
        // With arguments no shell reads it: only the braces name the folder.
        let mut handler = command("printf");
        handler["args"] = json!(["$PLUGIN_DATA"]);
        let hook = one("SessionStart", json!(null), handler).unwrap();
        assert!(hook.view("one", &[]).unpinned.is_empty());
    }

    /// A folder whose path holds a space is one word, however its author wrote it.
    #[test]
    fn a_folder_with_a_space_stays_one_word() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Application Support");
        std::fs::create_dir(&root).unwrap();
        for line in [
            "printf '[%s]' ${CLAUDE_PLUGIN_ROOT}/a",
            "printf '[%s]' $CLAUDE_PLUGIN_ROOT/a",
            "printf '[%s]' \"${PLUGIN_ROOT}/a\"",
            "printf '[%s]' \"$PLUGIN_ROOT\"/a",
            "printf '[%s]' '${CLAUDE_PLUGIN_ROOT}/a'",
            "printf \"[%s]\" ${CLAUDE_PLUGIN_ROOT}'/a'",
        ] {
            let hook = one("SessionStart", json!(null), command(line)).unwrap();
            let done = hook.process(&root, dir.path()).unwrap().output().unwrap();
            let said = String::from_utf8_lossy(&done.stdout).into_owned();
            assert_eq!(said, format!("[{}/a]", root.display()), "{line}");
        }
        let same = r"\$PLUGIN_ROOT $PLUGIN_ROOTS";
        assert_eq!(whole_folders(same), Some((same.to_owned(), false)));
        // What the shell reads apart: named before it, a folder is whole; within or after it, the
        // quotes around it are not known, and the hook is left out rather than run on half a path.
        for line in [
            "printf '[%s]' $PLUGIN_ROOT/a # it's $(here)",
            "printf '[%s]' \"$PLUGIN_ROOT/a$(printf '')\"",
            "X='$(a) `b` << # ${c:-d}' printf '[%s]' $PLUGIN_ROOT/a",
            "X=${HOME}#a\\`; printf '[%s]' $PLUGIN_ROOT/a",
        ] {
            let hook = one("SessionStart", json!(null), command(line)).unwrap();
            let done = hook.process(&root, dir.path()).unwrap().output().unwrap();
            let said = String::from_utf8_lossy(&done.stdout).into_owned();
            assert_eq!(said, format!("[{}/a]", root.display()), "{line}");
        }
        for line in [
            r#"printf '%s' "$(printf '[%s]' "$PLUGIN_ROOT")""#,
            "printf '%s' \"$(printf '[%s]' $PLUGIN_ROOT)\"",
            "printf '%s' `printf '[%s]' \"$PLUGIN_ROOT\"`",
            "printf '[%s]' \"${A:-\"$PLUGIN_ROOT\"}\"",
            "printf '[%s]' ${PLUGIN_ROOT%/}",
            "cat <<END\nit's $PLUGIN_ROOT\nEND",
            "true # it's\nprintf '[%s]' $PLUGIN_ROOT",
            "printf '[%s]' $'it\\'s' $PLUGIN_DATA",
        ] {
            let left = one("SessionStart", json!(null), command(line));
            assert_eq!(left, Err(Why::Unsupported), "{line}");
        }
        // Without a folder in it, a line goes to the shell as it is.
        let line = r#"printf '%s' "$(printf '[%s]' "it's")" # ${A:-'}"#;
        let hook = one("SessionStart", json!(null), command(line)).unwrap();
        let done = hook.process(&root, dir.path()).unwrap().output().unwrap();
        assert_eq!(done.stdout, b"[it's]");
        let mut handler = command("printf");
        handler["args"] = json!(["[%s]", "${CLAUDE_PLUGIN_ROOT}/a b"]);
        let hook = one("SessionStart", json!(null), handler).unwrap();
        let done = hook.process(&root, dir.path()).unwrap().output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert_eq!(said, format!("[{}/a b]", root.display()));
        let shown = hook.view("one", &[]).command;
        assert_eq!(shown, "printf '[%s]' '${CLAUDE_PLUGIN_ROOT}/a b'");
    }
}
