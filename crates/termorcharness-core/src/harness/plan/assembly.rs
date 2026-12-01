//! Immutable preparation of a final automatic-plan assembly. This does not
//! change any worktree or attest that a later candidate was tested.
use super::automatic::AutomaticPlan;
use super::replay::{replay_with_evidence, ReplayedPlan};
use super::run::{coordinator_file_lock, coordinator_lock};
use super::{automatic_candidate_ready, Harness, HarnessError};
use crate::harness::Task;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use termorcharness_git::{read_history, Change, Combination};

/// A pinned object-store assembly and the exact accepted inputs that made it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanAssembly {
    pub plan: String,
    pub declaration_seq: i64,
    pub base: String,
    pub commit: String,
    pub tree: String,
    pub inputs: Vec<Value>,
    pub merged: Vec<Value>,
    pub tainted_workers: Vec<String>,
    /// Earlier plans whose accepted changes are included in this candidate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior: Vec<PriorPlan>,
}

/// The immutable evidence for an earlier plan in a sequential assembly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PriorPlan {
    pub plan: String,
    pub declaration_seq: i64,
    pub base: String,
    pub inputs: Vec<Value>,
}

fn inputs_of(plan: &ReplayedPlan) -> Option<Vec<Value>> {
    plan.view
        .nodes
        .iter()
        .map(|node| {
            let accepted = plan.accepted.get(&node.node.id)?;
            Some(
                json!({"node":node.node.id, "task":node.task, "intentSeq":accepted.intent_seq,
            "base":accepted.base, "commit":accepted.commit}),
            )
        })
        .collect()
}

/// Match the complete ordered history, including every accepted checkpoint.
pub(super) fn matches_manifest(plans: &[ReplayedPlan], assembly: &PlanAssembly) -> bool {
    if plans.len() != assembly.prior.len() + 1 {
        return false;
    }
    for (plan, prior) in plans.iter().zip(&assembly.prior) {
        let Ok(authority) =
            serde_json::from_value::<AutomaticPlan>(plan.automatic.clone().unwrap_or(Value::Null))
        else {
            return false;
        };
        if plan.view.id != prior.plan
            || plan.declared_seq != prior.declaration_seq
            || authority.base != prior.base
            || inputs_of(plan).as_ref() != Some(&prior.inputs)
        {
            return false;
        }
    }
    let Some(last) = plans.last() else {
        return false;
    };
    let Ok(authority) =
        serde_json::from_value::<AutomaticPlan>(last.automatic.clone().unwrap_or(Value::Null))
    else {
        return false;
    };
    last.view.id == assembly.plan
        && last.declared_seq == assembly.declaration_seq
        && authority.base == assembly.base
        && inputs_of(last).as_ref() == Some(&assembly.inputs)
}

/// A reviewable, pinned candidate; preparing it never changes the worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssemblyProposal {
    pub assembly: PlanAssembly,
    pub before: String,
    pub candidate: String,
    pub paths: Vec<String>,
}

