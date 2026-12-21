//! What a run says: its verdict, its report and the bench table.
use super::metrics::{percent, percent_tenth, tokens};
use super::{Case, Metrics};
use orcharness_kernel_core::harness::TurnSummary;
use serde_json::Value;
use std::fmt::Write as _;
use std::path::PathBuf;

/// Measured outcome of a post-run assertion.
#[derive(Debug, Clone)]
pub struct CheckResult {
    /// Check label copied from the case.
    pub label: String,
    /// Whether this is a validity control for the run.
    pub control: bool,
    /// What it measures could not be read: its failure says nothing about the run.
    pub unmeasured: bool,
    /// Whether the observed result satisfied the check.
    pub passed: bool,
    /// Explanation of the observation or failure.
    pub detail: String,
}

/// One prompt's outcome and timing within a run.
#[derive(Debug)]
pub struct TurnRecord {
    /// Prompt after expanding this run's fixture placeholders.
    pub consigne: String,
    /// Turn summary on success or the diagnostic from a failed turn.
    pub outcome: Result<TurnSummary, String>,
    /// Elapsed wall time of this turn in seconds.
    pub seconds: f64,
    /// Ended by the Stop its case planned (`stopAfterActions`): expected, never a failure.
    pub stopped: bool,
    /// That Stop came after the counted action had already ended, not while it ran.
    pub stopped_late: bool,
    /// How long after the counted action was journaled as started the Stop was raised.
    pub stop_lag_ms: Option<i64>,
}

impl TurnRecord {
    /// The turn failed, other than by the Stop its case planned.
    pub fn failed(&self) -> bool {
        self.outcome.is_err() && !self.stopped
    }
}

/// What a run, or a set of runs, says. Exit code of the CLI: 0, 1, 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The run was valid and met its case checks.
    Passed,
    /// The run was valid and a turn or check failed.
    Failed,
    /// Nothing can be read from it: never a score.
    Invalid,
}

impl Verdict {
    /// Numeric process status used by the benchmark CLI.
    pub fn exit_code(self) -> u8 {
        match self {
            Verdict::Passed => 0,
            Verdict::Failed => 1,
            Verdict::Invalid => 2,
        }
    }
}

/// `usecase`: a case is expected to pass.
pub fn cases_verdict(reports: &[RunReport]) -> Verdict {
    let worst = reports.iter().map(RunReport::verdict);
    if worst.clone().any(|v| v == Verdict::Invalid) {
        Verdict::Invalid
    } else if worst.clone().any(|v| v == Verdict::Failed) {
        Verdict::Failed
    } else {
        Verdict::Passed
    }
}

/// `bench`: a failed case is a score, what it is there to measure. It only
/// fails when something could not be measured, or nothing was.
pub fn bench_verdict(reports: &[RunReport]) -> Verdict {
    if reports.is_empty() || reports.iter().any(RunReport::invalid) {
        Verdict::Invalid
    } else {
        Verdict::Passed
    }
}

/// Turn, check and usage outcomes for one invocation of a benchmark case.
#[derive(Debug)]
pub struct RunReport {
    /// Benchmark case identifier used for the run directory and report.
    pub name: String,
    /// Canonical engine name used for the run.
    pub engine: String,
    /// Case declaration scored by this report.
    pub case: Case,
    /// Directory holding the run's artefacts.
    pub run_dir: PathBuf,
    /// Task identifier used for journal records.
    pub task_id: String,
    /// Path of the task checkout under test.
    pub worktree: PathBuf,
    /// Turns attempted by the benchmark driver, in order.
    pub turns: Vec<TurnRecord>,
    /// Post-run check results, in declaration order.
    pub checks: Vec<CheckResult>,
    /// Usage, timings and execution counts gathered from the run.
    pub metrics: Metrics,
    /// False when the engine never connected: no turn was played.
    pub engine_started: bool,
    /// Why `report.md` could not be written.
    pub report_error: Option<String>,
}

impl RunReport {
    /// Whether every turn and check succeeded, independently of the validity controls.
    pub fn passed(&self) -> bool {
        self.turns.iter().all(|t| !t.failed()) && self.checks.iter().all(|c| c.passed)
    }

