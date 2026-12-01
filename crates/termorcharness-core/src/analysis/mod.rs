//! Health check of the journal: replays the events of each task and reports
//! what a correct run never produces (a turn that never ends, code run without
//! a recorded decision, an unanswered card, a secret in clear…), plus a summary
//! per task. Read-only; used by `termorcharness journal check` and the API.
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

use replay::TaskCheck;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use termorcharness_store::journal::{Event, Journal, JournalError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The harness broke one of its own invariants, or a turn failed.
    Error,
    /// Worth a look: provider refusal, model change, kernel restart…
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub severity: Severity,
    /// Stable identifier of the rule, e.g. `turn.unfinished`.
    pub code: &'static str,
    pub task_id: String,
    pub turn: Option<u32>,
    pub seq: Option<i64>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSummary {
    pub task_id: String,
    pub engine: Option<String>,
    pub first_ms: i64,
    pub last_ms: i64,
    pub turns: u32,
    pub turns_failed: u32,
    pub tools_executed: u32,
    pub tools_denied: u32,
    pub cards: u32,
    pub kernel_restarts: u32,
    /// ChatGPT: tokens reported by Codex, summed over threads.
    pub tokens: Option<u64>,
    /// ChatGPT: part of `tokens` read from the prompt cache, billed far less:
    /// two tasks compare on the uncached part, not on the total.
    pub cached_tokens: Option<u64>,
    /// Claude: cost reported by Claude Code (list price, not what a subscription pays).
    pub cost_usd: Option<f64>,
    pub flags: Option<Value>,
    /// Version of termorcharness that created the task; `None` for a journal older than 0.1.0.
    pub termorcharness_version: Option<String>,
    pub closed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Report {
    pub tasks: Vec<TaskSummary>,
    pub findings: Vec<Finding>,
}

impl Report {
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
                "{without_flags} tâche(s) sans état des feature flags (journal antérieur, ou tâche créée ailleurs)"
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
