//! Project-owned decisions in a dedicated journal stream. The stream survives deletion of
//! the session that requested the grant, and authority comes from its committed events.
use super::{Harness, HarnessError};
use crate::permissions::{Decision, ProjectRuleMatch};
use orcharness_kernel_git::Worktree;
use orcharness_kernel_mcp::{Hub, TransportKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

pub(super) struct Candidate {
    project: PathBuf,
    pub rule: ProjectRuleMatch,
}

pub(super) fn candidate(worktree: &Worktree, hub: &Hub, input: &Value) -> Option<Candidate> {
    if input
        .get("arguments")
        .is_some_and(|args| !args.as_object().is_some_and(|map| map.is_empty()))
    {
        return None;
    }
    let server = input["server"].as_str()?;
    let tool = input["tool"].as_str()?;
    if tool.is_empty()
        || tool.len() > 128
        || !tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return None;
    }
    let spec = hub.servers().iter().find(|spec| spec.name == server)?;
    let endpoint = spec.url.as_deref()?;
    if !anonymous(spec) || !endpoint.starts_with("https://") || endpoint.contains(['?', '#']) {
        return None;
    }
    Some(Candidate {
        project: super::trust::project_of(worktree).ok()?,
        rule: ProjectRuleMatch {
            server: server.into(),
            tool: tool.into(),
            endpoint_sha256: super::trust::sha256(endpoint.as_bytes()),
        },
    })
}

/// A connection that sends no credential: streamable HTTP, no header, no secret, and
/// `oauth: false` (with `oauth` absent or set, the vault may authenticate it after a
/// login, which a grant given before it must not cover; issue #136).
fn anonymous(spec: &orcharness_kernel_mcp::ServerSpec) -> bool {
    spec.transport == TransportKind::StreamableHttp
        && spec.headers.is_empty()
        && spec.secrets.is_empty()
        && spec.oauth == Some(orcharness_kernel_mcp::OAuth::Off)
}

/// Saved project approval for one eligible MCP invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRule {
    /// Identifier used by the client when revoking this grant.
    pub id: String,
    /// Exact server, tool and endpoint identity accepted by the grant.
    #[serde(flatten)]
    pub rule: ProjectRuleMatch,
}

fn stream(project: &Path) -> String {
    format!(
        "approval:{}",
        super::trust::sha256(project.as_os_str().as_encoded_bytes())
    )
}

impl Harness {
    fn project_grants_guard(&self) -> MutexGuard<'_, ()> {
        self.project_grants
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn project_grants_at(
        &self,
        stream: &str,
    ) -> Result<BTreeMap<String, ProjectRule>, HarnessError> {
        let mut rules = BTreeMap::new();
        for event in self
            .journal
            .task_events_matching(stream, "approval.rule_*")?
        {
            match event.kind.as_str() {
                "approval.rule_created" => {
                    if let Ok(rule) = serde_json::from_value::<ProjectRule>(event.payload) {
                        rules.insert(rule.id.clone(), rule);
                    }
                }
                "approval.rule_revoked" => {
                    if let Some(id) = event.payload["id"].as_str() {
                        rules.remove(id);
                    }
                }
                _ => {}
            }
        }
        Ok(rules)
    }

    /// Lists the active persistent approval rules for the resolved project.
    pub fn project_grants(&self, project: &Path) -> Result<Vec<ProjectRule>, HarnessError> {
        let _guard = self.project_grants_guard();
        Ok(self
            .project_grants_at(&stream(project))?
            .into_values()
            .collect())
    }

    /// Revokes the matching project approval and says whether it was active.
    pub fn revoke_project_grant(&self, project: &Path, id: &str) -> Result<bool, HarnessError> {
        let _guard = self.project_grants_guard();
        let stream = stream(project);
        if !self.project_grants_at(&stream)?.contains_key(id) {
            return Ok(false);
        }
        self.record(&stream, None, "approval.rule_revoked", json!({"id": id}))?;
        Ok(true)
    }

    pub(super) fn create_project_grant(
        &self,
        task_id: &str,
        card_id: &str,
        candidate: Candidate,
    ) -> Result<(), HarnessError> {
        let _guard = self.project_grants_guard();
        let stream = stream(&candidate.project);
        if !self
            .project_grants_at(&stream)?
            .values()
            .any(|entry| entry.rule == candidate.rule)
        {
            self.record(
                &stream,
                None,
                "approval.rule_created",
                json!({
                    "id": card_id, "taskId": task_id, "server": candidate.rule.server,
                    "tool": candidate.rule.tool, "endpointSha256": candidate.rule.endpoint_sha256,
                }),
            )?;
        }
        Ok(())
    }

