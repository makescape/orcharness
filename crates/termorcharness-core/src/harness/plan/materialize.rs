//! Durable materialization of an explicitly reviewed assembly proposal.
use super::assembly::{matches_manifest, AssemblyProposal};
use super::automatic::AutomaticPlan;
use super::replay::replay_with_evidence;
use super::run::{coordinator_file_lock, coordinator_lock};
use super::{automatic_candidate_ready, Harness, HarnessError};
use crate::harness::assembly_recovery;
use crate::harness::Task;
use crate::permissions::{Decision, PermissionRequest, RequestKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use termorcharness_git::{read_history, AssemblyDeltaState, Checkpoint};
use termorcharness_store::journal::Event;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Intent {
    proposal: AssemblyProposal,
    expected_ref: String,
}

/// The outcome of explicitly reconciling an interrupted assembly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssemblyRecovery {
    NothingPending,
    NotStarted,
    Completed,
}

/// Prove that this exact candidate descends from the materialized accepted
/// inputs and that a successful later turn verified its exact tree.
pub(in crate::harness) fn validate_assembly_lineage(
    events: &[Event],
    repo: &Path,
    commit: &str,
) -> Result<(), String> {
    let fail = || {
        "la filiation du candidat vérifié avec l’assemblage accepté n’est pas établie".to_owned()
    };
    let receipt = events
        .iter()
        .rev()
        .find(|event| event.kind == "plan.assembly_materialized")
        .ok_or_else(fail)?;
    let intent_seq = receipt.payload["intentSeq"].as_i64().ok_or_else(fail)?;
    let intent_event = events
        .iter()
        .find(|event| {
            event.seq == intent_seq
                && event.kind == "plan.assembly_intent"
                && event.seq < receipt.seq
        })
        .ok_or_else(fail)?;
    let intent: Intent =
        serde_json::from_value(intent_event.payload.clone()).map_err(|_| fail())?;
    let proposal = &intent.proposal;
    if receipt.payload["proposal"] != json!(proposal)
        || receipt.payload["checkpoint"] != proposal.candidate
    {
        return Err(fail());
    }
    if !events.iter().any(|event| {
        event.kind == "plan.assembly_proposed"
            && event.seq < intent_seq
            && event.payload == json!(proposal)
    }) || !events.iter().any(|event| {
        event.kind == "plan.assembly_prepared"
            && event.seq < intent_seq
            && event.payload == json!(proposal.assembly)
    }) || !events.iter().any(|event| {
        event.kind == "checkpoint.created"
            && event.seq > intent_seq
            && event.seq < receipt.seq
            && event.payload["commit"] == proposal.candidate
    }) {
        return Err(fail());
    }
    if events.iter().any(|event| {
        event.seq > receipt.seq
            && matches!(event.kind.as_str(), "checkpoint.restored" | "task.rebased")
    }) {
        return Err(fail());
    }
    let plans = replay_with_evidence(events);
    if !matches_manifest(&plans, &proposal.assembly) {
        return Err(fail());
    }
    let valid_oid =
        |id: &str| matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid_oid(&proposal.candidate) || !valid_oid(commit) {
        return Err(fail());
    }
    read_history(
        repo,
        None,
        &["merge-base", "--is-ancestor", &proposal.candidate, commit],
    )
    .map_err(|_| fail())?;
    let tree = read_history(
        repo,
        None,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )
    .map_err(|_| fail())?;
    let verification = events
        .iter()
        .rev()
        .find(|event| event.kind == "verification.finished")
        .ok_or_else(fail)?;
    let turn = verification.turn.ok_or_else(fail)?;
    if verification.seq <= receipt.seq
        || verification.payload["status"] != "verified"
        || verification.payload["treeUnchanged"] != true
        || verification.payload["tree"].as_str().map(str::trim) != Some(tree.trim())
    {
        return Err(fail());
    }
    let started = events
        .iter()
        .find(|event| {
            event.kind == "turn.started"
                && event.turn == Some(turn)
                && event.seq > receipt.seq
                && event.seq < verification.seq
        })
        .ok_or_else(fail)?;
    let checkpoint = events
        .iter()
        .find(|event| {
            event.kind == "checkpoint.created"
                && event.turn == Some(turn)
                && event.seq > verification.seq
                && event.payload["commit"] == commit
        })
        .ok_or_else(fail)?;
    let terminal = events
        .iter()
        .find(|event| {
            event.turn == Some(turn)
                && event.seq > started.seq
                && matches!(event.kind.as_str(), "turn.finished" | "turn.failed")
        })
        .ok_or_else(fail)?;
    if terminal.kind != "turn.finished"
        || terminal.seq <= checkpoint.seq
        || terminal.payload["checkpoint"] != commit
        || terminal.payload["completion"] != "verified"
    {
        return Err(fail());
    }
    Ok(())
}

