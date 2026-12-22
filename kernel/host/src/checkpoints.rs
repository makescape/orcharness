//! Back to a checkpoint of a task, or a new task from one, for the window (DEV-ESC-81).
//! The rule is `orcharness-kernel-core`'s (`harness/checkpoints/`); here, the task is held for the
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
use orcharness_kernel_core::harness::{CheckpointRestored, Forked, TurnEdit};

const RUNNING: &str = "the agent is still working: wait for the end of the turn";

impl HarnessHost {
    /// Undoes the last turn or redoes an undone turn using its recorded checkpoint.
    pub fn edit_turn(&self, task_id: &str, redo: bool) -> Result<TurnEdit, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut open = None;
        let _held = self.hold(task_id, Hold::Restore, |session| {
            let Some(session) = session else {
                return Ok(());
            };
            match session.view().state {
                TaskState::Running | TaskState::Starting => {
                    Err(format!("{RUNNING} to change a turn"))
                }
                TaskState::Idle => {
                    open = Some(session.edit_turn(redo)?);
                    Ok(())
                }
                TaskState::Closed | TaskState::Failed => Ok(()),
            }
        })?;
        match open {
            Some(answer) => answer
                .recv()
                .map_err(|_| "the task closed before the turn change: try again".to_string())?,
            None => ready
                .harness
                .edit_closed_turn(task_id, redo)
                .map_err(|e| e.to_string()),
        }
    }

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
                    Err(format!("{RUNNING} to go back to a checkpoint"))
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
                "the task closed before going back to the checkpoint: try again".to_string()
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
                    Err(format!("{RUNNING} to fork this session"))
                }
                _ => Ok(()),
            }
        })?;
        // The sandbox first, as for a new task: no worktree without it.
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        if self.sessions()?.contains_key(fork_id) {
            return Err(format!("task {fork_id} already exists"));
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
    use orcharness_kernel_core::permissions::{Answer, Decision, Scope};
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn repository(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        // The protected write of the scripted agent takes a card: the project has the folder.
        std::fs::create_dir(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/ci.yml"), "ci\n").unwrap();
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
            assert!(Instant::now() < deadline, "waited in vain: {what}");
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
        std::fs::write(task.worktree.path.join("notes.txt"), "turn 1\n").unwrap();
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
            Vec::new(),
            None,
        )
        .unwrap();
        harness
            .run_turn(&mut task, "Write the notes", engine.as_mut())
            .unwrap();
        drop(engine);
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_released_worktree_keeps_its_applied_checkpoint_and_can_work_again() {
        use orcharness_kernel_core::engine::ScriptedEngine;
        use serde_json::json;

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repository(dir.path());
        let data = dir.path().join("data");
        let task_id = "desk-source-1";
        let host = HarnessHost::open(data.clone());
        let harness = &host.ready_ref().unwrap().harness;
        let worktree = data.join("worktrees").join(task_id);
        let mut task = harness.create_task(&repo, task_id, "HEAD").unwrap();
        std::fs::write(worktree.join("notes.txt"), "turn 1\n").unwrap();
        harness
            .run_turn(
                &mut task,
                "Write the notes",
                &mut ScriptedEngine::from_cells::<&str>(&[]),
            )
            .unwrap();
        harness.close_task(task).unwrap();
        let call =
            |method| crate::rpc::dispatch(&host, method, json!({"taskId": task_id})).unwrap();
        let release = || call("harness_worktree_release");
        let preview = || call("harness_worktree_release_preview");
        assert_eq!(
            release()["reason"],
            "the task has unapplied checkpoint changes"
        );
        host.apply_changes(task_id).unwrap();
        let before = call("harness_changes");
        assert!(!before["files"].as_array().unwrap().is_empty());
        let current = preview();
        assert_eq!(current["status"], "ready", "{current}");

        let journal = harness.journal();
        journal
            .append(task_id, Some(2), "turn.started", json!({}))
            .unwrap();
        assert_eq!(release()["reason"], "the task has an unfinished turn");
        journal
            .append(task_id, Some(2), "turn.interrupted", json!({}))
            .unwrap();
        let intent = journal
            .append(
                task_id,
                None,
                "task.apply_intent",
                json!({"protocol": 1, "from": before["base"], "to": before["checkpoint"]}),
            )
            .unwrap();
        assert_eq!(release()["reason"], "the task has an unresolved apply");
        journal
            .append(
                task_id,
                None,
                "task.apply_aborted",
                json!({"from": before["base"], "to": before["checkpoint"], "intentSeq": intent.seq}),
            )
            .unwrap();

        let ignore = repo.join(".git/info/exclude");
        std::fs::write(ignore, "local-cache\n").unwrap();
        for file in ["local-cache", "untracked-notes"] {
            let file = worktree.join(file);
            std::fs::write(&file, "keep these bytes").unwrap();
            assert_eq!(release()["status"], "retained");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep these bytes");
            std::fs::remove_file(file).unwrap();
        }
        let registered = || {
            let output = Command::new("git")
                .current_dir(&repo)
                .args(["worktree", "list", "--porcelain"])
                .output()
                .unwrap();
            assert!(output.status.success());
            String::from_utf8_lossy(&output.stdout).contains(task_id)
        };
        let current = preview();
        assert_eq!(current["status"], "ready", "{current}");
        assert!(worktree.exists() && registered());
        let checkpoint = release()["checkpoint"].clone();
        assert_eq!(checkpoint, before["checkpoint"]);
        assert!(!worktree.exists() && !registered());
        assert_eq!(release()["status"], "released");
        assert_eq!(call("harness_changes"), before);

        let mut task = harness.reopen_task(task_id).unwrap().task;
        assert!(registered());
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes.txt")).unwrap(),
            "turn 1\n"
        );
        assert_eq!(call("harness_changes"), before);
        std::fs::write(worktree.join("after-reopen.txt"), "turn after reopening\n").unwrap();
        harness
            .run_turn(
                &mut task,
                "Make the next change",
                &mut ScriptedEngine::from_cells::<&str>(&[]),
            )
            .unwrap();
        harness.close_task(task).unwrap();
        host.apply_changes(task_id).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("after-reopen.txt")).unwrap(),
            "turn after reopening\n"
        );
    }

    #[test]
    fn undo_redo_restore_files_transcripts_and_the_engine_recap() {
        use orcharness_kernel_core::engine::{EngineStep, ScriptedEngine};
        use orcharness_kernel_core::permissions::PermissionMode;
        use orcharness_kernel_store::transcript;
        use serde_json::json;

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let host = HarnessHost::open(data);
        let harness = &host.ready_ref().unwrap().harness;
        let repo = repository(dir.path());
        let task_id = "desk-turn-edit";
        let mut task = harness.create_task(&repo, task_id, "HEAD").unwrap();
        harness.set_mode(&mut task, PermissionMode::Full).unwrap();

        let call = |method| crate::rpc::dispatch(&host, method, json!({"taskId":task_id}));
        assert!(call("harness_undo_turn")
            .unwrap_err()
            .contains("no finished turn"));
        let (sender, receiver) = std::sync::mpsc::channel();
        host.subscribe(move |update| sender.send(update).is_ok())
            .unwrap();
        let file = task.worktree.path.join("tracked-by-turn.txt");
        std::fs::write(&file, "before first").unwrap();
        let run =
            |task: &mut orcharness_kernel_core::Task, prompt: &str, content, attached: bool| {
                let code = format!(
                    "from pathlib import Path\nPath('tracked-by-turn.txt').write_text({content:?})"
                );
                let mut engine = ScriptedEngine::new(vec![
                    EngineStep::UseTool {
                        id: "write".into(),
                        name: "run_code".into(),
                        input: json!({"code":code}),
                    },
                    EngineStep::Say {
                        text: format!("Answer to {prompt}"),
                    },
                    EngineStep::Done,
                ]);
                let attachments = if attached {
                    crate::attachments::decode(vec![crate::attachments::AttachmentInput {
                        name: "note.txt".into(),
                        content: "data:text/plain;base64,aGk=".into(),
                    }])
                    .unwrap()
                } else {
                    Vec::new()
                };
                let turn = Turn {
                    consigne: prompt.into(),
                    attachments,
                    ..Turn::mail()
                };
                crate::session::run_with_images(harness, task, &mut engine, turn, None, false)
                    .unwrap();
            };
        run(&mut task, "first message", "first turn", false);
        std::fs::write(&file, "between turns").unwrap();
        run(&mut task, "second message", "second turn", true);
        let attachment_dir = task.worktree.path.join(".orcharness-attachments");
        assert!(attachment_dir.exists());
        harness.close_task(task).unwrap();

        assert_eq!(
            call("harness_undo_turn").unwrap(),
            json!({"turn":2,"prompt":"second message"})
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "between turns");
        assert!(attachment_dir.exists());
        let read = || serde_json::to_string(&host.transcript(task_id).unwrap()).unwrap();
        assert!(!read().contains("second message"));
        assert!(read().contains("first message"));
        let recap = harness.engine_restart_recap(task_id).unwrap();
        assert!(recap.contains("first message") && !recap.contains("second message"));
        let journal = harness.journal().task_events(task_id).unwrap();
        assert_eq!(
            transcript::verify(harness.transcripts().dir(), task_id, &journal).unwrap(),
            transcript::Sync::InSync
        );
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, crate::hub::Update::TranscriptChanged { .. }))
            .unwrap();
        let json = serde_json::to_value(update).unwrap();
        assert_eq!(json["type"], "transcriptChanged");
        assert_eq!(json["taskId"], task_id);
        assert_eq!(json["turn"], 2);
        assert_eq!(json["reverted"], true);
        assert!(json["seq"].as_i64().unwrap() > 0);
        assert_eq!(call("harness_undo_turn").unwrap()["turn"], 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before first");
        assert!(!read().contains("first message"));
        assert_eq!(call("harness_redo_turn").unwrap()["turn"], 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "between turns");
        assert_eq!(call("harness_redo_turn").unwrap()["turn"], 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second turn");
        assert!(attachment_dir.exists());
        assert!(read().contains("second message"));

        call("harness_undo_turn").unwrap();
        let mut task = harness.reopen_task(task_id).unwrap().task;
        run(&mut task, "third message", "replacement turn", false);
        harness.close_task(task).unwrap();
        assert!(call("harness_redo_turn")
            .unwrap_err()
            .contains("no turn to redo"));
        assert!(!read().contains("second message"));

        // A journal can still name a checkpoint whose Git object was lost.
        let journal = harness.journal();
        for (kind, payload) in [
            (
                "checkpoint.before_turn",
                json!({"commit":"0123456789abcdef0123456789abcdef01234567"}),
            ),
            ("turn.started", json!({"consigne":"Former message"})),
            ("turn.finished", json!({})),
        ] {
            journal.append(task_id, Some(4), kind, payload).unwrap();
        }
        let refused = call("harness_undo_turn").unwrap_err();
        assert!(
            refused.contains("the turn's checkpoint is gone"),
            "{refused}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "replacement turn");
    }

    /// The window's path end to end: a fork made from the turn of its source, then opened by
    /// its first message on a scripted agent, which reads the recap of the source; while that
    /// turn runs, neither a restore nor another fork goes; between turns, back to the start
    /// of the fork, then undone by its backup.
    #[test]
    fn a_fork_opens_on_its_recap_and_goes_back_between_turns_only() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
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
        assert!(unknown.contains("turn 7"), "{unknown}");
        let fork = host.fork_task("desk-source-1", "1", "desk-fork-1").unwrap();
        assert_eq!(
            (fork.task_id.as_str(), fork.source.as_str(), fork.turn),
            ("desk-fork-1", "desk-source-1", Some(1))
        );
        assert!(fork.worktree && !fork.checkpoint.is_empty());
        assert_eq!(
            PathBuf::from(&fork.repo),
            orcharness_kernel_platform::canonicalize(&repo).unwrap()
        );
        let worktree = data.join("worktrees").join("desk-fork-1");
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes.txt")).unwrap(),
            "turn 1\n"
        );

        // Its first message reopens it: the engine is told the turns of its source.
        let log = dir.path().join("fork.log");
        let turn = Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: "Continue".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        };
        host.resume(
            "desk-fork-1".into(),
            engines::scripted("protected", &log),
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
        wait_for("a card of the fork's turn", || !waiting().is_empty());
        let refused = host.compact("desk-fork-1").unwrap_err();
        assert!(refused.contains("still working"), "{refused}");
        let refused = host.edit_turn("desk-fork-1", false).unwrap_err();
        assert!(refused.contains("still working"), "{refused}");
        let refused = host.restore_checkpoint("desk-fork-1", "base").unwrap_err();
        assert!(refused.contains("still working"), "{refused}");
        let refused = host
            .fork_task("desk-fork-1", "base", "desk-fork-2")
            .unwrap_err();
        assert!(refused.contains("still working"), "{refused}");
        wait_for("the end of the fork's turn", || {
            for card in waiting() {
                let allow = Answer {
                    decision: Decision::Allow,
                    scope: Scope::Once,
                };
                let _ = host.answer(&card.id, allow);
            }
            state(&host, "desk-fork-1") == Some(TaskState::Idle)
        });
        assert!(worktree.join("hello.txt").exists(), "the turn wrote");

        let prompt = first_prompt(&log);
        assert!(
            prompt.contains(
                "This task is a fork of task desk-source-1, started from the checkpoint of turn 1"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains("Turn 1 request:\nWrite the notes"),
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
        wait_for("the fork's close", || {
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
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: "suite".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        };
        assert_eq!(host.send(task, turn).unwrap_err(), refusal);
        drop(held);
        assert_ne!(host.restore_checkpoint(task, "base").unwrap_err(), refusal);
    }
}
