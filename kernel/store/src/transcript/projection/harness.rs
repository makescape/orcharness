//! Events of orcharness's own loop: the consigne, the engine's messages, and
//! each `run_code` from its request to its result. Tracks pending tools and
//! the current turn's output cut and failure.
use super::emit::{capped, str_of, Emit};
use crate::transcript::model::{Block, Entry, Executor, ImageRef, MessageKind, Role};
use crate::transcript::MAX_TEXT;
use serde_json::Value;

/// Tool asked for in the current turn and not answered yet.
#[derive(Debug, Default)]
struct Pending {
    output: String,
    /// `kernel.exec` seen: the permission was granted, the cell runs.
    running: bool,
    /// `kernel.image`: what the cell showed the model.
    images: Vec<ImageRef>,
}

#[derive(Debug, Default)]
pub(super) struct Turn {
    pending: Vec<(String, Pending)>,
    output_cut: Option<(Option<u32>, String)>,
    failure: Option<(u32, String)>,
}

impl Turn {
    fn command_finished(id: &str, status: Option<&str>, command: &str) -> String {
        let how = match status {
            Some("succeeded") => return format!("Command {id} finished (succeeded)"),
            Some("timed_out") => "timed out",
            Some("interrupted") => "interrupted",
            Some("cpu_limit") => "CPU time exceeded",
            Some("memory_limit") => "memory exceeded",
            _ => "failed",
        };
        if command.is_empty() {
            format!("Command {id} finished ({how})")
        } else {
            format!("Command {id} finished ({how}): {command}")
        }
    }

    fn pending(&mut self, id: &str) -> Option<&mut Pending> {
        self.pending
            .iter_mut()
            .find(|(pending, _)| pending == id)
            .map(|(_, p)| p)
    }

    fn take(&mut self, id: &str) -> Option<Pending> {
        let at = self.pending.iter().position(|(pending, _)| pending == id)?;
        Some(self.pending.remove(at).1)
    }

