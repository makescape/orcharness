//! What Claude Code asks of its host: a checked session, and refusals by default.
use super::{
    err, is_ours, mcp_reply, ClaudeEngine, ClaudePermissionMode, PendingCall, TOOL_ID, TOOL_NAME,
};
use crate::{Mode, MCP_SERVER};
use serde_json::{json, Value};
use termorcharness_core::engine::{Capabilities, EngineError, EngineStep};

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
fn check_tools(init: &Value, capabilities: Capabilities) -> Result<(), EngineError> {
    let tools: Vec<&str> = init["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let extra: Vec<&str> = tools
        .iter()
        .copied()
        .filter(|t| !is_ours(capabilities, t))
        .collect();
    if !extra.is_empty() {
        return Err(EngineError(format!(
            "Claude Code expose d'autres outils que {TOOL_ID} : {} ; session arrêtée",
            extra.join(", ")
        )));
    }
    if !tools.contains(&TOOL_ID) {
        return Err(EngineError(format!(
            "{TOOL_ID} absent de la session Claude (serveur MCP {MCP_SERVER} : {})",
            init["mcp_servers"]
        )));
    }
    Ok(())
}

impl ClaudeEngine {
    /// Termorcharness mode accepts a session whose only tool is ours, whatever the version:
    /// `system/init` is journaled with it, and this check is what holds the floor.
    pub(super) fn check_init(&self, init: &Value) -> Result<(), EngineError> {
        if self.config.mode != Mode::Termorcharness {
            return Ok(());
        }
        if self.web_search.is_some() {
            return if init["tools"] == json!(["WebSearch"]) {
                Ok(())
            } else {
                Err(EngineError(
                    "Claude Code doit exposer WebSearch comme seul outil".into(),
                ))
            };
        }
        check_tools(init, self.config.capabilities)
    }

    pub(super) fn handle_request(&mut self, message: &Value) -> Result<(), EngineError> {
        let request = &message["request"];
        let id = message["request_id"].clone();
        let process = self.process.as_mut().expect("handled while running");
        match request["subtype"].as_str() {
            Some("mcp_message") if request["message"]["method"] == "tools/call" => {
                let call = &request["message"];
                let rpc_id = call.get("id").cloned().unwrap_or(json!(0));
                let name = call["params"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let offered = self.config.capabilities.offers(&name);
                if request["server_name"] != MCP_SERVER || !offered {
                    let reply = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {
                        "content": [{ "type": "text", "text": format!("Unknown tool {name}: only {TOOL_NAME} exists.") }],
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
                self.prompt_accepted = true;
                self.pending_call = Some(PendingCall::Tool {
                    request_id: id,
                    rpc_id,
                });
                self.steps.push_back(EngineStep::UseTool {
                    id: call_id,
                    name,
                    input,
                });
            }
            Some("mcp_message") => {
                process
                    .respond(
                        &id,
                        json!({ "mcp_response": mcp_reply(&request["message"], self.config.capabilities) }),
                    )
                    .map_err(err)?;
            }
            Some("can_use_tool")
                if self.config.mode == Mode::Termorcharness
                    && self.permission_mode == ClaudePermissionMode::Auto
                    && request["tool_name"]
                        .as_str()
                        .is_some_and(|name| is_ours(self.config.capabilities, name))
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
                if self.config.mode == Mode::Termorcharness
                    && self.permission_mode != ClaudePermissionMode::Auto
                    && request["tool_name"].as_str().is_some_and(|tool| {
                        is_ours(self.config.capabilities, tool)
                            && (tool == TOOL_ID
                                || self.permission_mode == ClaudePermissionMode::Plan
                                || self.config.sdk_bridge.is_some())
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

#[cfg(test)]
mod tests {
    use super::super::{allowed_tools, DELEGATE_ID};
    use super::*;
    use termorcharness_core::engine::DELEGATE_TOOL;

    const NONE: Capabilities = Capabilities {
        grep: false,
        container: None,
        mcp: false,
        agents: false,
        workers: false,
        combine: false,
        plan_revision: false,
        mail: false,
        review_loop: false,
        cross_project: false,
        schedule_proposals: false,
        ask: false,
        agent_engines: &[],
        service: false,
    };

    #[test]
    fn any_version_runs_but_never_with_another_tool() {
        let init = |tools: Value| json!({ "claude_code_version": "9.9.9", "tools": tools });
        assert!(check_tools(&init(json!([TOOL_ID])), NONE).is_ok());
        assert!(check_tools(&init(json!([TOOL_ID, "Bash"])), NONE).is_err());
        assert!(check_tools(&init(json!([])), NONE).is_err());
    }

    #[test]
    fn the_tools_are_named_after_a_neutral_server() {
        assert_eq!(MCP_SERVER, "kernel");
        assert_eq!(TOOL_ID, format!("mcp__{MCP_SERVER}__{TOOL_NAME}"));
        assert_eq!(DELEGATE_ID, format!("mcp__{MCP_SERVER}__{DELEGATE_TOOL}"));
        let init = |tools: Value| json!({ "tools": tools });
        let delegates = Capabilities {
            agents: true,
            ..NONE
        };
        assert!(check_tools(&init(json!([TOOL_ID, DELEGATE_ID])), delegates).is_ok());
        assert!(check_tools(&init(json!([TOOL_ID, DELEGATE_ID])), NONE).is_err());
        // The name of the journals before DEV-ESC-60 is another server: stopped.
        assert!(check_tools(&init(json!(["mcp__escape__run_code"])), NONE).is_err());
        assert!(check_tools(&init(json!([TOOL_ID, "mcp__escape__run_code"])), NONE).is_err());
    }

    #[test]
    fn the_worker_tools_count_only_for_a_task_that_has_them() {
        let init = |tools: Value| json!({ "tools": tools });
        let workers = Capabilities {
            agents: true,
            workers: true,
            ..NONE
        };
        let all = json!([
            TOOL_ID,
            DELEGATE_ID,
            "mcp__kernel__spawn_task",
            "mcp__kernel__plan_tasks",
            "mcp__kernel__wait",
            "mcp__kernel__result"
        ]);
        assert!(check_tools(&init(all.clone()), workers).is_ok());
        let delegates = Capabilities {
            workers: false,
            ..workers
        };
        assert!(check_tools(&init(all), delegates).is_err());
        assert_eq!(
            allowed_tools(workers),
            "mcp__kernel__delegate,mcp__kernel__spawn_task,mcp__kernel__plan_tasks,mcp__kernel__wait,mcp__kernel__result"
        );
        assert!(allowed_tools(NONE).is_empty());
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
