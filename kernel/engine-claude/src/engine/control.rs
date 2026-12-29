//! What Claude Code asks of its host: a checked session, and refusals by default.
use super::{
    err, is_ours, mcp_reply, ClaudeEngine, ClaudePermissionMode, PendingCall, ASK_USER_QUESTION,
    PROPOSE_PLAN, PROPOSE_PLAN_ID, TOOL_ID, TOOL_NAME, UNANSWERED,
};
use crate::{Mode, MCP_SERVER};
use orcharness_kernel_core::engine::{EngineError, EngineStep};
use serde_json::{json, Value};

/// The id of a `tools/call`: Claude Code's tool use id, else one made of its JSON-RPC id. The Agent SDK bridge sends
/// no tool use id and a string RPC id (`"sdk-2"`): its text is taken, not its JSON form, or the quotes reach the
/// sub-agents' directory names and the sandbox profile refuses them.
fn call_id(call: &Value, rpc_id: &Value) -> String {
    if let Some(id) = call["params"]["_meta"]["claudecode/toolUseId"].as_str() {
        return id.to_owned();
    }
    match rpc_id {
        Value::String(rpc) => format!("mcp-{rpc}"),
        other => format!("mcp-{other}"),
    }
}

/// The session's tools: ours alone, whatever Claude Code version declares them.
fn check_tools(init: &Value, offered: impl Fn(&str) -> bool) -> Result<(), EngineError> {
    let tools: Vec<&str> = init["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let extra: Vec<&str> = tools.iter().copied().filter(|t| !offered(t)).collect();
    if !extra.is_empty() {
        return Err(EngineError(format!(
            "Claude Code exposes tools other than {TOOL_ID}: {}; session stopped",
            extra.join(", ")
        )));
    }
    if !tools.contains(&TOOL_ID) {
        return Err(EngineError(format!(
            "{TOOL_ID} missing from the Claude session (MCP server {MCP_SERVER}: {})",
            init["mcp_servers"]
        )));
    }
    Ok(())
}

impl ClaudeEngine {
    pub(super) fn sdk_kernel_plan(&self) -> bool {
        self.config.sdk_bridge.is_some() && self.permission_mode == ClaudePermissionMode::KernelPlan
    }

    pub(super) fn question_tool(&self, name: &str) -> bool {
        self.config.mode == Mode::Orcharness
            && self.config.sdk_bridge.is_some()
            && name == ASK_USER_QUESTION
    }

    /// Orcharness mode accepts a session whose only tool is ours, whatever the version:
    /// `system/init` is journaled with it, and this check is what holds the floor.
    pub(super) fn check_init(&self, init: &Value) -> Result<(), EngineError> {
        if self.config.mode != Mode::Orcharness {
            return Ok(());
        }
        if let Some(scope) = &self.web_search {
            let (expected, rule) = if scope.allow_web_search {
                (json!(["WebSearch"]), "WebSearch as its only tool")
            } else {
                (json!([]), "no tool")
            };
            return if init["tools"] == expected {
                Ok(())
            } else {
                Err(EngineError(format!("Claude Code must expose {rule}")))
            };
        }
        check_tools(init, |name| {
            is_ours(&self.config.capabilities, name)
                || (name == crate::WEB_SEARCH && self.config.native_search())
                || self.question_tool(name)
                || (self.config.sdk_bridge.is_some() && name == PROPOSE_PLAN_ID)
        })
    }

    pub(super) fn handle_request(&mut self, message: &Value) -> Result<(), EngineError> {
        let request = &message["request"];
        let id = message["request_id"].clone();
        let kernel_plan = self.sdk_kernel_plan();
        let question_tool = self.question_tool(request["tool_name"].as_str().unwrap_or_default());
        let process = self.process.as_mut().expect("handled while running");
        let busy = "Another request is still waiting for a response.";
        match request["subtype"].as_str() {
            Some("can_use_tool") if self.pending_call.is_some() => {
                process.respond(&id, json!({
                    "behavior": "deny", "message": busy, "toolUseID": request["tool_use_id"],
                })).map_err(err)?;
            }
            Some("mcp_message") if request["message"]["method"] == "tools/call" => {
                let call = &request["message"];
                let rpc_id = call.get("id").cloned().unwrap_or(json!(0));
                if self.pending_call.is_some() {
                    let reply = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {
                        "content": [{ "type": "text", "text": busy }], "isError": true,
                    } });
                    return process
                        .respond(&id, json!({ "mcp_response": reply }))
                        .map_err(err);
                }
                let name = call["params"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let offered =
                    self.config.capabilities.offers(&name) || (kernel_plan && name == PROPOSE_PLAN);
                if request["server_name"] != MCP_SERVER || !offered {
                    let reason = if name == PROPOSE_PLAN && !kernel_plan {
                        "propose_plan is only available in Plan mode.".to_owned()
                    } else {
                        format!("Unknown tool {name}: only {TOOL_NAME} exists.")
                    };
                    let reply = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {
                        "content": [{ "type": "text", "text": reason }],
                        "isError": true,
                    } });
                    process
                        .respond(&id, json!({ "mcp_response": reply }))
                        .map_err(err)?;
                    return Ok(());
                }
                let call_id = call_id(call, &rpc_id);
                let mut input = call["params"]["arguments"].clone();
                if let Value::String(raw) = &input {
                    input = serde_json::from_str(raw).unwrap_or(Value::Null);
                }
                let step = if name == PROPOSE_PLAN {
                    let Some(text) = input["plan"]
                        .as_str()
                        .filter(|text| !text.trim().is_empty())
                    else {
                        let reply = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {
                            "content": [{ "type": "text", "text": "Provide the non-empty plan in Markdown." }],
                            "isError": true
                        } });
                        process
                            .respond(&id, json!({ "mcp_response": reply }))
                            .map_err(err)?;
                        return Ok(());
                    };
                    EngineStep::Plan {
                        text: text.to_owned(),
                        tool_id: Some(call_id),
                    }
                } else {
                    EngineStep::UseTool {
                        id: call_id,
                        name,
                        input,
                    }
                };
                self.prompt_accepted = true;
                self.pending_call = Some(PendingCall::Tool {
                    request_id: id,
                    rpc_id,
                });
                self.steps.push_back(step);
            }
            Some("mcp_message") => {
                process
                    .respond(
                        &id,
                        json!({ "mcp_response": mcp_reply(&request["message"], &self.config.capabilities) }),
                    )
                    .map_err(err)?;
            }
            Some("can_use_tool") if question_tool => {
                let input = &request["input"]["questions"];
                let tool_use_id = request["tool_use_id"].as_str().unwrap_or_default();
                if let Some(questions) = claude_questions(input).filter(|_| !tool_use_id.is_empty())
                {
                    self.prompt_accepted = true;
                    self.pending_call = Some(PendingCall::Question {
                        request_id: id,
                        tool_use_id: tool_use_id.to_owned(),
                        questions: input.clone(),
                    });
                    self.steps.push_back(EngineStep::Question {
                        id: tool_use_id.to_owned(),
                        questions,
                    });
                } else {
                    process.respond(&id, json!({
                        "behavior": "deny", "message": UNANSWERED, "toolUseID": request["tool_use_id"],
                    })).map_err(err)?;
                }
            }
            Some("can_use_tool")
                if self.config.mode == Mode::Orcharness
                    && self.permission_mode == ClaudePermissionMode::Auto
                    && request["tool_name"]
                        .as_str()
                        .is_some_and(|name| is_ours(&self.config.capabilities, name))
                    && request["input"].is_object()
                    && request["tool_use_id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty()) =>
            {
                let tool_use_id = request["tool_use_id"].as_str().unwrap().to_owned();
                self.handled_permissions.insert(tool_use_id.clone());
                let name = request["tool_name"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("mcp__kernel__");
                let input = request["input"].clone();
                self.prompt_accepted = true;
                self.pending_call = Some(PendingCall::Permission {
                    request_id: id,
                    tool_use_id: tool_use_id.clone(),
                    input: input.clone(),
                });
                self.steps.push_back(EngineStep::ToolPermission {
                    id: tool_use_id,
                    name: name.to_owned(),
                    input,
                });
            }
            // The other modes enforce their permissions when the kernel call arrives.
            Some("can_use_tool")
                if self.config.mode == Mode::Orcharness
                    && self.permission_mode != ClaudePermissionMode::Auto
                    && request["tool_name"].as_str().is_some_and(|tool| {
                        (kernel_plan && tool == PROPOSE_PLAN_ID)
                            || (is_ours(&self.config.capabilities, tool)
                                && (tool == TOOL_ID
                                    || self.permission_mode == ClaudePermissionMode::KernelPlan
                                    || self.config.sdk_bridge.is_some()))
                    })
                    && request["input"].is_object() =>
            {
                process
                    .respond(
                        &id,
                        json!({
                            "behavior": "allow",
                            "updatedInput": request["input"],
                            "toolUseID": request["tool_use_id"],
                        }),
                    )
                    .map_err(err)?;
            }
            Some("can_use_tool") => {
                let reason = format!("Only {TOOL_NAME} is allowed in this harness.");
                process
                    .respond(
                        &id,
                        json!({
                            "behavior": "deny",
                            "message": reason,
                            "toolUseID": request["tool_use_id"],
                        }),
                    )
                    .map_err(err)?;
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.declined".into(),
                    payload: json!({ "subtype": "can_use_tool", "tool": request["tool_name"], "input": request["input"] }),
                });
            }
            other => {
                let subtype = other.unwrap_or("?").to_owned();
                process
                    .respond_error(&id, &format!("{subtype} refused by the harness"))
                    .map_err(err)?;
                self.steps.push_back(EngineStep::Event {
                    kind: "claude.declined".into(),
                    payload: json!({ "subtype": subtype, "request": request }),
                });
            }
        }
        Ok(())
    }
}

