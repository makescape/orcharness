//! Receipts received through the trusted executor, never parsed from worker prose.
use super::valid_scope;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionStopProof {
    pub domain: String,
    /// Host observation after sealing the launch domain against new processes.
    pub receipt: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionCheckpoint {
    pub commit: String,
    pub base: String,
    pub changed_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionCheck {
    pub id: String,
    pub revision: String,
    pub checkpoint: String,
    pub passed: bool,
}

pub(super) fn check_receipts(
    receipts: &[MissionCheck],
    ids: &[&str],
    revision: &str,
    checkpoint: &str,
) -> Result<(), &'static str> {
    let ids: std::collections::BTreeSet<_> = ids.iter().copied().collect();
    let mut seen = std::collections::BTreeSet::new();
    if receipts.iter().any(|receipt| {
        receipt.revision != revision
            || receipt.checkpoint != checkpoint
            || !receipt.passed
            || !seen.insert(receipt.id.as_str())
    }) || seen != ids
    {
        return Err("approved checks are missing, stale or failed");
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionVerification {
    pub checks: Vec<MissionCheck>,
    pub review: MissionReview,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionReview {
    pub revision: String,
    pub checkpoint: String,
    /// A unique ID for the independent review session.
    pub session: String,
    pub provider: String,
    pub model: String,
    pub passed: bool,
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
        revision: &str,
        checkpoint: &str,
        worker_session: &str,
    ) -> Result<(), &'static str> {
        if self.revision != revision
            || self.checkpoint != checkpoint
            || self.session.is_empty()
            || self.session == worker_session
            || self.provider.is_empty()
            || self.model.is_empty()
            || !self.passed
        {
            return Err("independent review is missing, stale or failed");
        }
        Ok(())
    }
}

pub(super) fn commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut review = MissionReview {
            revision: "approved".into(),
            checkpoint: change.commit.clone(),
            session: "reviewer".into(),
            provider: "fixture".into(),
            model: "scripted".into(),
            passed: true,
        };
        review
            .validate("approved", &change.commit, "worker")
            .unwrap();
        assert!(review.validate("old", &change.commit, "worker").is_err());
        assert!(review.validate("approved", &base, "worker").is_err());
        review.session = "worker".into();
        assert!(review
            .validate("approved", &change.commit, "worker")
            .is_err());
    }
}
