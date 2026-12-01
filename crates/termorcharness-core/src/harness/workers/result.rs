//! `result`: what a worker did, read from its journal and from the repository it
//! shares with its coordinator: its last report, its checkpoints and its diff.
use super::status::worker_status;
use super::{Refusal, WorkerReply};
use crate::harness::secrets::values_strict;
use crate::harness::{Harness, HarnessError, Task};
use crate::secret_values::{parse::values_of, SecretValues};
use crate::taint::{is_secret_path, TaintSource};
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;
use termorcharness_store::journal::Event;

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
    ) -> Result<WorkerReply, Refusal> {
        let source = task.workers.clone().expect("checked by the turn");
        let read: Read = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("result: invalid input: {e}")))?;
        let workers = self.workers_of(&task.id)?;
        // A task id, or the id of the plan node the worker was started for.
        let plans = self.plans_of(&task.id)?;
        let record =
            super::named::named("result", &read.task, &workers, &plans).map_err(Refusal::Model)?;
        let mut events = self
            .journal
            .task_events(&record.task)
            .map_err(HarnessError::from)?;
        let accepted = if let Some((turn, evidence)) =
            self.accepted_worker_evidence(&task.id, &record.task)?
        {
            let end = events.iter().position(|event| {
                event.kind == "turn.finished"
                    && event.turn == Some(turn)
                    && event.payload["checkpoint"] == evidence["evidence"]["checkpoint"]
            }).ok_or_else(|| Refusal::Model(format!(
                "result: accepted evidence for worker {} is missing from its journal; reconcile the task before continuing",
                record.task
            )))?;
            events.truncate(end + 1);
            Some(evidence)
        } else {
            None
        };
        if accepted.is_none()
            && events.iter().any(|event| {
                event.kind == "task.created"
                    && event.payload["worker"]["coordinator"] == task.id
                    && !event.payload["worker"]["intentSeq"].is_null()
            })
        {
            return Err(Refusal::Model(format!(
                "result: worker {} has no accepted automatic-plan checkpoint yet; use wait or inspect the worker session before continuing",
                record.task
            )));
        }
        let worker_state = if accepted.is_some() {
            super::WorkerState::Idle
        } else {
            self.worker_state_now(&events, source.state(&record.task))
        };
        let status = worker_status(record, &events, &worker_state);
        let mut text = vec![format!(
            "Worker {} · {}: {}",
            record.task,
            record.title,
            serde_json::to_value(&status.step).unwrap_or_default()["state"]
                .as_str()
                .unwrap_or("?")
        )];
        if let Some(evidence) = accepted {
            text.push(format!("--- accepted plan evidence ---\n{evidence}"));
        }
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
        text.extend(self.worker_remarks(&events));
        // What the worker may have seen reaches this model with its report.
        let tainted = events.iter().any(|e| {
            e.kind == "task.tainted"
                || (self.review_loop_enabled()
                    && e.kind == "review.remark"
                    && e.payload["tainted"] == true)
        });
        let mut sources = match tainted {
            true => vec![TaintSource::Worker {
                task: record.task.clone(),
            }],
            false => Vec::new(),
        };
        // Masked here, with the worker's own values found from the task the name
        // resolved to (DEV-ESC-115): a plan node's id names no task of its own.
        let text = text.join("\n\n");
        let values = self
            .worker_values(&record.task, &events)
            .map_err(|e| {
                Refusal::Model(format!(
                    "result: the secret files of the worker {} cannot be read to mask them, so nothing \
of it is shown: {e}",
                    record.task
                ))
            })?;
        // With the coordinator's and the redaction, in one pass over the text as it
        // is: the mask of one registry must not cut a value of the other, nor a token
        // the redaction would find (`run_worker_tool` then finds nothing left).
        let coordinator = task.secrets.values();
        let mut registries: Vec<&SecretValues> = values.iter().map(|v| v.as_ref()).collect();
        registries.push(&coordinator);
        let sanitized = crate::secret_values::sanitize_all(&registries, &text);
        let text = sanitized.text;
        for hit in sanitized.hits {
            sources.push(TaintSource::masked("worker", None, &hit));
        }
        if sanitized.redacted {
            sources.push(TaintSource::redacted("worker", None));
        }
        let (mail_sources, read) = self.read_finished_mail(&task.id, &record.task, status.turn)?;
        sources.extend(mail_sources);
        Ok(WorkerReply {
            text,
            sources,
            read,
            ..WorkerReply::default()
        })
    }

    /// The values to mask in what `result` shows of `worker`: its own while its task is
    /// open here, else those of its folder's secret files, read strictly; and always those
    /// of the secret files its diff carries, at its base and at its last commit, which its
    /// folder may no longer hold (deleted, or changed since).
    fn worker_values(
        &self,
        worker: &str,
        events: &[Event],
    ) -> Result<Vec<Arc<SecretValues>>, String> {
        let mut all = Vec::new();
        let mut found = Vec::new();
        if let Some((repo, base, last)) = range(events) {
            found.extend(committed(Path::new(repo), base, last)?);
        }
        match self.secret_values(worker) {
            Some(values) => all.push(values),
            None => {
                let created = events.iter().find(|e| e.kind == "task.created");
                if let Some(folder) = created.and_then(|e| e.payload["worktree"].as_str()) {
                    let root = Path::new(folder);
                    if !root.is_dir() {
                        return Err(format!("its folder {folder} is gone"));
                    }
                    found.extend(values_strict(root)?);
                }
            }
        }
        if found.iter().any(|(_, values)| !values.is_empty()) {
            all.push(Arc::new(SecretValues::new(&found)));
        }
        Ok(all)
    }
}