impl Harness {
    /// Materialize the exact journaled proposal. The caller holds the task
    /// exclusively; protected paths still go through the ordinary permission cards.
    pub fn materialize_plan_assembly(
        &self,
        task: &mut Task,
        proposal: &AssemblyProposal,
    ) -> Result<Checkpoint, HarnessError> {
        if self.prepare_plan_assembly(task, &proposal.assembly.plan)? != proposal.assembly {
            return Err(HarnessError::Plan(
                "la proposition d’assemblage est périmée".into(),
            ));
        }
        // Never hold the coordinator lock while waiting for a permission card.
        for path in &proposal.paths {
            let request = PermissionRequest {
                kind: RequestKind::HostCall,
                name: "fs.write".into(),
                input: json!({"path": path}),
            };
            if let Decision::Deny { reason } = self.authorize(
                &task.id,
                task.turn,
                task.mode(),
                task.taint.sources(),
                request,
            )? {
                return Err(HarnessError::Plan(format!(
                    "écriture refusée pour {path} : {reason}"
                )));
            }
        }
        let lock = coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file =
            coordinator_file_lock(&self.config.data_dir, &task.id).map_err(HarnessError::Plan)?;
        let events = self.events_of(&task.id)?;
        assembly_recovery::ensure_resolved(&events)?;
        if crate::harness::resume::unfinished_turn(&events).is_some() {
            return Err(HarnessError::Plan("un tour est encore en cours".into()));
        }
        if !events
            .iter()
            .any(|event| event.kind == "plan.assembly_proposed" && event.payload == json!(proposal))
        {
            return Err(HarnessError::Plan("proposition absente du journal".into()));
        }
        if !automatic_candidate_ready(&events).map_err(HarnessError::Plan)? {
            return Err(HarnessError::Plan("aucun plan automatique accepté".into()));
        }
        let plans = replay_with_evidence(&events);
        if !matches_manifest(&plans, &proposal.assembly) {
            return Err(HarnessError::Plan("filiation des plans non établie".into()));
        }
        for plan in &plans {
            let authority: AutomaticPlan =
                serde_json::from_value(plan.automatic.clone().unwrap_or(Value::Null))
                    .map_err(|error| HarnessError::Plan(format!("autorité illisible : {error}")))?;
            self.check_plan_identity(task, &events, &authority)?;
        }
        self.check_plan_commit(task, &proposal.before)?;
        self.check_plan_commit(task, &proposal.candidate)?;
        let paths: Vec<String> = task
            .worktree
            .diff(&proposal.before, &proposal.candidate)?
            .into_iter()
            .map(|change| change.path)
            .collect();
        if paths != proposal.paths {
            return Err(HarnessError::Plan(
                "les chemins de la proposition ont changé".into(),
            ));
        }
        self.stop_rlm_jobs(task)?;
        task.kernel.shutdown();
        task.last_tree = None;
        let observed = task
            .worktree
            .assembly_delta_state(&proposal.before, &proposal.candidate)
            .map_err(|error| HarnessError::Plan(error.to_string()))?;
        if observed != AssemblyDeltaState::Before
            && !(observed == AssemblyDeltaState::After && paths.is_empty())
        {
            return Err(HarnessError::Plan(
                "le dossier a changé depuis la proposition".into(),
            ));
        }
        let intent = Intent {
            proposal: proposal.clone(),
            expected_ref: task.worktree.assembly_checkpoint_ref(),
        };
        let event = self.record(
            &task.id,
            Some(task.turn),
            "plan.assembly_intent",
            json!(intent),
        )?;
        task.worktree
            .apply_assembly_delta(&proposal.before, &proposal.candidate, &task.scratch)
            .map_err(|error| HarnessError::Plan(format!("assemblage à réconcilier : {error}")))?;
        self.finish_assembly(task, event.seq, &intent)
    }