fn claude_questions(input: &Value) -> Option<Vec<orcharness_kernel_core::questions::Question>> {
    let mut texts = std::collections::HashSet::new();
    let questions = input
        .as_array()?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut item = item.as_object()?.clone();
            if !texts.insert(item.get("question")?.as_str()?.to_owned()) {
                return None;
            }
            item.insert("id".into(), index.to_string().into());
            serde_json::from_value(Value::Object(item)).ok()
        })
        .collect::<Option<Vec<_>>>()?;
    orcharness_kernel_core::questions::prepare_questions(questions)
}

#[cfg(test)]
mod tests {
    use super::super::{allowed_tools, DELEGATE_ID};
    use super::*;
    use orcharness_kernel_core::engine::{Capabilities, DELEGATE_TOOL};

    fn none() -> Capabilities {
        Capabilities::default()
    }

    #[test]
    fn any_version_runs_but_never_with_another_tool() {
        let init = |tools: Value| json!({ "claude_code_version": "9.9.9", "tools": tools });
        assert!(check_tools(&init(json!([TOOL_ID])), |name| is_ours(&none(), name)).is_ok());
        assert!(check_tools(&init(json!([TOOL_ID, "Bash"])), |name| is_ours(
            &none(),
            name
        ))
        .is_err());
        assert!(check_tools(&init(json!([])), |name| is_ours(&none(), name)).is_err());
    }

