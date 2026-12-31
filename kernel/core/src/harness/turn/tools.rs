//! Tool authorization and dispatch, shared by every task-loop cycle.
use super::super::{hooks::ToolSite, Harness, HarnessError, Task};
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
        let requested = self.record(
            &task.id,
            Some(turn),
            "tool.requested",
            json!({ "toolId": id, "name": name, "input": input }),
        )?;
        // A native MCP tool (`codemode: false`) runs as the kernel's `tools[server][tool]`
        // would: the same host call, its rules and card, journal, Stop and timeouts. Its
        // own permission is that call's, never `tool:<name>`.
        if let Some((server, tool)) = task.native_mcp.get(&name).cloned() {
            let code = super::super::mcp_servers::native_cell(&server, &tool, &input);
            let (output, images) = self.run_code(task, &id, &code, messages, engine)?;
            return Ok((ToolResult::Completed { id, output, images }, None));
        }
        // OpenCode's resource tools run as `tools[server].resources()` and `.read(uri)`.
        let resource_tools = [
            super::super::mcp_servers::LIST_RESOURCES_TOOL,
            super::super::mcp_servers::READ_RESOURCE_TOOL,
        ];
        if task.native_resources && resource_tools.contains(&name.as_str()) {
            let code = super::super::mcp_servers::native_resource_cell(&name, &input);
            let (output, images) = self.run_code(task, &id, &code, messages, engine)?;
            return Ok((ToolResult::Completed { id, output, images }, None));
        }
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: name.clone(),
            input: input.clone(),
        };
        if task.system.is_some() {
            self.set_mode(task, task.mode())?;
        }
        let authorized_mode = task.mode();
        // The user's `PreToolUse` guards first, as in Claude Code: their refusal stands.
        let cwd = task.worktree.path.join(&task.rules.dir);
        let hook_site = ToolSite {
            task_id: &task.id,
            turn,
            cwd: &cwd,
            protected: [&task.worktree.path, &task.worktree.repo, &task.scratch],
            opened: task.copied_from.as_deref().unwrap_or(&task.worktree.repo),
            offline: task.offline,
            control: Some(&task.turn_control),
            tool_use_id: Some(&id),
        };
        let decision = match self.guard_tool(hook_site, &request)? {
            Some(refusal) => refusal,
            None => self.authorize(
                &task.id,
                turn,
                authorized_mode,
                task.taint.sources(),
                request,
                Some(&requested),
            )?,
        };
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
                crate::engine::PLAN_TOOL if has_workers => Some((
                    "workers",
                    "coordinator declared a worker plan",
                    json!({"tasks":input["tasks"]}),
                    "accepted checkpoints and checks on the delivered candidates",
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
                        let (output, images) = self.run_code_for_turn(
                            task,
                            None,
                            &id,
                            super::super::cell::CellCode::Requested {
                                code,
                                seq: requested.seq,
                            },
                            messages,
                            engine,
                        )?;
                        self.observe_tool(
                            ToolSite {
                                task_id: &task.id,
                                turn,
                                cwd: &cwd,
                                protected: [
                                    &task.worktree.path,
                                    &task.worktree.repo,
                                    &task.scratch,
                                ],
                                opened: task.copied_from.as_deref().unwrap_or(&task.worktree.repo),
                                offline: task.offline,
                                control: Some(&task.turn_control),
                                tool_use_id: Some(&id),
                            },
                            "run_code",
                            output["status"] == "ok",
                        );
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
                    ("report", _) => self.submit_worker_report(task, id, input, engine)?,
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
