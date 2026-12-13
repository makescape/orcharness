//! Guard mutations of a task whose journal holds an interrupted assembly of an
//! automatic plan. The assembly was removed with automatic plans, so nothing can
//! reconcile such an intent any more: the task stays held until explicitly deleted.
use super::HarnessError;
use orcharness_kernel_store::journal::Event;

/// Whether an assembly is pending or its journal cannot be reconciled safely.
pub fn assembly_recovery_needed(events: &[Event]) -> bool {
    pending(events).map_or(true, |pending| pending.is_some())
}

pub(super) fn ensure_resolved(events: &[Event]) -> Result<(), HarnessError> {
    if pending(events)?.is_some() {
        Err(held())
    } else {
        Ok(())
    }
}

fn pending(events: &[Event]) -> Result<Option<&Event>, HarnessError> {
    let mut pending = None;
    let mut completed = std::collections::HashMap::new();
    for event in events {
        match event.kind.as_str() {
            "plan.assembly_intent" => {
                if pending.replace(event).is_some() {
                    return Err(held());
                }
            }
            "plan.assembly_materialized" | "plan.assembly_aborted" => {
                let Some(intent) = event.payload["intentSeq"].as_i64() else {
                    return Err(held());
                };
                if pending.is_some_and(|event| event.seq == intent) {
                    pending = None;
                    completed.insert(intent, event.kind.as_str());
                } else if completed.get(&intent) != Some(&event.kind.as_str()) {
                    return Err(held());
                }
            }
            _ => {}
        }
    }
    Ok(pending)
}

fn held() -> HarnessError {
    HarnessError::Apply("interrupted assembly of an automatic plan, retired function, or inconsistent journal: this task can no longer be changed".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn event(seq: i64, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "task".into(),
            turn: None,
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn only_the_matching_durable_outcome_releases_an_intent() {
        let intent = event(1, "plan.assembly_intent", json!({}));
        assert!(ensure_resolved(std::slice::from_ref(&intent)).is_err());
        let wrong = event(2, "plan.assembly_materialized", json!({"intentSeq": 2}));
        assert!(ensure_resolved(&[intent.clone(), wrong]).is_err());
        let malformed = event(2, "plan.assembly_materialized", json!({}));
        assert!(ensure_resolved(&[intent.clone(), malformed]).is_err());
        let receipt = event(2, "plan.assembly_materialized", json!({"intentSeq": 1}));
        assert!(ensure_resolved(&[intent.clone(), receipt.clone()]).is_ok());
        let conflicting = event(3, "plan.assembly_aborted", json!({"intentSeq": 1}));
        assert!(ensure_resolved(&[intent.clone(), receipt, conflicting]).is_err());
        let second = event(2, "plan.assembly_intent", json!({}));
        assert!(ensure_resolved(&[intent, second]).is_err());
    }
}
