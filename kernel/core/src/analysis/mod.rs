//! Health check of the journal: replays the events of each task and reports
//! what a correct run never produces (a turn that never ends, code run without
//! a recorded decision, an unanswered card, a secret in clear…), plus a summary
//! per task. Read-only; used by `orcharness-kernel journal check` and the API.
//!
//! - [`replay`]: one task replayed event by event (tours, then engines)
//! - [`transcripts`]: each transcript compared with its journal
//! - [`window`]: `--since` windows such as `24h`
//! - [`outcomes`]: what worked and what failed, in numbers
mod cost;
mod outcomes;
mod replay;
mod transcripts;
mod window;

pub use cost::ClaudeCost;
pub use outcomes::{outcomes, Count, Failure, Outcomes};
pub use transcripts::check_transcripts;
pub use window::window_start;

use orcharness_kernel_store::journal::{Event, Journal, JournalError};
use replay::TaskCheck;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Importance assigned to a finding during journal replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The harness broke one of its own invariants, or a turn failed.
    Error,
    /// Worth a look: provider refusal, model change, kernel restart…
    Warning,
    /// An observation that needs neither a warning nor a failure.
    Info,
}

/// One observation from replaying a task's journal.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Importance of the observation to the caller.
    pub severity: Severity,
    /// Stable identifier of the rule, e.g. `turn.unfinished`.
    pub code: &'static str,
    /// Task whose events led to the observation.
    pub task_id: String,
    /// Turn involved, when the finding relates to one turn.
    pub turn: Option<u32>,
    /// Sequence of the relevant event, if the rule can identify it.
    pub seq: Option<i64>,
    /// Human-readable description of the observation.
    pub message: String,
}

/// Task-level facts accumulated while replaying the recorded events.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSummary {
    /// Journal identifier of the task.
    pub task_id: String,
    /// Named engine from the task or turn metadata, when available.
    pub engine: Option<String>,
    /// Timestamp of the first observed event, in Unix milliseconds.
    pub first_ms: i64,
    /// Timestamp of the latest observed event, in Unix milliseconds.
    pub last_ms: i64,
    /// Number of turns opened in the selected record stream.
    pub turns: u32,
    /// Number of turns whose replay recorded a failure.
    pub turns_failed: u32,
    /// Number of observed tool executions.
    pub tools_executed: u32,
    /// Number of tool requests the permission policy refused.
    pub tools_denied: u32,
    /// Number of recorded permission cards.
    pub cards: u32,
    /// Number of kernel starts that lost the previous state.
    pub kernel_restarts: u32,
    /// ChatGPT: tokens reported by Codex, summed over threads.
    pub tokens: Option<u64>,
    /// ChatGPT: part of `tokens` read from the prompt cache, billed far less:
    /// two tasks compare on the uncached part, not on the total.
    pub cached_tokens: Option<u64>,
    /// Claude: cost reported by Claude Code (list price, not what a subscription pays).
    pub cost_usd: Option<f64>,
    /// Flag values recorded for the task, when available.
    pub flags: Option<Value>,
    /// Version of orcharness that created the task; `None` for a journal older than 0.1.0.
    pub orcharness_version: Option<String>,
    /// Whether the selected events leave the task marked closed.
    pub closed: bool,
}

/// Journal replay summaries and observations for the selected tasks.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Report {
    /// One summary for each task represented in replay.
    pub tasks: Vec<TaskSummary>,
    /// Findings emitted by the replay rules.
    pub findings: Vec<Finding>,
}

impl Report {
    /// Counts findings at the specified severity.
    pub fn count(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == severity)
            .count()
    }
}

/// Analyses events of any number of tasks; order by `seq` is restored.
pub fn analyze(events: &[Event]) -> Report {
    let mut by_task: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for event in events {
        by_task.entry(&event.task_id).or_default().push(event);
    }
    let mut report = Report::default();
    let mut without_flags = 0;
    for (task_id, mut task_events) in by_task {
        task_events.sort_by_key(|e| e.seq);
        let mut check = TaskCheck::new(task_id, &mut report.findings);
        for event in task_events {
            check.event(event);
        }
        let summary = check.finish();
        if summary.flags.is_none() && summary.first_ms > 0 {
            without_flags += 1;
        }
        report.tasks.push(summary);
    }
    if without_flags > 0 {
        report.findings.push(Finding {
            severity: Severity::Info,
            code: "task.no_flags",
            task_id: String::new(),
            turn: None,
            seq: None,
            message: format!(
                "{without_flags} task(s) without a feature flag state (older journal, or task created elsewhere)"
            ),
        });
    }
    sort(&mut report.findings);
    report
}

/// The whole health check of `journal check` and of the API: events of the
/// window (one task or all), then the transcripts of the tasks seen.
/// Returns the report and the number of events read.
pub fn check(
    journal: &Journal,
    transcripts: &Path,
    since_ms: Option<i64>,
    task: Option<&str>,
) -> Result<(Report, usize), JournalError> {
    let mut events = journal.events_since(since_ms.unwrap_or(0))?;
    if let Some(task) = task {
        events.retain(|e| e.task_id == task);
    }
    let mut report = analyze(&events);
    check_transcripts(&mut report, transcripts, journal)?;
    Ok((report, events.len()))
}

/// Findings sorted by severity, then task, then position in the journal.
fn sort(findings: &mut [Finding]) {
    findings.sort_by(|a, b| (a.severity, &a.task_id, a.seq).cmp(&(b.severity, &b.task_id, b.seq)));
}

#[cfg(test)]
mod tests;
