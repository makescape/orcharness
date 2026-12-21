//! `journal check`, `journal transcript`, `journal rebuild`: reading the
//! journal and its transcripts from the terminal.
use crate::cli::Options;
use crate::term::{indent, paint, AMBER, BOLD, DIM, GREEN, RED};
use orcharness_kernel::analysis::{self, Severity};
use orcharness_kernel::journal::Journal;
use orcharness_kernel::transcript::{self, Block, Executor, Role};
use serde_json::Value;

pub fn check(options: &Options) -> Result<bool, String> {
    let path = options.data_dir().join("journal.sqlite3");
    if !path.exists() {
        return Err(format!("no journal: {}", path.display()));
    }
    let journal = Journal::open_query_only(&path).map_err(|e| e.to_string())?;
    let since = options.since_ms()?;
    let (report, read) = analysis::check(
        &journal,
        &options.data_dir().join(transcript::DIR),
        since,
        options.task.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    let errors = report.count(Severity::Error);
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
        return Ok(errors == 0);
    }
    let window = match (&options.task, since) {
        (Some(task), _) => format!("task {task}"),
        (None, None) => "the whole journal".into(),
        (None, Some(_)) => format!("since {}", options.since.as_deref().unwrap_or("24h")),
    };
    println!(
        "{} · {} · {} task(s), {} event(s)",
        path.display(),
        window,
        report.tasks.len(),
        read
    );
    for task in &report.tasks {
        let mut details = vec![format!(
            "{} turn(s){}",
            task.turns,
            if task.turns_failed > 0 {
                format!(", {} failed", task.turns_failed)
            } else {
                String::new()
            }
        )];
        details.push(format!(
            "{} cell(s), {} refusal(s), {} card(s)",
            task.tools_executed, task.tools_denied, task.cards
        ));
        if let Some(tokens) = task.tokens {
            let cached = task.cached_tokens.unwrap_or(0);
            details.push(format!(
                "{:.1} k tokens, {:.1} k from cache ({:.1} k outside the cache)",
                tokens as f64 / 1000.0,
                cached as f64 / 1000.0,
                tokens.saturating_sub(cached) as f64 / 1000.0
            ));
        }
        if let Some(cost) = task.cost_usd {
            details.push(format!("{cost:.2} $ (list price)"));
        }
        if !task.closed {
            details.push("not closed".into());
        }
        let on: Vec<&str> = task
            .flags
            .as_ref()
            .and_then(Value::as_object)
            .map(|flags| {
                flags
                    .iter()
                    .filter(|(_, v)| v["on"] == true)
                    .map(|(k, _)| k.as_str())
                    .collect()
            })
            .unwrap_or_default();
        if !on.is_empty() {
            details.push(format!("flags {}", on.join(", ")));
        }
        println!(
            "  {} {}  {}",
            paint(BOLD, &task.task_id),
            paint(DIM, task.engine.as_deref().unwrap_or("?")),
            paint(DIM, &details.join(" · "))
        );
    }
    for finding in &report.findings {
        let (mark, color) = match finding.severity {
            Severity::Error => ("✗", RED),
            Severity::Warning => ("!", AMBER),
            Severity::Info => ("·", DIM),
        };
        let place = match (finding.task_id.as_str(), finding.turn) {
            ("", _) => String::new(),
            (task, Some(turn)) => format!("{task} turn {turn}: "),
            (task, None) => format!("{task}: "),
        };
        println!(
            "{} {} {place}{}",
            paint(color, mark),
            paint(DIM, finding.code),
            finding.message
        );
    }
    let warnings = report.count(Severity::Warning);
    let verdict = format!("{errors} error(s), {warnings} warning(s)");
    println!(
        "{}",
        if errors > 0 {
            paint(RED, &verdict)
        } else {
            paint(GREEN, &verdict)
        }
    );
    Ok(errors == 0)
}

fn open_journal(options: &Options) -> Result<Journal, String> {
    Journal::open_query_only(options.data_dir().join("journal.sqlite3")).map_err(|e| e.to_string())
}

pub fn show_transcript(options: &Options, task: &str) -> Result<(), String> {
    let events = open_journal(options)?
        .task_events(task)
        .map_err(|e| e.to_string())?;
    if events.is_empty() {
        return Err(format!("no task {task} in the journal"));
    }
    for entry in transcript::project(&events) {
        if options.json {
            println!(
                "{}",
                serde_json::to_string(&entry).map_err(|e| e.to_string())?
            );
            continue;
        }
        for block in &entry.content {
            let line = match (entry.role, block) {
                (Role::User, Block::Text { text }) => {
                    format!("\n{} {text}", paint(BOLD, "▌ Instruction"))
                }
                (_, Block::Text { text } | Block::Plan { text }) => text.clone(),
                (_, Block::Reasoning { text }) => paint(DIM, &format!("  … {text}")),
                (
                    _,
                    Block::ToolUse {
                        name,
                        input,
                        executor,
                        ..
                    },
                ) => {
                    let shown = input["code"]
                        .as_str()
                        .or_else(|| input["command"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| input.to_string());
                    let by = match executor {
                        Executor::Harness => "kernel orcharness",
                        Executor::Engine => "engine",
                    };
                    format!(
                        "{}\n{}",
                        paint(BOLD, &format!("▸ {name} ({by})")),
                        paint(DIM, &indent(&shown, 12))
                    )
                }
                (
                    _,
                    Block::ToolResult {
                        status,
                        output,
                        error,
                        ..
                    },
                ) => {
                    let color = if status == "ok" { GREEN } else { RED };
                    let mut text = paint(color, &format!("  = {status}"));
                    if !output.is_empty() {
                        text.push('\n');
                        text.push_str(&indent(output, 12));
                    }
                    if let Some(error) = error {
                        text.push('\n');
                        text.push_str(&paint(RED, &indent(error, 6)));
                    }
                    text
                }
                (_, Block::Notice { kind, text }) => paint(AMBER, &format!("  ! {kind}: {text}")),
                (
                    _,
                    Block::Agent {
                        agent_id,
                        step,
                        text,
                        ..
                    },
                ) => paint(DIM, &format!("  ⤷ {agent_id} {step}: {text}")),
            };
            println!("{line}");
        }
    }
    Ok(())
}

pub fn rebuild_transcripts(options: &Options) -> Result<(), String> {
    // Writes the projection only: the journal itself is opened read-only.
    let journal = open_journal(options)?;
    let dir = options.data_dir().join(transcript::DIR);
    let tasks: Vec<String> = match &options.task {
        Some(task) => vec![task.clone()],
        None => {
            let ids: std::collections::BTreeSet<String> = journal
                .events_since(0)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|e| e.task_id)
                .collect();
            ids.into_iter().collect()
        }
    };
    for task in &tasks {
        let path = transcript::rebuild(&dir, &journal, task).map_err(|e| e.to_string())?;
        println!("{}", paint(DIM, &path.display().to_string()));
    }
    println!("{} transcript(s) rewritten", tasks.len());
    Ok(())
}
