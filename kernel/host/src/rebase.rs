//! A task's change replayed on the project's current commit, for a caller of
//! the host (flag `changes.rebase`, phase 1: no RPC method yet). The rule is
//! `orcharness-kernel-core`'s (`harness/rebase/`); here, as for a restore, the task is held
//! for the time of the operation and never touched while a turn runs. An open
//! task is rebased by the thread that owns it, between two turns; a closed one
//! by the harness, which reopens it for that.

use crate::hub::TaskState;
use crate::sessions::Hold;
use crate::HarnessHost;
use orcharness_kernel_core::harness::Rebased;

impl HarnessHost {
    /// Replays the change of `task_id` on the project's current commit, after a
    /// backup checkpoint: restoring it undoes this. A conflict changes nothing
    /// unless `with_conflicts`, which lays the conflicts out in the task's folder.
    /// Refused while a turn runs, while the task is held for another reason, and
    /// with the flag `changes.rebase` off.
    pub fn rebase_task(&self, task_id: &str, with_conflicts: bool) -> Result<Rebased, String> {
        let ready = self.ready_ref()?;
        let mut open = None;
        let _held = self.hold(task_id, Hold::Rebase, |session| {
            let Some(session) = session else {
                return Ok(());
            };
            match session.view().state {
                TaskState::Running | TaskState::Starting => Err(
                    "the agent is still working: wait for the end of the turn to replay its changes"
                        .to_string(),
                ),
                TaskState::Idle => {
                    open = Some(session.rebase(with_conflicts)?);
                    Ok(())
                }
                TaskState::Closed | TaskState::Failed => Ok(()),
            }
        })?;
        match open {
            Some(answer) => answer.recv().map_err(|_| {
                "the task closed before the replay on the project: try again".to_string()
            })?,
            None => ready
                .harness
                .rebase_task(task_id, with_conflicts)
                .map_err(|e| e.to_string()),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;

    fn git(repo: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A closed task goes through the harness, which reopens it; the flag is read from
    /// the machine's `flags.json`, off by default.
    #[test]
    fn a_closed_task_is_rebased_by_the_harness_and_only_with_the_flag() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let task_off = |data: &Path, id: &str| {
            let host = HarnessHost::open(data.to_path_buf());
            let harness = Arc::clone(&host.ready_ref().unwrap().harness);
            let task = harness.create_task(&repo, id, "HEAD").unwrap();
            std::fs::write(task.worktree.path.join("t.txt"), "t\n").unwrap();
            harness.close_task(task).unwrap();
            host
        };

        let off = task_off(&dir.path().join("off"), "desk-off-1");
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "moved"]);
        let refused = off.rebase_task("desk-off-1", false).unwrap_err();
        assert!(refused.contains("changes.rebase"), "{refused}");

        let data = dir.path().join("on");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("flags.json"), r#"{ "changes.rebase": true }"#).unwrap();
        let host = HarnessHost::open(data.clone());
        let harness = Arc::clone(&host.ready_ref().unwrap().harness);
        let task = harness.create_task(&repo, "desk-on-1", "HEAD~1").unwrap();
        std::fs::write(task.worktree.path.join("t.txt"), "t\n").unwrap();
        harness.close_task(task).unwrap();
        let rebased = host.rebase_task("desk-on-1", false).unwrap();
        assert!(rebased.conflicts.is_empty());
        assert_eq!(rebased.changes.len(), 1, "{:?}", rebased.changes);
        let changes = crate::changes::task_changes(harness.journal(), "desk-on-1").unwrap();
        assert_eq!(changes.base, rebased.new_base, "the changes view follows");
        assert_eq!(changes.files.len(), 1);
        let again = host.rebase_task("desk-on-1", false).unwrap_err();
        assert!(again.contains("nothing to do"), "{again}");
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !done() {
            assert!(
                std::time::Instant::now() < deadline,
                "waited in vain: {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn state(host: &HarnessHost, task_id: &str) -> Option<TaskState> {
        host.sessions()
            .unwrap()
            .get(task_id)
            .map(|s| s.view().state)
    }

    fn rebase_events(host: &HarnessHost, task_id: &str) -> Vec<String> {
        let harness = &host.ready_ref().unwrap().harness;
        harness
            .journal()
            .task_events(task_id)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind.starts_with("task.rebase"))
            .map(|e| e.kind)
            .collect()
    }

    /// An open session: refused while its turn runs (nothing journaled, nothing
    /// changed), then rebased by its own thread once idle; it stays open and idle,
    /// its folder and the changes view follow the new base, and its next turn runs.
    #[test]
    fn an_open_session_is_rebased_between_turns_only() {
        use crate::attachments::Turn;
        use crate::engines;
        use orcharness_kernel_core::flags::{write_file, Flag};
        use orcharness_kernel_core::permissions::{Answer, Decision, Scope};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        // The protected write of the scripted agent takes a card: the project has the folder.
        std::fs::create_dir(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/ci.yml"), "ci\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let data = dir.path().join("data");
        engines::unsandboxed(&data);
        write_file(&data, Flag::ChangesRebase, Some(true)).unwrap();
        let host = HarnessHost::open(data.clone());
        let harness = Arc::clone(&host.ready_ref().unwrap().harness);
        let task_id = "desk-open-1";
        let task = harness.create_task(&repo, task_id, "HEAD").unwrap();
        let worktree = task.worktree.path.clone();
        std::fs::write(worktree.join("t.txt"), "t\n").unwrap();
        harness.close_task(task).unwrap();

        let turn = |consigne: &str| Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: consigne.into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        };
        let log = dir.path().join("agent.log");
        host.resume(
            task_id.into(),
            engines::scripted("protected", &log),
            None,
            None,
            turn("Write"),
            false,
        )
        .unwrap();
        let approver = &host.ready_ref().unwrap().approver;
        let waiting = || {
            approver
                .waiting()
                .into_iter()
                .filter(|card| card.task_id == task_id)
                .collect::<Vec<_>>()
        };
        wait_for("a card of the turn", || !waiting().is_empty());
        // The project moves while the turn waits for its card.
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "moved"]);
        let refused = host.rebase_task(task_id, false).unwrap_err();
        assert!(refused.contains("still working"), "{refused}");
        assert!(
            rebase_events(&host, task_id).is_empty(),
            "nothing journaled"
        );
        assert!(!worktree.join("b.txt").exists(), "nothing written");