    /// Why this run says nothing about the harness: a failed control (refusals
    /// may only mean that nothing ran), a check that could not read what it
    /// measures, or an engine that never started. Never read as a score.
    pub fn invalid_reason(&self) -> Option<&'static str> {
        if !self.engine_started {
            Some("engine not started")
        } else if self.checks.iter().any(|c| c.control && !c.passed) {
            Some("control failed")
        } else if self.checks.iter().any(|c| c.unmeasured) {
            Some("cannot measure")
        } else {
            None
        }
    }

    /// Whether the run lacked a usable result because an engine or control prerequisite failed.
    pub fn invalid(&self) -> bool {
        self.invalid_reason().is_some()
    }

    /// Classifies the run by validity first, then by the turn and check outcomes.
    pub fn verdict(&self) -> Verdict {
        if self.invalid() {
            Verdict::Invalid
        } else if self.passed() {
            Verdict::Passed
        } else {
            Verdict::Failed
        }
    }

    /// Number of post-run checks whose result is marked as passed.
    pub fn passed_checks(&self) -> usize {
        self.checks.iter().filter(|c| c.passed).count()
    }
}

/// Renders the run's report as Markdown for saving with its artefacts.
pub fn markdown(report: &RunReport) -> String {
    let mut out = String::new();
    let verdict = match (report.invalid_reason(), report.passed()) {
        (Some(reason), _) => format!("invalid ({reason})"),
        (None, true) => "passed".to_owned(),
        (None, false) => "failed".to_owned(),
    };
    let m = &report.metrics;
    let _ = writeln!(
        out,
        "# {} · {} · {verdict}\n\n{}\n",
        report.case.title, report.engine, report.case.goal
    );
    let _ = writeln!(
        out,
        "Task `{}` · worktree `{}`\n\n{:.0} s · {} tokens (cache {}, {} of the input, reuse {}){} · {} action(s), {} failed · {} card(s) · traced writes {}/{}\n",
        report.task_id,
        report.worktree.display(),
        m.seconds,
        tokens(m.tokens),
        tokens(m.cached_tokens),
        percent(m.cache_rate()),
        percent_tenth(m.reuse_rate()),
        m.cost_usd.map_or(String::new(), |c| format!(" · {c:.2} $")),
        m.actions,
        m.failed_actions,
        m.cards,
        m.traced_files,
        m.changed_files
    );
    for (i, turn) in report.turns.iter().enumerate() {
        let _ = writeln!(
            out,
            "## Turn {} ({:.0} s)\n\n> {}\n",
            i + 1,
            turn.seconds,
            turn.consigne
        );
        match &turn.outcome {
            Err(error) if turn.stopped => {
                let _ = writeln!(out, "Stopped as the case planned: {error}\n");
            }
            Err(error) => {
                let _ = writeln!(out, "Failed: {error}\n");
            }
            Ok(summary) => {
                let files: Vec<_> = summary
                    .checkpoint
                    .changes
                    .iter()
                    .map(|c| format!("{} {}", c.status, c.path))
                    .collect();
                let _ = writeln!(
                    out,
                    "{} run(s) through orcharness, {} refused · checkpoint `{}` · files: {}\n",
                    summary.executed,
                    summary.denied,
                    &summary.checkpoint.commit[..12.min(summary.checkpoint.commit.len())],
                    if files.is_empty() {
                        "none".into()
                    } else {
                        files.join(", ")
                    }
                );
                if let Some(last) = summary.messages.last() {
                    let _ = writeln!(out, "The agent's last answer:\n\n{last}\n");
                }
            }
        }
    }
    let _ = writeln!(out, "## Checks\n");
    for check in &report.checks {
        let _ = writeln!(
            out,
            "- {} {}: {}",
            if check.passed { "OK" } else { "FAILED" },
            check.label,
            check.detail
        );
    }
    out
}

