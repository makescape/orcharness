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
//! coordinator's model calls `plan_tasks` or `wait` ([`run`]).
//! After a restart, a done node stays done and a started one is read from its worker's
//! journal; one cut in the middle is `interrupted` and never starts again by itself,
//! nor does a failed one: the user resumes its session, the same task, and the nodes
//! after it wait until it is done. A node therefore has one task, at most, ever.
//!
//! A plan an earlier version declared as automatic, with a combining node, or revised
//! after its declaration is still read back, and never advanced again.
pub(in crate::harness) mod combine;
#[cfg(test)]
mod golden;
mod graph;
mod replay;
mod run;

pub use graph::PlanNode;
pub use replay::{recap_line, replay, worker_node_state, NodeState, NodeView, PlanView};

use super::{Harness, HarnessError, Task};
use crate::harness::workers::Refusal;
use crate::permissions::{Answer, Card};
use crate::taint::TaintSource;
use serde_json::Value;

// RETIRED(wp6): the removed automatic plans were the only callers of `route_digest`
// (`workers/spawn.rs`); this reference keeps it until the surface sweep removes it.
type RouteDigest = fn(
    &Task,
    &dyn crate::harness::workers::WorkerSource,
    &crate::harness::workers::Spawn,
) -> Result<String, String>;
const _: RouteDigest = crate::harness::workers::route_digest;

/// RETIRED(wp6): the automatic-plan assembly is removed; kept for its re-export only.
#[derive(Debug, Clone)]
pub struct PlanAssembly;

/// RETIRED(wp6): the automatic-plan assembly is removed; kept for its re-export only.
#[derive(Debug, Clone)]
pub struct PriorPlan;

/// RETIRED(wp6): the automatic-plan assembly is removed; kept for its re-export only.
#[derive(Debug, Clone)]
pub struct AssemblyProposal;

/// RETIRED(wp6): the automatic-plan assembly is removed; kept for its re-export only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssemblyRecovery {}

impl Harness {
    fn events_of(
        &self,
        task_id: &str,
    ) -> Result<Vec<termorcharness_store::journal::Event>, HarnessError> {
        Ok(self.journal.task_events(task_id)?)
    }

    /// The plans of a coordinator as its journal says, for a reader of the journal.
    pub fn plans_of(&self, coordinator: &str) -> Result<Vec<PlanView>, HarnessError> {
        Ok(replay(&self.events_of(coordinator)?))
    }

    /// RETIRED(wp6): plan revision is removed; the tool is refused.
    pub(in crate::harness) fn propose_plan_revision(
        &self,
        _task: &Task,
        _turn: u32,
        _tool_id: &str,
        _input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        Err(Refusal::Model("Plan revision was removed.".into()))
    }

    /// RETIRED(wp6): plan revision is removed; no card is ever pending.
    pub fn pending_plan_revision_cards(&self) -> Result<Vec<Card>, HarnessError> {
        Ok(Vec::new())
    }

    /// RETIRED(wp6): plan revision is removed; no card is a revision card.
    pub fn answer_plan_revision_card(
        &self,
        _card_id: &str,
        _answer: &Answer,
    ) -> Result<Option<String>, HarnessError> {
        Ok(None)
    }

    /// RETIRED(wp6): automatic plans are removed; no worker has accepted evidence.
    pub(in crate::harness) fn accepted_worker_evidence(
        &self,
        _coordinator: &str,
        _worker: &str,
    ) -> Result<Option<(u32, Value)>, HarnessError> {
        Ok(None)
    }
}
