//! The plan of an orchestration (DEV-ESC-72): a graph of tasks a coordinator
//! declares with `plan_tasks`, each a worker ([`super::workers`]) that starts once
//! the tasks it comes after are done. The plan is state of the harness, kept in the
//! journal of the coordinator, not text in a prompt:
//!
//! - `plan.declared`: the plan (`plan`, `nodes`: id, title, prompt, `after`, agent,
//!   engine, model), checked whole first ([`graph`]): known dependencies, no cycle,
//!   no more nodes than workers left; a refusal is `plan.refused`.
//! - `worker.spawned` with `plan` and `node`: the node's task, fixed once for good.
//! - `plan.node`: each transition of a node as the harness sees it (`working`,
//!   `waiting_for_user`, `done`, `failed`, `interrupted`).
//!
//! [`replay`] rebuilds the plan from those events alone. The plan moves on while the
//! coordinator's model calls `plan_tasks` or `wait` ([`run`]). With
//! `plan.auto-advance`, the host also reconciles it between turns.
//! After a restart, a done node stays done and a started one is read from its worker's
//! journal; one cut in the middle is `interrupted` and never starts again by itself,
//! nor does a failed one: the user resumes its session, the same task, and the nodes
//! after it wait until it is done. A node therefore has one task, at most, ever.
//!
//! With the flag `plan.combine`, a node may also ask for `combine`: its worker starts
//! with the changes of the nodes it comes after already applied ([`combine`]).
mod assembly;
mod automatic;
pub(in crate::harness) mod combine;
mod graph;
mod materialize;
mod replay;
mod revision;
mod run;

pub use assembly::{AssemblyProposal, PlanAssembly, PriorPlan};
pub use graph::PlanNode;
pub(super) use materialize::validate_assembly_lineage;
pub use materialize::AssemblyRecovery;
pub use replay::{recap_line, replay, worker_node_state, NodeState, NodeView, PlanView};

use super::{Harness, HarnessError};
use std::collections::HashSet;
use termorcharness_store::journal::Event;

impl Harness {
    fn events_of(&self, task_id: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal.task_events(task_id)?)
    }

    /// The plans of a coordinator as its journal says, for a reader of the journal.
    pub fn plans_of(&self, coordinator: &str) -> Result<Vec<PlanView>, HarnessError> {
        let events = self.events_of(coordinator)?;
        validate_automatic_graphs(&events, &replay::replay_with_evidence(&events))
            .map_err(HarnessError::Plan)?;
        Ok(replay(&events))
    }
}

/// Automatic plans must have accepted every step before their coordinator can
/// offer its final candidate. Invalid declarations fail closed on replay.
pub(super) fn automatic_candidate_ready(events: &[Event]) -> Result<bool, String> {
    let replayed = replay::replay_with_evidence(events);
    validate_automatic_graphs(events, &replayed)?;
    let plans: Vec<_> = replayed
        .into_iter()
        .filter(|plan| plan.automatic.is_some())
        .collect();
    if plans
        .last()
        .is_some_and(|plan| revision::RevisionJournal::read(events).unresolved(plan))
    {
        return Err("le plan attend la décision ou l’admission d’une révision".into());
    }
    for plan in &plans {
        for node in &plan.view.nodes {
            if node.state != NodeState::Done || !plan.accepted.contains_key(&node.node.id) {
                return Err(format!(
                    "le plan {} attend le checkpoint accepté de {}",
                    plan.view.id, node.node.id
                ));
            }
        }
    }
    Ok(!plans.is_empty())
}

/// A malformed automatic declaration must never be treated as an absent plan,
/// nor may its invalid graph reach admission or candidate verification.
fn validate_automatic_graphs(
    events: &[Event],
    plans: &[replay::ReplayedPlan],
) -> Result<(), String> {
    let declared = events
        .iter()
        .filter(|event| event.kind == "plan.declared" && event.payload.get("automatic").is_some())
        .count();
    if declared == 0 {
        return Ok(());
    }
    if plans.iter().filter(|plan| plan.automatic.is_some()).count() != declared {
        return Err("déclaration de plan automatique illisible".into());
    }
    let mut ids = HashSet::new();
    for plan in plans {
        if !ids.insert(&plan.view.id) {
            return Err("identifiant de plan dupliqué dans le journal".into());
        }
        if plan.automatic.is_some() {
            let nodes = plan
                .view
                .nodes
                .iter()
                .map(|node| node.node.clone())
                .collect();
            graph::check(nodes, crate::engine_tools::MAX_WORKERS)
                .map_err(|reason| format!("graphe du plan {} invalide : {reason}", plan.view.id))?;
        }
    }
    Ok(())
}

/// Only the checkpoint accepted by replay, not a later stale completion, may
/// be applied directly from an automatic worker.
pub(super) fn automatic_worker_accepted(
    events: &[Event],
    plan_id: &str,
    node_id: &str,
    task_id: &str,
    intent_seq: i64,
    commit: &str,
) -> bool {
    let plans = replay::replay_with_evidence(events);
    if validate_automatic_graphs(events, &plans).is_err() {
        return false;
    }
    plans.iter().any(|plan| {
        plan.automatic.is_some()
            && plan.view.id == plan_id
            && plan.view.nodes.iter().any(|node| {
                node.node.id == node_id
                    && node.state == NodeState::Done
                    && node.task.as_deref() == Some(task_id)
            })
            && plan.accepted.get(node_id).is_some_and(|accepted| {
                accepted.intent_seq == intent_seq && accepted.commit == commit
            })
    })
}
