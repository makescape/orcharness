//! `result`: what a worker did, read from its journal and from the repository it
//! shares with its coordinator: its last report, its checkpoints and its diff.
use super::status::worker_status;
use super::Refusal;
use crate::harness::{Harness, HarnessError, Task};
use crate::taint::TaintSource;
use escape_store::journal::Event;
use serde::Deserialize;
use std::path::Path;

/// Of the patch, for the model: beyond, the coordinator reads it with git in its kernel.
const PATCH_LIMIT: usize = 16 * 1024;
/// Of the report, which comes first.
const REPORT_LIMIT: usize = 6 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    task: String,
}

impl Harness {
    pub(super) fn worker_result(
        &self,
        task: &Task,
        input: &serde_json::Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        let source = task.workers.clone().expect("checked by the turn");
        let read: Read = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("result: invalid input: {e}")))?;
        let workers = self.workers_of(&task.id)?;
        let Some(record) = workers.iter().find(|w| w.task == read.task) else {
            let known: Vec<&str> = workers.iter().map(|w| w.task.as_str()).collect();
            return Err(Refusal::Model(match known.is_empty() {
                true => "result: no worker was started from this session".into(),
                false => format!(
                    "result: {} is not a worker of this session; they are: {}",
                    read.task,
                    known.join(", ")
                ),
            }));
        };
        let events = self
            .journal
            .task_events(&record.task)
            .map_err(HarnessError::from)?;
        let status = worker_status(record, &events, &source.state(&record.task));
        let mut text = vec![format!(
            "Worker {} · {}: {}",
            record.task,
            record.title,
            serde_json::to_value(&status.step).unwrap_or_default()["state"]
                .as_str()
                .unwrap_or("?")
        )];
        text.push(format!("--- report ---\n{}", report(&events)));
        let checkpoints = checkpoints(&events);
        text.push(format!(
            "--- checkpoints ---\n{}",
            match checkpoints.is_empty() {
                true => "none yet".to_owned(),
                false => checkpoints.join("\n"),
            }
        ));
        text.push(format!("--- diff ---\n{}", diff(&events)));
        // What the worker may have seen reaches this model with its report.
        let tainted = events.iter().any(|e| e.kind == "task.tainted");
        let sources = match tainted {
            true => vec![TaintSource::Worker {
                task: record.task.clone(),
            }],
            false => Vec::new(),
        };
        Ok((text.join("\n\n"), sources))
    }
}

/// The last thing its model said, which ends its report.
fn report(events: &[Event]) -> String {
    let said = events
        .iter()
        .rev()
        .filter(|e| e.kind == "engine.message")
        .find_map(|e| e.payload["text"].as_str());
    match said {
        Some(text) => cut(text, REPORT_LIMIT),
        None => "nothing said yet".into(),
    }
}

/// One line per checkpoint that changed something: turn, commit and files.
fn checkpoints(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.kind == "checkpoint.created" && e.payload["unchanged"] != true)
        .map(|e| {
            let files = e.payload["changes"].as_array().map_or(0, Vec::len);
            format!(
                "turn {}: {} ({files} file(s) changed since the base)",
                e.turn.unwrap_or(0),
                e.payload["commit"].as_str().unwrap_or("?")
            )
        })
        .collect()
}

/// From the base to the last checkpoint: the files, then the patch, read in the
/// repository without textconv or external diff.
fn diff(events: &[Event]) -> String {
    let Some(created) = events.iter().find(|e| e.kind == "task.created") else {
        return "unknown: the worker is not in the journal".into();
    };
    let (Some(repo), Some(base)) = (
        created.payload["repo"].as_str(),
        created.payload["base"].as_str(),
    ) else {
        return "unknown: the worker has no repository".into();
    };
    let last = events
        .iter()
        .rev()
        .filter(|e| e.kind == "checkpoint.created")
        .find_map(|e| e.payload["commit"].as_str());
    let Some(last) = last.filter(|commit| *commit != base) else {
        return format!("no change from its base {base} yet");
    };
    let read = |args: &[&str]| escape_git::read_history(Path::new(repo), None, args);
    let diff = ["--no-color", "--no-ext-diff", "--no-textconv"];
    let files = read(&[&["diff", "--name-status"][..], &diff, &[base, last]].concat());
    let patch = read(&[&["diff"][..], &diff, &[base, last]].concat());
    match (files, patch) {
        (Ok(files), Ok(patch)) => {
            let whole = patch.len() <= PATCH_LIMIT;
            let mut text = format!(
                "git diff {base} {last}\n{files}\n{}",
                cut(&patch, PATCH_LIMIT)
            );
            if !whole {
                text += &format!(
                    "\n[The patch is cut. Its commits are in your repository: `git diff {base} {last}` in your kernel shows it whole.]"
                );
            }
            text
        }
        (Err(error), _) | (_, Err(error)) => format!("unreadable: {error}"),
    }
}

/// The start of `text`, at most `limit` bytes, cut on a character.
fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let end = (0..=limit)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    format!("{}\n[…]", &text[..end])
}