    /// `None`: not an event of the harness loop.
    pub fn project(&mut self, emit: &Emit) -> Option<Vec<Entry>> {
        let p = &emit.event.payload;
        Some(match emit.event.kind.as_str() {
            "turn.started" => {
                self.failure = None;
                let consigne = str_of(p, "consigne");
                if consigne.is_empty() && p["mail"].is_array() {
                    vec![]
                } else if p["goal"].is_object() {
                    vec![emit.notice(goal_turn(&p["goal"]))]
                } else {
                    vec![emit.text(Role::User, consigne)]
                }
            }
            // What the user sent: it opens the goal's turns in the thread, as a message would.
            "goal.created" => vec![emit.text(Role::User, &format!("/goal {}", p["spec"]["objective"].as_str().unwrap_or_default()))],
            "goal.claimed" => vec![emit.notice("The model says the goal is reached.".into())],
            "goal.checked" if p["skipped"] == true => vec![emit.notice("Goal checks not run again: worktree unchanged.".into())],
            "goal.checked" if p["ok"] == true => vec![emit.notice("Goal checks passed.".into())],
            "goal.checked" => vec![emit.notice("Goal checks failed.".into())],
            "goal.status" if p["message"].is_string() => vec![
                emit.text(Role::User, str_of(p, "message")),
                emit.notice(goal_status(p)),
            ],
            "goal.status" => vec![emit.notice(goal_status(p))],
            "problem.reported" => vec![emit.notice(format!("Environment problem reported by the model ({}): {}", str_of(p, "kind"), str_of(p, "detail")))],
            "kernel.job_finished" => vec![emit.notice(Self::command_finished(str_of(p, "id"), p["status"].as_str(), str_of(p, "command")))],
            "kernel.state_unavailable" => vec![emit.notice("The saved Python data is unavailable.".into())],
            "kernel.started" if p["state"].is_object() => vec![emit.notice(kernel_state(&p["state"]))],
            "mail.wake" if p["rlmJobs"].is_array() => vec![emit.notice("Wake-up: background commands finished.".into())],
            "mail.wake" if p["reason"] == "question" => vec![emit.notice("Wake-up: a worker is waiting for a content answer.".into())],
            "mail.wake" => vec![emit.notice("Wake-up: workers finished.".into())],
            "mail.wake_held" => vec![emit.notice("Wake-up held: limit of 10 wake-ups in 30 minutes. The news will come with your next message.".into())],
            "turn.steered" => vec![emit.text(Role::User, str_of(p, "text"))],
            "turn.steer_unconfirmed" | "turn.steer_refused" if p["preview"].is_string() => vec![emit.notice(
                format!("Delivery unconfirmed for follow-up “{}”. It will not be resent.", str_of(p, "preview")),
            )],
            "user.shell_requested" => vec![emit.entry(Role::User, vec![Block::ToolUse {
                id: format!("user-shell-{}", emit.event.seq),
                name: "user_shell".into(),
                input: serde_json::json!({"command":p["command"]}),
                executor: Executor::Harness,
            }])],
            "user.shell_result" => vec![emit.entry(Role::Tool, vec![Block::ToolResult {
                tool_use_id: str_of(p, "toolId").into(),
                status: str_of(&p["result"], "status").into(),
                output: str_of(&p["result"], "output").into(),
                error: p["result"]["error"].as_str().map(str::to_owned),
                images: Vec::new(),
            }])],
            "engine.plan" => vec![emit.entry(
                Role::Assistant,
                vec![Block::Plan { text: str_of(p, "text").into() }],
            )],
            "engine.message" => {
                let mut entry = emit.text(Role::Assistant, str_of(p, "text"));
                if matches!(p["source"].as_str(), Some("orcharness.say" | "termorch.say")) {
                    entry.message = p["final"].as_bool().map(|is_final| {
                        if is_final { MessageKind::Final } else { MessageKind::Progress }
                    });
                }
                if p["candidate"]==true { entry.content.insert(0,Block::Notice{kind:"verification.candidate".into(),text:"Candidate answer · verification to follow".into()}); }
                vec![entry]
            },
            "verification.started" => vec![emit.notice("Independent verification running…".into())],
            "runtime.continued" => vec![emit.notice(format!("Correction {}/2",p["cycle"]))],
            "verification.finished" => {
                let status = match p["status"].as_str() {
                    Some("verified") => "Criteria verified",
                    Some("needs_human") => "Verification needs your help to finish",
                    _ => "Result not verified",
                };
                let text = if p["summaryInActivity"] == true {
                    status.to_owned()
                } else {
                    format!("{status} · {}", str_of(p, "summary"))
                };
                vec![emit.notice(text)]
            },
            "verification.stopped" => vec![emit.notice("Corrections stopped: limit reached or no progress.".into())],
            "runtime.compaction_started" => vec![emit.notice("Compacting the context…".into())],
            "runtime.compacted" => vec![emit.notice("Context summarized; history kept.".into())],
            "runtime.resumed" => vec![emit.notice("Native conversation resumed.".into())],
            "runtime.reconstructed" => vec![emit.notice("Context rebuilt from the journal.".into())],
            "tool.requested" => {
                let id = str_of(p, "toolId").to_owned();
                self.pending.push((id.clone(), Pending::default()));
                vec![emit.entry(
                    Role::Assistant,
                    vec![Block::ToolUse {
                        id,
                        name: str_of(p, "name").into(),
                        input: p.get("input").cloned().unwrap_or(Value::Null),
                        executor: Executor::Harness,
                    }],
                )]
            }
            // A refusal before the cell starts answers the tool. Refusals of
            // host calls come while the cell runs and stay inside it.
            // A connection of a background command answers no tool either.
            "permission.decided"
                if p["decision"]["decision"] == "deny" && p["connection"].is_null() =>
            {
                let waiting = self
                    .pending
                    .iter()
                    .rev()
                    .find(|(_, pending)| !pending.running)
                    .map(|(id, _)| id.clone());
                match waiting {
                    Some(id) => {
                        self.take(&id);
                        let reason = str_of(&p["decision"], "reason").to_owned();
                        vec![emit.result(&id, "denied", "", Some(reason))]
                    }
                    None => Vec::new(),
                }
            }
            "tool.denied" => {
                let id = str_of(p, "toolId");
                match self.take(id) {
                    Some(_) => {
                        vec![emit.result(id, "denied", "", Some(str_of(p, "reason").into()))]
                    }
                    // Already answered by the permission refusal.
                    None => Vec::new(),
                }
            }
            "kernel.exec" => {
                if let Some(pending) = self.pending(str_of(p, "toolId")) {
                    pending.running = true;
                }
                Vec::new()
            }
            "kernel.output" => {
                if let Some(pending) = self.pending(str_of(p, "toolId")) {
                    // Stop growing once past the cap: `capped` marks the cut.
                    if pending.output.len() <= MAX_TEXT {
                        pending.output.push_str(str_of(p, "text"));
                    }
                }
                Vec::new()
            }
            "kernel.image" => {
                if let Some(pending) = self.pending(str_of(p, "toolId")) {
                    if let Ok(image) = serde_json::from_value(p.clone()) {
                        pending.images.push(image);
                    }
                }
                Vec::new()
            }
            "kernel.result" if p["userShell"] == true => vec![],
            "kernel.result" => {
                let id = str_of(p, "toolId");
                let pending = self.take(id).unwrap_or_default();
                let (mut output, images) = (pending.output, pending.images);
                let outcome = &p["outcome"];
                if let Some(value) = outcome.get("value").and_then(Value::as_str) {
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                    output.push_str(value);
                }
                let status = outcome
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("ok");
                let error = outcome.get("error").and_then(Value::as_str).map(capped);
                let mut entry = emit.result(id, status, &output, error);
                if let Some(Block::ToolResult { images: shown, .. }) = entry.content.first_mut() {
                    *shown = images;
                }
                vec![entry]
            }
            // Recording a worker's report completes the call, independently of
            // whether the coordinator will accept the reported outcome.
            "mission.worker_report" => {
                let id = str_of(p, "toolId");
                match self.take(id) {
                    Some(_) => vec![emit.result(id, "ok", "", None)],
                    None => Vec::new(),
                }
            }
            // Runtime context stores the structured observation after the actual
            // answer. Only the latter belongs in the transcript.
            "tool.result" if p.get("status").is_none() && p["output"].is_object() => vec![],
            // Delegate and worker tools record a flat answer even without runtime context.
            "tool.result" => {
                let id = str_of(p, "toolId");
                self.take(id);
                vec![emit.result(id, str_of(p, "status"), str_of(p, "output"), None)]
            }
            "agent.started" | "agent.cell" | "agent.web_search" | "agent.output"
            | "agent.message" | "agent.finished" => {
                let search = format!("Web search: {}", str_of(p, "query"));
                let (step, text) = match emit.event.kind.as_str() {
                    "agent.started" => ("started", str_of(p, "prompt")),
                    "agent.cell" => ("cell", str_of(p, "code")),
                    // As Bash's transcript tells it.
                    "agent.web_search" => ("cell", search.as_str()),
                    "agent.output" => ("output", str_of(p, "text")),
                    "agent.message" => ("message", str_of(p, "text")),
                    _ => ("finished", str_of(p, "text")),
                };
                vec![emit.entry(
                    Role::System,
                    vec![Block::Agent {
                        agent_id: str_of(p, "agentId").into(),
                        step: step.into(),
                        engine: str_of(p, "engine").into(),
                        agent: str_of(&p["agent"], "name").into(),
                        title: str_of(p, "title").into(),
                        text: capped(text),
                        ok: p["ok"].as_bool(),
                    }],
                )]
            }
            "runtime.turn_continued" if p["cause"] == "output_cut" => {
                self.output_cut = p["error"].as_str().map(|error| (emit.event.turn, error.to_owned()));
                vec![emit.notice("Answer cut: the model reached its output limit while \
                    reasoning, without running anything. Trying again.".into())]
            }
            "turn.failed" | "turn.finished" | "turn.interrupted" => {
                let output_cut = self.output_cut.take();
                let mut entries: Vec<Entry> = std::mem::take(&mut self.pending)
                    .into_iter()
                    .map(|(id, pending)| emit.result(&id, "no_result", &pending.output, None))
                    .collect();
                if emit.event.kind == "turn.failed" {
                    let error = p["error"].as_str();
                    self.failure = emit.event.turn.zip(error).map(|(turn, error)| (turn, error.to_owned()));
                    let text = if output_cut.is_some_and(|(turn, previous)| {
                        turn == emit.event.turn && Some(previous.as_str()) == error
                    }) {
                        "Turn stopped: the model reached its output limit again while \
                            reasoning, without running anything. Split the request into smaller \
                            steps, or ask it to start by writing code."
                    } else {
                        error.unwrap_or_default()
                    };
                    entries.push(emit.notice(capped(text)));
                }
                if emit.event.kind == "turn.interrupted" {
                    entries.push(emit.notice("turn interrupted: orcharness stopped before it ended".into()));
                }
                entries
            }
            // The turn waits for a place of its engine (DEV-ESC-32, DEV-ESC-45):
            // `engine running/limit`, then `engine` once it has one.
            "turn.queued" => vec![emit.notice(format!(
                "{} {}/{}",
                str_of(p, "engine"),
                p["running"].as_u64().unwrap_or(0),
                p["limit"].as_u64().unwrap_or(0)
            ))],
            "turn.placed" => vec![emit.notice(str_of(p, "engine").to_owned())],
            "task.closed" => vec![emit.notice("task closed".into())],
            // A request refused for its quota, waiting in its session (`quota.wait`):
            // `quota wait decision=… resets=<ms> wake=n/max · reason`.
            "task.quota_wait" => {
                let number = |key: &str| p[key].as_i64().map_or("-".into(), |n| n.to_string());
                vec![emit.notice(format!(
                    "quota wait decision={} resets={} wake={}/{} · {}",
                    str_of(p, "decision"),
                    number("resetsAtMs"),
                    number("wake"),
                    number("maxWakes"),
                    str_of(p, "reason")
                ))]
            }
            "task.mode_changed" => {
                let restarted = p["kernelRestarted"].as_bool() == Some(true);
                let tail = if restarted { ", kernel restarted" } else { "" };
                vec![emit.notice(format!("permission mode: {}{tail}", str_of(p, "to")))]
            }
            "task.engine_changed" => vec![emit.notice(engine_change(p))],
            "mission.execution" | "mission.operator_decided" | "mission.restriction_applied"
                if p["budgetWarning"].is_object() || p["execution"]["budgetWarning"].is_object() => {
                    vec![emit.notice("Mission budget reached 80% of a limit, including open reservations.".into())]
                }
            // Its engine's process ended, then a new one started from a recap, within a
            // bounded number of restarts (DEV-ESC-100).
            "task.engine_exited" if p["code"].is_null() && p["signal"].is_null()
                && self.failure.as_ref().is_some_and(|(turn, error)| {
                    Some(*turn) == emit.event.turn && p["reason"].as_str() == Some(error.as_str())
                }) => vec![],
            "task.engine_exited" => vec![emit.notice(engine_exit(p))],
            "task.engine_restarted" | "task.engine_restart_refused" => {
                vec![emit.notice(format!(
                    "{} {}/{} {}",
                    str_of(p, "engine"),
                    p["recent"].as_u64().unwrap_or(0),
                    p["max"].as_u64().unwrap_or(0),
                    p["windowSecs"].as_u64().unwrap_or(0) / 60
                ))]
            }
            "task.engine_restart_failed" => vec![emit.notice(capped(&format!(
                "{} · {}",
                str_of(p, "engine"),
                str_of(p, "error")
            )))],
            "task.rules_changed" => vec![emit.notice(rules(p))],
            "task.native_memory" => native_memory(p).map(|text| emit.notice(text)).into_iter().collect(),
            // A context hook that gave nothing because it failed (orcharness #189).
            "task.hook_context" => hook_failure(p).map(|text| emit.notice(text)).into_iter().collect(),
            // A note waits for the user. Its text is read in the memory (`harness_memory`), by
            // this id: it may be forgotten since.
            "memory.proposed" => vec![emit.notice(format!(
                "Note suggested: {} v{}",
                str_of(p, "id"),
                p["version"].as_u64().unwrap_or(1)
            ))],
            "memory.unread" => vec![emit.notice("Memory not reread for this message.".into())],
            // An extension something else changed on the disk, and a list nobody could read.
            "extension.suspended" => vec![emit.notice(format!(
                "Extension {} changed on the disk: not loaded.",
                str_of(p, "name")
            ))],
            // Hooks the user had allowed in another version: a guard may be one of them.
            "extension.hooks" => vec![emit.notice(lapsed_hooks(p))],
            "extension.unread" => {
                vec![emit.notice("Extensions not read for this message: none is loaded.".into())]
            }
            // The skills the engine got, and those left out with why.
            "skills.loaded" => vec![emit.notice(skills(p))],
            // A request that sent its prompt again without the cache: tokens billed in full.
            "cache.miss" => vec![emit.notice(cache_miss(p))],
            "cache.model_change" => vec![emit.notice(format!(
                "Changing model to {} may resend about {} tokens without the cache.",
                str_of(p, "toModel"),
                grouped_tokens(p["estimatedUncachedTokens"].as_u64().unwrap_or(0)),
            ))],
            // The declared agents `delegate` may run, and those left out with why.
            "agents.loaded" => agents(p).map(|text| emit.notice(text)).into_iter().collect(),
            // The user's answer about the project's skills and MCP servers.
            "review.blocked" => vec![emit.notice("Review limit reached · decision awaited".to_owned())],
            "system.revoked" => vec![emit.notice(format!(
                "System revoked · session suspended ({})",
                p["id"].as_str().unwrap_or("unknown system")
            ))],
            "project.trusted" | "project.trust_declined" => vec![emit.notice(declarations(p))],
            // Rules cut from the start: the user is told once, as the model is. A fork says
            // where it comes from (DEV-ESC-81), under a kind of its own.
            // One entry for both: clients tell entries apart by their `seq`, the event's.
            "task.created" => {
                let mut said = Vec::new();
                if p["rules"]["truncated"] == true {
                    said.extend(emit.notice(rules(&p["rules"])).content);
                }
                let origin = &p["forkedFrom"];
                if let Some(task) = origin["task"].as_str() {
                    let at = fork_point(origin);
                    let from = format!("forked from {task} at {at}");
                    said.extend(emit.notice_as("task.forked_from", from).content);
                }
                match said.is_empty() {
                    true => Vec::new(),
                    false => vec![emit.entry(Role::System, said)],
                }
            }
            // A named message edit is distinct from a whole-folder restore, even with its files.
            "checkpoint.restored"
                if matches!(
                    p["turnEdit"]["files"].as_str(),
                    Some("kept" | "restored")
                ) =>
            {
                let edit = &p["turnEdit"];
                let turn = &edit["turn"];
                let (kind, action, effect) = if edit["reverted"] == true {
                    ("turn.undone", "undone", "reverted")
                } else {
                    ("turn.redone", "restored", "restored")
                };
                let detail = if edit["files"] == "kept" {
                    "files kept as they were".to_owned()
                } else {
                    match p["files"].as_array().map_or(0, Vec::len) {
                        0 => "no file had to change".to_owned(),
                        1 => format!("1 file {effect}"),
                        n => format!("{n} files {effect}"),
                    }
                };
                vec![emit.notice_as(kind, format!("Message {turn} {action} · {detail}"))]
            }
            // Back to a checkpoint (DEV-ESC-48): what came back, and the backup that undoes it.
            "checkpoint.restored" => {
                let files = p["files"].as_array().map_or(0, Vec::len);
                vec![emit.notice(format!(
                    "restored to {} · {files} file(s) · backup {}",
                    checkpoint_named(&p["turn"], &p["target"]),
                    str_of(p, "backup")
                ))]
            }
            "checkpoint.restore_failed" => vec![emit.notice(capped(str_of(p, "error")))],
            "task.forked" => vec![emit.notice(format!(
                "forked to {} at {}",
                str_of(p, "to"),
                fork_point(p)
            ))],
            // A worker of this task (DEV-ESC-71): `engine · title · task`, `title · task`.
            "worker.spawned" => vec![emit.notice(format!(
                "{} · {} · {}",
                str_of(p, "engine"),
                str_of(p, "title"),
                str_of(p, "task")
            ))],
            "worker.stopped" => vec![emit.notice(format!(
                "{} · {}",
                str_of(p, "title"),
                str_of(p, "task")
            ))],
            "task.changes_applied" => {
                let files = p["files"].as_array().map_or(0, Vec::len);
                vec![emit.notice(files.to_string())]
            }
            "task.reopened" => vec![emit.notice(
                "task reopened: new kernel, the engine starts over with a recap of the earlier turns"
                    .into(),
            )],
            _ => return None,
        })
    }
}

