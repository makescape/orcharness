//! Live check of a sandboxed Claude Code on termorcharness's own login: needs a login
//! in `claude-home`, and spends one minimal request.
//! `cargo test -p termorcharness-engine-claude --test own_login -- --ignored`
use termorcharness_engine_claude::{auth, ClaudeConfig, EngineSandbox};

#[test]
#[ignore = "envoie une requête minimale avec le compte de termorcharness"]
fn a_sandboxed_claude_reads_its_own_login_without_a_token_from_termorcharness() {
    let mut config = ClaudeConfig::isolated(&termorcharness_platform::default_data_dir());
    config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: Vec::new(),
        denied: Vec::new(),
    });

    let status = auth::status(&config).unwrap();
    assert!(
        status.logged_in,
        "se connecter d'abord à Claude dans termorcharness"
    );

    let mut command = config.base_command().unwrap();
    assert!(!command
        .get_envs()
        .any(|(key, value)| key == "CLAUDE_CODE_OAUTH_TOKEN" && value.is_some()));
    let output = command
        .args([
            "-p",
            "Reply with ok",
            "--model",
            "haiku",
            "--max-turns",
            "1",
        ])
        .args([
            "--output-format",
            "json",
            "--tools",
            "",
            "--strict-mcp-config",
        ])
        .args(["--setting-sources", "", "--no-session-persistence"])
        .output()
        .unwrap();

    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!("{}", String::from_utf8_lossy(&output.stderr));
    });
    assert_eq!(result["is_error"], false, "{}", result["result"]);
}
