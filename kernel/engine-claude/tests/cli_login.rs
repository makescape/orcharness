//! Live check of the CLI's login (`AccountId::cli`, `~/.claude`, real HOME) under
//! the engine sandbox: needs `claude auth login` in a terminal, reads the quotas
//! (`get_usage`, no inference) and spends one tiny Haiku turn in plan mode, where
//! Claude Code asks `can_use_tool` before `run_code`.
//! `cargo test -p orcharness-kernel-engine-claude --test cli_login -- --ignored --nocapture`
//! Seatbelt denials, if any: `log show --last 5m --predicate 'sender == "Sandbox"'`.
#![cfg(target_os = "macos")]
use orcharness_kernel_core::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
use orcharness_kernel_engine_claude::accounts::AccountId;
use orcharness_kernel_engine_claude::engine::{probe, ClaudeEngine};
use orcharness_kernel_engine_claude::{ClaudeConfig, EngineSandbox};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

#[test]
#[ignore = "a Haiku turn on the CLI login (~/.claude)"]
fn the_cli_login_runs_a_plan_turn_under_the_engine_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut config = ClaudeConfig::for_account(&data, &AccountId::cli());
    // What `engine_sandbox` of orcharness-kernel-core gives with the flag on.
    config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: vec![data.join("worktrees")],
        denied: Vec::new(),
    });
    config.model = Some("haiku".into());

    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    ] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let harness = Harness::open(
        HarnessConfig::new(data.clone()),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness
        .create_task_with(&repo, "cli-1", "HEAD", PermissionMode::Plan, Some("cli"))
        .unwrap();

    let account = probe(config.clone(), &task.worktree.path).unwrap();
    eprintln!(
        "account: {:?} {:?}, quotas: {}",
        account.subscription,
        account.organization,
        account.rate_limits.is_some()
    );
    assert!(account.subscription.is_some(), "{account:?}");

    let mut engine = ClaudeEngine::connect(config, Duration::from_secs(120))
        .expect("`claude auth login` in a terminal first");
    engine.set_cwd(task.worktree.path.clone());
    let summary = harness
        .run_turn(
            &mut task,
            "Call run_code once with print('OK'), then reply with the single word OK.",
            &mut engine,
        )
        .unwrap();
    eprintln!("reply: {:?}", summary.messages);
    let kinds: Vec<String> = harness
        .journal()
        .events("cli-1", 0, 1000)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(summary.executed, 1, "{kinds:?}");
    assert!(
        !kinds.iter().any(|k| k == "engine.claude.declined"),
        "{kinds:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "engine.claude.context"),
        "{kinds:?}"
    );
    harness.close_task(task).unwrap();
}