/// `turn 3`, `the start of the task` (turn 0), or `checkpoint <commit>` for what a
/// restore made, which closed no turn.
pub(super) fn checkpoint_named(turn: &Value, commit: &Value) -> String {
    match turn.as_u64() {
        Some(0) => "the start of the task".to_owned(),
        Some(n) => format!("turn {n}"),
        None => format!("checkpoint {}", commit.as_str().unwrap_or_default()),
    }
}

/// Where a fork leaves its source: the last turn kept and, for a session started again from a
/// message (`variantForkProtocol`), the turn of that message. Numbers may skip.
fn fork_point(p: &Value) -> String {
    let kept = checkpoint_named(&p["turn"], &p["checkpoint"]);
    match p["before"].as_u64() {
        Some(chosen) => format!("{kept}, before turn {chosen}"),
        None => kept,
    }
}

/// `codex · code 3 · end of stream · <its last line on stderr>`: the engine, then what is
/// known of the end of its process, `cap` when orcharness stopped it for a cap.
pub(super) fn engine_exit(p: &Value) -> String {
    let mut parts = vec![str_of(p, "engine").to_owned()];
    if let Some(code) = p["code"].as_i64() {
        parts.push(format!("code {code}"));
    }
    if let Some(signal) = p["signal"].as_i64() {
        parts.push(format!("signal {signal}"));
    }
    if p["cap"] == true {
        parts.push("cap".into());
    }
    parts.extend(
        [
            str_of(p, "reason"),
            str_of(p, "stderr").lines().last().unwrap_or_default(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(str::to_owned),
    );
    capped(&parts.join(" · "))
}

/// `codex>claude`, or with the accounts when one is not the default:
/// `claude:travail-1>claude:perso-2`. An account is an id, never a `:` or a `>`.
pub(super) fn engine_change(p: &Value) -> String {
    let account = |key: &str| p[key].as_str().filter(|a| *a != "default");
    let (from, to) = (str_of(p, "from"), str_of(p, "to"));
    if account("fromAccount").is_none() && account("toAccount").is_none() {
        return format!("{from}>{to}");
    }
    let side = |engine: &str, key: &str| format!("{engine}:{}", account(key).unwrap_or("default"));
    format!("{}>{}", side(from, "fromAccount"), side(to, "toAccount"))
}

/// `project rules: (user), AGENTS.md, app/CLAUDE.md`, `project rules: none`, and
/// ` (cut at 32768 bytes)` when the model did not get them whole. `(user)` is the
/// user's own file, whose path says nothing of the project; `(user, Claude)` and
/// `(user, Codex)` the one that agent reads natively, for that engine only.
fn grouped_tokens(tokens: u64) -> String {
    let missed = tokens.to_string();
    // Thousands apart by a narrow no-break space.
    let mut grouped = String::new();
    for (index, digit) in missed.chars().enumerate() {
        if index > 0 && (missed.len() - index).is_multiple_of(3) {
            grouped.push('\u{202f}');
        }
        grouped.push(digit);
    }
    grouped
}

/// A drop in measured cache reuse does not prove that the prompt was edited.
pub(super) fn cache_miss(p: &Value) -> String {
    let grouped = grouped_tokens(p["missedTokens"].as_u64().unwrap_or(0));
    let cause = match p["reason"].as_str() {
        Some("model_changed") => "model changed".to_owned(),
        Some("idle") => format!(
            "{} min without a request",
            p["idleMs"].as_i64().unwrap_or(0) / 60_000
        ),
        _ => return format!("Prompt cache reuse decreased by {grouped} tokens"),
    };
    format!("Prompt cache missed: {grouped} tokens sent again without the cache ({cause})")
}

/// Why a context hook gave nothing, `None` when it ran.
pub(super) fn hook_failure(p: &Value) -> Option<String> {
    let error = p["error"].as_str()?;
    // Those of an extension: one of them, or all of them; without a name, those of every one.
    if let Some(extension) = p.get("extension") {
        let of = match extension.as_str() {
            Some(id) => format!("of the extension {id}"),
            None => "of the extensions".to_owned(),
        };
        return Some(capped(&match (p["event"].as_str(), p["index"].as_u64()) {
            (Some(event), Some(index)) => {
                format!("hook {event} #{} {of} had no effect: {error}", index + 1)
            }
            _ => format!("hooks {of} not run: {error}"),
        }));
    }
    Some(match p["file"].as_str() {
        Some(file) => capped(&format!(
            "context hooks skipped: {file} unreadable ({error})"
        )),
        None => capped(&format!(
            "context hook {} #{} had no effect: {error}",
            str_of(p, "event"),
            p["index"].as_u64().unwrap_or(0) + 1
        )),
    })
}

pub(super) fn rules(p: &Value) -> String {
    let files: Vec<&str> = p["files"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .filter_map(|f| match (f["origin"].as_str(), f["for"].as_str()) {
                    (Some("user"), Some("claude")) => Some("(user, Claude)"),
                    (Some("user"), Some("codex")) => Some("(user, Codex)"),
                    (Some("user"), _) => Some("(user)"),
                    _ => f["path"].as_str(),
                })
                .collect()
        })
        .unwrap_or_default();
    let files = match files.is_empty() {
        true => "none".to_owned(),
        false => files.join(", "),
    };
    match p["truncated"] == true {
        true => format!("project rules: {files} (cut at {} bytes)", p["limit"]),
        false => format!("project rules: {files}"),
    }
}

/// Claude Code's memory index, at a Claude turn that read it in a new state
/// (`docs/agents/memory.md`): the window shows a notice of a kind it does not know as
/// is. `None` when there is nothing to say (no index from the start).
pub(super) fn native_memory(p: &Value) -> Option<String> {
    let first = p["first"] == true;
    let lines = p["lines"].as_u64().unwrap_or(0);
    let cut = match p["truncated"] == true {
        true => format!(
            ", cut at {} lines or {} bytes: Claude does not read the end",
            p["limitLines"], p["limitBytes"]
        ),
        false => String::new(),
    };
    let shared = format!(
        "notes of the memory folder {}, which Claude Code shares between the paths of the same key",
        str_of(p, "key")
    );
    let reason = p["reason"].as_str().unwrap_or("unknown reason");
    Some(match (p["state"].as_str(), first) {
        (Some("read"), true) => format!(
            "Claude Code native memory read for Claude (MEMORY.md, {lines} lines{cut}): \
{shared} · unverified data, read-only."
        ),
        (Some("read"), false) => format!(
            "Claude Code native memory changed (MEMORY.md, {lines} lines{cut}): {shared} \
· Claude gets the new version."
        ),
        (Some("skipped" | "off"), true) => {
            format!("Claude Code native memory not read: {reason}.")
        }
        (_, true) => return None,
        (Some("skipped" | "off"), false) => {
            format!("Claude Code native memory removed ({reason}) · Claude no longer gets it.")
        }
        _ => "Claude Code native memory removed · Claude no longer gets it.".to_owned(),
    })
}

/// `skills: review, notes (user)`, `skills: none`, ` (cut at 8192 bytes)` when the
/// model's list was cut, then one line per skill left out: `warning: <path>: <reason>`.
pub(super) fn skills(p: &Value) -> String {
    let list = |key: &str| p[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let names: Vec<String> = list("skills")
        .iter()
        .map(|s| match s["origin"].as_str() {
            Some("user") => format!("{} (user)", str_of(s, "name")),
            Some("extension") => format!("{} (extension)", str_of(s, "name")),
            _ => str_of(s, "name").to_owned(),
        })
        .collect();
    let mut text = match names.is_empty() {
        true => "skills: none".to_owned(),
        false => format!("skills: {}", names.join(", ")),
    };
    if p["truncated"] == true {
        text += &format!(" (cut at {} bytes)", p["limit"]);
    }
    for warning in list("warnings") {
        let reason = str_of(warning, "reason").replace('\n', " ");
        text += &format!("\nwarning: {}: {reason}", str_of(warning, "path"));
    }
    text
}

/// `agents: reviewer, explorer (user), codex-review (orcharness)`, then a line per agent left
/// out; `None` when only orcharness's own agents are there, as in every session: nothing to say.
pub(super) fn agents(p: &Value) -> Option<String> {
    let list = |key: &str| p[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let (agents, warnings) = (list("agents"), list("warnings"));
    if warnings.is_empty() && agents.iter().all(|a| a["origin"] == "builtin") {
        return None;
    }
    let names: Vec<String> = agents
        .iter()
        .map(|a| match a["origin"].as_str() {
            Some("user") => format!("{} (user)", str_of(a, "name")),
            Some("builtin") => format!("{} (orcharness)", str_of(a, "name")),
            _ => str_of(a, "name").to_owned(),
        })
        .collect();
    let mut text = match names.is_empty() {
        true => "agents: none".to_owned(),
        false => format!("agents: {}", names.join(", ")),
    };
    if p["truncated"] == true {
        text += &format!(" (cut at {} bytes)", p["limit"]);
    }
    for warning in warnings {
        let reason = str_of(warning, "reason").replace('\n', " ");
        text += &format!("\nwarning: {}: {reason}", str_of(warning, "path"));
    }
    Some(text)
}

/// `mcp:github, skill:review`: what the project declared when the user answered.
pub(super) fn declarations(p: &Value) -> String {
    let named: Vec<String> = p["declarations"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|d| format!("{}:{}", str_of(d, "kind"), str_of(d, "name")))
                .collect()
        })
        .unwrap_or_default();
    named.join(", ")
}

/// What came back of the variables kept for a reopening (`kernel.started.state`).
fn kernel_state(state: &serde_json::Value) -> String {
    let names = |list: &serde_json::Value, field: Option<&str>| {
        let all: Vec<&str> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| field.map_or(item, |field| &item[field]).as_str())
            .collect();
        let mut text = all.iter().take(30).copied().collect::<Vec<_>>().join(", ");
        if all.len() > 30 {
            text += &format!(" and {} more", all.len() - 30);
        }
        text
    };
    if let Some(refused) = state["refused"].as_str() {
        let why = match refused {
            "other_task" => "the file belongs to another task",
            "python_changed" => "the Python interpreter changed",
            "mode_changed" => "the sandbox mode changed",
            "kernel_lost" => "loading them stopped the kernel",
            _ => "the file is damaged",
        };
        return format!("Saved Python variables not restored: {why}.");
    }
    let mut text = format!(
        "Python variables restored (end of turn {}): {}.",
        state["turn"],
        names(&state["restored"], None)
    );
    if state["missing"]
        .as_array()
        .is_some_and(|missing| !missing.is_empty())
    {
        text += &format!(" Not restored: {}.", names(&state["missing"], Some("name")));
    }
    text
}

