//! Some runners fail before there is an answer or even a journal. Only stable
//! messages go into the transcript. Diagnostic strings may contain file names
//! or engine output, and a transcript can be quoted to another engine.

use super::{Session, notice};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

const SEATBELT: &str = "Bash could not start its macOS sandbox (sandbox-exec).";
const BWRAP: &str =
    "Bash could not start Bubblewrap. Check that Bubblewrap and user namespaces are available.";
const ENGINE: &str =
    "Bash could not finish the turn. Check the engine connection with orcli doctor.";
const CLAUDE_ERROR: &str =
    "Claude Code could not complete the turn. Check your account access and the service status.";
const MODEL_ERROR: &str =
    "The model did not finish the turn. Review the work already done before continuing.";
const FAILED: &str = "Bash could not finish the turn. Check the session and the harness log.";

/// A reason whose words are ours, and that its reader can act on: the thread shows it whole.
fn stated(reason: &str) -> bool {
    reason.starts_with("policy:") || reason.starts_with(crate::claude::NOT_STARTED)
}

pub(super) fn runner(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    if let Some(reason) = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("error: "))
        .find(|line| stated(line))
    {
        return reason.into();
    }
    if let Some(reason) = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("error: "))
        .find(|line| {
            ["Codex ", "Grok ", "OpenCode "]
                .iter()
                .any(|name| line.starts_with(name))
        })
    {
        return reason.chars().take(400).collect();
    }
    if stderr
        .lines()
        .any(|line| line.starts_with("error: sandbox "))
    {
        if cfg!(target_os = "macos") {
            SEATBELT
        } else {
            BWRAP
        }
    } else {
        ENGINE
    }
    .into()
}

pub(super) fn from_stop(stop: &str, journal: &Path) -> String {
    match stop {
        "claude_error" => CLAUDE_ERROR.into(),
        "model_error" => format!("{MODEL_ERROR} Journal: {}", journal.display()),
        _ => format!(
            "Bash turn ended with {stop}. Journal: {}",
            journal.display()
        ),
    }
}

pub(super) fn entry(turn: usize, error: &str) -> Value {
    let text = match error {
        SEATBELT | BWRAP | ENGINE | CLAUDE_ERROR => error,
        error if stated(error) => error,
        // Without the path of its journal: a transcript may be quoted to another engine.
        error if error.starts_with(MODEL_ERROR) => MODEL_ERROR,
        _ => FAILED,
    };
    notice("turn.failed", turn, &json!(text))
}

