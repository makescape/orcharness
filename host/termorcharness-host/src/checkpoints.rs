//! Back to a checkpoint of a task, or a new task from one, for the window (DEV-ESC-81).
//! The rule is `termorcharness-core`'s (`harness/checkpoints/`); here, the task is held for the
//! time of the operation, like a deletion, and never touched while a turn runs.
//!
//! An open task is restored by the thread that owns it, between two turns; a closed one,
//! or one of an earlier launch, by the harness, which reopens it for that. A fork is
//! closed once made: its first message reopens it, and its engine starts from the recap
//! of the source up to the checkpoint.

use crate::api::ForkView;
use crate::hub::TaskState;
use crate::sessions::Hold;
use crate::HarnessHost;
use termorcharness_core::harness::{CheckpointRestored, Forked};

const RUNNING: &str = "l’agent travaille encore : attends la fin du tour";

impl HarnessHost {
    /// Brings the folder of `task_id` back to `checkpoint` (a turn, `base`, or a commit
    /// its journal names), after a backup of the folder as it is: restoring that backup
    /// undoes it. Refused while a turn runs, or while the task is held for another reason.
    pub fn restore_checkpoint(
        &self,
        task_id: &str,
        checkpoint: &str,
    ) -> Result<CheckpointRestored, String> {
        let ready = self.ready_ref()?;
        let mut open = None;
        let _held = self.hold(task_id, Hold::Restore, |session| {
            let Some(session) = session else {
                return Ok(());
            };
            match session.view().state {
                TaskState::Running | TaskState::Starting => {
                    Err(format!("{RUNNING} pour revenir à un checkpoint"))
                }
                TaskState::Idle => {
                    open = Some(session.restore(checkpoint)?);
                    Ok(())
                }
                TaskState::Closed | TaskState::Failed => Ok(()),
            }
        })?;
        match open {
            Some(answer) => answer.recv().map_err(|_| {
                "la tâche s’est fermée avant le retour au checkpoint : réessaie".to_string()
            })?,
            None => ready
                .harness
                .restore_task(task_id, checkpoint)
                .map_err(|e| e.to_string()),
        }
    }

