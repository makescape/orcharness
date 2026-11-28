//! `run_code`: one cell in the task kernel, its output journaled line by
//! line, and the redacted result handed back to the engine with the images
//! the cell showed.
use super::host::TurnHandler;
use super::images::{images_dir, CellImages};
use super::secrets::Look;
use super::{Harness, HarnessError, Task};
use crate::image::ToolImage;
use crate::secret_values::{Hit, SecretValues};
use crate::taint::TaintSource;
use codeharness_kernel::ExecOutcome;
use serde_json::{json, Value};

/// Observed changes take precedence over uncertain snapshots in the same phase.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum WorktreeChanges {
    #[default]
    Unchanged,
    Unknown,
    Changed,
}

impl WorktreeChanges {
    fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        if paths.into_iter().any(|path| {
            !path.split('/').any(|part| {
                matches!(
                    part,
                    "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" | ".cache"
                )
            })
        }) {
            Self::Changed
        } else {
            Self::Unchanged
        }
    }

    pub(super) fn since(task: &Task, before: Option<&str>) -> Self {
        let Some(before) = before else {
            return Self::Unknown;
        };
        match snapshot_worktree(task) {
            Ok(after) if before == after => Self::Unchanged,
            Ok(after) => match task.worktree.diff(before, &after) {
                Ok(changes) => Self::from_paths(changes.iter().map(|change| change.path.as_str())),
                Err(_) => Self::Unknown,
            },
            Err(_) => Self::Unknown,
        }
    }
}

