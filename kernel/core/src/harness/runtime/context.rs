//! Portable context is a projection of redacted events, never a native transcript.
use crate::secret_values::SecretValues;
use orcharness_kernel_store::{journal::Event, turn_edits::TurnEdits};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const MAX_CHECKPOINT_CHARS: usize = 96_000;
pub(in crate::harness) const LIVE_KERNEL_NOTE: &str = "The Python kernel was not restarted.";
pub(in crate::harness) const NEW_KERNEL_NOTE: &str =
    "The Python kernel is new. Inspect its state before relying on earlier variables.";
static TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    pub version: u32,
    pub identity: String,
    pub session: String,
    pub through: i64,
    pub boundary: i64,
    #[serde(default)]
    pub caches: Vec<Cache>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cache {
    pub path: std::path::PathBuf,
    pub session: String,
}

/// Remove only task-owned entries, beneath a canonical private provider root.
pub(super) fn delete_cache(data: &Path, task_id: &str, cache: &Cache) -> std::io::Result<()> {
    let path = &cache.path;
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(std::io::Error::other("invalid native cache path"));
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let resolved = orcharness_kernel_platform::canonicalize(path)?;
    let roots = std::iter::once(data.to_owned()).chain(
        orcharness_kernel_platform::home_dir()
            .into_iter()
            .flat_map(|h| [h.join(".claude/projects"), h.join(".codex/sessions")]),
    );
    let root_ok = roots
        .filter_map(|r| orcharness_kernel_platform::canonicalize(r).ok())
        .any(|r| resolved.starts_with(r));
    if root_ok
        && metadata.is_dir()
        && !metadata.file_type().is_symlink()
        && path.file_name().is_some_and(|n| n == "projects")
    {
        if cache.session.len() != 36
            || !cache
                .session
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return Err(std::io::Error::other("invalid Claude cache id"));
        }
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            for (name, directory) in [
                (format!("{}.jsonl", cache.session), false),
                (cache.session.clone(), true),
            ] {
                let owned = entry.path().join(name);
                let m = match std::fs::symlink_metadata(&owned) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                if m.file_type().is_symlink() || directory != m.is_dir() {
                    return Err(std::io::Error::other("Claude cache of an unexpected type"));
                }
                if directory {
                    std::fs::remove_dir_all(owned)?;
                } else {
                    std::fs::remove_file(owned)?;
                }
            }
        }
        return Ok(());
    }
    let directory = metadata.is_dir()
        && path
            .file_name()
            .is_some_and(|n| n == super::runtime_session_key(task_id).as_str());
    let file = metadata.is_file()
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.starts_with("rollout-") && n.ends_with(&format!("-{}.jsonl", cache.session))
        });
    if metadata.file_type().is_symlink() || !root_ok || (!directory && !file) {
        return Err(std::io::Error::other(
            "native cache not recognized: deletion refused",
        ));
    }
    if directory {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(super) fn boundary(events: &[Event]) -> i64 {
    events
        .iter()
        .filter(|e| {
            changes_history(&e.kind)
                || crate::harness::fresh::boundary(e)
                || matches!(e.kind.as_str(), "turn.failed" | "turn.interrupted")
        })
        .map(|e| e.seq)
        .max()
        .unwrap_or(0)
}

pub(super) fn changes_history(kind: &str) -> bool {
    matches!(
        kind,
        "checkpoint.restored"
            | "runtime.context_edited"
            | "runtime.compacted"
            | "task.rebased"
            | "task.engine_changed"
            | "task.rules_changed"
    )
}

pub(super) fn save(path: &Path, state: &Saved) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("context without a folder"))?;
    orcharness_kernel_platform::private_dir(parent)?;
    let tmp = path.with_extension(format!(
        "part-{}-{}",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = orcharness_kernel_platform::private_file(
            std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .open(&tmp)?;
        file.write_all(&serde_json::to_vec(state)?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

pub(super) fn load(path: &Path) -> std::io::Result<Option<Saved>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let state: Saved = serde_json::from_slice(&bytes)?;
            if state.version != 1
                || state.session.is_empty()
                || state.session.len() > 256
                || !state
                    .session
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
            {
                return Err(std::io::Error::other("invalid native session state"));
            }
            Ok(Some(state))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// What a cell printed is journaled apart from its result, in pieces (`kernel.output`). An
/// engine that takes over a task reads up to `limit` bytes of each output, its two ends.
#[derive(Clone, Copy)]
pub(super) struct Printed<'a> {
    pub limit: usize,
    /// Masked again over the whole output: a value may have been known at the cell's end only.
    pub values: &'a SecretValues,
}

impl Printed<'_> {
    /// What the call `result` answers printed; `events`: those of the call, in order.
    fn read<'e>(&self, events: impl Iterator<Item = &'e Event>, result: &Event) -> Option<Value> {
        if self.limit == 0 || result.kind != "kernel.result" {
            return None;
        }
        // What the journal holds of it may be more than its engine was shown.
        let mut withheld = result.payload["outputMasked"] == true;
        let mut text = String::new();
        for event in events {
            match event.kind.as_str() {
                "kernel.output" if event.seq < result.seq => {
                    text.push_str(event.payload["text"].as_str().unwrap_or_default());
                }
                "task.tainted" => withheld = true,
                _ => {}
            }
        }
        if text.is_empty() {
            return None;
        }
        if withheld {
            return Some(json!("[left out: this cell met a secret]"));
        }
        let mut text = Value::String(text);
        self.values.sanitize_value(&mut text);
        let text = text.as_str().unwrap_or_default();
        if text.len() <= self.limit {
            return Some(json!(text));
        }
        let head = text.floor_char_boundary(self.limit / 2);
        let tail = text.ceil_char_boundary(text.len() - self.limit / 2);
        Some(json!(format!(
            "{}\n[{} bytes left out: read them again if they matter]\n{}",
            &text[..head],
            tail - head,
            &text[tail..]
        )))
    }
}

/// A committed portable checkpoint supersedes older events, including earlier summaries.
pub(super) fn checkpoint(events: &[Event]) -> String {
    checkpoint_with(events, None)
}

pub(super) fn checkpoint_with(events: &[Event], printed: Option<Printed>) -> String {
    match latest_compaction(events) {
        Some(last) => format!(
            "Summary: {}\nRecent exchanges: {}\nLater events: {}",
            last.payload["summary"],
            last.payload["recent"],
            project_compaction_rows(events, Some(last), 0..i64::MAX, printed)
        ),
        None => project_range(events, 0, i64::MAX, printed),
    }
}

/// Before the first turn on a different engine, use exactly the budgeted handoff.
pub(in crate::harness) fn pending_engine_handoff(events: &[Event]) -> Option<&str> {
    let events = crate::harness::fresh::conversation(events);
    let last = events.iter().rev().find(|e| {
        matches!(
            e.kind.as_str(),
            "task.engine_changed"
                | "task.reopened"
                | "turn.started"
                | "checkpoint.restored"
                | "task.rebased"
        )
    })?;
    if !matches!(last.kind.as_str(), "task.engine_changed" | "task.reopened")
        || last.payload["portable"] != true
    {
        return None;
    }
    last.payload["recap"].as_str()
}

pub(super) fn latest_compaction(events: &[Event]) -> Option<&Event> {
    let events = crate::harness::fresh::conversation(events);
    let edits = TurnEdits::read(events);
    events
        .iter()
        .rev()
        .find(|e| e.kind == "runtime.compacted" && edits.keeps(e))
}

/// Include completed tool pairs together; an unfinished action stays a notice.
pub(super) fn project(events: &[Event], after: i64) -> String {
    project_range(events, after, i64::MAX, None)
}

pub(super) fn output_edits<'a>(
    events: &'a [Event],
    edits: &TurnEdits,
) -> BTreeMap<&'a str, &'a str> {
    events
        .iter()
        .filter(|event| event.kind == "runtime.context_edited" && edits.keeps(event))
        .filter_map(|event| event.payload["outputs"].as_object())
        .flat_map(|outputs| {
            outputs
                .iter()
                .filter_map(|(id, text)| Some((id.as_str(), text.as_str()?)))
        })
        .collect()
}