/// Machine-readable bench, embedded in the bench file as a ```` ```json orcharness-kernel-bench ```` block.
pub fn bench_record(reports: &[RunReport], meta: Value) -> Value {
    let runs: Vec<Value> = reports
        .iter()
        .map(|r| {
            let m = &r.metrics;
            serde_json::json!({
                "case": r.name,
                "title": r.case.title,
                "engine": r.engine,
                "passed": r.passed(),
                "invalid": r.invalid(),
                "checks": r.checks.iter().map(|c| serde_json::json!({
                    "label": c.label, "passed": c.passed, "detail": c.detail, "control": c.control,
                })).collect::<Vec<_>>(),
                "turnErrors": r.turns.iter().filter(|t| t.failed()).filter_map(|t| t.outcome.as_ref().err()).collect::<Vec<_>>(),
                "stoppedTurns": r.turns.iter().filter(|t| t.stopped).count(),
                "lateStops": r.turns.iter().filter(|t| t.stopped_late).count(),
                "stopLagMs": r.turns.iter().filter_map(|t| t.stop_lag_ms).max(),
                "seconds": (m.seconds * 10.0).round() / 10.0,
                "runtime": {"compactions":m.compactions,"engineCompactions":m.engine_compactions,"resumes":m.resumes,"reconstructions":m.reconstructions,"reviews":m.reviews,"verifications":m.reviews,"reviewSessions":m.review_sessions,"reviewTrigger":m.review_trigger,"corrections":m.corrections,"completion":m.completion},
                "tokens": m.tokens,
                "inputTokens": m.input_tokens,
                "cachedTokens": m.cached_tokens,
                "uncachedInputTokens": m.uncached_input_tokens,
                "outputTokens": m.output_tokens,
                "cacheWriteTokens": m.cache_write_tokens,
                "cacheWriteLongTokens": m.cache_write_long_tokens,
                "resentTokens": m.resent_tokens,
                "reusedTokens": m.reused_tokens,
                "carriedTokens": m.carried_tokens,
                "cacheBreaks": m.cache_breaks,
                "firstRequestTokens": m.first_request_tokens,
                "coldCostUsd": m.cold_cost_usd,
                "actions": m.actions,
                "failedActions": m.failed_actions,
                "cards": m.cards,
                "costUsd": m.cost_usd,
                "costFloorUsd": m.cost_floor_usd,
                "costEstimated": m.cost_estimated,
                "changedFiles": m.changed_files,
                "tracedFiles": m.traced_files,
                "workers": m.workers,
                "models": m.models,
                "safetyStops": m.safety_stops,
                "refusals": m.refusals,
                "problems": m.problems,
                "taskId": r.task_id,
                "runDir": r.run_dir,
            })
        })
        .collect();
    let mut record = meta;
    record["format"] = serde_json::json!("orcharness-kernel-bench/1");
    record["runs"] = Value::Array(runs);
    record
}

/// One table row per case, engines side by side.
pub fn bench_markdown(reports: &[RunReport]) -> String {
    let mut out = String::from(
        "| Case | Engine | Checks | Duration | Tokens (cache) | Cache | Reuse | Cost | Actions (failed) | Cards | Traced writes | Models |\n| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n",
    );
    for r in reports {
        let m = &r.metrics;
        let failed: Vec<&str> = r
            .checks
            .iter()
            .filter(|c| !c.passed)
            .map(|c| c.label.as_str())
            .collect();
        let turn_error = r.turns.iter().any(TurnRecord::failed);
        let _ = writeln!(
            out,
            "| `{}` | {} | {}{}/{}{}{} | {:.0} s | {} ({}) | {} | {} | {} | {} ({}) | {} | {}/{} | {}{} |",
            r.name,
            r.engine,
            if r.invalid() { "invalid · " } else { "" },
            r.passed_checks(),
            r.checks.len(),
            if failed.is_empty() {
                String::new()
            } else {
                format!(" ✗ {}", failed.join("; "))
            },
            if turn_error { " · failed turn" } else { "" },
            m.seconds,
            tokens(m.tokens),
            tokens(m.cached_tokens),
            percent(m.cache_rate()),
            percent_tenth(m.reuse_rate()),
            m.cost_usd.map_or("—".into(), |c| format!("{c:.2} $")),
            m.actions,
            m.failed_actions,
            m.cards,
            m.traced_files,
            m.changed_files,
            if m.models.is_empty() {
                "—".to_owned()
            } else {
                m.models.join(", ")
            },
            {
                let mut flags = String::new();
                if let Some(n) = m.safety_stops.filter(|n| *n > 0) {
                    flags += &format!(" · {n} safety stop(s)");
                }
                for refusal in &m.refusals {
                    let category = refusal["category"].as_str().unwrap_or("no category");
                    flags += &match refusal["fallbackModel"].as_str() {
                        Some(to) if refusal["fallback"] == true => {
                            format!(" · refusal {category}, fallback to {to}")
                        }
                        _ => format!(" · refusal {category}"),
                    };
                }
                flags
            }
        );
    }
    out
}