impl Session {
    /// Older sessions recorded a failure in the journal but left its user prompt
    /// alone in the transcript. Project the missing notice only for such turns.
    /// Never change the editable history, nor bring an undone turn back.
    pub(super) fn transcript(&self) -> Value {
        let failures: HashMap<_, _> = self
            .turn_events
            .iter()
            .filter(|event| event["kind"] == "turn.failed")
            .filter_map(|event| Some((event["turn"].as_u64()?, event)))
            .collect();
        if failures.is_empty() {
            return json!(self.entries);
        }
        let mut rows = Vec::with_capacity(self.entries.len());
        for group in self.entries.chunk_by(|a, b| a["turn"] == b["turn"]) {
            rows.extend_from_slice(group);
            let Some(turn) = group[0]["turn"].as_u64() else {
                continue;
            };
            if let Some(event) = failures.get(&turn)
                && let Some(error) = event["payload"]["error"].as_str()
                && let Some(at) = event["tsMs"].as_u64()
                && let Ok(number) = usize::try_from(turn)
                && number > 0
                && group
                    .last()
                    .is_some_and(|row| row["role"] == "user" && row["content"][0]["type"] == "text")
                && !group.iter().any(|row| row["role"] == "assistant")
            {
                let mut missing = entry(number, error);
                missing["tsMs"] = json!(at);
                rows.push(missing);
            }
        }
        Value::Array(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{Finished, fixture_session, interrupted, message};

    #[test]
    fn claude_error_has_the_same_safe_message_in_the_event_and_the_thread() {
        let expected = "Claude Code could not complete the turn. Check your account access and the service status.";
        let run = Finished {
            error: Some(from_stop("claude_error", Path::new("private/turn.jsonl"))),
            ..Default::default()
        };
        let rows = run.entries(3, 42);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["content"][0]["kind"], "turn.failed");
        assert_eq!(rows[0]["content"][0]["text"], expected);
        // The daemon also persists this value as turn.failed.payload.error.
        assert_eq!(run.error.as_deref(), Some(expected));
    }

    #[test]
    fn only_the_exact_summary_stop_identifies_a_claude_service_failure() {
        let error = from_stop("model_error", Path::new("private/turn.jsonl"));
        assert_eq!(error, format!("{MODEL_ERROR} Journal: private/turn.jsonl"));
        assert_eq!(
            entry(2, &error)["content"][0]["text"],
            "The model did not finish the turn. Review the work already done before continuing."
        );
        for stop in ["claude_error_extra", "tool_check"] {
            let error = from_stop(stop, Path::new("private/turn.jsonl"));
            assert_eq!(
                error,
                format!("Bash turn ended with {stop}. Journal: private/turn.jsonl")
            );
            assert_eq!(entry(2, &error)["content"][0]["text"], FAILED);
        }
        let diagnostic = "Bash turn ended with claude_error. Journal: private/turn.jsonl";
        assert_eq!(entry(2, diagnostic)["content"][0]["text"], FAILED);
    }

    #[test]
    fn runner_diagnostics_stay_out_of_the_thread() {
        let error = runner(b"error: sandbox unusable (the sandbox exited)");
        assert_eq!(
            error,
            if cfg!(target_os = "macos") {
                SEATBELT
            } else {
                BWRAP
            }
        );
        assert_eq!(entry(2, &error)["content"][0]["text"], error);
        let error = runner(b"error: Codex private details");
        assert_eq!(error, "Codex private details");
        assert_eq!(entry(2, &error)["content"][0]["text"], FAILED);
    }

    #[test]
    fn a_failure_before_the_engine_starts_has_a_timed_notice() {
        let run = Finished {
            error: Some("Bash could not start its macOS sandbox (sandbox-exec).".into()),
            ..Default::default()
        };
        let rows = run.entries(2, 54);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["turn"], 2);
        assert_eq!(rows[0]["tsMs"], 54);
        assert_eq!(rows[0]["content"][0]["kind"], "turn.failed");
        assert_eq!(rows[0]["content"][0]["text"], run.error.unwrap());
    }

    #[test]
    fn a_partial_answer_keeps_the_final_error_distinct_from_a_user_stop() {
        let mut run = Finished {
            partial: Some("First part".into()),
            started: true,
            error: Some("Engine output with private paths".into()),
            ..Default::default()
        };
        let rows = run.entries(5, 600);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["content"][0]["text"], "First part");
        assert_eq!(rows[1]["content"][0]["kind"], "turn.failed");
        assert_eq!(rows[1]["content"][0]["text"], FAILED);
        run.summary = json!({"stop":"stopped"});
        assert_eq!(
            run.entries(5, 600)[1]["content"][0]["kind"],
            "turn.interrupted"
        );
        run.summary = Value::Null;
        run.refusal = Some(json!({"text":"No."}));
        let rows = run.entries(5, 600);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["content"][0]["text"], "No.");
    }

    #[test]
    fn old_failures_are_projected_once_only_for_visible_unanswered_turns() {
        let (mut session, _cleanup) = fixture_session("old-failures");
        session.entries = vec![
            message("user", 1, "First"),
            message("user", 3, "Third"),
            interrupted(3),
            message("user", 4, "Fourth"),
            message("assistant", 4, "Done"),
        ];
        for turn in 1..=4 {
            session.turn_events.push(json!({
                "turn": turn, "kind": "turn.failed", "tsMs": 20 + turn,
                "payload": {"error": "details that must stay private"}
            }));
        }
        let rows = session.transcript();
        assert_eq!(rows.as_array().unwrap().len(), 6);
        assert_eq!(rows[1]["turn"], 1);
        assert_eq!(rows[1]["tsMs"], 21);
        assert_eq!(rows[1]["content"][0]["kind"], "turn.failed");
        assert!(!rows.to_string().contains("private"));
        assert_eq!(session.entries.len(), 5);
        session.entries.insert(1, rows[1].clone());
        assert_eq!(session.transcript(), rows);
    }
}
