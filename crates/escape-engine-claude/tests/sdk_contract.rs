//! Public SDK handshake with a signed-out CLI: no model request or subscription.
use escape_engine_claude::{engine::mcp_reply, sdk, stream::ClaudeProcess, ClaudeConfig};
use serde_json::json;
use std::time::Duration;

#[test]
fn sdk_bridge_preserves_the_signed_out_control_contract() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ClaudeConfig::isolated(data.path());
    let Ok(bridge) = sdk::program(data.path()) else {
        escape_sandbox::testing::skip(format_args!(
            "SDK bridge absent; build harness/claude-sdk first"
        ));
        return;
    };
    config.sdk_bridge = Some(bridge);
    let mut process = ClaudeProcess::spawn(
        config
            .agent_command(data.path(), Duration::from_secs(30))
            .unwrap(),
    )
    .unwrap();
    let init = process
        .control(
            json!({"subtype":"initialize","sdkMcpServers":["kernel"]}),
            Duration::from_secs(30),
            &mut |process, message| {
                if message["request"]["subtype"] == "mcp_message" {
                    let response = mcp_reply(&message["request"]["message"], Default::default());
                    process.respond(&message["request_id"], json!({"mcp_response":response}))?;
                    return Ok(true);
                }
                Ok(false)
            },
        )
        .unwrap();
    assert_eq!(init["bridgeVersion"], 1);
    assert_eq!(init["sdkVersion"], sdk::version().unwrap());
    assert_eq!(init["account"]["tokenSource"], "none");
}