impl Harness {
    pub(super) fn run_code(
        &self,
        task: &mut Task,
        tool_id: &str,
        code: &str,
        mut messages: Option<&mut super::messages::ExplicitMessages>,
        engine: Option<&dyn crate::engine::Engine>,
    ) -> Result<(Value, Vec<ToolImage>), HarnessError> {
        let turn = task.turn;
        let mut state_lost = false;
        let mut restarted = None;
        let variables = self.rlm_variables_enabled();
        let mut restored = 0;
        // A tainted session keeps nothing, from the moment it is marked.
        if !task.taint.sources().is_empty() {
            task.rlm.variables.discard();
        }
        // Only for a kernel that starts now: the variables kept in memory, checked against
        // the secrets known now, before its first cell.
        let restore = || match variables {
            true => task.rlm.variables.restore(&task.secrets.values()),
            false => Default::default(),
        };
        if let Some(start) = task.kernel.ensure_started_with(restore)? {
            state_lost = start.state_lost;
            restarted = start.notice.clone();
            restored = start.restored;
            self.record(
                &task.id,
                Some(turn),
                "kernel.started",
                serde_json::to_value(&start).unwrap_or(Value::Null),
            )?;
        }
        self.record(
            &task.id,
            Some(turn),
            "kernel.exec",
            json!({ "toolId": tool_id, "code": code }),
        )?;
        // Before it runs: a host call of this very cell may already be an exit.
        let named: Vec<TaintSource> = crate::taint::named_secret_files(code)
            .into_iter()
            .map(|path| TaintSource::File { path })
            .collect();
        for source in &named {
            self.taint(&task.id, turn, &mut task.taint, source.clone(), tool_id)?;
        }
        if task.last_tree.is_none() {
            task.last_tree = snapshot_worktree(task).ok();
        }
        // The kernel may have rewritten a secret file since the last cell.
        self.refresh_secrets(task, Look::Known)?;
        self.collect_rlm_jobs(task)?;
        let jobs_before = task.rlm.jobs.launch_sequence();
        let job_config = self.jobs_enabled().then(|| task.kernel.config.clone());
        let query = if self.rlm_enabled() {
            super::agents::QueryLaunches::new(task)
                .zip(task.agents.as_deref())
                .map(|(launches, source)| super::agents::QueryCell {
                    source,
                    kernel: task.kernel.config.clone(),
                    scratch: &task.scratch,
                    search: task.search.as_ref(),
                    control: task.turn_control.clone(),
                    stop: &task.agents_stop,
                    launches,
                    system: task.system.as_ref(),
                })
        } else {
            None
        };
        let mut handler = TurnHandler {
            harness: self,
            task_id: task.id.clone(),
            turn,
            mode: task.mode,
            tool_id: tool_id.into(),
            worktree: task.worktree.path.clone(),
            output: String::new(),
            failure: None,
            search: task.search.as_ref(),
            mcp: task.mcp.as_mut(),
            skills: &task.skills,
            taint: &mut task.taint,
            images_dir: images_dir(&task.scratch),
            image_budget: &mut task.image_budget,
            images: Vec::new(),
            cell_images: CellImages::new(named),
            secrets: task.secrets.cell(task.worktree.path.clone()),
            stream: Default::default(),
            rlm: &mut task.rlm,
            scratch: &task.scratch,
            job_config,
            query,
            engine,
            spend: &mut task.spend,
            coordinator: task.coordinator.as_deref(),
            turn_control: &task.turn_control,
            messages: messages.as_deref_mut(),
            cell_final: None,
            withheld: false,
            tails: Default::default(),
            variables: None,
        };
        let outcome = task.kernel.exec(code, &mut handler)?;
        handler.flush();
        let withheld = handler.withheld;
        let (failure, output, images) = (handler.failure, handler.output, handler.images);
        let mut cell_images = handler.cell_images;
        let cell_final = handler.cell_final;
        let reported = handler.variables.take();
        let provided = handler.secrets.take_provided();
        let (touched, seen) = handler.secrets.into_parts();
        // A credential the broker sent stays masked for the rest of the task.
        for (source, values) in provided {
            let values: Vec<crate::engine_env::SecretValue> = values
                .into_iter()
                .filter(|v| v.chars().count() >= crate::secret_values::forms::MIN_FORM_CHARS)
                .map(crate::engine_env::SecretValue::new)
                .collect();
            self.add_known_secrets(task, &source, &values)?;
        }
        if let Some(error) = failure {
            return Err(error);
        }
        self.record(
            &task.id,
            Some(turn),
            "kernel.result",
            json!({ "toolId": tool_id, "outcome": outcome }),
        )?;
        let mut changed = self.record_files(task, turn, tool_id)?;
        // Commands that ended before or during this cell: told with its result.
        self.collect_rlm_jobs(task)?;
        let jobs_note = self.rlm_job_notices(&task.id, turn)?;
        // A secret file this cell wrote: its values are masked from what follows.
        // `kernel.files` does not list an ignored `.env`; the watch saw it.
        changed.extend(touched);
        self.refresh_secrets(task, Look::Changed(&changed))?;
        // The whole output, and the value of the last line, which no chunk carried,
        // with the values read during the cell too: the file may be gone since.
        let values = task.secrets.values_with(&seen);
        let (mut output, held) = engine_output(&outcome, &output, state_lost, restored, &values);
        if let Some(kept) = outcome.kept_output {
            let withheld = withheld || held.redacted || !held.masked.is_empty();
            output["keptOutput"] = settle_kept_output(&mut task.kernel, kept, withheld);
        }
        // Stopped for a cap between two cells: the model learns why its state is gone.
        if let Some(notice) = restarted {
            output["kernelRestarted"] = json!(notice);
        }
        for source in held.sources("cell") {
            cell_images.met(&source);
            self.taint(&task.id, turn, &mut task.taint, source, tool_id)?;
        }
        // A secret found in the whole output only: the cell's images came from it too.
        if let Some(source) = cell_images.due() {
            cell_images.added(&source);
            self.taint(&task.id, turn, &mut task.taint, source, tool_id)?;
        }
        let wait_note = (task.rlm.jobs.launch_sequence() != jobs_before && !task.rlm.job_wait_noticed)
            .then_some("[codeharness] Utilisez `job.wait()` pour attendre la fin d’une commande, ou `job.wait(timeout=5)` pour limiter l’attente. Le champ `status` indique si elle tourne encore (`running`).");
        task.rlm.job_wait_noticed |= wait_note.is_some();
        for note in cell_images
            .note()
            .into_iter()
            .chain(jobs_note)
            .chain(wait_note.map(str::to_owned))
        {
            let stdout = output["stdout"].as_str().unwrap_or_default();
            let separator = if stdout.is_empty() || stdout.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            output["stdout"] = json!(format!("{stdout}{separator}{note}"));
        }
        if variables {
            use codeharness_kernel::Outcome;
            match outcome.status {
                // After the taint of this very cell: a session it tainted keeps nothing.
                _ if !task.taint.sources().is_empty() => task.rlm.variables.discard(),
                // A cell Python ended, failed or not: its namespace is what the next sees.
                Outcome::Ok | Outcome::Error => task.rlm.variables.received(reported, &values),
                // What an interrupted cell left half done is not kept.
                Outcome::Interrupted | Outcome::TimedOut => task.rlm.variables.discard(),
                // A crash or a cap: the kernel restarts with what the last cell left.
                Outcome::Crashed | Outcome::MemoryLimit | Outcome::CpuLimit => {}
            }
        }
        if outcome.status == codeharness_kernel::Outcome::Ok {
            if let (Some(messages), Some(text)) = (messages, cell_final) {
                messages.final_message = Some(super::messages::masked_message(&text, &values));
            }
        }
        Ok((output, images))
    }

