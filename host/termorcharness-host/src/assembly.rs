//! Host access to a task's automatic-plan assembly, between turns only.
#[cfg(feature = "orchestration")]
use crate::hub::TaskState;
#[cfg(feature = "orchestration")]
use crate::sessions::Hold;
use crate::HarnessHost;
use serde_json::Value;
#[cfg(feature = "orchestration")]
use termorcharness_core::{Harness, Task};
pub(crate) use termorcharness_rpc::session::PlanAssemblyAction as AssemblyAction;

#[cfg(feature = "orchestration")]
pub(crate) fn execute(
    harness: &Harness,
    task: &mut Task,
    action: AssemblyAction,
) -> Result<Value, String> {
    match action {
        AssemblyAction::Propose { plan } => {
            if plan.is_empty() || plan.len() > 128 {
                return Err("identifiant de plan invalide".into());
            }
            let proposal = harness
                .propose_plan_assembly(task, &plan)
                .map_err(|error| error.to_string())?;
            let events = harness
                .journal()
                .task_events(&task.id)
                .map_err(|error| error.to_string())?;
            let git_dir = events
                .iter()
                .find(|event| event.kind == "task.created")
                .and_then(|event| event.payload["gitDir"].as_str())
                .map(std::path::Path::new);
            let diff = termorcharness_git::read_history(
                &task.worktree.repo,
                git_dir,
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    &proposal.before,
                    &proposal.candidate,
                ],
            )
            .map_err(|error| error.to_string())?;
            let (files, truncated) = crate::changes::parse(&diff, crate::changes::MAX_LINES);
            let view = termorcharness_rpc::session::PlanAssemblyProposalView {
                proposal: serde_json::to_value(proposal).map_err(|error| error.to_string())?,
                files,
                truncated,
            };
            serde_json::to_value(view).map_err(|error| error.to_string())
        }
        AssemblyAction::Materialize { proposal } => {
            let proposal: termorcharness_core::harness::AssemblyProposal =
                serde_json::from_value(proposal)
                    .map_err(|error| format!("proposition illisible : {error}"))?;
            serde_json::to_value(
                harness
                    .materialize_plan_assembly(task, &proposal)
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())
        }
        AssemblyAction::Reconcile => serde_json::to_value(
            harness
                .reconcile_plan_assembly(task)
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string()),
    }
}

impl HarnessHost {
    #[cfg(feature = "orchestration")]
    pub(crate) fn plan_assembly(
        &self,
        task_id: &str,
        action: AssemblyAction,
    ) -> Result<Value, String> {
        let ready = self.ready_ref()?;
        let mut open = None;
        let _held = self.hold(task_id, Hold::Assembly, |session| {
            match session.map(|session| session.view().state) {
                Some(TaskState::Running | TaskState::Starting) => Err(
                    "l’agent travaille encore : attends la fin du tour avant l’assemblage".into(),
                ),
                Some(TaskState::Idle) => {
                    open = Some(session.expect("idle session").assembly(action.clone())?);
                    Ok(())
                }
                Some(TaskState::Closed | TaskState::Failed) | None => Ok(()),
            }
        })?;
        if let Some(answer) = open {
            return answer
                .recv()
                .map_err(|_| "la tâche s’est fermée avant la fin de l’assemblage".to_owned())?;
        }
        let events = ready
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|error| error.to_string())?;
        if termorcharness_core::harness::unfinished_turn(&events).is_some() {
            return Err("un tour interrompu doit être réconcilié avant l’assemblage".into());
        }
        let mut task = ready
            .harness
            .reopen_task(task_id)
            .map_err(|error| error.to_string())?
            .task;
        let result = execute(&ready.harness, &mut task, action);
        let closed = ready
            .harness
            .close_task(task)
            .map_err(|error| error.to_string());
        match (result, closed) {
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Ok(value), Ok(())) => Ok(value),
        }
    }

    #[cfg(not(feature = "orchestration"))]
    pub(crate) fn plan_assembly(
        &self,
        _task_id: &str,
        action: AssemblyAction,
    ) -> Result<Value, String> {
        match action {
            AssemblyAction::Propose { plan } => drop(plan),
            AssemblyAction::Materialize { proposal } => drop(proposal),
            AssemblyAction::Reconcile => {}
        }
        Err("orchestration indisponible sur cette machine".into())
    }
}

#[cfg(all(test, feature = "orchestration"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assembly_rpc_respects_task_reservation_and_parses_actions() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "desk-assembly-held";
        let held = host.hold(task, Hold::Assembly, |_| Ok(())).unwrap();
        let expected = Hold::Assembly.refusal(task);
        for params in [
            json!({"taskId":task,"action":"propose","plan":"p1"}),
            json!({"taskId":task,"action":"materialize","proposal":{}}),
            json!({"taskId":task,"action":"reconcile"}),
        ] {
            assert_eq!(
                crate::rpc::dispatch(&host, "harness_plan_assembly", params).unwrap_err(),
                expected
            );
        }
        assert_eq!(host.delete(task).unwrap_err(), expected);
        let other = host.hold("another-task", Hold::Apply, |_| Ok(())).unwrap();
        drop(other);
        drop(held);
        assert_ne!(
            crate::rpc::dispatch(
                &host,
                "harness_plan_assembly",
                json!({"taskId":task,"action":"reconcile"})
            )
            .unwrap_err(),
            expected
        );
    }
}
