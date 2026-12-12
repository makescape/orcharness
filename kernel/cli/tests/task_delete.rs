use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::{Harness, HarnessConfig, NullSink};
use serde_json::json;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

fn delete(data: &Path, task: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
        .args(["task", "delete", task, "--data"])
        .arg(data)
        .env("ORCHARNESS_KERNEL_SANDBOX", "none")
        .output()
        .unwrap()
}

#[test]
fn deleting_an_unknown_task_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = delete(dir.path(), "unknown");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("unknown is not in the journal"), "{error}");
}

#[test]
fn task_mutations_refuse_the_daemons_instance_lock() {
    use orcharness_kernel_host::daemon::{instance, local};

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let shared = local::hold_in_process(data).unwrap().unwrap();
    let result = delete(data, "busy-1");
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("daemon or another harness holds"));
    shared.unlock().unwrap();
    let held = instance::try_hold(&local::lock(data)).unwrap().unwrap();
    for action in [
        &["delete", "busy-1"][..],
        &["restore", "busy-1", "base"][..],
        &["fork", "busy-1", "base"][..],
        &["rebase", "busy-1"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
            .arg("task")
            .args(action)
            .arg("--data")
            .arg(data)
            .env("ORCHARNESS_KERNEL_SANDBOX", "none")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{action:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("daemon or another harness holds"),
            "{action:?}: {output:?}"
        );
    }
    held.unlock().unwrap();
    let next = delete(data, "busy-1");
    assert!(String::from_utf8_lossy(&next.stderr).contains("busy-1 is not in the journal"));
}

#[test]
fn task_delete_refuses_an_open_turn_and_removes_a_finished_task() {
    if orcharness_kernel::sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &["commit", "--allow-empty", "-qm", "base"],
    ] {
        assert!(Command::new("git")
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.test",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    let data = dir.path().join("data");
    let harness = Harness::open(
        HarnessConfig::new(&data),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let id = "run-cli-delete";
    let task = harness.create_task(&repo, id, "HEAD").unwrap();
    let worktree = task.worktree.path.clone();
    harness.close_task(task).unwrap();
    let transcript = data.join("transcripts").join(format!("{id}.jsonl"));
    let scratch = data.join("scratch").join(id);
    let journal = harness.journal();
    journal
        .append(id, Some(1), "turn.started", json!({}))
        .unwrap();
    assert!(worktree.is_dir() && scratch.is_dir() && transcript.is_file());
    let refused = delete(&data, id);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains("turn 1 of this task is not finished"),
        "{error}"
    );
    assert!(worktree.is_dir() && scratch.is_dir() && transcript.is_file());

    journal
        .append(id, Some(1), "turn.finished", json!({}))
        .unwrap();
    let deleted = delete(&data, id);
    assert!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    let receipt = String::from_utf8_lossy(&deleted.stdout);
    assert!(receipt.contains("Task run-cli-delete deleted"), "{receipt}");
    assert!(
        receipt.contains("checkpoints, transcript and journal"),
        "{receipt}"
    );
    assert!(!worktree.exists() && !scratch.exists() && !transcript.exists());
    assert!(journal.task_events(id).unwrap().is_empty());
    assert!(repo.join(".git").is_dir());
}
