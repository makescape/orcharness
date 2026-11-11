//! Every request goes through the policy; `ask` becomes a card, journaled
//! before anyone can answer it. Decisions are journaled too, including those
//! taken by a grant (an earlier answer for the turn or the task). A request
//! that leaves the machine from a tainted task is asked on its own card.
use super::grants::Grant;
use super::{Harness, HarnessError};
use crate::permissions::{
    Card, Decision, PermissionMode, PermissionRequest, RequestKind, Rule, Scope,
};
use crate::taint::TaintSource;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const JOURNAL_TEXT_PREVIEW: usize = 2000;

impl Harness {
    /// `taint`: the sources of the task's contamination; an exit of a tainted
    /// task is asked card by card, and the card and a refusal name them.
    pub(super) fn authorize(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
    ) -> Result<Decision, HarnessError> {
        let key = request.key();
        let tainted = !taint.is_empty() && crate::taint::is_exit(&request);
        let evaluation =
            crate::taint::guard(&request, self.config.policy.evaluate(&request), taint);
        let evaluation = mode.apply(&request, evaluation);
        // Journaled with every decision of an exit of a tainted task.
        let label = tainted.then(|| crate::taint::card_label(taint));
        let (kind, name, input) = (request.kind, request.name.as_str(), &request.input);
        let decision = match evaluation.rule {
            Rule::Allow => Decision::Allow,
            Rule::Deny => Decision::Deny {
                reason: evaluation
                    .reason
                    .unwrap_or_else(|| format!("refused by policy ({key})")),
            },
            Rule::Ask => {
                let covering = evaluation
                    .groupable
                    .then(|| self.grants().covering(task_id, turn, &key).cloned())
                    .flatten();
                if let Some(grant) = covering {
                    self.record(
                        task_id,
                        Some(turn),
                        "permission.decided",
                        json!({
                            "key": key, "by": "grant", "decision": Decision::Allow,
                            "grant": { "cardId": grant.card_id, "scope": grant.scope, "turn": grant.turn },
                        }),
                    )?;
                    return Ok(Decision::Allow);
                }
                let mut card_input = journal_preview(input);
                escape_store::redact::redact_value(&mut card_input);
                if let Some(values) = self.secret_values(task_id) {
                    values.mask_value(&mut card_input);
                }
                let card = Card {
                    id: format!("card-{}", self.next_card.fetch_add(1, Ordering::SeqCst) + 1),
                    task_id: task_id.into(),
                    turn,
                    kind,
                    name: name.into(),
                    summary: evaluation
                        .reason
                        .unwrap_or_else(|| summarize(kind, name, input)),
                    input: card_input,
                    groupable: evaluation.groupable,
                    taint: label.clone(),
                };
                // The card is on disk before anyone can answer it.
                self.record(
                    task_id,
                    Some(turn),
                    "permission.card",
                    serde_json::to_value(&card).unwrap_or(Value::Null),
                )?;
                let answer = self.approver.decide(&card);
                // A refusal, or a card that cannot be grouped, covers this card only.
                let scope = if card.groupable && answer.decision == Decision::Allow {
                    answer.scope
                } else {
                    Scope::Once
                };
                // The model learns why this one was asked, whoever refused it.
                let decision = match answer.decision {
                    Decision::Deny { reason } if tainted => Decision::Deny {
                        reason: format!("{reason} ({})", crate::taint::model_note(taint)),
                    },
                    decision => decision,
                };
                self.record(
                    task_id,
                    Some(turn),
                    "permission.decided",
                    with_taint(
                        json!({ "cardId": card.id, "by": "human", "decision": decision, "scope": scope }),
                        &label,
                    ),
                )?;
                // Kept only once journaled: a grant never covers anything unrecorded.
                self.grants().add(
                    task_id,
                    Grant {
                        key,
                        card_id: card.id,
                        scope,
                        turn,
                    },
                );
                return Ok(decision);
            }
        };
        self.record(
            task_id,
            Some(turn),
            "permission.decided",
            with_taint(
                json!({ "key": key, "by": "policy", "decision": decision }),
                &label,
            ),
        )?;
        Ok(decision)
    }
}

/// `taint` in a decision about an exit of a tainted task, absent otherwise.
fn with_taint(mut payload: Value, label: &Option<String>) -> Value {
    if let Some(label) = label {
        payload["taint"] = json!(label);
    }
    payload
}

fn summarize(kind: RequestKind, name: &str, input: &Value) -> String {
    match (kind, name) {
        (RequestKind::Tool, "run_code") => {
            let code = input.get("code").and_then(Value::as_str).unwrap_or("");
            let lines = code.lines().count();
            format!(
                "Exécuter {lines} ligne{} de Python dans le kernel",
                if lines > 1 { "s" } else { "" }
            )
        }
        (RequestKind::Tool, "delegate") => {
            let agents = input.get("agents").and_then(Value::as_array);
            let names: Vec<&str> = agents
                .into_iter()
                .flatten()
                .filter_map(|agent| agent.get("engine").and_then(Value::as_str))
                .collect();
            format!(
                "Lancer {} sous-agent{} en lecture seule ({})",
                names.len(),
                if names.len() > 1 { "s" } else { "" },
                names.join(", ")
            )
        }
        (RequestKind::HostCall, "fs.write") => format!(
            "Écrire {} dans le worktree",
            input.get("path").and_then(Value::as_str).unwrap_or("?")
        ),
        (RequestKind::HostCall, "mcp.call") => format!(
            "Appeler l'outil MCP {} du serveur {}",
            input.get("tool").and_then(Value::as_str).unwrap_or("?"),
            input.get("server").and_then(Value::as_str).unwrap_or("?")
        ),
        _ => format!("{name} demandé"),
    }
}

/// Long `text`/`code` fields are cut for the journal and cards; the file itself is complete.
pub(super) fn journal_preview(input: &Value) -> Value {
    let mut value = input.clone();
    if let Value::Object(map) = &mut value {
        for (_, field) in map.iter_mut() {
            if let Value::String(text) = field {
                if text.len() > JOURNAL_TEXT_PREVIEW {
                    let cut = (0..=JOURNAL_TEXT_PREVIEW)
                        .rev()
                        .find(|i| text.is_char_boundary(*i))
                        .unwrap_or(0);
                    *text = format!("{}… [{} octets au total]", &text[..cut], text.len());
                }
            }
        }
    }
    value
}