fn goal_turn(goal: &serde_json::Value) -> String {
    let n = goal["n"].as_u64().unwrap_or(0);
    match goal["reason"].as_str() {
        Some("started") => "Goal: first turn.".into(),
        Some("checks_failed") => format!("Goal: retry {n}, checks failed."),
        Some("checks_unchanged") => format!("Goal: retry {n}, worktree unchanged."),
        Some("wrap_up") => format!("Goal: retry {n}, limit reached, wrap-up requested."),
        _ => format!("Goal: retry {n}."),
    }
}

fn goal_status(p: &serde_json::Value) -> String {
    let status = match p["status"].as_str().unwrap_or_default() {
        "active" => "active",
        "paused" => "paused",
        "blocked" => "blocked",
        "budget_limited" => "limit reached",
        "completed" => "reached",
        "error" => "in error",
        "cleared" => "cleared",
        other => other,
    };
    match p["reason"].as_str() {
        Some(reason) => format!("Goal {status}: {reason}"),
        None => format!("Goal {status}."),
    }
}

/// The hooks the user had allowed that a new version changed (`count`), or no longer has (`gone`).
pub(super) fn lapsed_hooks(p: &Value) -> String {
    let name = str_of(p, "name");
    let (count, gone) = (
        p["count"].as_u64().unwrap_or(1),
        p["gone"].as_u64().unwrap_or(0),
    );
    let changed = format!(
        "Extension {name}: {count} of its hooks changed since they were allowed, and will not run until they are allowed again."
    );
    let are = if gone == 1 { "is" } else { "are" };
    match (count, gone) {
        (_, 0) => changed,
        (0, gone) => {
            format!("Extension {name}: {gone} of the hooks you had allowed {are} no longer in it.")
        }
        (_, gone) => format!("{changed} {gone} more {are} no longer in it."),
    }
}

