//! A proposed Plan-mode turn and the immutable revision it describes.

use super::{Harness, HarnessError, Task, TurnSummary};
use crate::permissions::PermissionMode;
use orcharness_kernel_git::{read_history, GitError};
use serde_json::json;
use std::path::Path;

const MAX_PLAN_BYTES: usize = 48 * 1024;
const MAX_NOTE_BYTES: usize = 4096;

impl Harness {
    pub(super) fn record_plan_proposal(
        &self,
        task: &Task,
        engine: &str,
        summary: &TurnSummary,
    ) -> Result<(), HarnessError> {
        if task.mode() != PermissionMode::Plan || task.reader.is_some() {
            return Ok(());
        }
        let events = self.journal.task_kinds(&[&task.id], &["engine.plan"])?;
        let structured = events
            .iter()
            .rev()
            .find(|event| event.turn == Some(summary.turn))
            .and_then(|event| event.payload["text"].as_str());
        // Engines with an explicit proposal can send plain text or ask for
        // clarification in the same mode. Only their plan block is actionable.
        let fallback = || {
            if matches!(engine, "codex" | "claude") {
                return None;
            }
            summary
                .messages
                .iter()
                .rev()
                .map(String::as_str)
                .find(|message| !message.trim().is_empty())
        };
        let Some(text) = structured
            .or_else(fallback)
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.len() <= MAX_PLAN_BYTES)
        else {
            return Ok(());
        };
        let revision = &summary.checkpoint.commit;
        self.record(
            &task.id,
            Some(summary.turn),
            "plan.proposed",
            json!({
                "planId": format!("plan-{}", super::trust::sha256(
                    format!("{}\0{}\0{revision}", task.id, summary.turn).as_bytes(),
                )),
                "text": text, "engine": engine, "revision": revision,
            }),
        )?;
        Ok(())
    }

    /// Validates a decision before admission. The host holds the session's
    /// admission lock throughout validation and queueing.
    pub fn plan_decision_prompt(
        &self,
        task_id: &str,
        plan_id: &str,
        mode: PermissionMode,
        note: Option<&str>,
    ) -> Result<String, HarnessError> {
        let refused = |message: &str| HarnessError::System(message.into());
        let events = self.journal.task_events(task_id)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| refused("the task has no journaled plan"))?;
        let proposal = events
            .iter()
            .rev()
            .find(|e| e.kind == "plan.proposed")
            .filter(|e| e.payload["planId"] == plan_id)
            .ok_or_else(|| refused("the proposed plan is unknown or has been superseded"))?;
        let later = events.iter().filter(|e| e.seq > proposal.seq);
        // A decision whose turn never started changed the mode, then put it back.
        let undone = super::decision::undone(&events);
        let changed = later.clone().any(|e| {
            if e.kind == "task.mode_changed" && undone.iter().any(|part| part.contains(&e.seq)) {
                return false;
            }
            matches!(
                e.kind.as_str(),
                "turn.started"
                    | "checkpoint.restore_started"
                    | "checkpoint.restored"
                    | "task.rebased"
                    | "task.engine_changed"
                    | "task.mode_changed"
            )
        });
        let finished = later.clone().any(|e| {
            e.turn == proposal.turn
                && e.kind == "turn.finished"
                && e.payload["checkpoint"] == proposal.payload["revision"]
        });
        if changed
            || !finished
            || super::resume::unfinished_turn(&events).is_some()
            || super::resume::journaled_mode(&events) != PermissionMode::Plan
            || super::checkpoints::pending_restore(&events).is_some()
        {
            return Err(refused("the proposed plan is no longer current"));
        }
        let revision = proposal.payload["revision"]
            .as_str()
            .ok_or_else(|| refused("the proposed plan has no revision"))?;
        let repo = created.payload["repo"]
            .as_str()
            .map(Path::new)
            .ok_or_else(|| refused("the task has no repository"))?;
        let git_dir = created.payload["gitDir"].as_str().map(Path::new);
        let reference = created.payload["checkpointRef"]
            .as_str()
            .ok_or_else(|| refused("the task has no checkpoint ref"))?;
        let current = match read_history(
            repo,
            git_dir,
            &["rev-parse", "--verify", "--quiet", reference],
        ) {
            Ok(found) => found.trim().to_owned(),
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => {
                super::rebase::task_base(&events).unwrap_or_default()
            }
            Err(error) => return Err(error.into()),
        };
        if current != revision {
            return Err(refused(
                "the task revision changed after the plan was proposed",
            ));
        }
        let system = self.reopen_system(task_id, &created.payload)?;
        if system
            .as_ref()
            .is_some_and(|system| system.mode(mode) != mode)
        {
            return Err(refused(
                "the approved mode exceeds this task's permission ceiling",
            ));
        }
        let text = proposal.payload["text"]
            .as_str()
            .ok_or_else(|| refused("the proposed plan has no text"))?;
        match (mode, note.map(str::trim).filter(|note| !note.is_empty())) {
            (PermissionMode::Auto, None) => Ok(format!(
                "The operator approved the following plan. Implement it now within the session's permissions.\n\n{text}"
            )),
            (PermissionMode::Plan, note) if note.is_none_or(|note| note.len() <= MAX_NOTE_BYTES) => {
                let note = note.unwrap_or("Continue refining the proposed plan.");
                Ok(format!("Continue planning and consider this operator feedback:\n{note}\n\nPrevious proposal:\n{text}"))
            }
            _ => Err(refused("invalid mode or note for the plan decision")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineStep, ScriptedEngine};
    use crate::harness::resume::tests::repo;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::fs;
    use std::sync::Arc;

    const PLAN: &str = "Write the approved change to planned.txt.";

    fn available() -> bool {
        orcharness_kernel_sandbox::testing::backend_or_skip().is_some()
            && orcharness_kernel_python::find_python().is_some()
    }

    fn open(config: HarnessConfig) -> Harness {
        Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    fn propose(harness: &Harness, task: &mut Task) -> String {
        let mut engine = ScriptedEngine::new(vec![EngineStep::Plan {
            text: PLAN.into(),
            tool_id: None,
        }]);
        let summary = harness.run_turn(task, "Make a plan", &mut engine).unwrap();
        let event = harness
            .journal
            .task_events(&task.id)
            .unwrap()
            .into_iter()
            .rev()
            .find(|event| event.kind == "plan.proposed")
            .unwrap();
        assert_eq!(event.turn, Some(summary.turn));
        assert_eq!(event.payload["revision"], summary.checkpoint.commit);
        event.payload["planId"].as_str().unwrap().into()
    }

    #[test]
    fn approves_only_the_current_tasks_plan_and_uses_it_to_run_the_normal_auto_turn() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open(HarnessConfig::new(dir.path().join("data")));
        let mut task = harness
            .create_task_with(&repo, "plan", "HEAD", PermissionMode::Plan, None)
            .unwrap();
        let mut other = harness
            .create_task_with(&repo, "other", "HEAD", PermissionMode::Plan, None)
            .unwrap();
        let original = propose(&harness, &mut task);
        let another = propose(&harness, &mut other);
        assert_ne!(original, another);
        assert!(harness
            .plan_decision_prompt(&other.id, &original, PermissionMode::Auto, None)
            .is_err());

        let current = propose(&harness, &mut task);
        assert!(harness
            .plan_decision_prompt(&task.id, &original, PermissionMode::Auto, None)
            .is_err());
        let prompt = harness
            .plan_decision_prompt(&task.id, &current, PermissionMode::Auto, None)
            .unwrap();
        assert!(prompt.ends_with(PLAN));
        assert_eq!(task.mode(), PermissionMode::Plan);
        assert!(!task.worktree.path.join("planned.txt").exists());

        harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
        let mut engine =
            ScriptedEngine::from_cells(&["open('planned.txt', 'w').write('approved')"]);
        harness.run_turn(&mut task, &prompt, &mut engine).unwrap();
        assert_eq!(task.mode(), PermissionMode::Auto);
        assert_eq!(
            fs::read_to_string(task.worktree.path.join("planned.txt")).unwrap(),
            "approved"
        );
        assert!(harness
            .plan_decision_prompt(&task.id, &current, PermissionMode::Auto, None)
            .is_err());
    }

    #[test]
    fn keeping_the_plan_delivers_the_note_with_a_read_only_kernel() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open(HarnessConfig::new(dir.path().join("data")));
        let mut task = harness
            .create_task_with(&repo, "plan", "HEAD", PermissionMode::Plan, None)
            .unwrap();
        let id = propose(&harness, &mut task);
        let note = "Also consider the reporting step.";
        let prompt = harness
            .plan_decision_prompt(&task.id, &id, PermissionMode::Plan, Some(note))
            .unwrap();
        assert!(prompt.contains(note));
        assert!(prompt.ends_with(PLAN));
        let mut engine = ScriptedEngine::from_cells(&["open('unexpected.txt', 'w').write('x')"]);
        harness.run_turn(&mut task, &prompt, &mut engine).unwrap();
        assert_eq!(task.mode(), PermissionMode::Plan);
        assert!(!task.worktree.path.join("unexpected.txt").exists());
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn auto_approval_is_refused_when_the_task_ceiling_is_plan() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let data = dir.path().join("data");
        // Import follows no link, in the package's parent folders either (`/var` is one
        // on macOS): the package is named where it lies, as every import test names it.
        let system = orcharness_kernel_platform::canonicalize(dir.path())
            .unwrap()
            .join("system");
        fs::create_dir(&system).unwrap();
        fs::write(system.join("orchestrator.md"), "Plan briefly.").unwrap();
        fs::write(
            system.join("system.json"),
            json!({
                "schemaVersion": 1, "id": "test", "version": "1.0", "name": "Test",
                "orchestrator": "orchestrator.md", "maxMode": "plan",
            })
            .to_string(),
        )
        .unwrap();
        let mut config = HarnessConfig::new(&data);
        config.flags =
            crate::flags::Flags::load(&data, Some("orchestration.systems"), &[]).unwrap();
        let harness = open(config);
        harness.import_system(&system).unwrap();
        let mut task = harness
            .create_task_with_system(
                &repo,
                "plan",
                "HEAD",
                PermissionMode::Plan,
                super::super::Identity::account(None),
                Some(harness.bind_system("test").unwrap()),
            )
            .unwrap();
        let id = propose(&harness, &mut task);
        assert!(harness
            .plan_decision_prompt(&task.id, &id, PermissionMode::Auto, None)
            .unwrap_err()
            .to_string()
            .contains("permission ceiling"));
        assert!(harness
            .plan_decision_prompt(&task.id, &id, PermissionMode::Plan, None)
            .is_ok());
    }
}