    /// Every file the cell changed in the worktree, whatever wrote it (`open()`,
    /// a subprocess, `codeharness.write_file`): the trace does not depend on the code
    /// going through the host. Nothing changed: no event. A failed snapshot is
    /// journaled as such rather than passed over, and the next cell compares
    /// against the last known tree. Returns the paths that changed.
    fn record_files(
        &self,
        task: &mut Task,
        turn: u32,
        tool_id: &str,
    ) -> Result<Vec<String>, HarnessError> {
        let mut paths = Vec::new();
        let started = std::time::Instant::now();
        let snapshot = snapshot_worktree(task);
        let ms = started.elapsed().as_millis() as u64;
        let payload = match (&task.last_tree, snapshot) {
            (_, Err(e)) => json!({ "toolId": tool_id, "error": e.to_string(), "ms": ms }),
            (None, Ok(tree)) => {
                task.last_tree = Some(tree);
                json!({ "toolId": tool_id, "error": "no tree before the cell", "ms": ms })
            }
            (Some(before), Ok(tree)) if *before == tree => return Ok(paths),
            (Some(before), Ok(tree)) => {
                let changes = task.worktree.diff(before, &tree);
                task.last_tree = Some(tree);
                match changes {
                    Ok(changes) => {
                        paths.extend(changes.iter().map(|change| change.path.clone()));
                        json!({ "toolId": tool_id, "changes": changes, "ms": ms })
                    }
                    Err(e) => json!({ "toolId": tool_id, "error": e.to_string(), "ms": ms }),
                }
            }
        };
        if let Some(changes) = task.cell_changes.as_mut() {
            let observed = if payload.get("error").is_some() {
                WorktreeChanges::Unknown
            } else {
                WorktreeChanges::from_paths(paths.iter().map(String::as_str))
            };
            *changes = (*changes).max(observed);
        }
        self.record(&task.id, Some(turn), "kernel.files", payload)?;
        Ok(paths)
    }
}

/// What the model is told of the output the kernel kept, composed here: the kernel's
/// report holds only numbers and a closed status. A file whose output the masking
/// or the redaction changed is deleted, never kept: its value would read in clear
/// from the file once the value changed and the masking no longer knew it.
fn settle_kept_output(
    kernel: &mut codeharness_kernel::KernelSupervisor,
    kept: codeharness_kernel::KeptOutput,
    withheld: bool,
) -> Value {
    use codeharness_kernel::KeptStatus;
    let status = match (kept.status, kept.number) {
        (KeptStatus::Pending, Some(number)) => {
            let sent = kernel.settle_kept_output(number, !withheld);
            match (withheld, sent) {
                (true, _) => "withheld",
                (false, true) => {
                    let path = kernel.kept_output_path(number);
                    return json!({
                        "status": "kept",
                        "path": path.to_string_lossy(),
                        "bytes": kept.bytes,
                        "removed": kept.removed,
                    });
                }
                (false, false) => "failed",
            }
        }
        (KeptStatus::Pending, None) | (KeptStatus::Failed, _) => "failed",
        (KeptStatus::Unsafe, _) => "unsafe",
        (KeptStatus::Unsupported, _) => "unsupported",
    };
    json!({ "status": status, "bytes": kept.bytes, "removed": kept.removed })
}

/// Private index of the cell snapshots: in the scratch directory, outside the
/// kernel's HOME, so code in the kernel cannot rewrite what it is compared to.
pub(super) fn snapshot_worktree(task: &Task) -> Result<String, codeharness_git::GitError> {
    task.worktree.snapshot(&task.scratch.join("cells.index"))
}

/// What a cell's output held before it reached the engine: a secret of a known
/// format, values of the task's secret files. Either taints its task.
pub(super) struct Held {
    redacted: bool,
    masked: Vec<Hit>,
}

impl Held {
    /// The sources of contamination, found `at` (`cell`, `agent`).
    pub(super) fn sources(&self, at: &str) -> Vec<TaintSource> {
        let redacted = self.redacted.then(|| TaintSource::redacted(at, None));
        let masked = self
            .masked
            .iter()
            .map(|hit| TaintSource::masked(at, None, hit));
        redacted.into_iter().chain(masked).collect()
    }
}

/// What the engine receives for a `run_code` call. It leaves the machine (model
/// provider), so it is redacted like the journal and the values of the task's
/// secret files are masked, in every form ([`crate::secret_values`]): a secret
/// read from a repo file never reaches the provider verbatim, nor encoded.
pub(super) fn engine_output(
    outcome: &ExecOutcome,
    output: &str,
    state_lost: bool,
    restored: usize,
    values: &SecretValues,
) -> (Value, Held) {
    let mut value = serde_json::to_value(outcome).unwrap_or(Value::Null);
    value["stdout"] = json!(output);
    value["stateLost"] = json!(state_lost);
    // Before the masking below, like the rest of what the model reads.
    if restored > 0 {
        value["variablesRestored"] = json!(super::rlm::restored_note(restored));
    }
    let redacted = crate::taint::value_holds_secret(&value);
    let masked = values.mask_value(&mut value);
    if redacted {
        codeharness_store::redact::redact_value(&mut value);
    }
    (value, Held { redacted, masked })
}
