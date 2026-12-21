//! The CLI's login under the engine sandbox (Seatbelt): Claude Code saves
//! `~/.claude.json` under a lock directory `~/.claude.json.lock`, through a new
//! sibling `~/.claude.json.tmp.<pid>.<hex>` renamed over it (2.1.319). The profile
//! must allow that family of names, and nothing else of the home.
//!
//! One test in its own binary: it points `HOME` at a temporary folder.
#![cfg(target_os = "macos")]
use orcharness_kernel_engine_claude::accounts::AccountId;
use orcharness_kernel_engine_claude::{ClaudeConfig, EngineSandbox};

#[test]
fn the_cli_login_saves_its_config_like_claude_code_and_nothing_else_of_the_home() {
    if !orcharness_kernel_sandbox::testing::seatbelt_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude.json"), "{}").unwrap();
    std::fs::write(home.join("secret.txt"), "secret").unwrap();
    std::env::set_var("HOME", &home);

    let mut config = ClaudeConfig::for_account(&dir.path().join("data"), &AccountId::cli());
    config.program = vec!["/bin/sh".into()];
    config.sandbox = Some(EngineSandbox::default());
    let run = |script: &str| {
        let output = config
            .base_command()
            .unwrap()
            .args(["-c", script])
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    // The steps of Claude Code's `saveGlobalConfig`, with an exclusive create.
    let (saved, stderr) = run("set -eC
        mkdir -p \"$HOME\"
        mkdir \"$HOME/.claude.json.lock\"
        echo '{\"n\":1}' > \"$HOME/.claude.json.tmp.42.0a1b2c3d4e5f\"
        mv \"$HOME/.claude.json.tmp.42.0a1b2c3d4e5f\" \"$HOME/.claude.json\"
        rmdir \"$HOME/.claude.json.lock\"
        mkdir -p \"$HOME/.claude/backups\"");
    assert!(saved, "{stderr}");
    assert_eq!(
        std::fs::read_to_string(home.join(".claude.json")).unwrap(),
        "{\"n\":1}\n"
    );

    for script in [
        "cat \"$HOME/secret.txt\"",
        "echo x > \"$HOME/secret.txt\"",
        "echo x > \"$HOME/.claude.jsonx\"",
        "echo x > \"$HOME/other.json\"",
        "mkdir \"$HOME/.claude.json.lock\" && mkdir \"$HOME/.claude.json.lock/inside\"",
    ] {
        let (ok, _) = run(script);
        assert!(!ok, "allowed: {script}");
    }
    assert_eq!(
        std::fs::read_to_string(home.join("secret.txt")).unwrap(),
        "secret"
    );
    assert!(!home.join(".claude.jsonx").exists() && !home.join("other.json").exists());
}
