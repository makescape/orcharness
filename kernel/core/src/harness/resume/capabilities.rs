//! Compares the harness-owned capabilities of an accepted prompt with those of a resumed one.
use super::super::{Harness, HarnessError, Task};
use crate::engine::{Capabilities, Engine};
use crate::permissions::PermissionMode;
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const EVENT: &str = "task.capabilities";
const WEB: &str =
    "public web helpers (`orcharness.fetch`, `orcharness.web_search`, subject to policy)";
const HOST: &str = "host commands (`orcharness.host_command`, Docker among them, once approved: \
     by a person, or by your own permission classifier in an attended session)";
const AVAILABLE: &str = "available";

/// Each key and every model-facing label comes from the harness. Journal data only
/// participates in equality tests. No rules, user prompts or server metadata enter the snapshot.
const LABELS: &[(&str, &str)] = &[
    ("instructions", "harness instructions"),
    ("permissionMode", "permission mode"),
    ("kernel", "kernel restrictions"),
    ("host", HOST),
    ("web", WEB),
    ("messages", "messages from a cell (`orcharness.say`)"),
    ("jobs", "background jobs"),
    ("goal", "persistent goals"),
    (
        "memory",
        "notes proposed to the user (`orcharness.remember`)",
    ),
    ("mcp", "MCP tools under the current MCP rules"),
];