/// Resolve references and tool pairs against the complete journal before selecting
/// rows for a compaction range. Mail can precede the first retained turn.
pub(super) fn project_range(
    events: &[Event],
    after: i64,
    before: i64,
    printed: Option<Printed>,
) -> String {
    project_rows(events, printed, |e| e.seq > after && e.seq < before)
}

/// A compaction at turn start omits that turn from the summary. Its user request
/// belongs with the rest of that turn even though it predates the compaction row.
pub(super) fn project_compaction_range(
    events: &[Event],
    last: Option<&Event>,
    range: std::ops::Range<i64>,
) -> String {
    project_compaction_rows(events, last, range, None)
}

fn project_compaction_rows(
    events: &[Event],
    last: Option<&Event>,
    range: std::ops::Range<i64>,
    printed: Option<Printed>,
) -> String {
    let after = last.map_or(0, |event| event.seq);
    let carried_turn = last.and_then(|event| event.turn);
    project_rows(events, printed, |e| {
        range.contains(&e.seq)
            && (e.seq > after
                || (carried_turn.is_some() && e.turn == carried_turn && e.kind == "turn.started"))
    })
}

fn project_rows(
    events: &[Event],
    printed: Option<Printed>,
    includes: impl Fn(&Event) -> bool,
) -> String {
    let events = crate::harness::fresh::conversation(events);
    let replayable = crate::harness::steering::replayable(events);
    let edits = TurnEdits::read(events);
    let replacements = output_edits(events, &edits);
    let mut rows = Vec::new();
    let undispatched = crate::harness::mail::undispatched_turns(events);
    for event in events.iter().filter(|e| {
        includes(e) && edits.keeps(e) && e.turn.is_none_or(|turn| !undispatched.contains(&turn))
    }) {
        let p = &event.payload;
        let row = match event.kind.as_str() {
            "task.created" if p["forkedFrom"].is_object() => Some(
                json!({"seq":event.seq,"kind":"inherited_checkpoint","detail":p["forkedFrom"]}),
            ),
            "turn.started" => Some(
                json!({"seq":event.seq,"role":"user","text":if p["mail"].is_array() { json!(crate::harness::mail::historical_request(events, event)) } else { p["consigne"].clone() }}),
            ),
            "user.shell_result" => Some(
                json!({"seq":event.seq,"kind":"user_shell","command":p["command"],"result":p["result"]}),
            ),
            "turn.steered" if replayable(event) => {
                Some(json!({"seq":event.seq,"role":"user","text":p["text"]}))
            }
            "engine.message" => Some(json!({"seq":event.seq,"role":"assistant","text":p["text"]})),
            "tool.requested" => {
                let matches = |r: &&Event| {
                    r.seq > event.seq && r.turn == event.turn && r.payload["toolId"] == p["toolId"]
                };
                let result = events
                    .iter()
                    .filter(matches)
                    .find(|r| r.kind == "tool.result")
                    .or_else(|| {
                        events
                            .iter()
                            .filter(matches)
                            .find(|r| r.kind == "kernel.result" || r.kind == "tool.denied")
                    });
                // The harness's note on the turn's limits (`turnLimit`: calls left, share of
                // the budget) spoke of that turn as it was then. It is left out, so a rebuilt
                // context never asks the model to wrap up on figures that no longer hold (a
                // new turn, a budget raised since).
                let result = result.map(|r| {
                    let mut payload = r.payload.clone();
                    if let Some(output) = payload
                        .get_mut("output")
                        .and_then(serde_json::Value::as_object_mut)
                    {
                        output.remove("turnLimit");
                        if let Some(text) = replacements.get(r.seq.to_string().as_str()) {
                            output.insert("stdout".into(), json!(text));
                        }
                    }
                    let calls = events.iter().filter(matches);
                    if let Some(text) = printed.and_then(|printed| printed.read(calls, r)) {
                        payload["output"] = json!({"stdout": text});
                    }
                    payload
                });
                Some(json!({"seq":event.seq,"tool":p,"result":result,
                    "outcome":if result.is_some(){"recorded; do not replay"}else{"unknown: inspect effects; do not replay"}}))
            }
            "task.engine_changed" => {
                let mut detail = p.clone();
                if let Some(fields) = detail.as_object_mut() {
                    fields.remove("recap");
                }
                Some(json!({"seq":event.seq,"kind":event.kind,"detail":detail}))
            }
            "checkpoint.created" if p["changes"].is_array() => {
                Some(json!({"seq":event.seq,"kind":event.kind,"changes":p["changes"]}))
            }
            "checkpoint.restored"
            | "task.rebased"
            | "turn.failed"
            | "turn.interrupted"
            | "runtime.compacted"
            | "verification.finished" => {
                Some(json!({"seq":event.seq,"kind":event.kind,"detail":p}))
            }
            _ => None,
        };
        if let Some(row) = row {
            rows.push(row);
        }
    }
    serde_json::to_string(&json!({"version":1,"events":rows})).expect("JSON values serialize")
}

