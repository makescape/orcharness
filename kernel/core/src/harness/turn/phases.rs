//! Beginning, native permission boundary and durable finalization of a turn.
use super::{CompletionStatus, Harness, HarnessError, Task, TurnOrigin, TurnSummary};
use crate::engine::{Engine, EngineError, StopProbe, ToolResult};
use crate::harness::task::ModelSelection;
use crate::permissions::{Decision, PermissionRequest, RequestKind};
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};

/// `prompt` with the block of notes before it.
pub(super) fn before(notes: Option<String>, prompt: &str) -> String {
    match notes {
        Some(notes) => format!("{notes}\n\n{prompt}"),
        None => prompt.to_owned(),
    }
}

fn model_start_error(engine: &dyn Engine, cause: EngineError) -> HarnessError {
    if engine.model_refused() {
        HarnessError::ModelRefused {
            engine: engine.name().to_owned(),
            cause,
        }
    } else {
        cause.into()
    }
}

impl Harness {
    pub(super) fn confirm_model_selection(
        &self,
        task: &mut Task,
        engine: &dyn Engine,
    ) -> Result<(), HarnessError> {
        let ModelSelection::AwaitingConfirmation(requested) = &task.model_selection else {
            return Ok(());
        };
        let Some(choice) = engine.confirmed_model_for_turn() else {
            return Ok(());
        };
        self.record(
            &task.id,
            None,
            "task.model_selected",
            choice.confirmed_selection(engine.id(), requested.as_ref()),
        )?;
        task.model = choice;
        task.model_selection = ModelSelection::Confirmed;
        Ok(())
    }

    pub(super) fn start_runtime_turn(
        &self,
        task: &mut Task,
        consigne: &str,
        engine: &mut dyn Engine,
        origin: TurnOrigin<'_>,
        stop: &StopProbe,
        capability_note: Option<&str>,
    ) -> Result<(), HarnessError> {
        // For the model only: the journal keeps the note with the event that made it.
        let taken_back = match self.rooted().contains(&task.id) {
            true => self.restored_roots_note(&task.id)?,
            false => None,
        };
        let notes: Vec<_> = task
            .note
            .as_deref()
            .into_iter()
            .chain(taken_back.as_deref())
            .chain(capability_note)
            .filter(|_| !engine.uses_native_tools())
            .collect();
        let noted = (!notes.is_empty())
            .then(|| format!("Operator note: {}\n\n{consigne}", notes.join("\n\n")));
        if (task.runtime.context || task.runtime.verify) && !engine.supports_runtime() {
            return Err(crate::engine::EngineError(
                "this engine does not support the experimental loop; Claude needs the Agent SDK"
                    .into(),
            )
            .into());
        }
        engine.set_request_trace(self.config.flags.on(crate::flags::Flag::RuntimeTrace));
        engine.set_mode(task.mode)?;
        let editable_runtime = self.runtime_outputs_editable(task, engine);
        let editable = origin.operator() && editable_runtime;
        let mut history = if task.runtime.context {
            self.journal.task_events(&task.id)?
        } else {
            Vec::new()
        };
        let rejected = if editable {
            let rejected = self.apply_runtime_output_edits(task, engine, &history)?;
            self.refresh_startup_history(task, &mut history)?;
            rejected
        } else {
            None
        };
        let restored = self.prepare_runtime(task, engine, &history)?;
        // A compaction freezes earlier stdout into its summary and retained exchanges.
        // Let the next user turn read the draft before starting that compaction.
        let context = if restored.is_some() || (!origin.operator() && editable_runtime) {
            restored
        } else {
            self.compact_runtime(task, engine, false, &history)?
        };
        if task.runtime.context {
            self.refresh_startup_history(task, &mut history)?;
        }
        let prompt = noted.as_deref().unwrap_or(consigne);
        let prompt = context.map_or_else(
            || prompt.to_owned(),
            |context| format!("{context}\n\nCurrent user request:\n{prompt}"),
        );
        let prompt = if editable {
            let mut note = String::new();
            if let Some(reason) = rejected {
                note =
                    format!("Context file edit rejected ({reason}). Previous history retained.\n");
            }
            if self.write_runtime_output_view(task, engine, None, &history)? {
                note.push_str("In your kernel HOME, orcharness-context.json lists prior tool stdout by result ID. Shorten text values in place or use an empty string to remove stdout. Valid edits take effect on the next user turn. The tool records remain historical data.");
            }
            format!("{note}\n\n{prompt}")
        } else {
            prompt
        };
        // The notes may all go again, which the engine's conversation decides below.
        let room = match task.runtime.context {
            true => before(self.memory_block(task, engine, true)?, &prompt),
            false => String::new(),
        };
        self.check_runtime_room_with_events(task, &room, &history)?;
        engine.reserve_runtime_session()?;
        self.save_runtime(task, engine, false)?;
        // Journaled before the prompt leaves, so that a crash right after the send still
        // names what the engine may have kept of it: an id chosen ahead (Claude Code's, before
        // its process starts), then the session the engine opens without a prompt (`warm`, an
        // ACP agent's `session/new`).
        if engine.loads_sessions() {
            self.record_engine_session(&task.id, engine)?;
            engine
                .warm()
                .map_err(|error| model_start_error(engine, error))?;
            self.record_engine_session(&task.id, engine)?;
        }
        let prompt = before(self.memory_block(task, engine, false)?, &prompt);
        let started = match origin.admission() {
            Some(id) => engine.dispatch_turn(&prompt, &mut || {
                stop.check()?;
                // Commit before dispatch. Once bytes can reach another process, recovery
                // cannot tell whether that process used the prompt before a crash.
                self.record(
                    &task.id,
                    Some(task.turn),
                    "turn.admission_dispatched",
                    json!({"admissionId": id}),
                )
                .map(drop)
                .map_err(|error| EngineError(error.to_string()))
            }),
            None => engine.start_turn(&prompt),
        };
        // The session it opened, journaled even when the turn fails after (a refused model).
        self.record_engine_session(&task.id, engine)?;
        started.map_err(|error| model_start_error(engine, error))?;
        task.note = None;
        task.spend.start_turn();
        Ok(())
    }
    fn refresh_startup_history(
        &self,
        task: &Task,
        history: &mut Vec<Event>,
    ) -> Result<(), HarnessError> {
        let after = history.last().map_or(0, |event| event.seq);
        history.extend(self.journal.events(&task.id, after, u32::MAX)?);
        Ok(())
    }

