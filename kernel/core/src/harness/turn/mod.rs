//! One turn: budget and place → consigne → engine → tool requests → decisions →
//! cells → checkpoint. A refusal goes back to the engine and nothing runs; a budget
//! spent stops the turn after its checkpoint.
use super::{Harness, HarnessError, LimitCheckpoint, Task};
mod completion;
mod deltas;
mod meter;
mod native;
mod phases;
pub(super) mod running;
mod shell;
pub use shell::UserShellResult;
mod tools;
use super::budget::{Limit, Spend};
use super::messages::{
    ExplicitMessages, CONTINUE_AFTER_FAILURE, CONTINUE_TASK_AFTER_CUT, REQUEST_FINAL,
    RESTART_AFTER_REFUSAL,
};
use super::CompletionStatus;
use crate::engine::{DeltaKind, Engine, EngineStep, ToolResult};
use crate::questions::QuestionRequest;
use completion::ReviewLoop;
use orcharness_kernel_git::Checkpoint;
use serde::Serialize;
use serde_json::{json, Value};

/// Continuations of the same engine session after a continuable failure that is not a
/// reasoning cut: a response cut by the output limit after it began its answer (Claude
/// Code's "exceeded the … output token maximum"), an overloaded API, a stalled stream, a
/// temporary rate limit or a broken connection. Each sends [`CONTINUE_AFTER_FAILURE`]
/// (or waits, then sends it, for a temporary refusal) as a new prompt in the session: one
/// more request that reads the whole context again. Raised from 2 to 4 on 22/11/2026
/// (commit 94728aa): one Terminal-Bench turn met five stalled API streams
/// (freight-dispatch-shift). The budget resets on a completed message, plan, or tool
/// request. Past it the turn fails with the engine's own error.
pub(super) const MAX_CONTINUED: u32 = 4;
/// Continuations after a response cut by the output limit while the model was still
/// reasoning, before any text or tool call (`Engine::output_cut_before_answer`), counted
/// apart from [`MAX_CONTINUED`]. Claude Code drops that reasoning and orcharness sends none
/// of it back, so the continuation [`CONTINUE_TASK_AFTER_CUT`] starts the model again from
/// its context. On Terminal-Bench `photonic-waveguide-routing` (24/11/2026, commit d66e0cb)
/// every repeated cut came back cut again, about 20 minutes and 128,000 output tokens each,
/// with no cell run: one continuation, then the turn fails.
pub(super) const MAX_CONTINUED_AFTER_CUT: u32 = 1;
/// New sessions after a turn every model refused (`Engine::refused_by_every_model`), each
/// with [`RESTART_AFTER_REFUSAL`] and the user's request, counted apart from
/// [`MAX_CONTINUED`]. On harness-v2 (04/12/2026, runs 42 and 43) a prompt injection in a
/// task file got every later request of the session refused, on Opus 5.5 then Opus 5, and
/// the turn failed after a minute with nothing written; orcharness-bash passed the same runs
/// once it started a new session (commit cba71bd there). Two, as there.
pub(super) const MAX_RESTARTED_AFTER_REFUSAL: u32 = 2;
/// Calls left in a turn under which each tool result says how many remain
/// ([`HarnessConfig::max_tool_calls`](super::HarnessConfig::max_tool_calls)): the last five
/// calls carry the note, the earlier ones nothing. A margin chosen, not measured: meant to
/// leave room to check the work, give the final answer (in explicit mode `orcharness.say`
/// takes a call of its own) and redo a failed cell, with nothing showing it suffices. With
/// the default of 64, a turn of 59 calls or fewer never sees it. The note goes only with a
/// new tool result: the instructions and earlier messages, and so the provider's prompt
/// cache, do not change.
pub(super) const TOOL_CALLS_WARNING: usize = 5;

/// The note for the result of the `call`-th tool call of a turn allowed `max`, or `None`
/// while [`TOOL_CALLS_WARNING`] calls or more remain after it.
fn tool_calls_note(call: usize, max: usize, explicit: bool) -> Option<String> {
    let left = max.checked_sub(call)?;
    if left >= TOOL_CALLS_WARNING {
        return None;
    }
    let answer = final_answer(explicit);
    let stop = "A tool call past the limit is not run and stops the turn; the user can then continue it with a new message.";
    Some(match left {
        // In explicit mode the answer itself is a call: past the last one it no longer runs.
        0 if explicit => format!(
            "[orcharness] That was the last tool call of this turn (limit {max} per turn). Even `orcharness.say` is a tool call: {stop}"
        ),
        0 => format!(
            "[orcharness] That was the last tool call of this turn (limit {max} per turn). Do not call a tool again: {answer} now. {stop}"
        ),
        1 => format!(
            "[orcharness] 1 tool call left in this turn (limit {max} per turn). Use it to {answer}. {stop}"
        ),
        left => format!(
            "[orcharness] {left} tool calls left in this turn (limit {max} per turn). Wrap up: check your work, then {answer}. {stop}"
        ),
    })
}

fn final_answer(explicit: bool) -> &'static str {
    if explicit {
        "give your final answer with `orcharness.say(text, final=True)`"
    } else {
        "give your final answer"
    }
}

/// The note on the task's own budget for the next completed tool result of a turn, or
/// `None`. Each limit at [`WARNING_RATIO`](super::budget::WARNING_RATIO) or more is told
/// once per turn (`told`, empty at the start of each turn), whether it was crossed in this
/// turn or in an earlier one: the model of a later turn may not have the earlier note in
/// its context (a new engine session, a restarted engine, a compacted context), and an
/// engine that reports its usage only at the end of a prompt (ACP) crosses the share after
/// the last tool result of that prompt, so its first chance to be told is the next turn.
/// Once per limit and turn keeps it off every result. Like [`tool_calls_note`] it travels
/// only with a new tool result: the instructions and earlier messages, and so the
/// provider's prompt cache, do not change. The numbers are what the engine reported so far,
/// which may lag behind what it already used: the note says so and gives no amount left.
fn budget_note(spend: &Spend, told: &mut Vec<Limit>, explicit: bool) -> Option<String> {
    let new: Vec<_> = spend
        .near_limits()
        .into_iter()
        .filter(|crossing| !told.contains(&crossing.limit))
        .collect();
    if new.is_empty() {
        return None;
    }
    told.extend(new.iter().map(|crossing| crossing.limit));
    // Cents from a dollar up; below, enough decimals to show two significant digits, so a
    // small amount never reads as zero nor as its limit.
    let dollars = |usd: f64| {
        if usd >= 1.0 || usd <= 0.0 {
            return format!("${usd:.2}");
        }
        let decimals = ((-usd.log10()).ceil() as usize + 1).clamp(4, 12);
        format!("${usd:.decimals$}")
    };
    let used: Vec<String> = new
        .iter()
        .map(|crossing| {
            // Floored: never more spent than reported, never "100 %" before the limit.
            let share = (crossing.used / crossing.budget * 100.0).floor() as u64;
            match crossing.limit {
                Limit::Tokens => format!(
                    "{} tokens of its budget of {} tokens ({share} %)",
                    crossing.used as u64, crossing.budget as u64
                ),
                Limit::Usd => format!(
                    "{} of its budget of {} in API-equivalent cost ({share} %{})",
                    dollars(crossing.used),
                    dollars(crossing.budget),
                    if spend.estimated() {
                        ", an estimate that may be above the bill"
                    } else {
                        ""
                    }
                ),
            }
        })
        .collect();
    Some(format!(
        "[orcharness] By the usage the engine reported so far, this task has used {}. Reports can lag, so the real figure may already be higher. When a budget limit is reached, the turn is stopped after its checkpoint, even before your final answer. Wrap up: finish the step in progress, check your work, then {}. The user can then raise the budget and continue the task.",
        used.join(" and "),
        final_answer(explicit)
    ))
}
/// First wait before a turn refused by a temporary limit, an overloaded or failing server or a
/// broken connection is continued,
/// when the provider gave no delay; doubled at each attempt, never more than
/// [`MAX_RETRY_WAIT`]. A used-up quota or a spending limit is never retried here.
const RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// How long to wait before continuing after `refusal`, at the `attempt`-th continuation (0
/// first): the provider's delay when it gave one, else a doubling wait.
fn retry_wait(refusal: &crate::refusal::Refusal, attempt: u32) -> std::time::Duration {
    let asked = match refusal {
        crate::refusal::Refusal::RateLimited {
            retry_after_ms: Some(ms),
        } => Some(std::time::Duration::from_millis(
            u64::try_from(*ms).unwrap_or(0),
        )),
        _ => None,
    };
    asked
        .unwrap_or_else(|| RETRY_WAIT.saturating_mul(1 << attempt.min(8)))
        .min(MAX_RETRY_WAIT)
}

