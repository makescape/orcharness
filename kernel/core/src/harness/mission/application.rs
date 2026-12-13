use super::{sha, Harness, HarnessError};
use crate::harness::apply::{pending_apply, project_file_lock, project_lock};
use orcharness_kernel_git::{
    apply_changes, common_dir, matches_apply_image, pin_apply_commits, pin_apply_images,
    prepare_apply, project_head, validate_apply_images, ApplyImages,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(super) const UNCERTAIN: &str = "mission.application_uncertain";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Preview {
    revision: String,
    head: String,
    candidate: String,
    evidence: String,
    images: ApplyImages,
}

impl Preview {
    pub(super) fn confirmation(&self) -> String {
        sha(&json!(self))
    }
}

fn refused(reason: impl Into<String>) -> HarnessError {
    HarnessError::Apply(reason.into())
}

fn plan_repo(plan: &Value) -> Result<PathBuf, HarnessError> {
    let path = Path::new(
        plan["repo"]
            .as_str()
            .ok_or_else(|| refused("approved project missing"))?,
    );
    let canonical = orcharness_kernel_platform::canonicalize(path)?;
    if path != canonical {
        return Err(refused("mission project path changed"));
    }
    let identity = orcharness_kernel_platform::directory_identity(&common_dir(path)?)?;
    if plan["repoIdentity"] != identity {
        return Err(refused("mission project identity changed"));
    }
    Ok(canonical)
}

impl Harness {
    pub(super) fn preview_mission_apply(
        &self,
        task_id: &str,
        view: &Value,
    ) -> Result<Preview, HarnessError> {
        let plan = &view["plan"];
        let repo = plan_repo(plan)?;
        let lock = project_lock(&repo)?;
        let _project = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = project_file_lock(&repo)?;
        plan_repo(plan)?;
        let (revision, candidate, evidence) = approved_candidate(view)?;
        let head = project_head(&repo)?;
        if plan["base"] != head {
            return Err(refused("project HEAD changed since the approved revision"));
        }
        let events = self.journal.task_events(task_id)?;
        crate::harness::assembly_recovery::ensure_resolved(&events)?;
        if pending_apply(&events).map_err(refused)?.is_some() {
            return Err(refused("earlier application must be reconciled first"));
        }
        let images =
            prepare_apply(&repo, &head, &candidate).map_err(|error| refused(error.to_string()))?;
        Ok(Preview {
            revision,
            head,
            candidate,
            evidence,
            images,
        })
    }

    pub(super) fn confirmed_mission_apply(
        &self,
        task_id: &str,
        view: &Value,
        preview: &Preview,
        key: &str,
    ) -> Result<Value, HarnessError> {
        let confirmation = preview.confirmation();
        let (revision, candidate, evidence) = approved_candidate(view)?;
        if (revision, candidate, evidence)
            != (
                preview.revision.clone(),
                preview.candidate.clone(),
                preview.evidence.clone(),
            )
        {
            return Err(refused(
                "candidate or verification changed after application preview",
            ));
        }
        let plan = &view["plan"];
        let repo = plan_repo(plan)?;
        let lock = project_lock(&repo)?;
        let _project = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = project_file_lock(&repo)?;
        plan_repo(plan)?;
        let events = self.journal.task_events(task_id)?;
        crate::harness::assembly_recovery::ensure_resolved(&events)?;
        let existing = events.iter().find(|event| {
            event.kind == "task.changes_applied"
                && event.payload["missionConfirmation"] == confirmation
        });
        if let Some(receipt) = existing {
            if receipt.payload["missionKey"] == key {
                return Ok(receipt.payload.clone());
            }
            return Err(refused("this candidate was already applied"));
        }
        let pending = pending_apply(&events).map_err(refused)?;
        if pending.is_some_and(|intent| {
            intent.payload["missionConfirmation"] != confirmation
                || intent.payload["missionKey"] != key
        }) {
            return Err(refused("another application must be reconciled first"));
        }
        let from = &preview.head;
        let to = &preview.candidate;
        if project_head(&repo)? != *from {
            if pending.is_some() {
                self.record(
                    task_id,
                    None,
                    UNCERTAIN,
                    json!({
                        "missionRevision":preview.revision, "missionConfirmation":confirmation,
                        "reason":"project HEAD changed during application",
                    }),
                )?;
            }
            return Err(refused("project HEAD changed after application preview"));
        }
        validate_apply_images(&repo, from, to, &preview.images)
            .map_err(|error| refused(error.to_string()))?;
        let matches = |tree: &str| {
            matches_apply_image(&repo, tree, &preview.images.paths)
                .map_err(|error| refused(error.to_string()))
        };
        let mut verified_after = false;
        let intent_seq = if let Some(intent) = pending {
            if intent.payload["from"] != *from
                || intent.payload["to"] != *to
                || intent.payload["images"] != json!(preview.images)
            {
                return Err(refused(
                    "application intent differs from the confirmed preview",
                ));
            }
            verified_after = matches(&preview.images.after)?;
            if !verified_after && !matches(&preview.images.before)? {
                self.record(
                    task_id,
                    None,
                    UNCERTAIN,
                    json!({
                        "missionRevision":preview.revision,"missionConfirmation":confirmation,
                        "reason":"project files match neither confirmed image",
                    }),
                )?;
                return Err(refused(
                    "application uncertain: project files match neither confirmed image",
                ));
            }
            intent.seq
        } else {
            if !matches(&preview.images.before)? {
                return Err(refused("project paths changed after application preview"));
            }
            pin_apply_commits(&repo, task_id, from, to)?;
            pin_apply_images(&repo, task_id, &preview.images)?;
            self.record(task_id, None, "task.apply_intent", json!({
                "from":from,"to":to,"images":preview.images,"protocol":1,
                "missionRevision":preview.revision,"missionConfirmation":confirmation,"missionKey":key,
            }))?.seq
        };
        if !verified_after {
            let applied = apply_changes(&repo, from, to);
            if applied.is_err() || !matches(&preview.images.after).unwrap_or(false) {
                self.record(
                    task_id,
                    None,
                    UNCERTAIN,
                    json!({
                        "missionRevision":preview.revision,"missionConfirmation":confirmation,
                        "reason":"could not verify the confirmed result after application",
                    }),
                )?;
                return Err(refused(
                    "application uncertain: confirmed result could not be verified",
                ));
            }
        }
        let receipt = self.record(
            task_id,
            None,
            "task.changes_applied",
            json!({
                "from":from,"to":to,"files":preview.images.paths,"intentSeq":intent_seq,
                "recovered":verified_after,"missionRevision":preview.revision,
                "missionConfirmation":confirmation,"missionKey":key,
            }),
        )?;
        Ok(receipt.payload)
    }
}

/// Bind the whole proof at completion, before a preview may be requested.
/// A later coordinator decision may have usage of its own, but cannot change
/// any worker's stop, checkpoint, correction, check or review receipt.
pub(super) fn evidence_digest(plan: &Value, run: &Value) -> String {
    sha(&json!({
        "revision":run["revision"], "plan":plan, "candidate":run["candidate"],
        "trials":run["trials"], "integrated":run["integrated"],
    }))
}

fn approved_candidate(view: &Value) -> Result<(String, String, String), HarnessError> {
    let plan = &view["plan"];
    let run = &view["execution"];
    let integrated = run["integrated"]
        .as_object()
        .ok_or_else(|| refused("verified integration evidence missing"))?;
    let task_count = plan["tasks"].as_array().map_or(0, Vec::len);
    let revision = view["revision"]
        .as_str()
        .ok_or_else(|| refused("mission revision missing"))?;
    let candidate = run["candidate"]
        .as_str()
        .ok_or_else(|| refused("mission candidate missing"))?;
    let evidence = evidence_digest(plan, run);
    if run["state"] != "verified"
        || run["revision"] != revision
        || run["verifiedEvidence"] != evidence
        || view["planDigest"] != sha(plan)
        || integrated.is_empty()
        || integrated.len() != task_count
        || !integrated
            .values()
            .any(|entry| entry["commit"] == candidate && entry["finalReview"]["verdict"] == "pass")
    {
        return Err(refused(
            "mission has no complete independently verified candidate",
        ));
    }
    Ok((revision.into(), candidate.into(), evidence))
}