#[cfg(test)]
mod tests {
    /// A guard the user had allowed is told whether it changed or is gone.
    #[test]
    fn hooks_that_no_longer_run_are_told() {
        let changed = "Extension pack: 2 of its hooks changed since they were allowed, and will not run until they are allowed again.";
        for (payload, said) in [
            (json!({ "name": "pack", "count": 2 }), changed.to_owned()),
            (
                json!({ "name": "pack", "count": 2, "gone": 1 }),
                format!("{changed} 1 more is no longer in it."),
            ),
            (
                json!({ "name": "pack", "count": 0, "gone": 3 }),
                "Extension pack: 3 of the hooks you had allowed are no longer in it.".to_owned(),
            ),
        ] {
            assert_eq!(lapsed_hooks(&payload), said);
        }
    }

    use super::{
        agents, cache_miss, declarations, engine_change, hook_failure, kernel_state, lapsed_hooks,
        rules, skills,
    };

    #[test]
    fn a_hook_notice_says_whose_it_is() {
        let said = |payload: serde_json::Value| hook_failure(&payload);
        let one = json!({ "event": "PreToolUse", "index": 1, "extension": "notes", "ms": 3 });
        assert_eq!(said(one.clone()), None, "it ran");
        let mut failed = one;
        failed["error"] = json!("exit code 3");
        assert_eq!(
            said(failed).unwrap(),
            "hook PreToolUse #2 of the extension notes had no effect: exit code 3"
        );
        assert_eq!(
            said(json!({ "extension": "notes", "error": "this session is offline" })).unwrap(),
            "hooks of the extension notes not run: this session is offline"
        );
        assert_eq!(
            said(json!({ "extension": null, "error": "extension_busy" })).unwrap(),
            "hooks of the extensions not run: extension_busy"
        );
        assert_eq!(
            said(json!({ "event": "SessionStart", "index": 0, "error": "exit code 1" })).unwrap(),
            "context hook SessionStart #1 had no effect: exit code 1"
        );
    }