/// Recorded outcome of an engine turn, including its task checkpoint.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSummary {
    /// Task that ran the turn.
    pub task_id: String,
    /// Number assigned to this turn in the task journal.
    pub turn: u32,
    /// Number of tool calls executed by the harness.
    pub executed: usize,
    /// Number of tool requests the harness refused.
    pub denied: usize,
    /// Finalized text responses recorded during the turn.
    pub messages: Vec<String>,
    /// Git checkpoint marking the resulting task files.
    pub checkpoint: Checkpoint,
    /// Reported completion status when the runtime provided one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion: Option<CompletionStatus>,
}

/// The project's folder and the task's worktree (the same folder for a task
/// run in place) are still there.
fn folders_present(task: &Task) -> Result<(), HarnessError> {
    for folder in [&task.worktree.repo, &task.worktree.path] {
        if !super::placement::exists(folder).map_err(HarnessError::Stopped)? {
            return Err(HarnessError::FolderGone(folder.clone()));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum TurnOrigin<'a> {
    User(Option<&'a str>),
    Automatic,
}

impl<'a> TurnOrigin<'a> {
    fn operator(self) -> bool {
        matches!(self, Self::User(_))
    }

    fn admission(self) -> Option<&'a str> {
        match self {
            Self::User(id) => id,
            Self::Automatic => None,
        }
    }
}

/// A file written by the host when it prepared the user message. The journal
/// records its identity alongside the turn, never its body.
#[derive(Serialize, serde::Deserialize)]
pub struct EditorAttachment {
    /// Name after the host's validation, before disambiguating duplicates.
    pub name: String,
    /// Path allocated by the host relative to the worktree.
    pub path: String,
    /// Decoded length.
    pub size: u64,
    /// Digest of the bytes the user submitted.
    pub sha256: String,
}

/// The input before the host appended its list of file paths to the prompt.
pub struct EditorMessage<'a> {
    /// Original editor text.
    pub text: &'a str,
    /// Files in submission order.
    pub attachments: &'a [EditorAttachment],
}

impl Harness {
    /// Runs a user prompt to completion with the supplied engine and task state.
    pub fn run_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
    ) -> Result<TurnSummary, HarnessError> {
        self.run_admitted_turn(task, consigne, engine, None)
    }

    /// Like `run_turn`, with a durable host admission consumed at prompt dispatch.
    pub fn run_admitted_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        admission_id: Option<&str>,
    ) -> Result<TurnSummary, HarnessError> {
        self.run_admitted_turn_with_editor_prompt(task, consigne, engine, admission_id, None)
    }

    /// The editor text can differ from the engine's prompt when the host joins attachments.
    pub fn run_admitted_turn_with_editor_prompt(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        admission_id: Option<&str>,
        editor_prompt: Option<&str>,
    ) -> Result<TurnSummary, HarnessError> {
        self.run_admitted_turn_with_editor_message(
            task,
            consigne,
            engine,
            admission_id,
            editor_prompt.map(|text| EditorMessage {
                text,
                attachments: &[],
            }),
        )
    }

    /// Like `run_admitted_turn_with_editor_prompt`, with the host's file identities.
    pub fn run_admitted_turn_with_editor_message(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        admission_id: Option<&str>,
        editor_prompt: Option<EditorMessage<'_>>,
    ) -> Result<TurnSummary, HarnessError> {
        self.run_turn_with_origin(
            task,
            consigne,
            engine,
            editor_prompt,
            TurnOrigin::User(admission_id),
        )
    }

    /// Runs a background wake or goal continuation admitted by the host.
    pub fn run_automatic_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
    ) -> Result<TurnSummary, HarnessError> {
        self.run_turn_with_origin(task, consigne, engine, None, TurnOrigin::Automatic)
    }

    fn run_turn_with_origin(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        editor_prompt: Option<EditorMessage<'_>>,
        origin: TurnOrigin<'_>,
    ) -> Result<TurnSummary, HarnessError> {
        // Until the turn is over in the journal: whoever finds it open there and this free
        // knows that nothing runs it any more.
        let _running = if task.fresh_admission.is_some() {
            // A second host recovering this same admission must never race
            // the first one to dispatch it.
            Some(running::none_runs(&task.scratch)?.ok_or_else(|| {
                HarnessError::Restore("another turn is running in this session".into())
            })?)
        } else {
            running::runs(&task.scratch).map_err(|why| HarnessError::Restore(why.into()))?
        };
        self.check_conversation(task)?;
        if task.fresh_admission.is_some() {
            if let Some(id) = origin.admission() {
                let events = self.journal.task_kinds(
                    &[&task.id],
                    &[
                        "turn.admission_dispatched",
                        "turn.admission_failed",
                        "checkpoint.restored",
                    ],
                )?;
                if events
                    .iter()
                    .any(|e| super::mail::consumed_admission(e) == Some(id))
                {
                    return Err(HarnessError::Mail(
                        "this message was already handled".into(),
                    ));
                }
            }
        }
        if task.reader.is_some() && engine.uses_native_tools() {
            return Err(HarnessError::Plan(
                "a worktree reader needs the read-only kernel".into(),
            ));
        }
        self.check_offline_turn(task, engine)?;
        let _reading = self.reading_worktree(task)?;
        #[cfg(feature = "orchestration")]
        {
            let turn = task
                .turn
                .checked_add(1)
                .ok_or_else(|| HarnessError::Plan("turn counter exhausted".into()))?;
            if let Some(turn_lock) = self.begin_mission_coordinator(&task.id, turn, engine)? {
                let result = self.run_turn_inner(task, consigne, engine, editor_prompt, origin);
                end_turn(task);
                let closed = self.finish_mission_coordinator(&task.id, turn, turn_lock);
                return result.and_then(|summary| closed.map(|()| summary));
            }
        }
        let result = self.run_turn_inner(task, consigne, engine, editor_prompt, origin);
        end_turn(task);
        result
    }

    fn run_turn_inner(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        editor_prompt: Option<EditorMessage<'_>>,
        origin: TurnOrigin<'_>,
    ) -> Result<TurnSummary, HarnessError> {
        // First, on what would really run: no hook, no title, no word to the model before it.
        self.turn_actor(&task.id, !origin.operator());
        self.org_turn(&task.id, engine, task.mode())?;
        super::assembly_recovery::ensure_resolved(
            &self
                .journal
                .task_events_matching(&task.id, "plan.assembly_*")?,
        )?;
        let restores = self
            .journal
            .task_events_matching(&task.id, "checkpoint.restor*")?;
        if super::checkpoints::pending_restore(&restores).is_some() {
            return Err(HarnessError::Restore(
                "reopen this task to reconcile its interrupted checkpoint restore".into(),
            ));
        }
        // Deleted while the task stayed open: no turn starts in what is not there.
        folders_present(task)?;
        if task.system.is_some() {
            if engine.uses_native_tools() || orcharness_kernel_sandbox::host_reason().is_some() {
                return Err(HarnessError::System("This engine or this machine cannot apply the orchestration system's restrictions".into()));
            }
            self.set_mode(task, task.mode())?;
            self.settle_trust(task)?;
            self.refresh_mcp(task)?;
        }
        // Without declared servers (the CLI's `--mcp`, the bench), the user's MCP
        // permission rules still hold: read before each turn, as a host reads them.
        if !self.config.declared_mcp && task.system.is_none() {
            self.refresh_mcp(task)?;
        }
        // Before the message it applies to, like a change of mode.
        let rules_for = super::RulesFor::of(engine.id());
        self.refresh_rules(task, engine.takes_rules(), rules_for)?;
        self.refresh_skills(task, engine.takes_rules())?;
        self.refresh_agents(task, engine.takes_rules())?;
        self.refresh_memory(task, engine)?;
        // The kernel may have written a secret file since: found before the turn's first cell.
        self.refresh_secrets(task, super::secrets::Look::Walk)?;
        self.collect_rlm_jobs(task)?;
        task.turn += 1;
        let turn = task.turn;
        if let Some(proxy) = &task.proxy {
            proxy.turn(turn);
        }
        // An interruption of an earlier turn does not count for this one.
        task.turn_control.reset();
        task.agents_stop
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let mut prompt = super::messages::expand_skill_command(&task.skills, consigne);
        let user_shell = self.user_shell_context(&task.id)?;
        if let Some(results) = &user_shell {
            prompt = format!("{results}\n\n{prompt}");
        }
        // What the user's hooks add to a message they send, before it (orcharness #189).
        let hooks = match origin.operator() {
            true => self.run_hooks(task, turn, consigne),
            false => super::hooks::HookRun::default(),
        };
        if let Some(context) = &hooks.context {
            prompt = format!("{context}\n\n{prompt}");
        }
        let (jobs, job_note) = if engine.uses_native_tools() {
            (Vec::new(), String::new())
        } else {
            self.rlm_job_prompt(&task.id)?
        };
        if !job_note.is_empty() {
            prompt = format!("{job_note}\n{prompt}");
        }
        let mut started = json!({ "consigne": consigne, "engine": engine.name() });
        if let Some(limits) = task.spend.request_limits() {
            started["turnLimits"] = limits;
        }
        if let Some(message) = editor_prompt {
            started["editorPrompt"] = json!(message.text);
            if !message.attachments.is_empty() {
                started["editorAttachments"] = json!(message.attachments);
            }
        }
        // The engine gets the message as written, and may keep it in its own transcript:
        // a value the journal masks bars its native resume (`native_resume_barred`).
        let masked = !orcharness_kernel_store::redact::ranges(consigne).is_empty()
            || self
                .secret_values(&task.id)
                .is_some_and(|values| !values.find(consigne).is_empty());
        if masked {
            started["secretInMessage"] = json!(true);
        }
        // The marker stays until `turn.started` is written: a goal turn that fails before
        // (its checkpoint included) is one that did not start (`Harness::goal_turn_unstarted`).
        if let Some(goal) = task.goal_turn.clone() {
            started["goal"] = goal;
        }
        if !jobs.is_empty() {
            started["rlmJobs"] = json!(jobs);
        }
        if let Some(id) = origin.admission() {
            started["admissionId"] = json!(id);
            started["admissionPending"] = json!(true);
            if task.fresh_admission.as_deref() == Some(id) {
                started["freshContext"] = json!(true);
            }
        }
        // Their names only, never a value (DEV-ESC-97).
        let withheld = engine.withheld_env();
        if !withheld.is_empty() {
            started["engineEnvWithheld"] = json!(withheld);
        }
        let before = task.worktree.checkpoint(
            &format!("orcharness {} · before turn {turn}", task.id),
            &task.scratch,
        )?;
        #[cfg(unix)]
        self.audit_turn(task, turn, engine)?;
        let mut journaled = json!({"commit":before.commit, "base":task.worktree.base});
        if before.exact {
            journaled["exact"] = json!(true);
        }
        self.record(&task.id, Some(turn), "checkpoint.before_turn", journaled)?;
        let started = self.record(&task.id, Some(turn), "turn.started", started)?;
        let running = task.turn_control.started(turn, started.seq);
        if let Some(request) = (turn == 1 && task.auto_title && origin.operator())
            .then(|| engine.session_title_request())
            .flatten()
        {
            task.spend.title_possible = true;
            self.start_session_title(task, (engine.id(), engine.name()), started, request);
        }
        self.record_hooks(task, turn, hooks.events)?;
        task.goal_turn = None;
        // A turn waits for a place of its engine; it holds it to its end.
        let mut accepted = false;
        let ran = self.budget_left(task).and_then(|()| {
            if hooks.interrupted {
                return Err(HarnessError::Stopped(
                    task.turn_control
                        .turn_stopped()
                        .unwrap_or_else(|| "context hooks interrupted".into()),
                ));
            }
            let _place = self.take_place(task, turn, engine.id())?;
            if task.system.is_some() {
                self.set_mode(task, task.mode())?;
            }
            self.drive(
                task,
                &prompt,
                engine,
                &mut accepted,
                user_shell.is_some(),
                origin,
            )
        });
        drop(running);
        // The kernel is idle until the next turn: its variables are kept for a reopening.
        self.save_kernel_state(task);
        match ran {
            Ok(summary) => {
                self.record_plan_proposal(task, engine.id(), &summary)?;
                self.record(
                    &task.id,
                    Some(turn),
                    "turn.finished",
                    json!({
                        "executed": summary.executed, "denied": summary.denied,
                        "checkpoint": summary.checkpoint.commit,
                        "completion": summary.completion,
                    }),
                )?;
                // Over as journaled: a title asked for after it carries nothing of it.
                end_turn(task);
                if let Err(error) = self.maybe_title(task, engine) {
                    let _ = self.record(
                        &task.id,
                        Some(turn),
                        "task.title_generation_failed",
                        json!({"error":error.to_string()}),
                    );
                }
                Ok(summary)
            }
            Err(mut error) => {
                if accepted {
                    self.settle_stopped_usage(task, engine, &error.to_string(), "main")?;
                }
                // Those a stop outside the turn's own loop left.
                self.stop_turn_jobs(task)?;
                if engine.uses_native_tools() {
                    if !accepted {
                        engine.abandon_turn(&error.to_string());
                    }
                    if engine.execution_confirmed_stopped() {
                        match task.worktree.checkpoint(
                            &format!("native {} · interrupted turn {turn}", task.id),
                            &task.scratch,
                        ) {
                            Ok(checkpoint) => {
                                let _ = self.record(
                                    &task.id,
                                    Some(turn),
                                    "checkpoint.created",
                                    serde_json::to_value(checkpoint).unwrap_or(Value::Null),
                                );
                                error = error.with_limit_checkpoint(LimitCheckpoint::Created {
                                    jobs_running: false,
                                });
                            }
                            Err(checkpoint_error) => {
                                error = error.with_limit_checkpoint(LimitCheckpoint::Failed);
                                let _ = self.record(
                                    &task.id,
                                    Some(turn),
                                    "checkpoint.failed",
                                    json!({"error":checkpoint_error.to_string()}),
                                );
                            }
                        }
                    } else {
                        error = error.with_limit_checkpoint(LimitCheckpoint::Unconfirmed);
                        let _ = self.record(
                            &task.id,
                            Some(turn),
                            "engine.execution_unconfirmed",
                            json!({"reason":"native server interruption was not confirmed"}),
                        );
                    }
                }
                let mut failed = json!({ "error": error.to_string() });
                if let Some(reason) = error.reason() {
                    failed["reason"] = json!(reason);
                }
                if let Some(refusal) = engine.refusal() {
                    failed["refusal"] = refusal.payload();
                }
                // Best effort: the journal itself may be the failing part.
                let _ = self.record(&task.id, Some(turn), "turn.failed", failed);
                Err(error)
            }
        }
    }

    fn drive(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        accepted: &mut bool,
        user_shell: bool,
        origin: TurnOrigin<'_>,
    ) -> Result<TurnSummary, HarnessError> {
        let turn = task.turn;
        // Stopped before it began (a worker stopped right after its spawn): the engine
        // is not even given the message.
        if let Some(reason) = task.turn_control.turn_stopped() {
            return Err(HarnessError::Stopped(reason));
        }
        self.check_task_system(task)?;
        let mut meter = meter::Meter::new(self.config.flags.on(crate::flags::Flag::RuntimeMeter));
        let trace =
            self.config.flags.on(crate::flags::Flag::RuntimeTrace) && !engine.uses_native_tools();
        let editable = origin.operator() && self.runtime_outputs_editable(task, engine);
        // Watched by the engine itself while it waits (`Engine::watch_stop`): once it reads
        // that the provider took the prompt, or from its start for Claude Code.
        let stop_probe = task.turn_control.stop_probe();
        engine.watch_stop(stop_probe.clone());
        // A stop the engine saw while it started (a cold Claude Code's `initialize`): the turn
        // ends as one stopped before it began, its prompt never sent.
        let mut capability_update = self.capability_update(task, engine);
        let capability_note = capability_update
            .as_ref()
            .and_then(|update| update.note.as_deref());
        if let Err(error) =
            self.start_runtime_turn(task, consigne, engine, origin, &stop_probe, capability_note)
        {
            return Err(match stop_probe.take_seen() {
                Some(reason) => HarnessError::Stopped(reason),
                None => error,
            });
        }
        if engine.prompt_accepted() {
            self.record_capabilities(task, capability_update.take())?;
            if self.jobs_enabled() || user_shell {
                self.record(&task.id, Some(turn), "turn.prompt_accepted", json!({}))?;
            }
            self.memory_left(task, engine)?;
            *accepted = true;
        }
        self.confirm_model_selection(task, engine)?;
        let steering = task.turn_control.steering();
        let mut followups = steering.open(self, &task.id, turn, engine.supports_steering());
        // What the user adds while a tool runs is not given to an engine that will not go on.
        let control = task.turn_control.clone();
        let system = task.system.as_ref().map(|system| system.binding.clone());
        let ending = || {
            control.turn_stopped().is_some()
                || system
                    .as_ref()
                    .is_some_and(|system| self.check_system_active(None, system).is_err())
        };
        let (mut executed, mut denied, mut messages) = (0, 0, Vec::new());
        let mut last = None;
        let mut tool_calls = 0;
        let max_tool_calls = task.spend.step_limit(self.config.max_tool_calls);
        // Budget limits the model was told of in this turn (`budget_note`).
        let mut budget_told = Vec::new();
        // Set when the budget is spent: the turn ends after its checkpoint.
        let mut stopped = None;
        let verify = task.reader.is_none()
            && task.runtime.verify
            && engine.supports_runtime()
            && !engine.uses_native_tools();
        let mut review = ReviewLoop::default();
        let mut explicit = (!engine.uses_native_tools() && self.explicit_messages_enabled())
            .then(ExplicitMessages::default);
        let structured = engine.output_schema().is_some();
        let mut structured_reply = None;
        let mut requested_final = false;
        let mut continued = 0;
        let mut continued_after_cut = 0;
        let mut restarted = 0;
        let mut refused_cells = Vec::new();
        let mut deltas = deltas::LiveDeltas::new(self, &task.id);
        while stopped.is_none() {
            // Stopped from outside: the result of the last tool is not given to the
            // engine, which would go on from it (an interrupted cell run again).
            if let Some(reason) = task.turn_control.turn_stopped() {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            self.check_task_system(task)?;
            let result = last.take();
            let handoff = if trace {
                result.as_ref().map(|result| match result {
                    ToolResult::Completed { id, output, images } => {
                        json!({"toolId":id,"output":output,"images":images.len()})
                    }
                    ToolResult::Denied { id, reason } => json!({"toolId":id,"denied":reason}),
                })
            } else {
                None
            };
            let step = engine
                .next_with_steering(result, &mut |send| {
                    self.check_task_system(task)
                        .map_err(|error| crate::engine::EngineError(error.to_string()))?;
                    followups.poll(send)
                })
                .map_err(HarnessError::from);
            // A step that ends the model's writing, an error included: what waited goes
            // before that step is handled. Metadata between two deltas keeps it waiting.
            deltas.before(&step);
            // The engine returned on the turn's stop (`StopProbe::check`), with the reason it
            // saw: whatever the step says and whatever stop is requested now, the turn ends
            // as when the stop is seen between two steps, below. A revocation found after it
            // waits, as it does behind a stop seen at the top of this loop.
            let seen_stop = stop_probe.take_seen();
            if seen_stop.is_none() {
                self.check_task_system(task)?;
            }
            // A deferred engine may accept the prompt, then fail in this same call.
            // Preserve that boundary before propagating the error.
            if !*accepted && engine.prompt_accepted() {
                self.record_capabilities(task, capability_update.take())?;
                if self.jobs_enabled() || user_shell {
                    self.record(&task.id, Some(turn), "turn.prompt_accepted", json!({}))?;
                }
                *accepted = true;
            }
            // Those of a conversation started over within the turn too.
            if engine.prompt_accepted() {
                self.memory_left(task, engine)?;
            }
            self.confirm_model_selection(task, engine)?;
            // A retry or a fallback can finish without ever having received
            // the follow-up sent to the failed request.
            if step.is_err() {
                followups.settle(false)?;
            }
            if let Some(reason) = seen_stop {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            if let Some(handoff) = handoff.filter(|_| step.is_ok()) {
                self.record(&task.id, Some(turn), "runtime.tool_result_handoff", handoff)?;
            }
            let step = match step {
                // Refused by the model and its fallback: the refusal follows what this session
                // read, so a new one on the same files and kernel takes the request again.
                Err(HarnessError::Engine(error)) if engine.refused_by_every_model() => {
                    if restarted >= MAX_RESTARTED_AFTER_REFUSAL {
                        return Err(error.into());
                    }
                    let prompt = format!("{RESTART_AFTER_REFUSAL}\n\n{consigne}");
                    let resumed = self
                        .turn_measured(task, turn, engine.name())
                        .and_then(|()| self.budget_left(task))
                        .and_then(|()| match task.turn_control.turn_stopped() {
                            Some(reason) => Err(HarnessError::Stopped(reason)),
                            None => Ok(()),
                        })
                        .and_then(|()| {
                            restarted += 1;
                            self.record(
                                &task.id,
                                Some(turn),
                                "runtime.turn_continued",
                                json!({
                                    "error": error.to_string(),
                                    "attempt": restarted,
                                    "max": MAX_RESTARTED_AFTER_REFUSAL,
                                    "cause": "model_refusal",
                                    "newSession": true,
                                }),
                            )?;
                            engine.reset_context()?;
                            let notes = self.memory_block(task, engine, true)?;
                            engine.continue_turn(&phases::before(notes, &prompt))?;
                            task.spend.start_turn();
                            Ok(())
                        });
                    stopped = resumed.err();
                    continue;
                }
                // Only the engine's own error is the session's to continue from, when the
                // engine flagged its last failure as continuable or the provider's refusal
                // as temporary.
                Err(HarnessError::Engine(error))
                    if engine.continuable_failure()
                        || engine.refusal().is_some_and(|refusal| refusal.transient()) =>
                {
                    // A temporary limit, an overloaded or failing server, a broken stream:
                    // waited out before the same session goes on, within the same bounded
                    // count of continuations, even when the engine also flagged it as
                    // continuable (Claude Code's overload).
                    let temporary = engine.refusal().filter(|refusal| refusal.transient());
                    let output_cut = engine.output_cut_before_answer();
                    let (attempt, max, prompt) = if output_cut {
                        (
                            &mut continued_after_cut,
                            MAX_CONTINUED_AFTER_CUT,
                            CONTINUE_TASK_AFTER_CUT,
                        )
                    } else {
                        (&mut continued, MAX_CONTINUED, CONTINUE_AFTER_FAILURE)
                    };
                    if *attempt >= max {
                        return Err(error.into());
                    }
                    let waited = match &temporary {
                        Some(refusal) => {
                            let wait = retry_wait(refusal, *attempt);
                            if let Err(stop) = wait_unless_stopped(task, wait) {
                                stopped = Some(stop);
                                break;
                            }
                            Some(wait)
                        }
                        None => None,
                    };
                    // Stopped meanwhile: no new request for a task the user ended.
                    if let Some(reason) = task.turn_control.turn_stopped() {
                        stopped = Some(HarnessError::Stopped(reason));
                        break;
                    }
                    // The failed request's measure is settled first. Every check passes before
                    // the event, so the journal never shows a continuation that was not sent.
                    let resumed = self
                        .turn_measured(task, turn, engine.name())
                        .and_then(|()| self.budget_left(task))
                        .and_then(|()| self.check_runtime_room(task, prompt))
                        .and_then(|()| match task.turn_control.turn_stopped() {
                            Some(reason) => Err(HarnessError::Stopped(reason)),
                            None => Ok(()),
                        })
                        .and_then(|()| {
                            *attempt += 1;
                            let mut continued = json!({
                                "error": error.to_string(),
                                "attempt": *attempt,
                                "max": max,
                                "cause": match &temporary {
                                    Some(refusal) => refusal.kind(),
                                    None if output_cut => "output_cut",
                                    None => "failure",
                                },
                            });
                            if let Some(waited) = waited {
                                continued["waitedMs"] =
                                    json!(u64::try_from(waited.as_millis()).unwrap_or(u64::MAX));
                            }
                            self.record(&task.id, Some(turn), "runtime.turn_continued", continued)?;
                            engine.continue_turn(prompt)?;
                            task.spend.start_turn();
                            Ok(())
                        });
                    stopped = resumed.err();
                    continue;
                }
                step => step?,
            };
            self.save_runtime(task, engine, false)?;
            // Partial text and usage can arrive during an answer that still fails.
            if matches!(
                step,
                EngineStep::Say { .. }
                    | EngineStep::Plan { .. }
                    | EngineStep::Question { .. }
                    | EngineStep::UseTool { .. }
                    | EngineStep::ToolPermission { .. }
                    | EngineStep::NativePermission { .. }
            ) {
                continued = 0;
            }
            // Asked while the engine was thinking: what it wants next is not run.
            let acts = matches!(
                step,
                EngineStep::UseTool { .. }
                    | EngineStep::ToolPermission { .. }
                    | EngineStep::NativePermission { .. }
                    | EngineStep::Plan {
                        tool_id: Some(_),
                        ..
                    }
            );
            if let Some(reason) = task.turn_control.turn_stopped().filter(|_| acts) {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            match step {
                EngineStep::Done => {
                    followups.settle(true)?;
                    if let Err(error) = self.turn_measured(task, turn, engine.name()) {
                        stopped = Some(error);
                        break;
                    }
                    if !refused_cells.is_empty() && !task.turn_control.interrupted() {
                        // Claude Code has finished its response to the refusal. Continue
                        // its session before finalizing this harness turn.
                        let guidance = std::mem::take(&mut refused_cells).join("\n");
                        structured_reply = None;
                        let retry = self.budget_left(task).and_then(|()| {
                            self.check_runtime_room(task, &guidance)?;
                            if let Some(reason) = task.turn_control.turn_stopped() {
                                return Err(HarnessError::Stopped(reason));
                            }
                            if task.turn_control.interrupted() {
                                return Ok(());
                            }
                            engine.continue_turn(&guidance)?;
                            task.spend.start_turn();
                            if let Some(explicit) = explicit.as_mut() {
                                explicit.final_message = None;
                                explicit.plan = None;
                            }
                            requested_final = false;
                            Ok(())
                        });
                        stopped = retry.err();
                        continue;
                    }
                    if let Some(explicit) = explicit.as_ref().filter(|_| !structured) {
                        if let Some(reason) = task.turn_control.turn_stopped() {
                            stopped = Some(HarnessError::Stopped(reason));
                            break;
                        }
                        if explicit.final_message.is_none() && explicit.plan.is_none() {
                            if requested_final {
                                stopped = Some(HarnessError::MissingFinalMessage);
                                break;
                            }
                            requested_final = true;
                            let retry = self.budget_left(task).and_then(|()| {
                                self.check_runtime_room(task, REQUEST_FINAL)?;
                                self.record(
                                    &task.id,
                                    Some(turn),
                                    "runtime.final_requested",
                                    json!({}),
                                )?;
                                engine.continue_turn(REQUEST_FINAL)?;
                                task.spend.start_turn();
                                Ok(())
                            });
                            stopped = retry.err();
                            continue;
                        }
                    }
                    if !verify {
                        break;
                    }
                    let answers = if structured {
                        structured_reply.as_slice()
                    } else {
                        explicit.as_ref().map_or(messages.as_slice(), |explicit| {
                            if explicit.final_message.is_some() {
                                explicit.final_message.as_slice()
                            } else {
                                explicit.plan.as_slice()
                            }
                        })
                    };
                    match self.review_cycle(task, engine, consigne, answers, &mut review) {
                        Ok(true) => {
                            structured_reply = None;
                            if let Some(explicit) = explicit.as_mut() {
                                explicit.final_message = None;
                                explicit.plan = None;
                            }
                        }
                        Ok(false) => break,
                        Err(error) => {
                            stopped = Some(error);
                            break;
                        }
                    }
                }
                EngineStep::Delta { kind, text } => {
                    if kind != DeltaKind::Text || explicit.is_none() {
                        deltas.push(kind, &text);
                    }
                }
                // Only the host can create a chat message in explicit mode.
                EngineStep::Event { kind, .. } if explicit.is_some() && kind == "message" => {}
                EngineStep::Event { kind, payload } => {
                    if kind == "claude.steering_undelivered" {
                        followups.settle(false)?;
                    }
                    meter.observe(&kind, &payload);
                    self.record(&task.id, Some(turn), &format!("engine.{kind}"), payload)?;
                }
                EngineStep::NativeTool {
                    kind,
                    payload,
                    tool,
                } => {
                    if !engine.uses_native_tools() {
                        return Err(crate::engine::EngineError(
                            "native tool event from a kernel engine".into(),
                        )
                        .into());
                    }
                    self.native_tool(task, turn, &kind, payload, &tool)?;
                }
                EngineStep::Usage(report) => {
                    stopped = self.engine_usage(task, turn, engine.name(), &report)?;
                }
                EngineStep::Say { text } if structured => structured_reply = Some(text),
                EngineStep::Say { .. } if explicit.is_some() => {}
                EngineStep::Say { text } => {
                    self.record(
                        &task.id,
                        Some(turn),
                        "engine.message",
                        json!({ "text": text, "candidate":verify, "cycle":review.cycle }),
                    )?;
                    messages.push(text);
                }
                EngineStep::Plan { text, tool_id } => {
                    if let Some(id) = &tool_id {
                        tool_calls += 1;
                        if tool_calls > max_tool_calls {
                            stopped = Some(HarnessError::StepLimit(
                                max_tool_calls,
                                LimitCheckpoint::Pending,
                            ));
                            continue;
                        }
                        if task.mode != crate::permissions::PermissionMode::Plan {
                            last = Some(ToolResult::Denied {
                                id: id.clone(),
                                reason: "propose_plan is available only in Plan mode.".into(),
                            });
                            continue;
                        }
                    }
                    let event =
                        self.record(&task.id, Some(turn), "engine.plan", json!({ "text": text }))?;
                    let text = event.payload["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    if let Some(explicit) = explicit.as_mut() {
                        explicit.progress.push(text.clone());
                        explicit.plan = Some(text);
                    } else {
                        messages.push(text);
                    }
                    last = tool_id.map(|id| ToolResult::Completed {
                        id,
                        output: json!({"status": "ok", "value": "The plan was shown to the user. End your turn now with at most one short sentence. Do not repeat or summarize the plan or its questions."}),
                        images: Vec::new(),
                    });
                }
                EngineStep::Question { id, questions } => {
                    tool_calls += 1;
                    if tool_calls > max_tool_calls {
                        stopped = Some(HarnessError::StepLimit(
                            max_tool_calls,
                            LimitCheckpoint::Pending,
                        ));
                        continue;
                    }
                    let mut request = QuestionRequest {
                        id: format!(
                            "question-{}",
                            self.next_card
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                                + 1
                        ),
                        task_id: task.id.clone(),
                        turn,
                        questions,
                    };
                    let question_ids: Vec<_> = request
                        .questions
                        .iter()
                        .map(|question| question.id.clone())
                        .collect();
                    // Keep the engine IDs for its result. If one would be masked,
                    // use indices in the journal and on the wire to avoid ambiguous IDs.
                    let secrets = self.secret_values(&task.id);
                    if question_ids.iter().any(|id| {
                        secrets.as_ref().map_or_else(
                            || orcharness_kernel_store::redact::redact(id) != *id,
                            |secrets| secrets.sanitize(id).text != *id,
                        )
                    }) {
                        for (index, question) in request.questions.iter_mut().enumerate() {
                            question.id = index.to_string();
                        }
                    }
                    let event = self.record(
                        &task.id,
                        Some(turn),
                        "question.asked",
                        serde_json::to_value(&request).expect("serializable question"),
                    )?;
                    let request: QuestionRequest = serde_json::from_value(event.payload)
                        .expect("journal redaction preserves question fields");
                    let cancelled = || {
                        task.turn_control.interrupted()
                            || task.turn_control.turn_stopped().is_some()
                    };
                    let answers = followups.during(engine.steering_line(), &ending, || {
                        self.approver.ask(&request, &cancelled)
                    })?;
                    if answers.is_empty() {
                        let reason = if cancelled() {
                            "The turn was stopped before the question was answered."
                        } else {
                            crate::questions::QUESTION_DISMISSED
                        };
                        self.record(
                            &task.id,
                            Some(turn),
                            "question.unanswered",
                            json!({
                                "questionId": request.id, "reason": reason
                            }),
                        )?;
                        last = Some(ToolResult::Denied {
                            id,
                            reason: reason.into(),
                        });
                        continue;
                    } else {
                        self.record(
                            &task.id,
                            Some(turn),
                            "question.answered",
                            json!({
                                "questionId": request.id, "answers": answers
                            }),
                        )?;
                    }
                    let answers: crate::questions::QuestionAnswers = request
                        .questions
                        .iter()
                        .zip(question_ids)
                        .filter_map(|(question, id)| {
                            answers.get(&question.id).map(|values| (id, values.clone()))
                        })
                        .collect();
                    last = Some(ToolResult::Completed {
                        id,
                        output: json!({ "answers": answers }),
                        images: Vec::new(),
                    });
                }
                EngineStep::NativePermission {
                    id,
                    name,
                    input,
                    exit,
                } => {
                    if !engine.uses_native_tools() {
                        return Err(crate::engine::EngineError(
                            "native permission from a kernel engine".into(),
                        )
                        .into());
                    }
                    tool_calls += 1;
                    if tool_calls > max_tool_calls {
                        // Returned, not `stopped`: the engine's own tools may still run, so the
                        // checkpoint waits until it confirms they stopped (`run_admitted_turn`).
                        return Err(HarnessError::StepLimit(
                            max_tool_calls,
                            LimitCheckpoint::Pending,
                        ));
                    }
                    let answer = followups.during(engine.steering_line(), &ending, || {
                        self.native_permission(task, id, name, input, exit, &mut denied)
                    })?;
                    last = Some(answer?);
                }
                EngineStep::ToolPermission { id, name, input } => {
                    if tool_calls >= max_tool_calls {
                        stopped = Some(HarnessError::StepLimit(
                            max_tool_calls,
                            LimitCheckpoint::Pending,
                        ));
                        continue;
                    }
                    let answer = followups.during(engine.steering_line(), &ending, || {
                        self.tool_permission(task, id, name, input, &mut denied)
                    })?;
                    match answer {
                        Ok(result) => {
                            // An approved call counts when it arrives as UseTool.
                            if matches!(result, ToolResult::Denied { .. }) {
                                tool_calls += 1;
                            }
                            last = Some(result);
                        }
                        Err(error) => stopped = Some(error),
                    }
                }
                EngineStep::ToolRefused { id, name, reason } => {
                    denied += 1;
                    tool_calls += 1;
                    self.record(
                        &task.id,
                        Some(turn),
                        "tool.denied",
                        json!({"toolId": id, "name": name, "reason": reason, "source": "engine"}),
                    )?;
                    refused_cells.push(format!(
                        "The code cell ({id}) was refused and did not run. If its work is still pending, \
                         redo it in smaller cells with one concern each. For edits, change a few files per cell \
                         or use orcharness.write_file once per file. Do not end the turn with the work undone \
                         unless a smaller step is refused too."
                    ));
                    if tool_calls > max_tool_calls {
                        stopped = Some(HarnessError::StepLimit(
                            max_tool_calls,
                            LimitCheckpoint::Pending,
                        ));
                    }
                }
                EngineStep::UseTool { id, name, input } => {
                    tool_calls += 1;
                    if tool_calls > max_tool_calls {
                        // Not run. The turn ends like any other stop, after the checkpoint of
                        // what the earlier calls wrote; the engine's stop drops this call.
                        stopped = Some(HarnessError::StepLimit(
                            max_tool_calls,
                            LimitCheckpoint::Pending,
                        ));
                        continue;
                    }
                    let mode = task.mode;
                    let ran = followups.during(engine.steering_line(), &ending, || {
                        self.turn_tool(task, id, name, input, explicit.as_mut(), Some(engine))
                    })?;
                    let (mut result, stop) = ran?;
                    if task.mode != mode {
                        engine.set_mode(task.mode)?;
                    }
                    // Only a result that can carry the note decides it: a budget limit not
                    // told now is told with the next one. The elapsed time (or the meter) comes
                    // first, then the budget, the calls left last, under the one `turnLimit` header.
                    if let ToolResult::Completed { output, .. } = &mut result {
                        if let Some(output) = output.as_object_mut() {
                            let notes: Vec<String> = [
                                meter.note(&task.spend),
                                budget_note(&task.spend, &mut budget_told, explicit.is_some()),
                                tool_calls_note(tool_calls, max_tool_calls, explicit.is_some()),
                            ]
                            .into_iter()
                            .flatten()
                            .collect();
                            if !notes.is_empty() {
                                output.insert("turnLimit".into(), json!(notes.join("\n")));
                            }
                        }
                    }
                    stopped = stop.or(stopped);
                    match &result {
                        ToolResult::Denied { id, reason } => {
                            denied += 1;
                            // What the engine is told, including refusals
                            // that do not come from the policy.
                            self.record(
                                &task.id,
                                Some(turn),
                                "tool.denied",
                                json!({ "toolId": id, "reason": reason }),
                            )?;
                        }
                        ToolResult::Completed { id, output, .. } => {
                            executed += 1;
                            if task.runtime.context {
                                let event = self.record(
                                    &task.id,
                                    Some(turn),
                                    "tool.result",
                                    json!({"toolId":id,"output":output}),
                                )?;
                                if editable
                                    && output["stdout"]
                                        .as_str()
                                        .is_some_and(|text| !text.is_empty())
                                {
                                    self.refresh_runtime_output_view(
                                        task,
                                        engine,
                                        Some(event.seq),
                                    )?;
                                }
                            }
                        }
                    }
                    last = Some(result);
                }
            }
        }
        deltas.flush();
        let final_message = explicit.and_then(|explicit| {
            messages = explicit.progress;
            explicit.final_message
        });
        let final_message = if let Some(schema) = engine.output_schema() {
            if stopped.is_some() {
                None
            } else {
                let checked = structured_reply
                    .as_deref()
                    .ok_or_else(|| {
                        crate::engine::EngineError("Missing structured final response".into())
                    })
                    .and_then(|text| {
                        let reply = schema.validate(text)?.to_string();
                        // Check decoded strings as well as the raw text: JSON escapes must not
                        // let a secret reach the client, or change the value it parses.
                        let secrets = self.secret_values(&task.id);
                        let changed = |text: &str| {
                            secrets.as_ref().map_or_else(
                                || orcharness_kernel_store::redact::redact(text) != text,
                                |values| values.sanitize(text).text != text,
                            )
                        };
                        if changed(text) || changed(&reply) {
                            return Err(crate::engine::EngineError(
                                "Structured final response contains masked data".into(),
                            ));
                        }
                        Ok(reply)
                    });
                match checked {
                    Ok(reply) => Some(reply),
                    Err(error) => {
                        stopped = Some(error.into());
                        None
                    }
                }
            }
        } else {
            final_message
        };
        let mut summary = self.finish_runtime_turn(
            task,
            engine,
            (executed, denied, messages),
            stopped,
            review.status,
        )?;
        if let Some(text) = final_message {
            let event = self.record(
                &task.id,
                Some(turn),
                "engine.message",
                json!({
                    "text": text, "final": true,
                    "source": if structured { "outputSchema" } else { "orcharness.say" },
                }),
            )?;
            if let Some(text) = event.payload["text"].as_str() {
                summary.messages.push(text.to_owned());
            }
        }
        Ok(summary)
    }
}

/// Sleeps `wait`, ending early with the stop when the task is stopped meanwhile.
fn wait_unless_stopped(task: &Task, wait: std::time::Duration) -> Result<(), HarnessError> {
    let until = std::time::Instant::now() + wait;
    loop {
        if let Some(reason) = task.turn_control.turn_stopped() {
            return Err(HarnessError::Stopped(reason));
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(std::time::Duration::from_millis(100)));
    }
}

/// The turn is over: what its connections were allowed for it closes.
fn end_turn(task: &Task) {
    if let Some(proxy) = &task.proxy {
        proxy.end_turn();
    }
}

#[cfg(test)]
mod tests {
    use super::{budget_note, tool_calls_note, Limit, Spend, TOOL_CALLS_WARNING};
    use crate::harness::Budget;
    use crate::usage::TokenUsage;

    fn spent(budget: Budget, model: Option<&str>, input: u64, output: u64) -> Spend {
        let mut spend = Spend::new(budget);
        spend.add(&[TokenUsage {
            model: model.map(str::to_owned),
            input,
            output,
            ..TokenUsage::default()
        }]);
        spend
    }

    fn tokens(n: u64) -> Budget {
        Budget {
            tokens: Some(n),
            usd: None,
        }
    }

    #[test]
    fn the_budget_note_comes_at_eighty_percent_once_per_limit_and_turn() {
        // Below the share: nothing, and nothing marked as told.
        let mut told = Vec::new();
        assert_eq!(
            budget_note(&spent(tokens(1000), None, 799, 0), &mut told, false),
            None
        );
        assert!(told.is_empty());
        // At the share: told once, with the numbers reported and no amount left.
        let spend = spent(tokens(1000), None, 850, 0);
        let note = budget_note(&spend, &mut told, false).unwrap();
        assert!(note.starts_with("[orcharness] By the usage the engine reported so far, this task has used 850 tokens of its budget of 1000 tokens (85 %)."), "{note}");
        assert!(note.contains("the real figure may already be higher"));
        assert!(note.contains("the turn is stopped after its checkpoint"));
        assert!(note.contains("then give your final answer."));
        assert!(note.contains("The user can then raise the budget and continue the task."));
        assert!(!note.contains("left"), "{note}");
        assert_eq!(told, [Limit::Tokens]);
        // Not repeated in the same turn, even as more is used.
        let more = spent(tokens(1000), None, 990, 0);
        assert_eq!(budget_note(&more, &mut told, false), None);
        // A new turn starts with nothing told: the same limit is told again, once.
        let mut next_turn = Vec::new();
        assert!(budget_note(&more, &mut next_turn, false)
            .unwrap()
            .contains("990 tokens of its budget of 1000 tokens (99 %)"));
    }

    #[test]
    fn the_budget_note_names_dollars_and_both_limits() {
        // 1 M output tokens of Opus 5.5: 20 $.
        let usd = Budget {
            tokens: None,
            usd: Some(24.0),
        };
        let note = budget_note(
            &spent(usd, Some("claude-opus-5-5"), 0, 1_000_000),
            &mut Vec::new(),
            false,
        )
        .unwrap();
        assert!(
            note.contains("$20.00 of its budget of $24.00 in API-equivalent cost (83 %)."),
            "{note}"
        );
        assert!(!note.contains("tokens of its budget"));
        // Both limits crossed at once: one note naming both.
        let both = Budget {
            tokens: Some(1_200_000),
            usd: Some(24.0),
        };
        let mut told = Vec::new();
        let spend = spent(both.clone(), Some("claude-opus-5-5"), 0, 1_000_000);
        let note = budget_note(&spend, &mut told, false).unwrap();
        assert!(
            note.contains("1000000 tokens of its budget of 1200000 tokens (83 %) and $20.00 of its budget of $24.00"),
            "{note}"
        );
        assert_eq!(told, [Limit::Tokens, Limit::Usd]);
        // One told, the other crossed later: only the new one.
        let mut told = vec![Limit::Tokens];
        let note = budget_note(&spend, &mut told, false).unwrap();
        assert!(!note.contains("tokens of its budget"), "{note}");
        assert!(note.contains("$20.00 of its budget of $24.00"));
        // A small amount keeps two significant digits (2 output tokens of Opus 5.5 against
        // a limit of $0.00005): four decimals would read "$0.0000 of its budget of $0.0001".
        let small = Budget {
            tokens: None,
            usd: Some(0.00005),
        };
        let note = budget_note(
            &spent(small, Some("claude-opus-5-5"), 0, 2),
            &mut Vec::new(),
            false,
        )
        .unwrap();
        assert!(
            note.contains("$0.000040 of its budget of $0.000050 in API-equivalent cost (80 %)."),
            "{note}"
        );
        // A dollar budget that does not apply (a model without a price) is not told.
        let unpriced = spent(
            Budget {
                tokens: None,
                usd: Some(0.0001),
            },
            Some("local"),
            10,
            0,
        );
        assert_eq!(budget_note(&unpriced, &mut Vec::new(), false), None);
    }

    #[test]
    fn the_budget_note_asks_for_the_explicit_answer_and_reads_with_the_calls_note() {
        let spend = spent(tokens(1000), None, 900, 0);
        let note = budget_note(&spend, &mut Vec::new(), true).unwrap();
        assert!(
            note.contains("then give your final answer with `orcharness.say(text, final=True)`."),
            "{note}"
        );
        // Joined as the turn loop joins them: the budget first, the calls left last,
        // each a whole `[orcharness]` paragraph of its own.
        let calls = tool_calls_note(63, 64, true).unwrap();
        let joined = [note.clone(), calls.clone()].join("\n");
        assert_eq!(joined.matches("[orcharness]").count(), 2);
        assert!(joined.starts_with(&note) && joined.ends_with(&calls));
    }

    #[test]
    fn only_the_last_calls_of_a_turn_carry_the_note() {
        let noted: Vec<usize> = (1..=64)
            .filter(|call| tool_calls_note(*call, 64, false).is_some())
            .collect();
        assert_eq!(
            noted,
            (64 - TOOL_CALLS_WARNING + 1..=64).collect::<Vec<_>>()
        );
        assert!(tool_calls_note(60, 64, false)
            .unwrap()
            .contains("4 tool calls left in this turn (limit 64 per turn)"));
        assert!(tool_calls_note(64, 64, false)
            .unwrap()
            .contains("That was the last tool call"));
        // In explicit mode the final answer is a call of its own.
        assert!(tool_calls_note(63, 64, true)
            .unwrap()
            .contains("Use it to give your final answer with `orcharness.say(text, final=True)`"));
        assert!(tool_calls_note(64, 64, true)
            .unwrap()
            .contains("Even `orcharness.say` is a tool call"));
        // A limit below the threshold: every call says it; none past the limit.
        assert!(tool_calls_note(1, 2, false)
            .unwrap()
            .contains("1 tool call left"));
        assert!(tool_calls_note(3, 2, false).is_none());
    }
}
