use serde_json::json;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use termorcharness::permissions::{Decision, StaticApprover};
use termorcharness::{Harness, HarnessConfig, NullSink};

fn delete(data: &Path, task: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_termorcharness"))
        .args(["task", "delete", task, "--data"])
        .arg(data)
        .env("TERMORCHARNESS_SANDBOX", "none")
        .output()
        .unwrap()
}

#[test]
fn deleting_an_unknown_task_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = delete(dir.path(), "unknown");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("unknown est absente du journal"), "{error}");
}

#[test]
fn task_delete_refuses_an_open_turn_and_removes_a_finished_task() {
    if termorcharness::sandbox::testing::backend_or_skip().is_none() {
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
        error.contains("le tour 1 de cette tâche n'est pas fini"),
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
    assert!(
        receipt.contains("Tâche run-cli-delete supprimée"),
        "{receipt}"
    );
    assert!(
        receipt.contains("checkpoints, transcription et journal"),
        "{receipt}"
    );
    assert!(!worktree.exists() && !scratch.exists() && !transcript.exists());
    assert!(journal.task_events(id).unwrap().is_empty());
    assert!(repo.join(".git").is_dir());
}