        wait_for("the end of the turn", || {
            for card in waiting() {
                let allow = Answer {
                    decision: Decision::Allow,
                    scope: Scope::Once,
                };
                let _ = host.answer(&card.id, allow);
            }
            state(&host, task_id) == Some(TaskState::Idle)
        });
        assert!(worktree.join("hello.txt").exists(), "the turn wrote");

        let rebased = host.rebase_task(task_id, false).unwrap();
        assert!(rebased.conflicts.is_empty());
        assert_eq!(state(&host, task_id), Some(TaskState::Idle), "still open");
        assert_eq!(rebase_events(&host, task_id), ["task.rebased"]);
        assert_eq!(
            std::fs::read_to_string(worktree.join("b.txt")).unwrap(),
            "b\n"
        );
        assert!(worktree.join("t.txt").exists() && worktree.join("hello.txt").exists());
        let changes = crate::changes::task_changes(harness.journal(), task_id).unwrap();
        assert_eq!(changes.base, rebased.new_base, "the changes view follows");
        let mut files: Vec<String> = changes.files.iter().map(|f| f.path.clone()).collect();
        files.sort();
        assert_eq!(files, [".github/test.txt", "hello.txt", "t.txt"]);

        // The next turn runs on the rebased folder.
        host.send(task_id, turn("Again")).unwrap();
        wait_for("the next turn", || {
            for card in waiting() {
                let allow = Answer {
                    decision: Decision::Allow,
                    scope: Scope::Once,
                };
                let _ = host.answer(&card.id, allow);
            }
            state(&host, task_id) == Some(TaskState::Idle)
                && harness
                    .journal()
                    .task_events(task_id)
                    .unwrap()
                    .iter()
                    .filter(|e| e.kind == "turn.finished")
                    .count()
                    == 2
        });
        let again = host.rebase_task(task_id, false).unwrap_err();
        assert!(again.contains("nothing to do"), "{again}");
        host.close(task_id).unwrap();
        wait_for("the close", || {
            state(&host, task_id) == Some(TaskState::Closed)
        });
    }
}
