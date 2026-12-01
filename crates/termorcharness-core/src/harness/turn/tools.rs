//! Tool authorization and dispatch, shared by every task-loop cycle.
use super::super::{Harness, HarnessError, Task};
use crate::engine::{ToolResult, DELEGATE_TOOL};
use crate::permissions::{Decision, PermissionRequest, RequestKind};
use serde_json::{json, Value};
impl Harness {
    pub(in crate::harness) fn turn_tool(
        &self,
        task: &mut Task,
        id: String,
        name: String,
        input: Value,
        messages: Option<&mut super::super::messages::ExplicitMessages>,
        engine: Option<&dyn crate::engine::Engine>,
    ) -> Result<(ToolResult, Option<HarnessError>), HarnessError> {
        let turn = task.turn;
        let mut stopped = None;
        self.record(
            &task.id,
            Some(turn),
            "tool.requested",
            json!({ "toolId": id, "name": name, "input": input }),
        )?;
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: name.clone(),
            input: input.clone(),
        };
        if task.system.is_some() {
            self.set_mode(task, task.mode())?;
        }
        // RETIRED(wp6): plan revisions are deleted; this guard keeps the ordinary grant
        // from approving one until the plan tool stops accepting `revision`.
        #[cfg(feature = "orchestration")]
        if name == crate::engine_tools::PLAN_TOOL && input.get("revision").is_some() {
            if task.workers.is_none() {
                return Ok((
                    ToolResult::Denied {
                        id,
                        reason: "Only a coordinator may propose a plan revision.".into(),
                    },
                    None,
                ));
            }
            // A revision asks for a card bound to the durable proposal, after
            // validating its evidence. The ordinary grant cannot approve it.
            let (output, sources) = self.worker_tool(task, turn, &id, &name, &input)?;
            for source in sources {
                self.taint(&task.id, turn, &mut task.taint, source, &id)?;
            }
            return Ok((
                ToolResult::Completed {
                    id,
                    output,
                    images: Vec::new(),
                },
                None,
            ));
        }
        let authorized_mode = task.mode();
        let decision = self.authorize(
            &task.id,
            turn,
            authorized_mode,
            task.taint.sources(),
            request,
        )?;
        #[cfg(feature = "orchestration")]
        let has_workers = task.workers.is_some();
        #[cfg(not(feature = "orchestration"))]
        let has_workers = false;
        if has_workers || task.agents.is_some() {
            let selected = match name.as_str() {
                "run_code" => Some((
                    "solo",
                    "coordinator requested a code cell",
                    json!({"task":task.id}),
                    "reproducible diagnosis or a tested targeted fix",
                )),
                DELEGATE_TOOL if task.agents.is_some() => Some((
                    "read",
                    "coordinator requested a read-only sub-agent",
                    json!({"question":input["prompt"]}),
                    "a finding with a file, reproduction or test",
                )),
                crate::engine::SPAWN_TASK_TOOL if has_workers => Some((
                    "workers",
                    "coordinator requested an isolated worker",
                    json!({"task":input["title"],"assignment":input["prompt"]}),
                    "accepted checkpoint and checks on the delivered candidate",
                )),
                crate::engine::PLAN_TOOL if has_workers && input.get("revision").is_none() => {
                    Some((
                        "workers",
                        "coordinator declared a worker plan",
                        json!({"tasks":input["tasks"]}),
                        "accepted checkpoints and checks on the combined candidate",
                    ))
                }
                // RETIRED(wp6): plan revisions are deleted.
                crate::engine::PLAN_TOOL if has_workers => Some((
                    "revise",
                    "coordinator proposed an additional step",
                    json!({"plan":input["revision"]["plan"],"scope":input["revision"]["scope"],"evidence":input["revision"]["evidence"]}),
                    input["revision"]["expectedEvidence"]
                        .as_str()
                        .unwrap_or("accepted evidence and a validated revision"),
                )),
                _ => None,
            };
            if let Some((choice, signal, scope, evidence)) = selected {
                let (choice, signal, reason) = match &decision {
                    Decision::Allow => (choice, signal, None),
                    Decision::Deny { reason } => ("hold", "authorization denied", Some(reason)),
                };
                self.record(&task.id, Some(turn), "orchestration.decision", json!({
                    "toolId":id,"decision":choice,"signal":signal,"scope":scope,"expectedEvidence":evidence,"reason":reason
                }))?;
            }
        }
        let result = match decision {
            Decision::Deny { reason } => ToolResult::Denied { id, reason },
            Decision::Allow => {
                if task.system.is_some() {
                    self.set_mode(task, authorized_mode)?;
                    if task.mode() != authorized_mode {
                        return Ok((ToolResult::Denied {
                            id,
                            reason: "Permission mode narrowed while awaiting approval. Retry under the current mode.".into(),
                        }, None));
                    }
                }
                match (name.as_str(), input.get("code").and_then(Value::as_str)) {
                    ("run_code", Some(code)) => {
                        let (output, images) = self.run_code(task, &id, code, messages, engine)?;
                        ToolResult::Completed { id, output, images }
                    }
                    ("run_code", None) => ToolResult::Denied {
                        id,
                        reason: "run_code input has no `code` field".into(),
                    },
                    (DELEGATE_TOOL, _) if task.agents.is_some() => {
                        let (output, sources, budget_stop) =
                            self.delegate(task, turn, &id, &input)?;
                        // What a sub-agent read reaches this task's model.
                        for source in sources {
                            self.taint(&task.id, turn, &mut task.taint, source, &id)?;
                        }
                        stopped = budget_stop;
                        ToolResult::Completed {
                            id,
                            output,
                            images: Vec::new(),
                        }
                    }
                    #[cfg(feature = "orchestration")]
                    (tool, _)
                        if task.workers.is_some()
                            && matches!(
                                tool,
                                crate::engine::SPAWN_TASK_TOOL
                                    | crate::engine::PLAN_TOOL
                                    | crate::engine::WAIT_TOOL
                                    | crate::engine::RESULT_TOOL
                            ) =>
                    {
                        let (output, sources) = self.worker_tool(task, turn, &id, tool, &input)?;
                        // What a worker read reaches this model with its result.
                        for source in sources {
                            self.taint(&task.id, turn, &mut task.taint, source, &id)?;
                        }
                        ToolResult::Completed {
                            id,
                            output,
                            images: Vec::new(),
                        }
                    }
                    _ => ToolResult::Denied {
                        id,
                        reason: format!("tool {name} is not handled by this harness"),
                    },
                }
            }
        };
        Ok((result, stopped))
    }
}
