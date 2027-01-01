//! The hooks of a session another harness runs on this machine (orcharness-bash, through
//! `harness_mcp_gateway`). That harness says what happens; this one starts what is due, with the
//! answers, the lock, the limits and the refusals of its own sessions, and says what came of it.
//! The other one keeps it in its journal and tells it in its thread.
use super::hooks::{HookState, BASH};
use super::{ExtensionError, TaskExtensions};
use crate::harness::hooks::{call_input, MessageSite, ToolCall};
use crate::harness::{Harness, HarnessError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Something that happens in such a session.
#[derive(Debug, Clone, Copy)]
pub struct EventElsewhere<'a> {
    /// The session, as that harness names it.
    pub session: &'a str,
    /// Its turn, from 1.
    pub turn: u32,
    /// The folder the user opened; none for a session without a project.
    pub folder: Option<&'a Path>,
    /// Where it works.
    pub cwd: &'a Path,
    /// No way out but the model: no hook runs.
    pub offline: bool,
    /// What happens.
    pub moment: Moment<'a>,
}

/// When a hook may run.
#[derive(Debug, Clone, Copy)]
pub enum Moment<'a> {
    /// A message is about to leave.
    Message {
        /// As the user wrote it.
        prompt: &'a str,
    },
    /// A command is about to run.
    Before {
        /// Names the call.
        id: &'a str,
        /// The whole command.
        command: &'a str,
        /// What the model says it does.
        description: &'a str,
    },
    /// Its tool returned.
    After {
        /// The one given before it.
        id: &'a str,
        /// How it ended.
        ended: Ended,
    },
}

/// How a command ended, as far as anyone knows when its tool returns: the `status` a hook reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Ended {
    /// With the exit code zero.
    Completed,
    /// With another one, or out of time.
    Failed,
    /// It still runs, in the background: nobody says later how it ended.
    Background,
}

/// A client can disappear before it relays a close.
pub(super) const NOTICES_KEPT: usize = 512;

/// Kernel task IDs cannot contain ':'. The hook input keeps the original session ID.
fn gateway_key(session: &str) -> String {
    format!("gateway:{session}")
}

/// What a session of another harness was told of its hooks.
#[derive(Default)]
pub(super) struct Told {
    known: TaskExtensions,
    /// With the last answer, by its name, until that harness says it kept that one.
    sent: Option<(String, TaskExtensions)>,
}

/// What the hooks of one event gave.
#[derive(Debug, Default)]
pub struct HooksElsewhere {
    /// For the model, before the message.
    pub context: Option<String>,
    /// The guard that refuses the command.
    pub refused: Option<RefusedBy>,
    /// The turn was stopped meanwhile: the command does not run.
    pub stopped: bool,
    /// What the journal keeps of each (`task.hook_context`).
    pub events: Vec<Value>,
}

/// A guard that refused a command.
#[derive(Debug)]
pub struct RefusedBy {
    /// Its extension.
    pub extension: String,
    /// Its rank among the hooks of the extension.
    pub hook: usize,
    /// What the model and the user read.
    pub reason: String,
}

/// What a session may expect of the hooks, before a message.
#[derive(Debug, Default)]
pub struct HooksThere {
    /// Those the user allowed and that an event of this session may start.
    pub allowed: usize,
    /// One of them has something to do or to say before this message.
    pub due: bool,
    /// A loaded extension has a hook for the commands, allowed or not yet: each command asks.
    pub commands: bool,
    /// What the thread is told of those that no longer run (`extension.hooks`).
    pub lapsed: Vec<Value>,
    /// The name of this answer, for the next question.
    pub answer: Option<String>,
}