    /// Reconcile an intent without retrying a possibly partial write. A clean
    /// preimage is recorded as not started; a postimage receives its checkpoint.
    pub fn reconcile_plan_assembly(
        &self,
        task: &mut Task,
    ) -> Result<AssemblyRecovery, HarnessError> {
        let lock = coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file =
            coordinator_file_lock(&self.config.data_dir, &task.id).map_err(HarnessError::Plan)?;
        let events = self.events_of(&task.id)?;
        let Some(event) = assembly_recovery::pending(&events)? else {
            return Ok(AssemblyRecovery::NothingPending);
        };
        let intent: Intent = serde_json::from_value(event.payload.clone()).map_err(|error| {
            HarnessError::Plan(format!("intention d’assemblage illisible : {error}"))
        })?;
        self.check_plan_commit(task, &intent.proposal.before)?;
        self.check_plan_commit(task, &intent.proposal.candidate)?;
        if !intent.expected_ref.is_empty() {
            self.check_plan_commit(task, &intent.expected_ref)?;
        }
        self.stop_rlm_jobs(task)?;
        task.kernel.shutdown();
        task.last_tree = None;
        match task.worktree.assembly_delta_state(&intent.proposal.before, &intent.proposal.candidate).map_err(|error| HarnessError::Plan(error.to_string()))? {
            AssemblyDeltaState::Before => {
                if task.worktree.assembly_checkpoint_ref() != intent.expected_ref {
                    return Err(HarnessError::Plan("checkpoint modifié : assemblage incertain".into()));
                }
                self.record(&task.id, Some(task.turn), "plan.assembly_aborted", json!({"intentSeq":event.seq,"reason":"before"}))?;
                Ok(AssemblyRecovery::NotStarted)
            }
            AssemblyDeltaState::After => {
                self.finish_assembly(task, event.seq, &intent)?;
                Ok(AssemblyRecovery::Completed)
            }
            AssemblyDeltaState::Uncertain => Err(HarnessError::Plan("assemblage partiel ou dossier modifié : conserver les fichiers et résoudre manuellement".into())),
        }
    }

    fn finish_assembly(
        &self,
        task: &mut Task,
        intent_seq: i64,
        intent: &Intent,
    ) -> Result<Checkpoint, HarnessError> {
        let checkpoint = task
            .worktree
            .checkpoint_assembly(
                &intent.proposal.before,
                &intent.proposal.candidate,
                &intent.expected_ref,
            )
            .map_err(|error| HarnessError::Plan(format!("assemblage à réconcilier : {error}")))?;
        // Cached private indexes may predate newly tracked ignored files.
        for name in ["cells.index", "verification.index", "rlm-state.index"] {
            match std::fs::remove_file(task.scratch.join(name)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.record(
            &task.id,
            Some(task.turn),
            "checkpoint.created",
            json!(checkpoint),
        )?;
        self.record(&task.id, Some(task.turn), "plan.assembly_materialized", json!({"intentSeq":intent_seq,"proposal":intent.proposal,"checkpoint":checkpoint.commit}))?;
        Ok(checkpoint)
    }
}