impl Harness {
    /// Prepare a candidate preserving the coordinator's current changes.
    /// The host must hold the task exclusively until this method returns.
    /// The proposal does not authorize or perform materialization.
    pub fn propose_plan_assembly(
        &self,
        task: &mut Task,
        plan_id: &str,
    ) -> Result<AssemblyProposal, HarnessError> {
        let assembly = self.prepare_plan_assembly(task, plan_id)?;
        let lock = coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file =
            coordinator_file_lock(&self.config.data_dir, &task.id).map_err(HarnessError::Plan)?;
        let events = self.events_of(&task.id)?;
        crate::harness::assembly_recovery::ensure_resolved(&events)?;
        if crate::harness::resume::unfinished_turn(&events).is_some() {
            return Err(HarnessError::Plan("un tour est encore en cours".into()));
        }
        if !automatic_candidate_ready(&events).map_err(HarnessError::Plan)? {
            return Err(HarnessError::Plan(
                "aucun plan automatique à assembler".into(),
            ));
        }
        let plans = replay_with_evidence(&events);
        if !matches_manifest(&plans, &assembly) {
            return Err(HarnessError::Plan(
                "les checkpoints acceptés ont changé pendant la préparation".into(),
            ));
        }
        // The coordinator can inspect the proposed commit after this call.
        // Preserve the provenance of any tainted accepted worker before that.
        let mut tainted_workers = assembly.tainted_workers.clone();
        for plan in &plans {
            let authority: AutomaticPlan = serde_json::from_value(
                plan.automatic.clone().unwrap_or(Value::Null),
            )
            .map_err(|error| HarnessError::Plan(format!("autorité du plan illisible : {error}")))?;
            self.check_plan_identity(task, &events, &authority)?;
            for worker in self.combine_all(plan)?.tainted {
                if !tainted_workers.contains(&worker) {
                    tainted_workers.push(worker);
                }
            }
        }
        for worker in &tainted_workers {
            self.taint(
                &task.id,
                task.turn,
                &mut task.taint,
                crate::taint::TaintSource::Worker {
                    task: worker.clone(),
                },
                "plan.assembly",
            )?;
        }
        self.stop_rlm_jobs(task)?;
        task.kernel.shutdown();
        task.last_tree = None;
        let before = task.worktree.freeze_strict_now(
            &format!("termorcharness {} · avant assemblage", task.id),
            &task.scratch,
        )?;
        task.worktree.pin_plan_commit(&task.id, &before)?;
        let change = Change {
            from: assembly.base.clone(),
            to: before.clone(),
            message: format!("termorcharness {} · travail du coordinateur", task.id),
        };
        let candidate = match task
            .worktree
            .combine(&assembly.commit, &[change])
            .map_err(|error| HarnessError::Plan(format!("assemblage : {error}")))?
        {
            Combination::Combined { commit, .. } => commit,
            Combination::Conflict { paths, .. } => {
                self.record(
                    &task.id,
                    Some(task.turn),
                    "plan.assembly_conflict",
                    json!({
                        "plan": plan_id, "declarationSeq": assembly.declaration_seq,
                        "base": assembly.base, "before": before, "paths": paths
                    }),
                )?;
                return Err(HarnessError::Plan(format!(
                    "conflit entre le coordinateur et les checkpoints acceptés : {}",
                    paths.join(", ")
                )));
            }
        };
        task.worktree.pin_plan_commit(&task.id, &candidate)?;
        let paths = task
            .worktree
            .diff(&before, &candidate)?
            .into_iter()
            .map(|change| change.path)
            .collect();
        let proposal = AssemblyProposal {
            assembly,
            before,
            candidate,
            paths,
        };
        self.record(
            &task.id,
            Some(task.turn),
            "plan.assembly_proposed",
            json!(proposal),
        )?;
        Ok(proposal)
    }