impl Harness {
    /// What the hooks of `session` are before the message of `turn`. Nothing starts. `heard`:
    /// the last answer that harness kept; the news of another one is given again.
    pub fn hooks_there(
        &self,
        session: &str,
        turn: u32,
        folder: Option<&Path>,
        offline: bool,
        heard: Option<&str>,
    ) -> Result<HooksThere, ExtensionError> {
        let mut there = HooksThere::default();
        if !self.config.declared_mcp {
            return Ok(there);
        }
        let project = folder.and_then(|folder| self.memory_project(folder).ok().flatten());
        let mut loaded = self.extensions_of(project.as_deref())?;
        let refused = self.org_extension_hooks().is_err();
        for one in &mut loaded.each {
            // A cell guard is neither a guard Bash had nor one that can replace it.
            one.decided.retain(|decision| !decision.kernel_only);
            one.package.hooks.retain(|hook| {
                if hook.with_bash() {
                    return true;
                }
                // Older decisions did not record the matcher's applicability.
                let said = hook.said();
                one.decided.retain(|decision| decision.said != said);
                false
            });
            for hook in &one.package.hooks {
                if hook.stands(&one.digest, &one.decided).0 == HookState::Allowed {
                    there.allowed += 1;
                    // Why none runs is told before the message too.
                    there.due |= refused || offline || hook.event.before_message(turn);
                }
                there.commands |= !refused && !offline && hook.event.of_a_tool();
            }
        }
        if !offline {
            let told = &self.extensions.elsewhere;
            let mut told = told.lock().unwrap_or_else(|p| p.into_inner());
            // A close sent while disconnected may never have reached this Kernel.
            let ran = self.extensions.take_ran(&gateway_key(session));
            let fresh = turn == 1 && heard.is_none();
            if fresh {
                told.remove(session);
            }
            if told.len() >= NOTICES_KEPT && !told.contains_key(session) {
                // Answer names are timestamps. Forget the least recently asked session first.
                let oldest = told
                    .iter()
                    .min_by_key(|(_, entry)| entry.sent.as_ref().map(|(name, _)| name));
                if let Some((id, _)) = oldest {
                    let id = id.clone();
                    told.remove(&id);
                    self.extensions.take_ran(&gateway_key(&id));
                }
            }
            let told = told.entry(session.to_owned()).or_default();
            match told.sent.take() {
                Some((name, sent)) if heard == Some(name.as_str()) => told.known = sent,
                Some((_, sent)) => told.known.unheard(sent),
                None => {}
            }
            if !fresh {
                told.known.ran(&loaded, ran);
            }
            let mut next = told.known.clone();
            there.lapsed = next.lapsed(&loaded);
            // Of this Kernel alone: that harness may have kept the answer of the one before it.
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            let name = format!("{:x}", now.unwrap_or_default().as_nanos());
            there.answer = Some(name.clone());
            told.sent = Some((name, next));
        }
        Ok(there)
    }

    /// Runs the hooks of `event`, one after the other, until `stopped`.
    pub fn hooks_elsewhere(
        &self,
        event: EventElsewhere<'_>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<HooksElsewhere, HarnessError> {
        let mut gave = HooksElsewhere::default();
        let EventElsewhere { session, cwd, .. } = event;
        let key = gateway_key(session);
        let call = |before| ToolCall {
            id: &key,
            opened: event.folder,
            offline: event.offline,
            tool: BASH,
            before,
        };
        let events = &mut gave.events;
        let ran = match event.moment {
            Moment::Message { prompt } => {
                let site = MessageSite {
                    id: session,
                    turn: event.turn,
                    cwd,
                    opened: event.folder,
                    offline: event.offline,
                };
                let mut parts = Vec::new();
                let ran = self.run_extension_hooks(site, prompt, stopped, events, &mut parts);
                gave.context = (!parts.is_empty()).then(|| parts.join("\n\n"));
                gave.stopped = ran && stopped();
                return Ok(gave);
            }
            Moment::Before {
                id,
                command,
                description,
            } => {
                let mut input = call_input("PreToolUse", session, cwd, BASH, Some(id));
                input["tool_input"] = json!({ "command": command, "description": description });
                self.extension_tool_hooks(call(true), &input, stopped, &mut |one| {
                    events.push(one);
                    Ok(())
                })
            }
            Moment::After { id, ended } => {
                let mut input = call_input("PostToolUse", session, cwd, BASH, Some(id));
                input["status"] = json!(ended);
                self.extension_tool_hooks(call(false), &input, stopped, &mut |one| {
                    events.push(one);
                    Ok(())
                })
            }
        };
        match ran {
            Ok(refused) => {
                gave.refused = refused.map(|(extension, hook, reason)| RefusedBy {
                    extension,
                    hook,
                    reason,
                });
            }
            Err(HarnessError::Stopped(_)) => gave.stopped = true,
            Err(error) => return Err(error),
        }
        Ok(gave)
    }
}