    pub(super) fn native_permission(
        &self,
        task: &Task,
        id: String,
        name: String,
        input: Value,
        exit: bool,
        denied: &mut usize,
    ) -> Result<ToolResult, HarnessError> {
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name,
            input,
        };
        let grouping = native_grouping(&request);
        let decision = self.authorize_grouped(
            &task.id,
            task.turn,
            task.mode,
            task.taint.sources(),
            request,
            grouping,
            exit,
            false,
        )?;
        Ok(permission_result(id, decision, denied))
    }
    pub(super) fn tool_permission(
        &self,
        task: &mut Task,
        id: String,
        name: String,
        input: Value,
        denied: &mut usize,
    ) -> Result<ToolResult, HarnessError> {
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name,
            input,
        };
        let decision = self.authorize_grouped(
            &task.id,
            task.turn,
            task.mode,
            task.taint.sources(),
            request,
            None,
            false,
            true,
        )?;
        self.check_task_system(task)?;
        if let Some(reason) = task.turn_control.turn_stopped() {
            return Err(HarnessError::Stopped(reason));
        }
        Ok(permission_result(id, decision, denied))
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
            self.settle_stopped_usage(task, engine, &error.to_string(), "main")?;
        }
        // A native engine's own tools may still run: its stop is finalized once, by the
        // failure path of `run_admitted_turn`, which checkpoints only after the engine
        // confirms they stopped (`execution_confirmed_stopped`), as at the tool-call limit.
        if engine.uses_native_tools() {
            if let Some(error) = stopped {
                return Err(error.with_limit_checkpoint(super::super::LimitCheckpoint::Pending));
            }
        }
        // Before the checkpoint, which then holds what they last wrote.
        if stopped.is_some() {
            self.stop_turn_jobs(task)?;
        }
        let turn = task.turn;
        let checkpoint = task.worktree.checkpoint(
            &format!("orcharness {} · turn {turn}", task.id),
            &task.scratch,
        )?;
        self.record(
            &task.id,
            Some(turn),
            "checkpoint.created",
            serde_json::to_value(&checkpoint).unwrap_or(Value::Null),
        )?;
        if let Some(error) = stopped {
            // The same checkpoint as any end of turn: background commands outlive it.
            return Err(
                error.with_limit_checkpoint(super::super::LimitCheckpoint::Created {
                    jobs_running: task.has_rlm_jobs(),
                }),
            );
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

fn permission_result(id: String, decision: Decision, denied: &mut usize) -> ToolResult {
    match decision {
        Decision::Allow => ToolResult::Completed {
            id,
            output: json!({"allowed":true}),
            images: Vec::new(),
        },
        Decision::Deny { reason } => {
            *denied += 1;
            ToolResult::Denied { id, reason }
        }
    }
}

/// What a grant on a native permission covers: the same action on the same
/// resources (`bash ls` does not cover `bash rm -rf`). Without a readable list
/// of resources the request is asked card by card.
pub(super) fn native_grouping(request: &PermissionRequest) -> Option<String> {
    let mut resources = request
        .input
        .get("resources")?
        .as_array()?
        .iter()
        .map(|resource| resource.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    if resources.is_empty() {
        return None;
    }
    resources.sort();
    resources.dedup();
    Some(json!([request.key(), resources]).to_string())
}

#[cfg(test)]
mod tests {
    use super::native_grouping;
    use crate::permissions::{PermissionRequest, RequestKind};
    use serde_json::json;

    fn request(name: &str, input: serde_json::Value) -> PermissionRequest {
        PermissionRequest {
            kind: RequestKind::Tool,
            name: name.into(),
            input,
        }
    }

    #[test]
    fn a_native_grant_covers_the_same_resources_only() {
        let ls = native_grouping(&request("opencode.bash", json!({"resources":["ls"]})));
        let rm = native_grouping(&request("opencode.bash", json!({"resources":["rm -rf /"]})));
        let edit = native_grouping(&request("opencode.edit", json!({"resources":["ls"]})));
        assert!(ls.is_some() && ls != rm && ls != edit);
        assert_eq!(
            native_grouping(&request(
                "opencode.read",
                json!({"resources":["b","a","a"]})
            )),
            native_grouping(&request("opencode.read", json!({"resources":["a","b"]}))),
        );
    }

    #[test]
    fn a_native_request_without_readable_resources_is_never_grouped() {
        for input in [
            json!({}),
            json!({"resources":[]}),
            json!({"resources":"ls"}),
            json!({"resources":["ls", 1]}),
        ] {
            assert_eq!(native_grouping(&request("opencode.bash", input)), None);
        }
    }
}