    pub(super) fn use_project_grant(
        &self,
        task_id: &str,
        turn: u32,
        candidate: &Candidate,
        ambiguous: Option<&str>,
    ) -> Result<bool, HarnessError> {
        let _guard = self.project_grants_guard();
        let Some(rule) = self
            .project_grants_at(&stream(&candidate.project))?
            .into_values()
            .find(|entry| entry.rule == candidate.rule)
        else {
            return Ok(false);
        };
        let mut receipt = json!({
            "key": "host:mcp.call", "by": "project_rule", "decision": Decision::Allow, "ruleId": rule.id,
        });
        if let Some(reason) = ambiguous {
            receipt["ambiguous"] = json!(reason);
        }
        self.record(task_id, Some(turn), "permission.decided", receipt)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{
        PermissionMode, PermissionRequest, RequestKind, Rule, StaticApprover,
    };
    use std::sync::Arc;

    /// A server the vault may authenticate after a login (`oauth` absent or set) never
    /// counts as anonymous: a grant given before the login would cover the calls after it.
    #[test]
    fn only_an_oauth_false_server_is_anonymous() {
        let mut spec = orcharness_kernel_mcp::ServerSpec::remote(
            "docs",
            TransportKind::StreamableHttp,
            "https://docs.example/mcp",
        )
        .unwrap();
        assert!(!anonymous(&spec));
        spec.oauth = Some(orcharness_kernel_mcp::OAuth::Client(Default::default()));
        assert!(!anonymous(&spec));
        spec.oauth = Some(orcharness_kernel_mcp::OAuth::Off);
        assert!(anonymous(&spec));
    }

    #[test]
    fn a_project_grant_survives_reopen_and_revocation_stops_later_uses() {
        let data = tempfile::tempdir().unwrap();
        let open = |policy_denies| {
            let mut config = HarnessConfig::new(data.path());
            if policy_denies {
                config
                    .policy
                    .rules
                    .insert("host:mcp.call".into(), Rule::Deny);
            }
            Harness::open(
                config,
                Arc::new(StaticApprover(Decision::Deny {
                    reason: "refused".into(),
                })),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let mut candidate = Candidate {
            project: data.path().join("project"),
            rule: ProjectRuleMatch {
                server: "docs".into(),
                tool: "summary".into(),
                endpoint_sha256: "a".repeat(64),
            },
        };
        let project = candidate.project.clone();
        open(false)
            .create_project_grant(
                "first",
                "card-1",
                Candidate {
                    project: project.clone(),
                    rule: candidate.rule.clone(),
                },
            )
            .unwrap();
        let authorize = |harness: &Harness, candidate: &Candidate| {
            harness
                .authorize_mcp_call(
                    "different-task",
                    1,
                    PermissionMode::Auto,
                    PermissionRequest {
                        kind: RequestKind::HostCall,
                        name: "mcp.call".into(),
                        input: json!({"server":candidate.rule.server,"tool":candidate.rule.tool}),
                    },
                    super::super::authorize::McpVerdict {
                        server: candidate.rule.server.clone(),
                        tool: candidate.rule.tool.clone(),
                        action: crate::mcp_permissions::tool_name(
                            &candidate.rule.server,
                            &candidate.rule.tool,
                        ),
                        rule: Some(crate::mcp_permissions::McpRule {
                            action: "*".into(),
                            resource: "*".into(),
                            effect: crate::permissions::Rule::Ask,
                            source: "test".into(),
                        }),
                        ambiguous: None,
                    },
                    Some(Candidate {
                        project: candidate.project.clone(),
                        rule: candidate.rule.clone(),
                    }),
                )
                .unwrap()
        };
        let harness = open(false);
        assert_eq!(harness.project_grants(&project).unwrap()[0].id, "card-1");
        assert_eq!(authorize(&harness, &candidate), Decision::Allow);
        assert!(matches!(
            authorize(&open(true), &candidate),
            Decision::Deny { .. }
        ));
        candidate.rule.endpoint_sha256 = "b".repeat(64);
        assert!(matches!(
            authorize(&harness, &candidate),
            Decision::Deny { .. }
        ));
        candidate.rule.endpoint_sha256 = "a".repeat(64);
        assert!(harness.revoke_project_grant(&project, "card-1").unwrap());
        assert!(matches!(
            authorize(&open(false), &candidate),
            Decision::Deny { .. }
        ));
    }
}