fn fingerprint(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

pub(in crate::harness) fn previous(events: &[Event]) -> Option<Value> {
    if let Some(event) = events.iter().rev().find(|event| event.kind == EVENT) {
        return Some(event.payload.clone());
    }
    // Before fingerprints, the creation flags only describe turns before the first
    // reopening. A later reopening could have changed those flags without recording them.
    let finished = events
        .iter()
        .rposition(|event| event.kind == "turn.finished")?;
    let turn_history = &events[..finished];
    if turn_history
        .iter()
        .any(|event| event.kind == "task.reopened")
    {
        return None;
    }
    let created = &turn_history
        .iter()
        .find(|event| event.kind == "task.created")?
        .payload;
    let mode = super::journaled_mode(turn_history);
    let web = created["flags"]["web.access"]["on"].as_bool()? && mode != PermissionMode::Plan;
    Some(json!({ "scope": { "web": web.then_some(AVAILABLE) } }))
}

pub(in crate::harness) struct Update {
    pub note: Option<String>,
    snapshot: Value,
}

impl Harness {
    pub(in crate::harness) fn capability_update(
        &self,
        task: &Task,
        engine: &dyn Engine,
    ) -> Option<Update> {
        if engine.uses_native_tools() {
            return None;
        }
        let helpers = &task.kernel_config().helpers;
        let has = |name| helpers.iter().any(|helper| helper == name);
        let mode = task.mode();
        let instructions = Capabilities::from_flags(&self.config.flags).instructions();
        let engine_id = fingerprint(engine.id());
        let permission_mode = fingerprint(mode.engine_note());
        let previous = task.advertised_capabilities.as_ref();
        // The home visibility check walks the protected roots. Reuse its last result
        // inside a live session until the mode or engine changes.
        let kernel = previous
            .filter(|previous| {
                !task.refresh_capabilities
                    && previous["engine"] == engine_id
                    && previous["scope"]["permissionMode"] == permission_mode
            })
            .and_then(|previous| previous["scope"]["kernel"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                fingerprint(
                    task.kernel_note()
                        .unwrap_or("Kernel instructions are provided by the container."),
                )
            });
        let mut snapshot = json!({
            "engine": engine_id,
            "scope": {
                "instructions": fingerprint(&instructions),
                "permissionMode": permission_mode,
                "kernel": kernel,
                "host": task.host_command_available(mode).then(|| fingerprint(super::super::host_command::INSTRUCTIONS)),
                "web": has("web").then(|| fingerprint(super::super::web::INSTRUCTIONS)),
                "messages": has("say").then(|| fingerprint(super::super::messages::INSTRUCTIONS)),
                "jobs": has("rlm_jobs").then(|| fingerprint(super::super::task::JOBS_NOTE)),
                "goal": has("goal").then(|| fingerprint(super::super::task::GOAL_NOTE)),
                "memory": has("memory").then(|| fingerprint(super::super::memory::propose::INSTRUCTIONS)),
                "mcp": task.has_mcp().then_some(AVAILABLE),
            },
        });
        // For the journal alone, without a label: an engine reads its own variant when it
        // starts, and a switch from one to the other is no news for it.
        if engine.short_instructions() {
            snapshot["scope"]["shortInstructions"] = json!(true);
        }
        if previous == Some(&snapshot) {
            return None;
        }
        let note = previous
            .filter(|previous| task.refresh_capabilities || previous["engine"] != engine_id)
            .and_then(|previous| changed_note(&previous["scope"], &snapshot["scope"]));
        Some(Update { note, snapshot })
    }

    pub(in crate::harness) fn record_capabilities(
        &self,
        task: &mut Task,
        update: Option<Update>,
    ) -> Result<(), HarnessError> {
        if let Some(update) = update {
            self.record(&task.id, Some(task.turn), EVENT, update.snapshot.clone())?;
            task.advertised_capabilities = Some(update.snapshot);
        }
        task.refresh_capabilities = false;
        Ok(())
    }
}

fn changed_note(previous: &Value, current: &Value) -> Option<String> {
    let changes: Vec<_> = LABELS
        .iter()
        .filter_map(|&(key, label)| {
            let previous = previous.get(key)?;
            let current = current.get(key)?;
            let verb = match (previous.as_str(), current.as_str()) {
                (None, Some(_)) => "Now available",
                (Some(_), None) => "No longer available",
                (Some(old), Some(new)) if old != AVAILABLE && old != new => "Updated",
                _ => return None,
            };
            Some(format!("{verb}: {label}."))
        })
        .collect();
    if changes.is_empty() {
        return None;
    }
    Some(format!(
        "Harness capabilities changed since earlier messages. {} Follow the current permission mode and approval requirements. Earlier decisions reflect what was available at the time.",
        changes.join(" ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::event;

    #[test]
    fn only_known_labels_of_changed_capabilities_reach_the_prompt() {
        let old = json!({"host": null, "web": "fixture-persisted-text", "untrusted-key": null});
        let current = json!({"host": "digest", "web": null, "untrusted-key": "unsafe-key-payload"});
        let note = changed_note(&old, &current).unwrap();
        assert!(note.contains("orcharness.host_command"));
        // Docker judged by the engine's classifier needs no person (C8, fifth review).
        assert!(note.contains("once approved: by a person, or by your own permission classifier"));
        assert!(note.contains("No longer available: public web helpers"));
        for text in [
            "fixture-persisted-text",
            "unsafe-key-payload",
            "untrusted-key",
        ] {
            assert!(!note.contains(text));
        }
        assert!(changed_note(&current, &current).is_none());
    }

    #[test]
    fn a_legacy_journal_uses_only_a_provable_earlier_web_state() {
        let mut events = vec![
            event(
                1,
                None,
                "task.created",
                json!({
                    "flags": {"web.access": {"on": true}},
                    "permissionMode": "auto",
                }),
            ),
            event(2, Some(1), "turn.finished", json!({})),
        ];
        let old = previous(&events).unwrap();
        assert!(changed_note(&old["scope"], &json!({"web": "digest", "host": "digest"})).is_none());
        assert!(changed_note(&old["scope"], &json!({"web": null}))
            .unwrap()
            .contains("No longer available"));
        events.push(event(3, None, "task.reopened", json!({})));
        assert_eq!(previous(&events), Some(old));
        events.push(event(4, Some(2), "turn.finished", json!({})));
        assert!(previous(&events).is_none());
    }
}
