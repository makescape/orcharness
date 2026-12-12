//! Receipts received through the trusted executor, never parsed from worker prose.
use super::{valid_scope, MissionCheckRequest, MissionEvidenceBinding, MissionReviewRequest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// Host evidence that no process of this attempt can act again.
pub struct MissionStopProof {
    /// Launch domain assigned to the attempt before it started.
    pub domain: String,
    /// Host observation after sealing the launch domain against new processes.
    pub receipt: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// Frozen Git state produced after the worker has stopped.
pub struct MissionCheckpoint {
    /// Commit containing the output being assessed.
    pub commit: String,
    /// Starting commit against which changes were measured.
    pub base: String,
    /// Repository-relative paths in the measured change.
    pub changed_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// Result of an approved check against one frozen commit.
pub struct MissionCheck {
    /// Identifier of the check in the approved definition.
    pub id: String,
    /// Exact approved check operation, revision, commit and policy.
    #[serde(flatten)]
    pub binding: MissionEvidenceBinding,
    /// Whether the check met its acceptance condition.
    pub passed: bool,
    /// Proof that the disposable check scope is sealed and stopped.
    #[serde(default)]
    pub stop_receipt: String,
}

pub(super) fn check_receipts(
    receipts: &[MissionCheck],
    request: &MissionCheckRequest,
) -> Result<bool, &'static str> {
    let ids: BTreeSet<_> = request.definitions.keys().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    if receipts.iter().any(|receipt| {
        receipt.binding != request.binding
            || !valid_receipt(&receipt.stop_receipt)
            || !seen.insert(receipt.id.as_str())
    }) || seen != ids
    {
        return Err("approved check evidence is missing, unbound or lacks stop proof");
    }
    Ok(receipts.iter().all(|receipt| receipt.passed))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// Evidence required to accept a frozen worker result.
pub struct MissionVerification {
    /// Receipts for the checks approved for the node.
    pub checks: Vec<MissionCheck>,
    /// Independent verdict on the same revision and commit.
    pub review: Option<MissionReview>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// A reviewer identity and verdict bound to the exact input it examined.
pub struct MissionReview {
    /// Exact approved review operation, revision, commit and policy.
    #[serde(flatten)]
    pub binding: MissionEvidenceBinding,
    /// A unique ID for the independent review session.
    pub session: String,
    /// Provider of the review session.
    pub provider: String,
    /// Model used by the reviewer.
    pub model: String,
    /// Verdict submitted through the structured reviewer tool, when available.
    pub verdict: Option<MissionVerdict>,
    /// Structured findings from the same tool submission.
    #[serde(default)]
    pub findings: Vec<MissionFinding>,
    /// Proof that the independent review scope is sealed and stopped.
    #[serde(default)]
    pub stop_receipt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
/// A structured independent review decision.
pub enum MissionVerdict {
    /// The frozen work meets the approved criteria.
    Pass,
    /// The frozen work fails the approved criteria.
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
/// Severity reported by the structured reviewer tool.
pub enum MissionFindingSeverity {
    /// Low impact.
    Low,
    /// Moderate impact.
    Medium,
    /// High impact.
    High,
    /// Severe impact that blocks the result.
    Critical,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Location and impact of a structured reviewer finding.
pub struct MissionFinding {
    /// Repository-relative file.
    pub file: String,
    /// One-based line number.
    pub line: u32,
    /// Impact of the reported issue.
    pub severity: MissionFindingSeverity,
}

impl MissionCheckpoint {
    pub(super) fn validate(
        &self,
        base: &str,
        touches: Option<&[String]>,
    ) -> Result<(), &'static str> {
        if !commit_id(&self.commit) || self.base != base {
            return Err("checkpoint does not match the admitted base");
        }
        if self.changed_paths.iter().any(|path| {
            !valid_scope(path)
                || touches.is_some_and(|allowed| {
                    !allowed.iter().any(|scope| {
                        path == scope
                            || path
                                .strip_prefix(scope)
                                .is_some_and(|suffix| suffix.starts_with('/'))
                    })
                })
        }) {
            return Err("checkpoint contains changes outside the approved paths");
        }
        Ok(())
    }
}

impl MissionReview {
    pub(super) fn validate(
        &self,
        request: &MissionReviewRequest,
        used_sessions: &BTreeSet<String>,
    ) -> Result<MissionVerdict, &'static str> {
        if self.binding != request.binding
            || !valid_receipt(&self.session)
            || used_sessions.contains(&self.session)
            || self.provider != request.reviewer.provider
            || self.model != request.reviewer.model
            || !valid_receipt(&self.stop_receipt)
            || self.findings.len() > 64
            || self
                .findings
                .iter()
                .any(|finding| !valid_scope(&finding.file) || finding.line == 0)
            || self.verdict == Some(MissionVerdict::Fail) && self.findings.is_empty()
        {
            return Err("independent review is stale, reused or missing trusted evidence");
        }
        self.verdict
            .ok_or("independent review returned no structured verdict")
    }
}

pub(super) fn valid_receipt(receipt: &str) -> bool {
    !receipt.trim().is_empty() && receipt.len() <= 256 && !receipt.chars().any(char::is_control)
}

pub(super) fn commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{MissionReviewTarget, MissionReviewer, MissionVerificationPolicy};

    #[test]
    fn paths_and_independent_evidence_are_bound_to_the_approved_checkpoint() {
        let base = "1".repeat(40);
        let mut change = MissionCheckpoint {
            commit: "2".repeat(40),
            base: base.clone(),
            changed_paths: vec!["src/ok.rs".into()],
        };
        change.validate(&base, Some(&["src".into()])).unwrap();
        assert!(change.validate(&base, Some(&[])).is_err());
        change.changed_paths.push("src-other/forbidden.rs".into());
        assert!(change.validate(&base, Some(&["src".into()])).is_err());
        let binding = MissionEvidenceBinding::checks(
            "owner",
            "approved",
            &change.commit,
            &MissionVerificationPolicy::default(),
            "node",
        )
        .for_review();
        let request = MissionReviewRequest {
            binding: binding.clone(),
            reviewer: MissionReviewer {
                provider: "fixture".into(),
                model: "scripted".into(),
            },
            limits: Default::default(),
            target: MissionReviewTarget::Node,
            mission_objective: None,
            objectives: Vec::new(),
            diff: change,
            checks: Vec::new(),
        };
        let mut review = MissionReview {
            binding,
            session: "reviewer".into(),
            provider: "fixture".into(),
            model: "scripted".into(),
            verdict: Some(MissionVerdict::Pass),
            findings: Vec::new(),
            stop_receipt: "stop".into(),
        };
        let used = BTreeSet::from(["worker".to_owned()]);
        assert_eq!(review.validate(&request, &used), Ok(MissionVerdict::Pass));
        review.binding.revision = "old".into();
        assert!(review.validate(&request, &used).is_err());
        review.binding = request.binding.clone();
        review.binding.checkpoint = base;
        assert!(review.validate(&request, &used).is_err());
        review.binding = request.binding.clone();
        review.session = "worker".into();
        assert!(review.validate(&request, &used).is_err());
    }
}
