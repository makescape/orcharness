//! Authority and completion evidence for plans declared with automatic admission.
use super::graph::PlanNode;
use super::replay::{AcceptedCheckpoint, ReplayedPlan};
use super::run::spawn_of;
use crate::harness::workers::{route_digest, Refusal, WorkerState};
use crate::harness::{Harness, HarnessError, Task};
use crate::permissions::PermissionMode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use termorcharness_store::journal::Event;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AutomaticPlan {
    pub base: String,
    mode: PermissionMode,
    authority: String,
    pub routes: BTreeMap<String, String>,
}

impl Harness {
    pub(super) fn prepare_automatic_plan(
        &self,
        task: &Task,
        id: &str,
        nodes: &[PlanNode],
    ) -> Result<AutomaticPlan, Refusal> {
        let source = task.workers.as_deref().expect("checked by the turn");
        let mut routes = BTreeMap::new();
        for node in nodes {
            let route = route_digest(task, source, &spawn_of(node, String::new()))
                .map_err(Refusal::Model)?;
            routes.insert(node.id.clone(), route);
        }
        let base = task
            .worktree
            .freeze_now(
                &format!("termorcharness {} · base du plan {id}", task.id),
                &task.scratch,
            )
            .map_err(HarnessError::from)?;
        task.worktree
            .pin_plan_commit(&task.id, &base)
            .map_err(HarnessError::from)?;
        Ok(AutomaticPlan {
            base,
            mode: task.mode,
            authority: self.plan_authority(task)?,
            routes,
        })
    }

    fn plan_authority(&self, task: &Task) -> Result<String, HarnessError> {
        let mut trusted: Vec<_> = self
            .trusted_declarations(task)?
            .into_iter()
            .map(|item| (item.kind, item.name, item.source, item.sha256))
            .collect();
        trusted.sort();
        let payload = json!({
            "policy": self.config.policy,
            "trusted": trusted,
            "system": task.system_binding(),
            "engineSandbox": crate::engine::engine_sandboxed(&self.config.flags),
        });
        Ok(format!(
            "{:x}",
            Sha256::digest(payload.to_string().as_bytes())
        ))
    }

