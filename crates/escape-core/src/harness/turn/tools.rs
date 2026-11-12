//! Tool authorization and dispatch, shared by every task-loop cycle.
use super::super::{Harness, HarnessError, Task};
use crate::engine::{ToolResult, DELEGATE_TOOL};
use crate::permissions::{Decision, PermissionRequest, RequestKind};
use serde_json::{json, Value};
impl Harness {
    pub(in crate::harness) fn turn_tool(
        &self,
        task: &mut Task,
        turn: u32,
        id: String,
        name: String,
        input: Value,
    ) -> Result<(ToolResult, Option<HarnessError>), HarnessError> {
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
        let decision = self.authorize(&task.id, turn, task.mode, task.taint.sources(), request)?;
        let result = match decision {
            Decision::Deny { reason } => ToolResult::Denied { id, reason },
            Decision::Allow => {
                match (name.as_str(), input.get("code").and_then(Value::as_str)) {
                    ("run_code", Some(code)) => {
                        let (output, images) = self.run_code(task, turn, &id, code)?;
                        ToolResult::Completed { id, output, images }
                    }
                    ("run_code", None) => ToolResult::Denied {
                        id,
                        reason: "run_code input has no `code` field".into(),
                    },
                    (DELEGATE_TOOL, _) if task.agents.is_some() => {
                        let (output, sources, usages) = self.delegate(task, turn, &id, &input)?;
                        // What a sub-agent read reaches this task's model.
                        for source in sources {
                            self.taint(&task.id, turn, &mut task.taint, source, &id)?;
                        }
                        // What they used counts in this task.
                        stopped = self.agents_usage(task, turn, &id, &usages)?;
                        ToolResult::Completed {
                            id,
                            output,
                            images: Vec::new(),
                        }
                    }
                    #[cfg(feature = "orchestration")]
                    (tool, _)
                        if task.workers.is_some()
                            && crate::engine::WORKER_TOOLS.contains(&tool) =>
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