pub(super) fn context_usage(events: &[Event]) -> Option<(u64, u64)> {
    let events = crate::harness::fresh::conversation(events);
    let edits = orcharness_kernel_store::turn_edits::TurnEdits::read(events);
    events
        .iter()
        .rev()
        .filter(|e| edits.keeps(e))
        .take_while(|e| {
            !matches!(
                e.kind.as_str(),
                "runtime.compacted" | "runtime.context_edited"
            ) && orcharness_kernel_store::turn_edits::change(e).is_none()
        })
        .find_map(|e| context_measurement(e.kind.strip_prefix("engine.")?, &e.payload))
}

fn context_measurement(kind: &str, p: &serde_json::Value) -> Option<(u64, u64)> {
    let (used, max) = match kind {
        "claude.context" => (
            p["usedTokens"]
                .as_u64()
                .or_else(|| p["totalTokens"].as_u64())?,
            p["maxTokens"].as_u64()?,
        ),
        "codex.usage" => (
            p.pointer("/tokenUsage/last/totalTokens")?.as_u64()?,
            p.pointer("/tokenUsage/modelContextWindow")?.as_u64()?,
        ),
        _ => return None,
    };
    (max > 0).then_some((used, max))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn e(seq: i64, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: 0,
            task_id: "t".into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        }
    }
    #[test]
    fn fresh_context_rejects_old_compaction_handoff_and_provider_cache() {
        let events = [
            e(1, "turn.started", json!({"consigne":"OLD-REQUEST"})),
            e(2, "runtime.compacted", json!({"summary":"OLD-SUMMARY"})),
            e(
                3,
                "task.engine_changed",
                json!({"portable":true,"recap":"OLD-RELAY"}),
            ),
            e(4, "turn.queued_by_user", json!({"freshContext":true})),
            e(5, "turn.started", json!({"consigne":"FRESH"})),
        ];
        assert_eq!(pending_engine_handoff(&events[..3]), Some("OLD-RELAY"));
        assert_eq!(pending_engine_handoff(&events[..4]), None);
        assert_eq!(boundary(&events), 4);
        for text in [checkpoint(&events), project(&events, 0)] {
            assert!(!text.contains("OLD-"), "{text}");
            assert!(text.contains("FRESH"), "{text}");
        }
    }

    #[test]
    fn steering_replays_only_the_follow_up_confirmed_by_the_provider() {
        let events = vec![
            e(1, "turn.started", json!({"consigne":"Start"})),
            e(
                2,
                "turn.steered",
                json!({"text":"first-note","pendingConfirmation":true}),
            ),
            e(3, "turn.steer_confirmed", json!({"messageSeq":2})),
            e(
                4,
                "turn.steered",
                json!({"text":"second-note","pendingConfirmation":true}),
            ),
            e(5, "turn.steer_unconfirmed", json!({"messageSeq":4})),
            e(6, "turn.steered", json!({"text":"old-note"})),
            e(7, "turn.failed", json!({"error":"stopped"})),
        ];
        let text = project(&events, 0);
        assert_eq!(text.matches("first-note").count(), 1);
        assert!(text.contains("old-note"));
        assert!(!text.contains("second-note"));
        assert!(!project(&events[..2], 0).contains("first-note"));
    }

    #[test]
    fn tool_pair_stays_whole_and_ambiguous_actions_are_not_replayable() {
        let events = vec![
            e(1, "tool.requested", json!({"toolId":"a","name":"run_code"})),
            e(
                2,
                "kernel.result",
                json!({"toolId":"a","outcome":{"status":"ok"}}),
            ),
            e(3, "tool.requested", json!({"toolId":"b"})),
        ];
        let text = project(&events, 0);
        assert!(text.contains("recorded"));
        assert!(text.contains("do not replay"));
    }
    /// What a cell printed is journaled apart: an engine that takes over reads it too, its two
    /// ends when it is long, never what its engine was not shown.
    #[test]
    fn a_handoff_carries_what_the_cells_printed_but_no_secret() {
        let values = SecretValues::default();
        let cell = |seq: i64, id: &str, text: &str, result: Value| {
            let mut result = result;
            result["toolId"] = json!(id);
            let (head, tail) = text.split_at(text.len() / 2);
            [
                e(
                    seq,
                    "tool.requested",
                    json!({"toolId":id,"name":"run_code"}),
                ),
                e(seq + 1, "kernel.output", json!({"toolId":id,"text":head})),
                e(seq + 2, "kernel.output", json!({"toolId":id,"text":tail})),
                e(seq + 3, "kernel.result", result),
            ]
        };
        let long = format!("BEGIN{}é{}END", "x".repeat(600), "y".repeat(600));
        let mut events = Vec::new();
        events.extend(cell(
            1,
            "a",
            "lot 7a2255a6",
            json!({"outcome":{"status":"ok"}}),
        ));
        events.extend(cell(5, "b", &long, json!({"outcome":{"status":"ok"}})));
        events.extend(cell(9, "c", "late-value", json!({"outputMasked":true})));
        events.extend(cell(13, "d", "old-value", json!({})));
        events.push(e(17, "task.tainted", json!({"toolId":"d","source":{}})));
        let with = |limit| {
            let values = &values;
            checkpoint_with(&events, Some(Printed { limit, values }))
        };
        let text = with(512);
        assert!(text.contains("lot 7a2255a6"), "{text}");
        assert!(text.contains("BEGIN") && text.contains("END"), "{text}");
        assert!(text.contains("bytes left out"), "{text}");
        assert!(!text.contains(&long) && with(8_192).contains(&long));
        for secret in ["late-value", "old-value"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(text.matches("this cell met a secret").count(), 2);
        // Without room for any output, what was handed over before still is.
        assert_eq!(with(0), checkpoint(&events));
        assert!(!checkpoint(&events).contains("lot 7a2255a6"));
        // A known format cut between two pieces is masked over the whole.
        let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
        let events = cell(1, "a", &token, json!({}));
        let printed = Printed {
            limit: 512,
            values: &values,
        };
        let text = checkpoint_with(&events, Some(printed));
        assert!(
            text.contains("stdout") && !text.contains(&token[..18]),
            "{text}"
        );
    }
    #[test]
    fn a_turn_limit_note_of_a_journaled_result_stays_out_of_the_rebuilt_context() {
        let events = vec![
            e(1, "tool.requested", json!({"toolId":"a","name":"run_code"})),
            e(
                2,
                "tool.result",
                json!({"toolId":"a","output":{
                    "stdout":"kept output",
                    "turnLimit":"[orcharness] By the usage the engine reported so far, wrap up.",
                }}),
            ),
        ];
        let text = project(&events, 0);
        assert!(text.contains("kept output"), "{text}");
        assert!(!text.contains("turnLimit"), "{text}");
        assert!(!text.contains("wrap up"), "{text}");
        assert!(text.contains("recorded; do not replay"), "{text}");
    }
    #[test]
    fn corrupt_or_unknown_state_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert!(load(&path).unwrap().is_none());
        std::fs::write(&path, b"broken").unwrap();
        assert!(load(&path).is_err());
        let state = Saved {
            version: 1,
            identity: "i".into(),
            session: "thr_123".into(),
            through: 4,
            boundary: 0,
            caches: vec![],
        };
        save(&path, &state).unwrap();
        assert_eq!(load(&path).unwrap().unwrap().through, 4);
    }
    #[test]
    fn deleting_a_cache_never_accepts_an_unrelated_directory() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("unrelated");
        std::fs::create_dir(&other).unwrap();
        let cache = Cache {
            path: other.clone(),
            session: "session".into(),
        };
        assert!(delete_cache(dir.path(), "task", &cache).is_err());
        assert!(other.exists());
    }
    #[test]
    fn deleting_a_claude_session_keeps_other_sessions_in_the_same_project() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let project = projects.join("cwd-key");
        std::fs::create_dir_all(&project).unwrap();
        let id = "12345678-1234-1234-1234-123456789abc";
        let owned = project.join(format!("{id}.jsonl"));
        let other = project.join("other-session.jsonl");
        std::fs::write(&owned, b"owned").unwrap();
        std::fs::write(&other, b"other").unwrap();
        std::fs::create_dir(project.join(id)).unwrap();
        delete_cache(
            dir.path(),
            "task",
            &Cache {
                path: projects.clone(),
                session: id.into(),
            },
        )
        .unwrap();
        assert!(!owned.exists());
        assert!(!project.join(id).exists());
        assert!(other.exists());
        delete_cache(
            dir.path(),
            "task",
            &Cache {
                path: projects,
                session: id.into(),
            },
        )
        .unwrap();
    }
}

