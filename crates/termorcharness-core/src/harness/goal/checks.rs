//! The goal's checks: the commands its creator declared, run when the model claims it done.
use super::{prompts, GoalState, GoalStatus, GoalStep, MAX_UNCHANGED_CHECKS};
use crate::harness::{Harness, HarnessError, Task};
use serde_json::json;
use std::time::Duration;

/// Each check's limit.
const CHECK_TIMEOUT: Duration = Duration::from_secs(600);
/// The output tail kept of a failed check, for the journal and the model.
const CHECK_OUTPUT_CHARS: usize = 6000;

impl Harness {
    pub(super) fn goal_check(
        &self,
        task: &mut Task,
        goal: &GoalState,
    ) -> Result<GoalStep, HarnessError> {
        if goal.checks.is_empty() {
            self.goal_status(
                &task.id,
                None,
                &goal.id,
                GoalStatus::Completed,
                Some("terminé, sans vérification déclarée"),
                json!({}),
            )?;
            return Ok(GoalStep::Idle);
        }
        // Its own index: the cells' (`cells.index`) keeps its meaning for `kernel.files`.
        let tree = task
            .worktree
            .snapshot(&task.scratch.join("goal.index"))
            .map_err(|e| HarnessError::Goal(format!("état du worktree illisible : {e}")))?;
        if goal.last_failed_tree.as_deref() == Some(tree.as_str()) {
            self.record(
                &task.id,
                None,
                "goal.checked",
                json!({"id": goal.id, "ok": false, "skipped": true, "tree": tree}),
            )?;
            let goal = self.goal(&task.id)?.unwrap_or_else(|| goal.clone());
            if goal.unchanged_checks >= MAX_UNCHANGED_CHECKS {
                self.goal_status(
                    &task.id,
                    None,
                    &goal.id,
                    GoalStatus::Blocked,
                    Some("vérifications en échec et worktree inchangé, trois fois de suite"),
                    json!({}),
                )?;
                return Ok(GoalStep::Idle);
            }
            return self.goal_continue(
                task,
                &goal,
                "checks_unchanged",
                format!("[goal] {}", prompts::GOAL_CHECK_UNCHANGED),
            );
        }
        if !self.jobs_enabled() {
            self.goal_status(
                &task.id,
                None,
                &goal.id,
                GoalStatus::Error,
                Some("vérifications impossibles : pas de commandes en arrière-plan sur cette machine"),
                json!({}),
            )?;
            return Ok(GoalStep::Idle);
        }
        let mut results = Vec::new();
        let mut failed = None;
        for command in &goal.checks {
            let run = task.rlm.jobs.run_to_end(
                self,
                &task.kernel.config,
                &task.scratch,
                (&task.id, task.turn),
                &task.turn_control,
                command,
                CHECK_TIMEOUT,
                &task.secrets.values(),
            );
            let (status, exit, duration, output) = match run {
                Ok(run) => (run.status, run.exit_code, run.duration_ms, run.output),
                Err(error) => ("launch_failed", None, 0, error),
            };
            let output = tail(&output, CHECK_OUTPUT_CHARS);
            let ok = status == "succeeded";
            results.push(json!({
                "command": command, "status": status, "exitCode": exit,
                "durationMs": duration, "output": if ok { String::new() } else { output.clone() },
            }));
            if !ok {
                failed = Some((command.clone(), status, exit, output));
                break;
            }
        }
        self.record(
            &task.id,
            None,
            "goal.checked",
            json!({"id": goal.id, "ok": failed.is_none(), "tree": tree, "results": results}),
        )?;
        let Some((command, status, exit, output)) = failed else {
            self.goal_status(
                &task.id,
                None,
                &goal.id,
                GoalStatus::Completed,
                Some("vérifications réussies"),
                json!({}),
            )?;
            return Ok(GoalStep::Idle);
        };
        let goal = self.goal(&task.id)?.unwrap_or_else(|| goal.clone());
        self.goal_continue(
            task,
            &goal,
            "checks_failed",
            prompts::check_failed(&command, status, exit, &output),
        )
    }
}

fn tail(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(chars)).collect()
}
