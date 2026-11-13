//! One turn: budget and place → consigne → engine → tool requests → decisions →
//! cells → checkpoint. A refusal goes back to the engine and nothing runs; a budget
//! spent stops the turn after its checkpoint.
use super::{Harness, HarnessError, Task};
mod completion;
mod native;
mod phases;
mod tools;
use super::CompletionStatus;
use crate::engine::{Engine, EngineStep, ToolResult};
use completion::ReviewLoop;
use escape_git::Checkpoint;
use serde::Serialize;
use serde_json::{json, Value};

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
        // Before the message it applies to, like a change of mode.
        self.refresh_rules(task, engine.takes_rules())?;
        self.refresh_skills(task, engine.takes_rules())?;
        self.refresh_agents(task, engine.takes_rules())?;
        // The kernel may have written a secret file since: found before the turn's first cell.
        self.refresh_secrets(task, super::secrets::Look::Walk)?;
        task.turn += 1;
        let turn = task.turn;
        // An interruption of an earlier turn does not count for this one.
        task.turn_control.reset();
        let mut started = json!({ "consigne": consigne, "engine": engine.name() });
        // Their names only, never a value (DEV-ESC-97).
        let withheld = engine.withheld_env();
        if !withheld.is_empty() {
            started["engineEnvWithheld"] = json!(withheld);
        }
        self.record(&task.id, Some(turn), "turn.started", started)?;
        // A turn waits for a place of its engine; it holds it to its end.
        let ran = self.budget_left(task).and_then(|()| {
            let _place = self.take_place(task, turn, engine.id())?;
            self.drive(task, turn, consigne, engine)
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
                Ok(summary)
            }
            Err(error) => {
                if engine.uses_native_tools() {
                    engine.abandon_turn(&error.to_string());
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
                let _ = self.record(&task.id, Some(turn), "turn.failed", failed);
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
    ) -> Result<TurnSummary, HarnessError> {
        // Stopped before it began (a worker stopped right after its spawn): the engine
        // is not even given the message.
        if let Some(reason) = task.turn_control.stopped() {
            return Err(HarnessError::Stopped(reason));
        }
        self.start_runtime_turn(task, consigne, engine)?;
        let (mut executed, mut denied, mut messages) = (0, 0, Vec::new());
        let mut last = None;
        let mut tool_calls = 0;
        // Set when the budget is spent: the turn ends after its checkpoint.
        let mut stopped = None;
        let verify =
            task.runtime.verify && engine.supports_runtime() && !engine.uses_native_tools();
        let mut review = ReviewLoop::default();
        while stopped.is_none() {
            // Stopped from outside: the result of the last tool is not given to the
            // engine, which would go on from it (an interrupted cell run again).
            if let Some(reason) = task.turn_control.stopped() {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            let step = engine.next(last.take())?;
            self.save_runtime(task, engine, false)?;
            // Asked while the engine was thinking: what it wants next is not run.
            let acts = matches!(
                step,
                EngineStep::UseTool { .. } | EngineStep::NativePermission { .. }
            );
            if let Some(reason) = task.turn_control.stopped().filter(|_| acts) {
                stopped = Some(HarnessError::Stopped(reason));
                break;
            }
            match step {
                EngineStep::Done => {
                    if !verify {
                        break;
                    }
                    match self.review_cycle(task, engine, consigne, &messages, &mut review) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => {
                            stopped = Some(error);
                            break;
                        }
                    }
                }
                EngineStep::Delta { kind, text } => self.sink.delta(&task.id, kind, &text),
                EngineStep::Event { kind, payload } => {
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
                EngineStep::UseTool { id, name, input } => {
                    tool_calls += 1;
                    if tool_calls > self.config.max_tool_calls {
                        return Err(HarnessError::StepLimit(self.config.max_tool_calls));
                    }
                    let (result, stop) = self.turn_tool(task, turn, id, name, input)?;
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
        self.finish_runtime_turn(
            task,
            engine,
            (executed, denied, messages),
            stopped,
            review.status,
        )
    }
}