#[cfg(test)]
mod mail_history_tests {
    use super::*;
    #[test]
    fn mail_compaction_resolves_mail_before_selecting_the_earliest_retained_turn() {
        let event = |seq, turn, kind: &str, payload| Event {
            seq,
            ts_ms: 0,
            task_id: "t".into(),
            turn,
            kind: kind.into(),
            payload,
        };
        let events = vec![
            event(
                1,
                Some(1),
                "turn.started",
                json!({"consigne":"Old request"}),
            ),
            event(2, Some(1), "turn.finished", json!({})),
            event(
                3,
                None,
                "mail.sent",
                json!({"id":"m-c-1","from":"c","to":"t","kind":"message","text":"Earliest retained mail"}),
            ),
            event(
                4,
                Some(2),
                "turn.started",
                json!({"consigne":"Retained request","mail":["m-c-1"]}),
            ),
            event(5, Some(2), "turn.finished", json!({})),
            event(
                6,
                Some(3),
                "turn.started",
                json!({"consigne":"Latest request"}),
            ),
            event(7, Some(3), "turn.finished", json!({})),
        ];
        let older = project_range(&events, 0, 4, None);
        let recent = project(&events, 3);
        assert!(older.contains("Old request"));
        assert!(!older.contains("Earliest retained mail"));
        assert!(recent.contains("Earliest retained mail"), "{recent}");
        assert!(recent.contains("m-c-1 from c") && recent.contains("Retained request"));
        assert!(!recent.contains("Old request"));
    }

    #[test]
    fn mail_portable_context_keeps_processed_mail_with_provenance() {
        for (kind, heading) in [
            ("message", "Messages from your coordinator"),
            ("finished", "Workers that finished"),
        ] {
            let event = |seq, kind: &str, payload| Event {
                seq,
                ts_ms: 0,
                task_id: "t".into(),
                turn: Some(1),
                kind: kind.into(),
                payload,
            };
            let mut events = vec![
                event(
                    1,
                    "mail.sent",
                    json!({"id":"m-c-1","to":"t","from":"c","kind":kind,"text":"Important mail"}),
                ),
                event(2, "turn.started", json!({"consigne":"","mail":["m-c-1"]})),
            ];
            assert!(!project(&events, 0).contains("Important mail"));
            events.push(event(3, "turn.finished", json!({})));
            let context = checkpoint(&events);
            assert!(context.contains(heading), "{context}");
            assert!(context.contains("Important mail") && context.contains("m-c-1 from c"));
        }
    }
}
