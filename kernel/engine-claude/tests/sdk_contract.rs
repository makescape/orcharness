//! Public SDK handshake with a signed-out CLI: no model request or subscription.
use orcharness_kernel_engine_claude::{
    engine::mcp_reply, sdk, stream::ClaudeProcess, ClaudeConfig,
};
use serde_json::json;
use std::time::Duration;

#[test]
fn sdk_bridge_preserves_the_signed_out_control_contract() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ClaudeConfig::isolated(data.path());
    // As `contract.rs`: the expected version kept by the native installer, by default.
    if std::env::var_os("ORCHARNESS_KERNEL_CLAUDE").is_none() {
        let expected = std::env::var("ORCHARNESS_KERNEL_CLAUDE_CONTRACT_VERSION")
            .unwrap_or_else(|_| orcharness_kernel_engine_claude::CLAUDE_VERSION.into());
        if let Some(kept) = orcharness_kernel_engine_claude::native_installer_version(&expected) {
            config.program = vec![kept.into_os_string()];
        }
    }
    let bridge = match sdk::program(data.path()) {
        Ok(bridge) => bridge,
        Err(error) => {
            orcharness_kernel_sandbox::testing::skip(format_args!(
                "{error} Build kernel/claude-sdk first and set ORCHARNESS_KERNEL_CLAUDE_SDK"
            ));
            return;
        }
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
                    let response = mcp_reply(&message["request"]["message"], &Default::default());
                    process.respond(&message["request_id"], json!({"mcp_response":response}))?;
                    return Ok(true);
                }
                Ok(false)
            },
        )
        .unwrap();
    assert_eq!(init["bridgeVersion"], sdk::PROTOCOL_VERSION);
    assert_eq!(init["sdkVersion"], sdk::version().unwrap());
    assert_eq!(init["account"]["tokenSource"], "none");
    // Exercise both an explicit window and removal of session overrides
    // without sending a user message or writing a provider configuration.
    for (enabled, window) in [(Some(false), None), (None, Some(500000)), (None, None)] {
        process
            .control(
                json!({"subtype":"apply_flag_settings","settings":{
                    "autoCompactEnabled":enabled,"autoCompactWindow":window,
                    "precomputeCompactionEnabled":enabled,"idleCompaction":enabled
                }}),
                Duration::from_secs(30),
                &mut |_, _| Ok(false),
            )
            .unwrap();
    }
}