    #[test]
    fn the_tools_are_named_after_a_neutral_server() {
        assert_eq!(MCP_SERVER, "kernel");
        assert_eq!(TOOL_ID, format!("mcp__{MCP_SERVER}__{TOOL_NAME}"));
        assert_eq!(DELEGATE_ID, format!("mcp__{MCP_SERVER}__{DELEGATE_TOOL}"));
        let init = |tools: Value| json!({ "tools": tools });
        let delegates = Capabilities {
            agents: true,
            ..none()
        };
        assert!(
            check_tools(&init(json!([TOOL_ID, DELEGATE_ID])), |name| is_ours(
                &delegates, name
            ))
            .is_ok()
        );
        assert!(
            check_tools(&init(json!([TOOL_ID, DELEGATE_ID])), |name| is_ours(
                &none(),
                name
            ))
            .is_err()
        );
        // The name of the journals before DEV-ESC-60 is another server: stopped.
        assert!(
            check_tools(&init(json!(["mcp__escape__run_code"])), |name| is_ours(
                &none(),
                name
            ))
            .is_err()
        );
        assert!(
            check_tools(&init(json!([TOOL_ID, "mcp__escape__run_code"])), |name| {
                is_ours(&none(), name)
            })
            .is_err()
        );
    }

    #[test]
    fn the_worker_tools_count_only_for_a_task_that_has_them() {
        let init = |tools: Value| json!({ "tools": tools });
        let workers = Capabilities {
            agents: true,
            workers: true,
            ..none()
        };
        let all = json!([
            TOOL_ID,
            DELEGATE_ID,
            "mcp__kernel__spawn_task",
            "mcp__kernel__plan_tasks",
            "mcp__kernel__wait",
            "mcp__kernel__result"
        ]);
        assert!(check_tools(&init(all.clone()), |name| is_ours(&workers, name)).is_ok());
        let delegates = Capabilities {
            workers: false,
            ..workers.clone()
        };
        assert!(check_tools(&init(all), |name| is_ours(&delegates, name)).is_err());
        assert_eq!(
            allowed_tools(&workers),
            "mcp__kernel__delegate,mcp__kernel__spawn_task,mcp__kernel__plan_tasks,mcp__kernel__wait,mcp__kernel__result"
        );
        assert!(allowed_tools(&none()).is_empty());
    }

    /// A server with `codemode: false`: its tools are the session's own, allowed and served.
    #[test]
    fn a_native_mcp_tool_is_listed_allowed_and_served() {
        let native = Capabilities {
            mcp: true,
            mcp_tools: vec![orcharness_kernel_core::engine::ToolSpec {
                name: "gh_get-issue".into(),
                description: "Get one issue".into(),
                input_schema: json!({ "type": "object" }),
            }]
            .into(),
            ..none()
        };
        assert!(is_ours(&native, "mcp__kernel__gh_get-issue"));
        assert!(!is_ours(&none(), "mcp__kernel__gh_get-issue"));
        assert_eq!(allowed_tools(&native), "mcp__kernel__gh_get-issue");
        let list =
            super::super::mcp::mcp_reply(&json!({ "id": 1, "method": "tools/list" }), &native);
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools[1]["name"], "gh_get-issue");
        assert_eq!(tools[1]["inputSchema"], json!({ "type": "object" }));
        let init = json!({ "tools": [TOOL_ID, "mcp__kernel__gh_get-issue"] });
        assert!(check_tools(&init, |name| is_ours(&native, name)).is_ok());
    }

    #[test]
    fn a_call_id_never_carries_the_quotes_of_a_json_rpc_id() {
        let call = |meta: Value| json!({ "params": { "_meta": meta } });
        assert_eq!(
            call_id(
                &call(json!({ "claudecode/toolUseId": "toolu_01" })),
                &json!("sdk-2")
            ),
            "toolu_01"
        );
        assert_eq!(call_id(&call(json!({})), &json!("sdk-2")), "mcp-sdk-2");
        assert_eq!(call_id(&call(Value::Null), &json!(7)), "mcp-7");
    }
}
