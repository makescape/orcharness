//! One turn: budget and place → consigne → engine → tool requests → decisions →
//! cells → checkpoint. A refusal goes back to the engine and nothing runs; a budget
//! spent stops the turn after its checkpoint.
use super::{Harness, HarnessError, Task};
mod completion;
mod native;
mod phases;
mod tools;
use super::messages::{
    continue_after_cut_reasoning, ExplicitMessages, CONTINUE_AFTER_FAILURE,
    CONTINUE_TASK_AFTER_CUT, REQUEST_FINAL, SELF_CHECK,
};
use super::runtime::{context_measurement, prompt_room};
use super::CompletionStatus;
use crate::engine::{DeltaKind, Engine, EngineStep, ToolResult};
use completion::ReviewLoop;
use escape_git::Checkpoint;
use serde::Serialize;
use serde_json::{json, Value};

/// Continuation turns after engine errors the session survives, per turn: past this, the
/// error ends the turn as any other (an API that stays overloaded, a model that keeps
/// writing past its output limit). Each continuation opens a full engine turn timeout. Four:
/// one Terminal-Bench turn met five stalled API streams (freight-dispatch-shift, 22/11/2026).
pub(super) const MAX_CONTINUED: u32 = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSummary {
    pub task_id: String,
    pub turn: u32,
    pub executed: usize,
    pub denied: usize,
    pub messages: Vec<String>,
    pub checkpoint: Checkpoint,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion: Option<CompletionStatus>,
}