    /// Starts `fork_id` from `checkpoint` of `task_id`, with its mode, account and the
    /// recap of its turns up to there, then closes it: its first message reopens it.
    /// Refused while a turn of the source runs: the window offers it between turns only.
    pub fn fork_task(
        &self,
        task_id: &str,
        checkpoint: &str,
        fork_id: &str,
    ) -> Result<ForkView, String> {
        let ready = self.ready_ref()?;
        let _held = self.hold(task_id, Hold::Fork, |session| {
            match session.map(|s| s.view().state) {
                Some(TaskState::Running | TaskState::Starting) => {
                    Err(format!("{RUNNING} pour forker cette session"))
                }
                _ => Ok(()),
            }
        })?;
        // The sandbox first, as for a new task: no worktree without it.
        termorcharness_sandbox::require().map_err(|e| e.to_string())?;
        if self.sessions()?.contains_key(fork_id) {
            return Err(format!("la tâche {fork_id} existe déjà"));
        }
        let Forked { task, .. } = ready
            .harness
            .fork_task(task_id, checkpoint, fork_id)
            .map_err(|e| e.to_string())?;
        let started = ready
            .harness
            .journal()
            .task_events(fork_id)
            .map_err(|e| e.to_string())?;
        let origin = started
            .iter()
            .find(|e| e.kind == "task.created")
            .map(|e| e.payload["forkedFrom"].clone())
            .unwrap_or_default();
        let view = ForkView {
            task_id: fork_id.to_owned(),
            source: task_id.to_owned(),
            checkpoint: origin["checkpoint"].as_str().unwrap_or_default().to_owned(),
            turn: origin["turn"].as_u64().and_then(|n| u32::try_from(n).ok()),
            repo: task.worktree.repo.display().to_string(),
            worktree: task.worktree.repo != task.worktree.path,
        };
        ready.harness.close_task(task).map_err(|e| e.to_string())?;
        Ok(view)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::attachments::Turn;
    use crate::engines;
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use termorcharness_core::permissions::{Answer, Decision, Scope};

    fn repository(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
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
        repo
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "attendu en vain : {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn state(host: &HarnessHost, task_id: &str) -> Option<TaskState> {
        host.sessions()
            .unwrap()
            .get(task_id)
            .map(|s| s.view().state)
    }

    /// What the scripted agent received with its first `session/prompt`.
    fn first_prompt(log: &Path) -> String {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|entry| entry["received"] == "session/prompt")
            .map(|entry| {
                entry["params"]["prompt"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }

    /// The source: one turn of a scripted agent, which leaves `notes.txt` in its checkpoint.
    fn source_with_a_turn(host: &HarnessHost, repo: &Path, data: &Path, log: &Path) {
        let harness = Arc::clone(&host.ready_ref().unwrap().harness);
        let mut task = harness.create_task(repo, "desk-source-1", "HEAD").unwrap();
        std::fs::write(task.worktree.path.join("notes.txt"), "tour 1\n").unwrap();
        let mut engine = engines::connect(
            engines::scripted("text", log),
            &engines::EngineIdentity::default(),
            data,
            &host.ready_ref().unwrap().flags,
            &task.worktree.path,
            None,
            None,
            false,
            false,
            false,
            None,
        )
        .unwrap();
        harness
            .run_turn(&mut task, "Écris les notes", engine.as_mut())
            .unwrap();
        drop(engine);
        harness.close_task(task).unwrap();
    }

    /// The window's path end to end: a fork made from the turn of its source, then opened by
    /// its first message on a scripted agent, which reads the recap of the source; while that
    /// turn runs, neither a restore nor another fork goes; between turns, back to the start
    /// of the fork, then undone by its backup.
    #[test]
    fn a_fork_opens_on_its_recap_and_goes_back_between_turns_only() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        if termorcharness_kernel::find_python().is_none() {
            termorcharness_sandbox::testing::skip(
                "l’agent scripté est un script Python 3, introuvable ici",
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = repository(dir.path());
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data.clone());
        source_with_a_turn(&host, &repo, &data, &dir.path().join("source.log"));

        let unknown = host
            .fork_task("desk-source-1", "7", "desk-fork-0")
            .unwrap_err();
        assert!(unknown.contains("le tour 7"), "{unknown}");
        let fork = host.fork_task("desk-source-1", "1", "desk-fork-1").unwrap();
        assert_eq!(
            (fork.task_id.as_str(), fork.source.as_str(), fork.turn),
            ("desk-fork-1", "desk-source-1", Some(1))
        );
        assert!(fork.worktree && !fork.checkpoint.is_empty());
        assert_eq!(
            PathBuf::from(&fork.repo),
            termorcharness_platform::canonicalize(&repo).unwrap()
        );
        let worktree = data.join("worktrees").join("desk-fork-1");
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes.txt")).unwrap(),
            "tour 1\n"
        );

        // Its first message reopens it: the engine is told the turns of its source.
        let log = dir.path().join("fork.log");
        let turn = Turn {
            runtime: None,
            review: None,
            request_review: false,
            consigne: "Continue".into(),
            attachments: Vec::new(),
            model: None,
            permission_mode: None,
        };
        host.resume(
            "desk-fork-1".into(),
            engines::scripted("tool", &log),
            None,
            None,
            turn,
            false,
        )
        .unwrap();
        let approver = &host.ready_ref().unwrap().approver;
        let waiting = || {
            approver
                .waiting()
                .into_iter()
                .filter(|card| card.task_id == "desk-fork-1")
                .collect::<Vec<_>>()
        };
        wait_for("une carte du tour du fork", || !waiting().is_empty());
        let refused = host.restore_checkpoint("desk-fork-1", "base").unwrap_err();
        assert!(refused.contains("travaille encore"), "{refused}");
        #[cfg(feature = "orchestration")]
        {
            let error = crate::rpc::dispatch(
                &host,
                "harness_plan_assembly",
                serde_json::json!({"taskId":"desk-fork-1","action":"reconcile"}),
            )
            .unwrap_err();
            assert!(error.contains("travaille encore"), "{error}");
        }
        let refused = host
            .fork_task("desk-fork-1", "base", "desk-fork-2")
            .unwrap_err();
        assert!(refused.contains("travaille encore"), "{refused}");
        wait_for("la fin du tour du fork", || {
            for card in waiting() {
                let allow = Answer {
                    decision: Decision::Allow,
                    scope: Scope::Once,
                };
                let _ = host.answer(&card.id, allow);
            }
            state(&host, "desk-fork-1") == Some(TaskState::Idle)
        });
        assert!(worktree.join("hello.txt").exists(), "le tour a écrit");
        #[cfg(feature = "orchestration")]
        {
            for task in ["desk-fork-1", "desk-source-1"] {
                assert_eq!(
                    crate::rpc::dispatch(
                        &host,
                        "harness_plan_assembly",
                        serde_json::json!({"taskId":task,"action":"reconcile"})
                    )
                    .unwrap(),
                    serde_json::json!("nothing_pending")
                );
            }
        }

        let prompt = first_prompt(&log);
        assert!(
            prompt.contains(
                "This task is a fork of task desk-source-1, started from the checkpoint of turn 1"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains("Turn 1 request:\nÉcris les notes"),
            "{prompt}"
        );
        assert!(!prompt.contains("reopened"), "{prompt}");

        // Between turns: back to the start of the fork, the project's commit, by its thread.
        let restored = host.restore_checkpoint("desk-fork-1", "base").unwrap();
        assert_eq!(restored.turn, Some(0));
        assert!(!worktree.join("hello.txt").exists());
        assert!(!worktree.join("notes.txt").exists());
        assert_eq!(state(&host, "desk-fork-1"), Some(TaskState::Idle));
        // Its backup undoes it.
        host.restore_checkpoint("desk-fork-1", &restored.backup)
            .unwrap();
        assert!(worktree.join("hello.txt").exists());
        assert!(worktree.join("notes.txt").exists());
        // The source, closed, goes back too, reopened for it by the harness.
        let source = host.restore_checkpoint("desk-source-1", "base").unwrap();
        assert_eq!(source.turn, Some(0));

        host.close("desk-fork-1").unwrap();
        wait_for("la fermeture du fork", || {
            state(&host, "desk-fork-1") == Some(TaskState::Closed)
        });
    }

    #[test]
    fn a_held_task_is_neither_restored_forked_sent_to_nor_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "desk-held-1";
        let held = host.hold(task, Hold::Restore, |_| Ok(())).unwrap();
        let refusal = Hold::Restore.refusal(task);
        assert_eq!(host.restore_checkpoint(task, "base").unwrap_err(), refusal);
        assert_eq!(
            host.fork_task(task, "base", "desk-held-2").unwrap_err(),
            refusal
        );
        assert_eq!(host.delete(task).unwrap_err(), refusal);
        let turn = Turn {
            runtime: None,
            review: None,
            request_review: false,
            consigne: "suite".into(),
            attachments: Vec::new(),
            model: None,
            permission_mode: None,
        };
        assert_eq!(host.send(task, turn).unwrap_err(), refusal);
        drop(held);
        assert_ne!(host.restore_checkpoint(task, "base").unwrap_err(), refusal);
    }
}
