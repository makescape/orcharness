//! Orcharness's MCP server, as far as it answers outside a tool call.
use super::TOOL_NAME;
use crate::stream::{ClaudeProcess, StreamError};
use crate::MCP_SERVER;
use orcharness_kernel_core::engine::{render_result, turn_limit_note, Capabilities, ToolResult};
use serde_json::{json, Value};

/// `CallToolResult` of `run_code`: its text, then each image it showed as an
/// MCP `ImageContent` (`type`, base64 `data`, `mimeType`), which Claude Code
/// hands the model as an image block, then the harness's turn-limit note as a text
/// block of its own, apart from what the cell printed.
pub fn tool_result(result: &ToolResult) -> Value {
    let (success, text) = render_result(result);
    let mut content = vec![json!({ "type": "text", "text": text })];
    for image in result.images() {
        content
            .push(json!({ "type": "image", "data": image.base64(), "mimeType": image.mime_type }));
    }
    if let Some(note) = turn_limit_note(result) {
        content.push(json!({ "type": "text", "text": note }));
    }
    json!({ "content": content, "isError": !success })
}

/// JSON-RPC answer of orcharness's MCP server to everything except `tools/call`.
pub fn mcp_reply(message: &Value, capabilities: &Capabilities) -> Value {
    let id = message.get("id").cloned();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": MCP_SERVER, "version": env!("CARGO_PKG_VERSION") },
        }),
        "tools/list" => {
            let mut tools = vec![json!({
                "name": TOOL_NAME,
                "description": capabilities.tool_description(),
                "inputSchema": orcharness_kernel_core::engine::tool_input_schema(),
            })];
            // `delegate`, then the worker tools, as the task has them.
            for tool in capabilities.tools() {
                tools.push(json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": tool.input_schema,
                }));
            }
            json!({ "tools": tools })
        }
        "ping" => json!({}),
        _ if id.is_none() => json!({}),
        _ => {
            return json!({ "jsonrpc": "2.0", "id": id, "error": {
                "code": -32601, "message": format!("{method} not supported by this server"),
            } })
        }
    };
    // Notifications get the acknowledgement the Agent SDK sends (id 0).
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(json!(0)), "result": result })
}

/// Answers a host request that is not a tool call; `true` when handled.
pub(super) fn answer_outside_turn(
    capabilities: Capabilities,
) -> impl FnMut(&mut ClaudeProcess, &Value) -> Result<bool, StreamError> {
    move |process, message| answer_mcp(process, message, &capabilities)
}

/// What a tool call or a permission request still open when a turn is interrupted gets back:
/// an error result, so Claude Code ends the call and its session goes on.
pub(super) const ABORTED: &str = "Operation aborted";

pub(super) fn answer_during_interrupt(
    capabilities: Capabilities,
    deadline: std::time::Instant,
) -> impl FnMut(&mut ClaudeProcess, &Value) -> Result<bool, StreamError> {
    move |process, message| {
        let request = &message["request"];
        let id = &message["request_id"];
        let reason = ABORTED;
        match request["subtype"].as_str() {
            Some("mcp_message") if request["message"]["method"] != "tools/call" =>
                process.respond_before(id,
                    json!({ "mcp_response": mcp_reply(&request["message"], &capabilities) }), deadline)?,
            Some("mcp_message") => process.respond_before(id, json!({
                "mcp_response": { "jsonrpc": "2.0", "id": request["message"]["id"],
                    "result": { "isError": true, "content": [{ "type": "text", "text": reason }] } }
            }), deadline)?,
            Some("can_use_tool") => process.respond_before(id, json!({
                "behavior": "deny", "message": reason, "toolUseID": request["tool_use_id"],
            }), deadline)?,
            _ => process.respond_error_before(id, reason, deadline)?,
        }
        Ok(true)
    }
}

fn answer_mcp(
    process: &mut ClaudeProcess,
    message: &Value,
    capabilities: &Capabilities,
) -> Result<bool, StreamError> {
    let request = &message["request"];
    let id = &message["request_id"];
    match request["subtype"].as_str() {
        Some("mcp_message") if request["message"]["method"] != "tools/call" => {
            process.respond(
                id,
                json!({ "mcp_response": mcp_reply(&request["message"], capabilities) }),
            )?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_removed_coordination_tools_are_neither_listed_nor_recognized() {
        let caps = Capabilities {
            workers: true,
            ..Default::default()
        };
        let list = mcp_reply(&json!({"id":1,"method":"tools/list"}), &caps);
        let listed = list["result"]["tools"].as_array().unwrap();
        assert!(listed.iter().any(|t| t["name"] == "spawn_task"));
        assert!(super::super::is_ours(&caps, "mcp__kernel__spawn_task"));
        for removed in ["send_task", "answer", "ask_coordinator"] {
            assert!(!listed.iter().any(|t| t["name"] == removed), "{removed}");
            let tool = format!("mcp__kernel__{removed}");
            assert!(!super::super::is_ours(&caps, &tool), "{removed}");
            assert!(
                !super::super::allowed_tools(&caps).contains(&tool),
                "{removed}"
            );
        }
    }

    #[test]
    fn the_mcp_server_lists_run_code_only_and_rejects_unknown_methods() {
        let init = mcp_reply(
            &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }),
            &Capabilities::default(),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"], "kernel");
        let list = mcp_reply(
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            &Capabilities::default(),
        );
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "run_code");
        let other = mcp_reply(
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }),
            &Capabilities::default(),
        );
        assert_eq!(other["error"]["code"], -32601);
        let note = mcp_reply(
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            &Capabilities::default(),
        );
        assert_eq!(note["id"], 0);
    }
}