impl Harness {
    pub fn run_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
    ) -> Result<TurnSummary, HarnessError> {
        self.run_admitted_turn(task, consigne, engine, None)
    }

    /// Like `run_turn`, with the durable host admission consumed by this attempt.
    pub fn run_admitted_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        admission_id: Option<&str>,
    ) -> Result<TurnSummary, HarnessError> {
        super::assembly_recovery::ensure_resolved(&self.journal.task_events(&task.id)?)?;
        if task.worker_project.is_some() {
            self.set_mode(task, task.mode())?;
        }
        if task.system.is_some() {
            if engine.uses_native_tools() || escape_sandbox::host_reason().is_some() {
                return Err(HarnessError::System("Ce moteur ou cette machine ne peut pas appliquer les restrictions du système d’orchestration".into()));
            }
            self.set_mode(task, task.mode())?;
            self.settle_trust(task)?;
            self.refresh_mcp(task)?;
        }
        // Before the message it applies to, like a change of mode.
        self.refresh_rules(task, engine.takes_rules())?;
        self.refresh_skills(task, engine.takes_rules())?;
        self.refresh_agents(task, engine.takes_rules())?;
        // The kernel may have written a secret file since: found before the turn's first cell.
        self.refresh_secrets(task, super::secrets::Look::Walk)?;
        self.collect_rlm_jobs(task)?;
        task.turn += 1;
        let turn = task.turn;
        // An interruption of an earlier turn does not count for this one.
        task.turn_control.reset();
        task.agents_stop
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let (mut prompt, mail) = self.deliver_mail(task, consigne)?;
        let (jobs, job_note) = if engine.uses_native_tools() {
            (Vec::new(), String::new())
        } else {
            self.rlm_job_prompt(&task.id)?
        };
        if !job_note.is_empty() {
            prompt = format!("{job_note}\n{prompt}");
        }
        let mut started = json!({ "consigne": consigne, "engine": engine.name() });
        if let Some(goal) = task.goal_turn.take() {
            started["goal"] = goal;
        }
        if !jobs.is_empty() {
            started["rlmJobs"] = json!(jobs);
        }
        if !mail.is_empty() {
            started["mail"] = json!(mail);
        }
        if let Some(id) = admission_id {
            started["admissionId"] = json!(id);
        }
        // Their names only, never a value (DEV-ESC-97).
        let withheld = engine.withheld_env();
        if !withheld.is_empty() {
            started["engineEnvWithheld"] = json!(withheld);
        }
        self.record(&task.id, Some(turn), "turn.started", started)?;
        // A turn waits for a place of its engine; it holds it to its end.
        let mut accepted = false;
        let ran = self.budget_left(task).and_then(|()| {
            let _place = self.take_place(task, turn, engine.id())?;
            self.pool_left(task.coordinator().unwrap_or(&task.id))?;
            // Admission may have waited while the coordinator narrowed its mode.
            if !mail.is_empty() {
                self.enforce_mail_ceiling(task)?;
            }
            if task.system.is_some() || task.worker_project.is_some() {
                self.set_mode(task, task.mode())?;
            }
            self.drive(task, turn, &prompt, engine, &mut accepted)
        });
        match ran {
            Ok(summary) => {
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
                self.finish_rlm_state(task, &summary.checkpoint.commit)?;
                self.finish_mail_turn(task, &mail)?;
                Ok(summary)
            }
            Err(error) => {
                self.discard_staged_rlm_state(task);
                if accepted {
                    self.settle_stopped_usage(task, engine, &error.to_string(), "main")?;
                }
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
                            }
                            Err(checkpoint_error) => {
                                let _ = self.record(
                                    &task.id,
                                    Some(turn),
                                    "checkpoint.failed",
                                    json!({"error":checkpoint_error.to_string()}),
                                );
                            }
                        }
                    } else {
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
                // Best effort: the journal itself may be the failing part.
                if self
                    .record(&task.id, Some(turn), "turn.failed", failed)
                    .is_ok()
                {
                    self.finish_mail_turn(task, if accepted { &mail } else { &[] })?;
                }
                Err(error)
            }
        }
    }

    fn drive(
        &self,
        task: &mut Task,
        turn: u32,
        consigne: &str,
        engine: &mut dyn Engine,
        accepted: &mut bool,
    ) -> Result<TurnSummary, HarnessError> {
        // Stopped before it began (a worker stopped right after its spawn): the engine
        // is not even given the message.
        if let Some(reason) = task.turn_control.stopped() {
            return Err(HarnessError::Stopped(reason));
        }
        self.check_task_system(task)?;
        self.start_runtime_turn(task, consigne, engine)?;
        if engine.prompt_accepted() {
            if self.mail_enabled()
                || self.wake_enabled()
                || self.pool_enabled()
                || self.plan_auto_advance_enabled()
                || self.rlm_enabled()
                || self.jobs_enabled()
            {
                self.record(&task.id, Some(turn), "turn.prompt_accepted", json!({}))?;
            }
            *accepted = true;
        }
        let (mut executed, mut denied, mut messages) = (0, 0, Vec::new());
        let mut last = None;
        let mut tool_calls = 0;
        // Set when the budget is spent: the turn ends after its checkpoint.
        let mut stopped = None;
        let verify =
            task.runtime.verify && engine.supports_runtime() && !engine.uses_native_tools();
        let mut review = ReviewLoop::default();
        let mut explicit = (!engine.uses_native_tools() && self.explicit_messages_enabled())
            .then(ExplicitMessages::default);
        let mut requested_final = false;
        let mut continued = 0;
        let mut context_measure = None;
        // Once per turn, and only for a turn that acted: a chat answer has nothing to check.
        // A goal's continuation already asks the same audit.
        let mut self_check = !engine.uses_native_tools()
            && self.config.flags.on(crate::flags::Flag::RuntimeSelfCheck)
            && !self.goal_active(&task.id)?;
        while stopped.is_none() {
            // Stopped from outside: the result of the last tool is not given to the
            // engine, which would go on from it (an interrupted cell run again).
            if let Some(reason) = task.turn_control.stopped() {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            self.check_task_system(task)?;
            let step =
                self.next_budgeted(task.coordinator().unwrap_or(&task.id), engine, last.take());
            self.check_task_system(task)?;
            // A deferred engine may accept the prompt, then fail in this same call.
            // Preserve that boundary before propagating the error.
            if !*accepted && engine.prompt_accepted() {
                if self.mail_enabled()
                    || self.wake_enabled()
                    || self.pool_enabled()
                    || self.plan_auto_advance_enabled()
                    || self.rlm_enabled()
                    || self.jobs_enabled()
                {
                    self.record(&task.id, Some(turn), "turn.prompt_accepted", json!({}))?;
                }
                *accepted = true;
            }
            let step = match step {
                // Only the engine's own error: a pool or journal error is never the session's to
                // continue from, even when the engine flagged its last failure as continuable.
                Err(HarnessError::Engine(error))
                    if engine.continuable_failure() && continued < MAX_CONTINUED =>
                {
                    // Stopped meanwhile: no new request for a task the user ended.
                    if let Some(reason) = task.turn_control.stopped() {
                        stopped = Some(HarnessError::Stopped(reason));
                        break;
                    }
                    // The failed request's measure is settled first: a shared budget admits the
                    // next request only on a complete measure. Every check passes before the
                    // event, so the journal never shows a continuation that was not sent.
                    // A reasoning cut at the output limit goes back to the model: without it, the
                    // model reasons the same ground again and can hit the limit again.
                    let reasoning = engine.cut_reasoning();
                    let measurement = context_measure.take();
                    let handback = reasoning.as_deref().and_then(|text| {
                        continue_after_cut_reasoning(
                            text,
                            measurement.map(prompt_room),
                            CONTINUE_TASK_AFTER_CUT,
                        )
                    });
                    let (prompt, reasoning_chars) = handback
                        .as_ref()
                        .map_or((CONTINUE_AFTER_FAILURE, None), |(prompt, chars)| {
                            (prompt.as_str(), Some(chars))
                        });
                    let resumed = self
                        .turn_measured(task, turn, engine.name())
                        .and_then(|()| self.budget_left(task))
                        .and_then(|()| {
                            if reasoning.is_some() {
                                self.check_measured_room(task, prompt, measurement)
                            } else {
                                self.check_runtime_room(task, prompt)
                            }
                        })
                        .and_then(|()| match task.turn_control.stopped() {
                            Some(reason) => Err(HarnessError::Stopped(reason)),
                            None => Ok(()),
                        })
                        .and_then(|()| {
                            continued += 1;
                            self.record(
                                &task.id,
                                Some(turn),
                                "runtime.turn_continued",
                                json!({
                                    "error": error.to_string(),
                                    "attempt": continued,
                                    "max": MAX_CONTINUED,
                                    "reasoningChars": reasoning_chars,
                                }),
                            )?;
                            engine.start_turn(prompt)?;
                            task.spend.start_turn();
                            Ok(())
                        });
                    stopped = resumed.err();
                    continue;
                }
                step => step?,
            };
            self.save_runtime(task, engine, false)?;
            // Asked while the engine was thinking: what it wants next is not run.
            let acts = matches!(
                step,
                EngineStep::UseTool { .. }
                    | EngineStep::ToolPermission { .. }
                    | EngineStep::NativePermission { .. }
            );
            if let Some(reason) = task.turn_control.stopped().filter(|_| acts) {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            match step {
                EngineStep::Done => {
                    context_measure = None;
                    self.turn_measured(task, turn, engine.name())?;
                    if let Some(explicit) = explicit.as_ref() {
                        if let Some(reason) = task.turn_control.stopped() {
                            stopped = Some(HarnessError::Stopped(reason));
                            break;
                        }
                        if explicit.final_message.is_none() {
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
                                engine.start_turn(REQUEST_FINAL)?;
                                task.spend.start_turn();
                                Ok(())
                            });
                            stopped = retry.err();
                            continue;
                        }
                    }
                    if self_check && executed > 0 {
                        self_check = false;
                        let audit = self.budget_left(task).and_then(|()| {
                            self.check_runtime_room(task, SELF_CHECK)?;
                            self.record(
                                &task.id,
                                Some(turn),
                                "runtime.self_check",
                                json!({"executed": executed}),
                            )?;
                            engine.start_turn(SELF_CHECK)?;
                            task.spend.start_turn();
                            Ok(())
                        });
                        // The answer given before the audit is not the turn's final one.
                        if let Some(explicit) = explicit.as_mut() {
                            explicit.final_message = None;
                        }
                        stopped = audit.err();
                        continue;
                    }
                    if !verify {
                        break;
                    }
                    let answers = explicit.as_ref().map_or(messages.as_slice(), |explicit| {
                        explicit.final_message.as_slice()
                    });
                    match self.review_cycle(task, engine, consigne, answers, &mut review) {
                        Ok(true) => {
                            if let Some(explicit) = explicit.as_mut() {
                                explicit.final_message = None;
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
                    if explicit.is_none() || kind != DeltaKind::Text {
                        self.sink.delta(&task.id, kind, &text);
                    }
                }
                // Only the host can create a chat message in explicit mode.
                EngineStep::Event { kind, .. } if explicit.is_some() && kind == "message" => {}
                EngineStep::Event { kind, payload } => {
                    if let Some(measurement) = context_measurement(&kind, &payload) {
                        context_measure = Some(measurement);
                    }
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
                    stopped = self.engine_usage(task, turn, &report)?;
                }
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
                    if tool_calls > self.config.max_tool_calls {
                        return Err(HarnessError::StepLimit(self.config.max_tool_calls));
                    }
                    last =
                        Some(self.native_permission(task, id, name, input, exit, &mut denied)?);
                }
                EngineStep::ToolPermission { id, name, input } => {
                    if tool_calls >= self.config.max_tool_calls {
                        stopped = Some(HarnessError::StepLimit(self.config.max_tool_calls));
                        continue;
                    }
                    match self.tool_permission(task, id, name, input, &mut denied) {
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
                EngineStep::UseTool { id, name, input } => {
                    tool_calls += 1;
                    if tool_calls > self.config.max_tool_calls {
                        return Err(HarnessError::StepLimit(self.config.max_tool_calls));
                    }
                    let mode = task.mode;
                    let (result, stop) =
                        self.turn_tool(task, id, name, input, explicit.as_mut())?;
                    if task.mode != mode {
                        engine.set_mode(task.mode)?;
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
                                self.record(
                                    &task.id,
                                    Some(turn),
                                    "tool.result",
                                    json!({"toolId":id,"output":output}),
                                )?;
                            }
                        }
                    }
                    last = Some(result);
                }
            }
        }
        let final_message = explicit.and_then(|explicit| {
            messages = explicit.progress;
            explicit.final_message
        });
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
                json!({"text": text, "source": "escape.say", "final": true}),
            )?;
            if let Some(text) = event.payload["text"].as_str() {
                summary.messages.push(text.to_owned());
            }
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_handback_fits_the_whole_prompt_and_keeps_complete_suffix_characters() {
        let text = "ab🌍é";
        let (full, _) =
            continue_after_cut_reasoning(text, Some(1000), CONTINUE_TASK_AFTER_CUT).unwrap();
        let wrapper = full.len() - text.len();
        let (prompt, characters) =
            continue_after_cut_reasoning(text, Some(wrapper + 5), CONTINUE_TASK_AFTER_CUT).unwrap();
        assert!(prompt.contains("<previous_reasoning>\né\n</previous_reasoning>"));
        assert_eq!(characters, 1);
        assert_eq!(prompt.len(), wrapper + 2);
        assert!(
            continue_after_cut_reasoning(text, Some(wrapper + 1), CONTINUE_TASK_AFTER_CUT)
                .is_none()
        );
        assert!(continue_after_cut_reasoning(text, None, CONTINUE_TASK_AFTER_CUT).is_none());
    }
}