    pub(super) fn check_automatic_step<'a>(
        &self,
        task: &Task,
        events: &[Event],
        authority: &'a AutomaticPlan,
        plan: &'a ReplayedPlan,
        index: usize,
    ) -> Result<&'a str, HarnessError> {
        self.check_plan_authority(task, events, authority)?;
        let node = &plan.view.nodes[index].node;
        if plan.revised_nodes.contains_key(&node.id) && !self.plan_revision_enabled() {
            return Err(HarnessError::Plan(
                "le flag plan.revision est désactivé".into(),
            ));
        }
        let route = authority
            .routes
            .get(&node.id)
            .or_else(|| {
                plan.revised_nodes
                    .get(&node.id)
                    .map(|revision| &revision.route)
            })
            .ok_or_else(|| {
                HarnessError::Plan(format!("aucun moteur approuvé pour le nœud {}", node.id))
            })?;
        let source = task.workers.as_deref().expect("checked by the turn");
        let current = route_digest(task, source, &spawn_of(node, String::new()))
            .map_err(HarnessError::Plan)?;
        if &current != route {
            return Err(HarnessError::Plan(format!(
                "le moteur, compte ou agent approuvé du nœud {} a changé",
                node.id
            )));
        }
        for dep in &node.after {
            let accepted = plan.accepted.get(dep).ok_or_else(|| {
                HarnessError::Plan(format!("aucun checkpoint accepté pour {dep}"))
            })?;
            self.check_plan_commit(task, &accepted.commit)?;
            self.check_plan_commit(task, &accepted.base)?;
        }
        Ok(route)
    }

    fn check_plan_authority(
        &self,
        task: &Task,
        events: &[Event],
        plan: &AutomaticPlan,
    ) -> Result<(), HarnessError> {
        self.check_plan_identity(task, events, plan)?;
        self.check_plan_budget(task, events)
    }

    pub(super) fn check_plan_identity(
        &self,
        task: &Task,
        events: &[Event],
        plan: &AutomaticPlan,
    ) -> Result<(), HarnessError> {
        let hold = |reason: &str| HarnessError::Plan(reason.into());
        if !self.plan_auto_advance_enabled() {
            return Err(hold("le flag plan.auto-advance est désactivé"));
        }
        if task.mode == PermissionMode::Plan
            || task.mode != plan.mode
            || task.mode != crate::harness::resume::journaled_mode(events)
        {
            return Err(hold(
                "les permissions du plan ont changé depuis son autorisation",
            ));
        }
        if let Some(binding) = task.system_binding() {
            self.check_system_active(Some(&task.id), binding)?;
        }
        if plan.authority != self.plan_authority(task)? {
            return Err(hold(
                "la politique ou les déclarations approuvées du plan ont changé",
            ));
        }
        self.check_plan_commit(task, &plan.base)
    }

    fn check_plan_budget(&self, task: &Task, events: &[Event]) -> Result<(), HarnessError> {
        let hold = |reason: &str| HarnessError::Plan(reason.into());
        if !self.pool_enabled() && events.iter().any(|event| event.kind == "budget.pool_set") {
            return Err(hold("le budget partagé est indisponible"));
        }
        self.budget_left(task)?;
        if self.pool_enabled() && !self.coordinator_pool(&task.id)?.budget.is_empty() {
            self.check_plan_pool_usage(task, events)?;
        }
        let budget = task.spend.budget();
        if events.iter().any(|event| match event.kind.as_str() {
            "budget.unmeasured" => !budget.is_empty(),
            "budget.unpriced" => budget.usd.is_some(),
            _ => false,
        }) {
            return Err(hold("la consommation du budget de la tâche est incomplète"));
        }
        Ok(())
    }

    fn check_plan_pool_usage(&self, task: &Task, events: &[Event]) -> Result<(), HarnessError> {
        let source = task.workers.as_deref().expect("checked by the turn");
        let coordinator_measured = |id: &str, turn: Option<u32>| {
            events.iter().any(|event| {
                event.kind == "budget.pool_usage"
                    && event.payload["from"] == id
                    && event.payload["turn"].as_u64() == turn.map(u64::from)
                    && event.payload["source"]["source"] == "engine"
            })
        };
        let settled = |id: &str, events: &[Event]| {
            let incomplete = events
                .iter()
                .filter(|event| event.kind == "turn.started")
                .any(|started| {
                    let terminal = events.iter().any(|event| {
                        event.seq > started.seq
                            && event.turn == started.turn
                            && matches!(event.kind.as_str(), "turn.finished" | "turn.failed")
                    });
                    let measured = coordinator_measured(id, started.turn);
                    let succeeded = events.iter().any(|event| {
                        event.seq > started.seq
                            && event.turn == started.turn
                            && event.kind == "turn.finished"
                    });
                    !terminal || (succeeded && !measured)
                });
            if incomplete {
                return Err(HarnessError::Budget(format!(
                    "Budget partagé : consommation de {id} non confirmée"
                )));
            }
            Ok(())
        };
        // Do not start another cost-bearing worker while usage of a live turn is unsettled.
        if crate::harness::resume::unfinished_turn(events).is_some() {
            return Err(HarnessError::Budget(
                "Budget partagé : le tour du coordinateur est en cours".into(),
            ));
        }
        settled(&task.id, events)?;
        for worker in self.workers_of(&task.id)? {
            if source.state(&worker.task) == WorkerState::Working {
                return Err(HarnessError::Budget(format!(
                    "Budget partagé : le travailleur {} est en cours",
                    worker.task
                )));
            }
            let worker_events = self.events_of(&worker.task)?;
            settled(&worker.task, &worker_events)?;
        }
        Ok(())
    }

    pub(super) fn check_plan_commit(&self, task: &Task, commit: &str) -> Result<(), HarnessError> {
        if !matches!(commit.len(), 40 | 64)
            || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            || task.worktree.commit_of(commit)? != commit
        {
            return Err(HarnessError::Plan("commit de plan invalide".into()));
        }
        Ok(())
    }
}

/// Recover the earliest successful result of this very attempt. A matching
/// checkpoint must have been recorded in the same turn, before its successful end.
pub(super) fn completed_attempt(
    events: &[Event],
    coordinator: &str,
    plan: &str,
    node: &str,
    intent_seq: i64,
) -> Option<AcceptedCheckpoint> {
    let created = events.iter().find(|event| event.kind == "task.created")?;
    let worker = &created.payload["worker"];
    if worker["coordinator"] != coordinator
        || worker["plan"] != plan
        || worker["node"] != node
        || worker["attempt"] != 1
        || worker["intentSeq"].as_i64() != Some(intent_seq)
        || created.seq <= intent_seq
    {
        return None;
    }
    let mut open = None;
    let mut checkpoint = None;
    for (index, event) in events.iter().enumerate() {
        match event.kind.as_str() {
            "turn.started" => {
                open = event.turn;
                checkpoint = None;
            }
            "checkpoint.created" if open.is_some() && event.turn == open => {
                checkpoint = event.payload["commit"].as_str();
            }
            "turn.finished" if open.is_some() && event.turn == open => {
                let commit = event.payload["checkpoint"].as_str();
                let completion = &event.payload["completion"];
                if commit.is_some()
                    && commit == checkpoint
                    && (completion.is_null() || completion == "verified")
                {
                    return Some(AcceptedCheckpoint {
                        attempt: 1,
                        intent_seq,
                        turn: event.turn?,
                        base: crate::harness::rebase::task_base(&events[..index])?,
                        commit: commit?.to_owned(),
                    });
                }
                open = None;
                checkpoint = None;
            }
            "turn.failed" | "turn.interrupted" if event.turn == open => {
                open = None;
                checkpoint = None;
            }
            // A relay or an engine switch: no turn of the engine left behind completes.
            "task.engine_changed" => {
                open = None;
                checkpoint = None;
            }
            _ => {}
        }
    }
    None
}
