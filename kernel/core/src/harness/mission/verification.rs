//! Project-approved verification policy and frozen evidence requests.
use super::{sha, valid_label, MissionCheckpoint};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// A local project check approved before it can appear in a mission.
pub struct MissionCheckDefinition {
    /// Literal program and arguments from the approved configuration.
    pub argv: Vec<String>,
    /// Maximum wall seconds for the check and its processes.
    pub timeout_seconds: u64,
    /// Maximum memory available to the isolated process domain.
    pub memory_bytes: u64,
    /// Maximum number of processes in the isolated process domain.
    pub max_processes: u32,
    /// Maximum retained output for the whole check.
    pub output_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Watchdog limits for a fresh read-only reviewer.
pub struct MissionReviewLimits {
    /// Maximum seconds to start the review.
    pub start_seconds: u64,
    /// Maximum seconds without reviewer activity.
    pub idle_seconds: u64,
    /// Maximum wall seconds for the entire review.
    pub total_seconds: u64,
}

impl Default for MissionReviewLimits {
    fn default() -> Self {
        Self {
            start_seconds: 60,
            idle_seconds: 300,
            total_seconds: 900,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Exact provider and model selected by the approved review policy.
pub struct MissionReviewer {
    /// Provider receiving the frozen diff.
    pub provider: String,
    /// Model used in an independent session.
    pub model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Verification rules from a project's operator-approved configuration.
pub struct MissionVerificationPolicy {
    /// The approved definitions models may reference by identifier.
    pub checks: BTreeMap<String, MissionCheckDefinition>,
    /// Approved reviewer model for each worker provider.
    pub review_models: BTreeMap<String, String>,
    /// Explicit project opt-in to a specific reviewer on another provider.
    #[serde(default)]
    pub cross_provider: Option<MissionReviewer>,
    /// Watchdog settings for every node and final review.
    #[serde(default)]
    pub review_limits: MissionReviewLimits,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum VerificationMode {
    Checks,
    #[default]
    Review,
}

impl VerificationMode {
    pub(super) fn from_task(task: &Value) -> Result<Self, String> {
        task.get("verify")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map(Option::unwrap_or_default)
            .map_err(|_| "mission verify must be checks or review".into())
    }
}

impl MissionVerificationPolicy {
    pub(super) fn validate(&self) -> Result<(), String> {
        let valid_model = |model: &str| {
            !model.trim().is_empty() && model.len() <= 256 && !model.chars().any(char::is_control)
        };
        let limits = self.review_limits;
        if self.checks.len() > 64
            || self.checks.iter().any(|(id, check)| {
                !valid_label(id, 64)
                    || check.argv.is_empty()
                    || check.argv.len() > 32
                    || check.argv[0].trim().is_empty()
                    || check
                        .argv
                        .iter()
                        .any(|arg| arg.len() > 1024 || arg.contains('\0'))
                    || !(1..=2700).contains(&check.timeout_seconds)
                    || check.memory_bytes == 0
                    || check.max_processes == 0
                    || !(1..=65_536).contains(&check.output_bytes)
            })
            || self.review_models.len() > 16
            || self
                .review_models
                .iter()
                .any(|(provider, model)| !valid_label(provider, 64) || !valid_model(model))
            || self.cross_provider.as_ref().is_some_and(|reviewer| {
                !valid_label(&reviewer.provider, 64) || !valid_model(&reviewer.model)
            })
            || !(1..=2700).contains(&limits.total_seconds)
            || !(1..=limits.total_seconds).contains(&limits.start_seconds)
            || !(1..=limits.total_seconds).contains(&limits.idle_seconds)
        {
            return Err("invalid mission verification policy".into());
        }
        Ok(())
    }

    pub(super) fn from_plan(plan: &Value) -> Result<Self, String> {
        let policy: Self = serde_json::from_value(plan["verificationPolicy"].clone())
            .map_err(|_| "the revision has no pinned project verification policy".to_owned())?;
        policy.validate()?;
        policy.check_definitions(&plan["finalChecks"])?;
        for task in plan["tasks"]
            .as_array()
            .ok_or("missing approved task graph")?
        {
            let mode = VerificationMode::from_task(task)?;
            let definitions = policy.check_definitions(&task["checks"])?;
            if mode == VerificationMode::Checks && definitions.is_empty() {
                return Err("checks verification must name a check for done_when".into());
            }
        }
        Ok(policy)
    }

    pub(super) fn check_definitions(
        &self,
        ids: &Value,
    ) -> Result<BTreeMap<String, MissionCheckDefinition>, String> {
        let ids = ids.as_array().ok_or("missing verification checks")?;
        let mut definitions = BTreeMap::new();
        for id in ids {
            let id = id.as_str().ok_or("invalid verification check ID")?;
            let definition = self.checks.get(id).ok_or("unapproved verification check")?;
            if definitions
                .insert(id.to_owned(), definition.clone())
                .is_some()
            {
                return Err("duplicate verification check".into());
            }
        }
        Ok(definitions)
    }

    pub(super) fn reviewer<'a>(
        &self,
        providers: impl IntoIterator<Item = &'a str>,
    ) -> Result<MissionReviewer, String> {
        let providers: BTreeSet<_> = providers.into_iter().collect();
        if let (1, Some(&provider)) = (providers.len(), providers.first()) {
            if let Some(model) = self.review_models.get(provider) {
                return Ok(MissionReviewer {
                    provider: provider.into(),
                    model: model.clone(),
                });
            }
        }
        self.cross_provider
            .clone()
            .filter(|_| !providers.is_empty())
            .ok_or_else(|| "no approved independent reviewer for these worker providers".into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// Identity of one verification operation and its exact approved inputs.
pub struct MissionEvidenceBinding {
    /// Durable operation ID used for dispatch and recovery.
    #[serde(default)]
    pub operation_id: String,
    /// Approved revision.
    pub revision: String,
    /// Frozen commit under test.
    pub checkpoint: String,
    /// Digest of the whole approved verification policy.
    #[serde(default)]
    pub policy_digest: String,
}

impl MissionEvidenceBinding {
    pub(super) fn checks(
        owner: &str,
        revision: &str,
        checkpoint: &str,
        policy: &MissionVerificationPolicy,
        scope: &str,
    ) -> Self {
        let policy_digest = sha(&json!(policy));
        Self {
            operation_id: sha(&json!([owner, revision, checkpoint, policy_digest, scope])),
            revision: revision.into(),
            checkpoint: checkpoint.into(),
            policy_digest,
        }
    }

    pub(super) fn for_review(&self) -> Self {
        Self {
            operation_id: sha(&json!([self.operation_id, "review"])),
            ..self.clone()
        }
    }
}

/// Approved check batch for a single frozen tree.
#[derive(Debug)]
pub struct MissionCheckRequest {
    /// Binding that every check receipt must reproduce.
    pub binding: MissionEvidenceBinding,
    /// Literal definitions from the approved project configuration.
    pub definitions: BTreeMap<String, MissionCheckDefinition>,
}

/// The complete context that a fresh read-only reviewer may receive.
#[derive(Debug)]
pub struct MissionReviewRequest {
    /// Binding that the structured verdict must reproduce.
    pub binding: MissionEvidenceBinding,
    /// Exact permitted reviewer destination.
    pub reviewer: MissionReviewer,
    /// Time limits enforced by a watchdog on the review domain.
    pub limits: MissionReviewLimits,
    /// Whether this review assesses a node or the whole mission candidate.
    pub target: MissionReviewTarget,
    /// Common mission objective, if the approved plan includes one.
    pub mission_objective: Option<String>,
    /// Approved assignment and completion criterion for each node under review.
    pub objectives: Vec<MissionReviewObjective>,
    /// Source references for the approved, frozen diff.
    pub diff: MissionCheckpoint,
    /// Evidence of approved checks already validated by Core.
    pub checks: Vec<super::MissionCheck>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Scope of a structured independent verdict.
pub enum MissionReviewTarget {
    /// One frozen worker checkpoint assessed against its `done_when`.
    Node,
    /// The complete candidate assessed against the approved mission objective.
    Final,
}

#[derive(Debug)]
/// A node's approved objective and the specific criterion for the verdict.
pub struct MissionReviewObjective {
    /// Node identity in the approved plan.
    pub node: String,
    /// Approved assignment text.
    pub prompt: String,
    /// Criterion on which the structured verdict is rendered.
    pub done_when: String,
}

impl MissionReviewObjective {
    pub(super) fn from_task(task: &Value) -> Result<Self, String> {
        Ok(Self {
            node: task["id"]
                .as_str()
                .ok_or("review node is missing")?
                .to_owned(),
            prompt: task["prompt"]
                .as_str()
                .ok_or("review objective is missing")?
                .to_owned(),
            done_when: task["done_when"]
                .as_str()
                .ok_or("review criterion is missing")?
                .to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_defaults_to_the_worker_provider_and_needs_explicit_cross_provider_approval() {
        let mut policy = MissionVerificationPolicy {
            review_models: [("worker".into(), "same-provider-model".into())].into(),
            ..Default::default()
        };
        let same_provider = MissionReviewer {
            provider: "worker".into(),
            model: "same-provider-model".into(),
        };
        assert_eq!(policy.reviewer(["worker"]), Ok(same_provider.clone()));
        assert!(policy.reviewer(["worker", "another-worker"]).is_err());
        assert!(policy.reviewer(["another-worker"]).is_err());
        let cross_provider = MissionReviewer {
            provider: "independent".into(),
            model: "project-approved-model".into(),
        };
        policy.cross_provider = Some(cross_provider.clone());
        assert_eq!(policy.reviewer(["worker"]), Ok(same_provider));
        assert_eq!(
            policy.reviewer(["worker", "another-worker"]),
            Ok(cross_provider)
        );
        assert!(policy.reviewer([]).is_err());
    }
}
