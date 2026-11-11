//! Beginning, native permission boundary and durable finalization of a turn.
use super::{CompletionStatus, Harness, HarnessError, Task, TurnSummary};
use crate::engine::{Engine, ToolResult};
use crate::permissions::{Decision, PermissionRequest, RequestKind};
use serde_json::{json, Value};
impl Harness {
    pub(super) fn start_runtime_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
    ) -> Result<(), HarnessError> {
        // For the model only: the journal keeps the note with the event that made it.
        let noted = (!engine.uses_native_tools())
            .then_some(task.note.as_ref())
            .flatten()
            .map(|note| format!("Operator note: {note}\n\n{consigne}"));
        if (task.runtime.context || task.runtime.verify) && !engine.supports_runtime() {
            return Err(crate::engine::EngineError("ce moteur ne prend pas en charge la boucle expérimentale ; Claude nécessite Agent SDK".into()).into());
        }
        engine.set_mode(task.mode)?;
        let restored = self.prepare_runtime(task, engine)?;
        let context = if restored.is_some() {
            restored
        } else {
            self.compact_runtime(task, engine)?
        };
        let prompt = noted.as_deref().unwrap_or(consigne);
        let prompt = context.map_or_else(
            || prompt.to_owned(),
            |context| format!("{context}\n\nCurrent user request:\n{prompt}"),
        );
        self.check_runtime_room(task, &prompt)?;
        engine.reserve_runtime_session()?;
        self.save_runtime(task, engine, false)?;
        engine.start_turn(&prompt)?;
        task.note = None;
        task.spend.start_turn();
        Ok(())
    }
    pub(super) fn native_permission(
        &self,
        task: &Task,
        id: String,
        name: String,
        input: Value,
        denied: &mut usize,
    ) -> Result<ToolResult, HarnessError> {
        let decision = self.authorize(
            &task.id,
            task.turn,
            task.mode,
            task.taint.sources(),
            PermissionRequest {
                kind: RequestKind::Tool,
                name,
                input,
            },
        )?;
        Ok(match decision {
            Decision::Allow => ToolResult::Completed {
                id,
                output: json!({"allowed":true}),
                images: Vec::new(),
            },
            Decision::Deny { reason } => {
                *denied += 1;
                ToolResult::Denied { id, reason }
            }
        })
    }
    pub(super) fn finish_runtime_turn(
        &self,
        task: &mut Task,
        engine: &mut dyn Engine,
        stats: (usize, usize, Vec<String>),
        stopped: Option<HarnessError>,
        completion: Option<CompletionStatus>,
    ) -> Result<TurnSummary, HarnessError> {
        let (executed, denied, messages) = stats;
        if let Some(error) = &stopped {
            engine.abandon_turn(&error.to_string());
        }
        let turn = task.turn;
        self.turn_measured(task, turn, engine.name())?;
        let checkpoint = task
            .worktree
            .checkpoint(&format!("escape {} · tour {turn}", task.id), &task.scratch)?;
        self.record(
            &task.id,
            Some(turn),
            "checkpoint.created",
            serde_json::to_value(&checkpoint).unwrap_or(Value::Null),
        )?;
        if let Some(error) = stopped {
            return Err(error);
        }
        self.save_runtime(task, engine, true)?;
        Ok(TurnSummary {
            task_id: task.id.clone(),
            turn,
            executed,
            denied,
            messages,
            checkpoint,
            completion,
        })
    }
}