    /// Prepare all completed automatic plans without touching a worktree.
    /// This is not an approval, a materialization, or verification of a candidate.
    pub fn prepare_plan_assembly(
        &self,
        task: &Task,
        plan_id: &str,
    ) -> Result<PlanAssembly, HarnessError> {
        let refuse = |reason: String| HarnessError::Plan(reason);
        let lock = coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = coordinator_file_lock(&self.config.data_dir, &task.id).map_err(refuse)?;
        let events = self.events_of(&task.id)?;
        crate::harness::assembly_recovery::ensure_resolved(&events)?;
        if !automatic_candidate_ready(&events).map_err(refuse)? {
            return Err(refuse("aucun plan automatique à assembler".into()));
        }
        let plans = replay_with_evidence(&events);
        let plan = plans
            .last()
            .filter(|plan| plan.view.id == plan_id)
            .ok_or_else(|| refuse("seul le dernier plan peut être assemblé".into()))?;
        let latest: AutomaticPlan = serde_json::from_value(
            plan.automatic
                .clone()
                .ok_or_else(|| refuse("ce plan n’est pas automatique".into()))?,
        )
        .map_err(|error| refuse(format!("autorité du plan illisible : {error}")))?;
        // The latest frozen coordinator tree can already contain an earlier
        // accepted plan. Starting there keeps later edits based on that result
        // from conflicting with an older snapshot of the coordinator.
        let base = latest.base;
        let mut commit = base.clone();
        let inputs = inputs_of(plan).ok_or_else(|| refuse("checkpoint accepté manquant".into()))?;
        let mut prior = Vec::new();
        let mut merged = Vec::new();
        let mut tainted_workers = Vec::new();
        for current in &plans {
            let authority: AutomaticPlan = serde_json::from_value(
                current
                    .automatic
                    .clone()
                    .ok_or_else(|| refuse("un plan précédent n’est pas automatique".into()))?,
            )
            .map_err(|error| refuse(format!("autorité du plan illisible : {error}")))?;
            self.check_plan_identity(task, &events, &authority)?;
            let current_inputs =
                inputs_of(current).ok_or_else(|| refuse("checkpoint accepté manquant".into()))?;
            for accepted in current.accepted.values() {
                self.check_plan_commit(task, &accepted.base)?;
                self.check_plan_commit(task, &accepted.commit)?;
            }
            let combine = self.combine_all(current)?;
            let combined =
                match combine.build(&task.worktree, &commit, &task.id) {
                    Ok(combined) => combined,
                    Err(reason) => {
                        if let Some(conflict) = combine.conflict() {
                            self.record(&task.id, Some(task.turn), "plan.assembly_conflict", json!({
                            "plan":current.view.id, "declarationSeq":current.declared_seq,
                            "base":authority.base, "inputs":current_inputs, "conflict":conflict
                        }))?;
                        }
                        return Err(refuse(reason));
                    }
                };
            let parts = combined.journal["merged"]
                .as_array()
                .ok_or_else(|| refuse("manifeste d’assemblage illisible".into()))?;
            for part in parts {
                let mut part = part.clone();
                if plans.len() > 1 {
                    part["plan"] = json!(current.view.id);
                }
                merged.push(part);
            }
            for worker in combine.tainted {
                if !tainted_workers.contains(&worker) {
                    tainted_workers.push(worker);
                }
            }
            if current.declared_seq != plan.declared_seq {
                prior.push(PriorPlan {
                    plan: current.view.id.clone(),
                    declaration_seq: current.declared_seq,
                    base: authority.base,
                    inputs: current_inputs,
                });
            }
            commit = combined.commit;
        }
        let tree = read_history(
            &task.worktree.repo,
            None,
            &["rev-parse", "--verify", &format!("{}^{{tree}}", commit)],
        )?
        .trim()
        .to_owned();
        let mut candidate = PlanAssembly {
            plan: plan_id.to_owned(),
            declaration_seq: plan.declared_seq,
            base,
            commit,
            tree,
            inputs,
            merged,
            tainted_workers,
            prior,
        };
        // Rebuilding the same trees can make a different commit timestamp. Reuse
        // the already journaled, pinned commit for the same complete manifest.
        for event in events
            .iter()
            .rev()
            .filter(|event| event.kind == "plan.assembly_prepared")
        {
            let Ok(previous) = serde_json::from_value::<PlanAssembly>(event.payload.clone()) else {
                continue;
            };
            let mut compare = candidate.clone();
            compare.commit = previous.commit.clone();
            if compare == previous && self.check_plan_commit(task, &previous.commit).is_ok() {
                let previous_tree = read_history(
                    &task.worktree.repo,
                    None,
                    &[
                        "rev-parse",
                        "--verify",
                        &format!("{}^{{tree}}", previous.commit),
                    ],
                )?;
                if previous_tree.trim() == previous.tree {
                    candidate.commit = previous.commit;
                    task.worktree.pin_plan_commit(&task.id, &candidate.commit)?;
                    return Ok(candidate);
                }
            }
        }
        task.worktree.pin_plan_commit(&task.id, &candidate.commit)?;
        self.record(
            &task.id,
            Some(task.turn),
            "plan.assembly_prepared",
            json!(candidate),
        )?;
        Ok(candidate)
    }
}
