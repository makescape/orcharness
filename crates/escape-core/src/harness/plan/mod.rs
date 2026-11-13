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
//! coordinator's model calls `plan_tasks` or `wait` ([`run`]): no thread of its own.
//! After a restart, a done node stays done and a started one is read from its worker's
//! journal; one cut in the middle is `interrupted` and never starts again by itself,
//! nor does a failed one: the user resumes its session, the same task, and the nodes
//! after it wait until it is done. A node therefore has one task, at most, ever.
//!
//! With the flag `plan.combine`, a node may also ask for `combine`: its worker starts
//! with the changes of the nodes it comes after already applied ([`combine`]).
pub(in crate::harness) mod combine;
mod graph;
mod replay;
mod run;

pub use graph::PlanNode;
pub use replay::{recap_line, replay, worker_node_state, NodeState, NodeView, PlanView};

use super::{Harness, HarnessError};
use escape_store::journal::Event;

impl Harness {
    fn events_of(&self, task_id: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal.task_events(task_id)?)
    }

    /// The plans of a coordinator as its journal says, for a reader of the journal.
    pub fn plans_of(&self, coordinator: &str) -> Result<Vec<PlanView>, HarnessError> {
        Ok(replay(&self.events_of(coordinator)?))
    }
}