    #[test]
    fn a_cache_miss_notice_says_how_much_and_why() {
        let p = json!({ "missedTokens": 23_000, "reason": "model_changed", "idleMs": 1000 });
        assert_eq!(
            cache_miss(&p),
            "Prompt cache missed: 23\u{202f}000 tokens sent again without the cache (model changed)"
        );
        let idle = json!({ "missedTokens": 1_500_000, "reason": "idle", "idleMs": 420_000 });
        assert!(cache_miss(&idle).ends_with(
            "1\u{202f}500\u{202f}000 tokens sent again without the cache (7 min without a request)"
        ));
    }

    #[test]
    fn a_reopened_kernel_says_which_variables_came_back() {
        assert_eq!(
            kernel_state(&json!({ "turn": 3, "restored": ["df", "x"],
                "missing": [{ "name": "f", "reason": "defined_in_cell" }] })),
            "Python variables restored (end of turn 3): df, x. Not restored: f."
        );
        assert_eq!(
            kernel_state(
                &json!({ "turn": 0, "restored": [], "missing": [], "refused": "damaged" })
            ),
            "Saved Python variables not restored: the file is damaged."
        );
    }

    #[test]
    fn an_agents_notice_names_them_unless_only_orcharness_kernel_s_are_there() {
        let p = json!({
            "agents": [
                { "name": "reviewer", "origin": "project" }, { "name": "explorer", "origin": "user" },
                { "name": "codex-review", "origin": "builtin" },
            ],
            "warnings": [{ "path": ".claude/agents/bad.md", "reason": "name missing" }],
        });
        assert_eq!(
            agents(&p).unwrap(),
            "agents: reviewer, explorer (user), codex-review (orcharness)\nwarning: .claude/agents/bad.md: name missing"
        );
        let shipped =
            json!({ "agents": [{ "name": "codex-review", "origin": "builtin" }], "warnings": [] });
        assert_eq!(agents(&shipped), None, "every session has orcharness's own");
        assert_eq!(agents(&json!({ "agents": [], "truncated": true, "limit": 4096, "warnings": [{ "path": "a", "reason": "r" }] })).unwrap(),
            "agents: none (cut at 4096 bytes)\nwarning: a: r");
    }