/// The repository, base and last commit of a worker's changes, when it has any.
fn range(events: &[Event]) -> Option<(&str, String, &str)> {
    let created = events.iter().find(|e| e.kind == "task.created")?;
    // `task.created.base`, unless a rebase moved it since.
    let base = crate::harness::rebase::task_base(events)?;
    let repo = created.payload["repo"].as_str()?;
    let last = events
        .iter()
        .rev()
        .filter(|e| e.kind == "checkpoint.created" || e.kind == "task.rebased")
        .find_map(|e| e.payload["commit"].as_str())?;
    (last != base).then_some((repo, base, last))
}

/// The values of the secret files changed from `base` to `last`, as each side holds
/// them; a side that cannot be read is an error.
fn committed(repo: &Path, base: String, last: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let read = |args: &[&str]| {
        termorcharness_git::read_history(repo, None, args).map_err(|e| e.to_string())
    };
    let changed = read(&[
        "diff",
        "--name-status",
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
        &base,
        last,
    ])?;
    let mut found = Vec::new();
    for line in changed.lines() {
        let Some((kind, path)) = line.split_once('\t') else {
            continue;
        };
        if !is_secret_path(path) {
            continue;
        }
        let sides: &[&str] = match kind {
            "A" => &[last],
            "D" => &[base.as_str()],
            _ => &[base.as_str(), last],
        };
        for commit in sides {
            let text = read(&["show", "--no-textconv", &format!("{commit}:{path}")])?;
            found.push((path.to_owned(), values_of(path, &text)));
        }
    }
    Ok(found)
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
    // `task.created.base`, unless a rebase moved it since.
    let base = crate::harness::rebase::task_base(events);
    let (Some(repo), Some(base)) = (created.payload["repo"].as_str(), base.as_deref()) else {
        return "unknown: the worker has no repository".into();
    };
    let last = events
        .iter()
        .rev()
        .filter(|e| e.kind == "checkpoint.created" || e.kind == "task.rebased")
        .find_map(|e| e.payload["commit"].as_str());
    let Some(last) = last.filter(|commit| *commit != base) else {
        return format!("no change from its base {base} yet");
    };
    let read = |args: &[&str]| termorcharness_git::read_history(Path::new(repo), None, args);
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
