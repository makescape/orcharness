//! A correction reuses the worker session and budget, never its sealed process domain.
use super::{
    git_object, sha, MissionCheckpoint, MissionContinuation, MissionExecutor, MissionStopProof,
    MissionVerification, Phase, Run, Trial,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

const MAX_CORRECTIONS: usize = 2;

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct RejectedCheckpoint {
    id: String,
    proof: MissionStopProof,
    checkpoint: MissionCheckpoint,
    verification: MissionVerification,
}

impl Trial {
    pub(super) fn check_correction_progress(
        &self,
        repo: &Path,
        next: &MissionCheckpoint,
    ) -> Result<(), &'static str> {
        if self.corrections.is_empty() {
            return Ok(());
        }
        let tree = |commit: &str| {
            git_object(repo, commit, "^{tree}").ok_or("cannot verify the corrected tree")
        };
        let current = tree(&next.commit)?;
        for earlier in &self.corrections {
            if tree(&earlier.checkpoint.commit)? == current {
                return Err("correction did not change the rejected tree");
            }
        }
        Ok(())
    }
}

impl Run {
    pub(super) fn occupied_domains(&self) -> BTreeSet<String> {
        self.trials
            .iter()
            .flat_map(|trial| {
                std::iter::once(trial.attempt.domain.clone()).chain(
                    trial
                        .corrections
                        .iter()
                        .map(|earlier| earlier.proof.domain.clone()),
                )
            })
            .collect()
    }

    pub(super) fn correct_or_hold(
        &mut self,
        index: usize,
        backend: &dyn MissionExecutor,
        failure: &str,
    ) {
        let occupied = self.occupied_domains();
        let trial = &mut self.trials[index];
        if trial.corrections.len() >= MAX_CORRECTIONS {
            trial.hold(format!("{failure}: correction limit reached"));
            return;
        }
        let (Some(proof), Some(checkpoint), Some(verification), Some(session)) = (
            &trial.proof,
            &trial.checkpoint,
            &trial.verification,
            &trial.worker_session,
        ) else {
            trial.hold("correction requires a stopped worker and frozen verification evidence");
            return;
        };
        let id = sha(&json!({
            "attempt": trial.attempt.task_id, "revision": self.revision,
            "checkpoint": checkpoint.commit, "correction": trial.corrections.len() + 1,
        }));
        let domain = match backend.prepare_correction(&trial.attempt, session, &id) {
            Ok(domain) if !domain.trim().is_empty() && !occupied.contains(&domain) => domain,
            Ok(_) => {
                trial.hold("correction refused a missing or reused process domain");
                return;
            }
            Err(_) => {
                trial.hold(format!("{failure}: worker correction unavailable"));
                return;
            }
        };
        let request = MissionContinuation::Correction {
            id: id.clone(),
            worker_session: session.clone(),
            checkpoint: checkpoint.commit.clone(),
            failed_checks: verification
                .checks
                .iter()
                .filter(|check| !check.passed)
                .map(|check| check.id.clone())
                .collect(),
            findings: verification
                .review
                .as_ref()
                .map(|review| review.findings.clone())
                .unwrap_or_default(),
        };
        trial.corrections.push(RejectedCheckpoint {
            id,
            proof: proof.clone(),
            checkpoint: checkpoint.clone(),
            verification: verification.clone(),
        });
        trial.proof = None;
        trial.checkpoint = None;
        trial.verification = None;
        trial.untrusted_report = None;
        trial.reason = None;
        trial.attempt.domain = domain;
        // The caller persists this intent before another sweep can dispatch it.
        trial.phase = Phase::Continuation { request };
    }
}