    #[test]
    fn a_skills_notice_names_them_and_each_warning() {
        let p = json!({
            "skills": [{ "name": "review", "origin": "project" }, { "name": "notes", "origin": "user" }],
            "warnings": [{ "path": ".claude/skills/bad", "reason": "name missing" }],
            "truncated": true, "limit": 8192,
        });
        assert_eq!(
            skills(&p),
            "skills: review, notes (user) (cut at 8192 bytes)\nwarning: .claude/skills/bad: name missing"
        );
        assert_eq!(skills(&json!({ "skills": [] })), "skills: none");
    }

    #[test]
    fn a_trust_notice_names_the_declarations() {
        let p = json!({ "declarations": [
            { "kind": "mcp", "name": "github" }, { "kind": "skill", "name": "review" },
        ] });
        assert_eq!(declarations(&p), "mcp:github, skill:review");
        assert_eq!(declarations(&json!({})), "");
    }

    #[test]
    fn a_rules_notice_names_the_files_and_a_cut() {
        assert_eq!(
            rules(&json!({ "files": [
                { "path": "/home/k/.config/orcharness/AGENTS.md", "origin": "user" },
                { "path": "/home/k/.claude/CLAUDE.md", "origin": "user", "for": "claude" },
                { "path": "/home/k/.codex/AGENTS.md", "origin": "user", "for": "codex" },
                { "path": "AGENTS.md", "origin": "project" }, { "path": "app/CLAUDE.md" },
            ] })),
            "project rules: (user), (user, Claude), (user, Codex), AGENTS.md, app/CLAUDE.md"
        );
        assert_eq!(rules(&json!({ "files": [] })), "project rules: none");
        assert_eq!(
            rules(
                &json!({ "files": [{ "path": "AGENTS.md" }], "truncated": true, "limit": 32768 })
            ),
            "project rules: AGENTS.md (cut at 32768 bytes)"
        );
    }
    use serde_json::json;

    #[test]
    fn an_engine_change_names_the_accounts_only_when_one_is_not_the_default() {
        let change = |p| engine_change(&p);
        assert_eq!(
            change(json!({ "from": "codex", "to": "claude" })),
            "codex>claude"
        );
        assert_eq!(
            change(json!({ "from": "codex", "to": "claude",
                "fromAccount": "default", "toAccount": "default" })),
            "codex>claude"
        );
        assert_eq!(
            change(json!({ "from": "claude", "to": "claude",
                "fromAccount": "default", "toAccount": "travail-1" })),
            "claude:default>claude:travail-1"
        );
    }
}
