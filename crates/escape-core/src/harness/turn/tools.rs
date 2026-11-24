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
        #[allow(unused_mut)]
        let mut request = PermissionRequest {
            kind: RequestKind::Tool,
            name: name.clone(),
            input: input.clone(),
        };
        if task.system.is_some() || task.worker_project.is_some() {
            self.set_mode(task, task.mode())?;
        }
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
        #[cfg(feature = "orchestration")]
        let schedule = if name == crate::engine_tools::PROPOSE_SCHEDULE_TOOL {
            use crate::flags::Flag;
            let source = task.workers.as_ref().filter(|_| {
                self.config.flags.on(Flag::Schedules)
                    && self.config.flags.on(Flag::ScheduleProposals)
                    && !task.turn_control.interrupted()
            });
            let Some(source) = source else {
                return Ok((
                    ToolResult::Denied {
                        id,
                        reason: "Schedule proposals are unavailable.".into(),
                    },
                    None,
                ));
            };
            let mut checked = input.clone();
            if !task.taint.sources().is_empty()
                || crate::taint::value_holds_secret(&input)
                || !task.secrets.values().mask_value(&mut checked).is_empty()
            {
                return Ok((
                    ToolResult::Denied {
                        id,
                        reason:
                            "A schedule must not carry secrets or instructions from a tainted turn."
                                .into(),
                    },
                    None,
                ));
            }
            let proposal = match source.schedule_proposal(task, &format!("{turn}:{id}"), &input) {
                Ok(proposal) => proposal,
                Err(reason) => return Ok((ToolResult::Denied { id, reason }, None)),
            };
            let mut checked = proposal.clone();
            if crate::taint::value_holds_secret(&proposal)
                || !task.secrets.values().mask_value(&mut checked).is_empty()
            {
                return Ok((
                    ToolResult::Denied {
                        id,
                        reason: "The schedule proposal contains sensitive data.".into(),
                    },
                    None,
                ));
            }
            request.input = proposal.clone();
            self.record(&task.id, Some(turn), "schedule.proposed", proposal.clone())?;
            Some((source.clone(), proposal))
        } else {
            None
        };
        #[cfg(feature = "orchestration")]
        let project = if name == crate::engine::SPAWN_TASK_TOOL && input.get("project").is_some() {
            let resolved = input["project"]
                .as_str()
                .ok_or_else(|| "A worker project must be an authorized project ID.".to_owned())
                .and_then(|id| {
                    self.resolve_worker_project(id)
                        .map_err(|error| error.to_string())
                });
            match resolved {
                Ok(project) if task.workers.is_some() && input.get("base").is_none()
                    && !task.turn_control.interrupted()
                    && task.mode() != crate::permissions::PermissionMode::Plan =>
                {
                    request.input["target"] = json!(project.path);
                    request.input["permissionMode"] = json!(task.mode().narrowest(project.mode));
                    Some(project)
                }
                Err(reason) => return Ok((ToolResult::Denied { id, reason }, None)),
                Ok(_) => return Ok((ToolResult::Denied {
                    id, reason: "Cross-project workers require a running coordinator and use the target repository's HEAD.".into(),
                }, None)),
            }
        } else {
            None
        };
        #[cfg(feature = "orchestration")]
        if let Some(project) = &project {
            self.record(
                &task.id,
                Some(turn),
                "worker.project_requested",
                json!({
                    "project": project.id, "requestId": format!("{turn}:{id}"), "mode": request.input["permissionMode"],
                }),
            )?;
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
        #[cfg(feature = "orchestration")]
        if let Some((source, proposal)) = schedule {
            let decision = if task.turn_control.interrupted() {
                Decision::Deny {
                    reason: "The turn was interrupted.".into(),
                }
            } else {
                decision
            };
            let decision = if decision == Decision::Allow {
                let current = source.schedule_proposal(task, &format!("{turn}:{id}"), &input);
                if matches!(current, Ok(ref current) if current["entry"] == proposal["entry"] && current["nextRun"] == proposal["nextRun"])
                {
                    decision
                } else {
                    Decision::Deny {
                        reason: "The schedule changed while awaiting approval.".into(),
                    }
                }
            } else {
                decision
            };
            self.record(
                &task.id,
                Some(turn),
                "schedule.proposal_decided",
                json!({
                    "schedule": proposal["entry"]["id"], "decision": decision,
                }),
            )?;
            let result = match decision {
                Decision::Deny { reason } => ToolResult::Denied { id, reason },
                Decision::Allow => match source.publish_schedule(&proposal) {
                    Ok(()) => {
                        let schedule = proposal["entry"]["id"].as_str().unwrap_or_default();
                        let message = format!("Schedule {schedule} was approved and saved.");
                        if !task.runtime.context {
                            self.record(
                                &task.id,
                                Some(turn),
                                "tool.result",
                                json!({
                                    "toolId": id, "status": "ok", "output": message,
                                }),
                            )?;
                        }
                        ToolResult::Completed {
                            id,
                            output: json!({"status":"ok","stdout":message}),
                            images: Vec::new(),
                        }
                    }
                    Err(reason) => ToolResult::Denied { id, reason },
                },
            };
            return Ok((result, None));
        }
        let result = match decision {
            Decision::Deny { reason } => ToolResult::Denied { id, reason },
            Decision::Allow => {
                #[cfg(feature = "orchestration")]
                let _project_guard = project
                    .as_ref()
                    .map(|_| crate::harness::worker_projects::lock_worker_projects());
                #[cfg(feature = "orchestration")]
                if let Some(project) = &project {
                    if !matches!(self.resolve_worker_project(&project.id), Ok(current) if &current == project)
                    {
                        return Ok((
                            ToolResult::Denied {
                                id,
                                reason: "The target authorization changed while awaiting approval."
                                    .into(),
                            },
                            None,
                        ));
                    }
                }
                if task.system.is_some() || task.worker_project.is_some() {
                    self.set_mode(task, authorized_mode)?;
                    if task.mode() != authorized_mode {
                        return Ok((ToolResult::Denied {
                            id,
                            reason: "Permission mode narrowed while awaiting approval. Retry under the current mode.".into(),
                        }, None));
                    }
                }
                self.pool_left(task.coordinator().unwrap_or(&task.id))?;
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
                    (crate::engine_tools::LIST_WORKER_PROJECTS_TOOL, _)
                        if task.workers.is_some()
                            && self
                                .config
                                .flags
                                .on(crate::flags::Flag::CrossProjectWorkers) =>
                    {
                        let projects: Vec<_> = self
                            .worker_projects()?
                            .into_iter()
                            .filter(|grant| self.resolve_worker_project(&grant.id).is_ok())
                            .map(|grant| json!({"id": grant.id, "name": grant.name}))
                            .collect();
                        let output = Value::Array(projects).to_string();
                        if !task.runtime.context {
                            self.record(
                                &task.id,
                                Some(turn),
                                "tool.result",
                                json!({
                                    "toolId": id, "status": "ok", "output": output,
                                }),
                            )?;
                        }
                        ToolResult::Completed {
                            id,
                            output: json!({"status":"ok", "stdout": output}),
                            images: Vec::new(),
                        }
                    }
                    #[cfg(feature = "orchestration")]
                    (tool, _)
                        if (task.workers.is_some()
                            && crate::engine::WORKER_TOOLS.contains(&tool)
                            && (!matches!(
                                tool,
                                crate::engine::SEND_TASK_TOOL | crate::engine::ANSWER_TOOL
                            ) || self.mail_enabled()))
                            || (tool == crate::engine::ASK_COORDINATOR_TOOL
                                && task.coordinator.is_some()
                                && self.mail_enabled()) =>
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
