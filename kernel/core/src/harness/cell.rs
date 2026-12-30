//! `run_code`: one cell in the task kernel, its output journaled line by
//! line, and the redacted result handed back to the engine with the images
//! the cell showed.
use super::host::TurnHandler;
use super::images::{images_dir, CellImages};
use super::outputs::{Capture, OutputStore};
use super::secrets::Look;
use super::{Harness, HarnessError, Task};
use crate::image::ToolImage;
use crate::secret_values::{Hit, SecretValues};
use crate::taint::TaintSource;
use orcharness_kernel_python::ExecOutcome;
use serde_json::{json, Value};

pub(super) enum CellCode<'a> {
    Inline(&'a str),
    Requested { code: &'a str, seq: i64 },
}

impl Harness {
    pub(super) fn run_code(
        &self,
        task: &mut Task,
        tool_id: &str,
        code: &str,
        messages: Option<&mut super::messages::ExplicitMessages>,
        engine: Option<&dyn crate::engine::Engine>,
    ) -> Result<(Value, Vec<ToolImage>), HarnessError> {
        self.run_code_for_turn(
            task,
            None,
            tool_id,
            CellCode::Inline(code),
            messages,
            engine,
        )
    }

    pub(super) fn run_code_for_turn(
        &self,
        task: &mut Task,
        user_turn: Option<u32>,
        tool_id: &str,
        code: CellCode<'_>,
        mut messages: Option<&mut super::messages::ExplicitMessages>,
        engine: Option<&dyn crate::engine::Engine>,
    ) -> Result<(Value, Vec<ToolImage>), HarnessError> {
        let turn = user_turn.unwrap_or(task.turn);
        let _reading = self.reading_worktree(task)?;
        let mut state_lost = false;
        let mut restored = None;
        let mut restarted = self.prepare_secrets(task)?;
        task.kernel.config.retained_outputs = task
            .outputs
            .as_ref()
            .and_then(OutputStore::accessible_path)
            .map(ToOwned::to_owned);
        if let Some(start) = task.kernel.ensure_started()? {
            state_lost = start.state_lost || restarted.is_some();
            restarted = start.notice.clone().or(restarted);
            restored = start
                .state
                .as_ref()
                .map(orcharness_kernel_python::Restored::note);
            self.record(
                &task.id,
                Some(turn),
                "kernel.started",
                serde_json::to_value(&start).unwrap_or(Value::Null),
            )?;
        }
        let (code, payload) = match code {
            CellCode::Inline(code) => (code, json!({"toolId": tool_id, "code": code})),
            CellCode::Requested { code, seq } => {
                (code, json!({"toolId": tool_id, "requestSeq": seq}))
            }
        };
        self.record(&task.id, Some(turn), "kernel.exec", payload)?;
        // Before it runs: a host call of this very cell may already be an exit.
        let names = self.cell_names(code);
        let named: Vec<TaintSource> = names
            .iter()
            .map(|path| TaintSource::File { path: path.clone() })
            .filter(|source| task.contaminated_by(source))
            .collect();
        for source in &named {
            self.taint(&task.id, turn, &mut task.taint, source.clone(), tool_id)?;
        }
        if task.last_tree.is_none() {
            task.last_tree = snapshot_worktree(task).ok();
        }
        self.collect_rlm_jobs(task)?;
        let jobs_before = task.rlm.jobs.launch_sequence();
        let mut job_config =
            (task.reader.is_none() && self.jobs_enabled()).then(|| task.kernel.config.clone());
        let host_command = task.host_command_available(task.mode) && engine.is_some();
        // Judged by the engine's own classifier, which read `docker` in it (D3').
        // ... in a session someone answers: its classifier may ask them (D3'). Whatever the
        // cell's text (a helper of an earlier cell may run `docker`): the classifier judged
        // the call in its context, and the program is the resolved Docker (`host_command`).
        let judged = engine.is_some_and(|engine| engine.judges_cells())
            && task.attended
            && user_turn.is_none();
        // Its connections too, and those of the commands it starts.
        if let Some(proxy) = &task.proxy {
            let door = proxy.judged(judged);
            let network = job_config.as_mut().and_then(|job| job.network.as_mut());
            if let Some(network) = network {
                *network = network.through(door);
            }
        }
        let view = task.secret_view();
        let mut handler = TurnHandler {
            view,
            naming: user_turn.is_none(),
            host_command,
            offline: task.offline,
            judged,
            extra_directories: task.kernel.config.extra_directories.clone(),
            write_denied: task.kernel.config.write_denied.clone(),
            harness: self,
            task_id: task.id.clone(),
            turn,
            mode: task.mode,
            tool_id: tool_id.into(),
            worktree: task.kernel.config.worktree.clone(),
            placement: &task.worktree,
            copied_from: task.copied_from.as_deref(),
            held: &task.held,
            output: String::new(),
            journal_output_bytes: 0,
            output_truncated: false,
            failure: None,
            search: task.search.as_ref(),
            mcp: task.mcp.as_mut(),
            mcp_rules: &task.mcp_rules,
            mcp_declared: &task.mcp_declared,
            skills: &task.skills,
            taint: &mut task.taint,
            images_dir: images_dir(&task.scratch),
            image_budget: &mut task.image_budget,
            images: Vec::new(),
            cell_images: CellImages::new(named),
            created: &task.created,
            // What the user runs in the task's kernel makes the user's files.
            secrets: task.secrets.cell(
                task.kernel.config.worktree.clone(),
                if user_turn.is_some() {
                    Vec::new()
                } else {
                    names
                },
            ),
            stream: Default::default(),
            rlm: &mut task.rlm,
            scratch: &task.scratch,
            job_config,
            engine,
            spend: &mut task.spend,
            turn_control: &task.turn_control,
            messages: messages.as_deref_mut(),
            cell_final: None,
            withheld: false,
            captured: self
                .config
                .flags
                .on(crate::flags::Flag::KernelKeepOutputs)
                .then(Capture::default),
        };
        let outcome = task.kernel.exec(code, &mut handler)?;
        handler.flush();
        let withheld = handler.withheld;
        // A value rotated during this cell can disappear from the refreshed registry.
        let capture_values = handler.secrets.values().clone();
        let captured = handler.captured;
        let (failure, output, images) = (handler.failure, handler.output, handler.images);
        let mut cell_images = handler.cell_images;
        let cell_final = handler.cell_final;
        let provided = handler.secrets.take_provided();
        let (touched, own, by_cell, seen) = handler.secrets.into_parts();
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
        let mut changed = self.record_files(task, turn, tool_id)?;
        // A secret file this cell wrote: its values are masked from what follows.
        // `kernel.files` does not list an ignored `.env`; the watch saw it.
        changed.extend(touched.iter().cloned());
        self.refresh_secrets(task, Look::Changed(&changed))?;
        task.secrets
            .keep_own(&touched, &own, &by_cell, user_turn.is_some());
        // The whole output, and the value of the last line, which no chunk carried,
        // with the values read during the cell too: the file may be gone since.
        let values = task.secrets.values_with(&seen);
        let (mut output, held) =
            engine_output(&outcome, &output, state_lost, &values, self.config.baseline);
        if host_command
            && ["stdout", "error", "value"]
                .iter()
                .any(|field| match &output[field] {
                    Value::String(text) => super::host_command::socket_refusal(text),
                    Value::Null => false,
                    other => super::host_command::socket_refusal(&other.to_string()),
                })
        {
            output["hostCommand"] = json!(super::host_command::HINT);
        }
        let mut result = json!({ "toolId": tool_id, "outcome": outcome });
        if user_turn.is_some() {
            result["userShell"] = json!(true);
        }
        // The pieces journaled as it ran may tell what the engine was not shown.
        if held.redacted || !held.masked.is_empty() {
            result["outputMasked"] = json!(true);
        }
        if let Some(kept) = captured.and_then(|captured| {
            captured.finish(
                task.outputs.as_ref(),
                outcome.status,
                withheld || held.redacted || !held.masked.is_empty(),
                &[&capture_values, &values],
                !super::task::kernel_confined(task.mode),
            )
        }) {
            result["outcome"]["keptOutput"] = kept.clone();
            output["keptOutput"] = kept;
        }
        self.record(&task.id, Some(turn), "kernel.result", result)?;
        // Commands that ended before or during this cell: told with its result.
        self.collect_rlm_jobs(task)?;
        let jobs_note = self.rlm_job_notices(&task.id, turn)?;
        // Stopped for a cap between two cells: the model learns why its state is gone.
        if let Some(notice) = restarted {
            output["kernelRestarted"] = json!(notice);
        }
        // What came back of the variables saved before the harness restarted.
        if let Some(note) = restored {
            output["variablesRestored"] = json!(note);
        }
        for source in held.sources("cell") {
            if !task.contaminated_by(&source) {
                continue;
            }
            cell_images.met(&source);
            self.taint(&task.id, turn, &mut task.taint, source, tool_id)?;
        }
        // A secret found in the whole output only: the cell's images came from it too.
        if let Some(source) = cell_images.due() {
            cell_images.added(&source);
            self.taint(&task.id, turn, &mut task.taint, source, tool_id)?;
        }
        let wait_note = (task.rlm.jobs.launch_sequence() != jobs_before && !task.rlm.job_wait_noticed)
            .then_some("[orcharness] Use `job.wait()` to wait for a command to end, or `job.wait(timeout=5)` to wait less. Its `status` field says whether it is still running (`running`).");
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
        if outcome.status == orcharness_kernel_python::Outcome::Ok {
            if let (Some(messages), Some(text)) = (messages, cell_final) {
                messages.final_message = Some(super::messages::masked_message(&text, &values));
            }
        }
        Ok((output, images))
    }

    /// Every file the cell changed in the worktree, whatever wrote it (`open()`,
    /// a subprocess, `orcharness.write_file`): the trace does not depend on the code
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
        self.record(&task.id, Some(turn), "kernel.files", payload)?;
        Ok(paths)
    }
}

/// Private index of the cell snapshots: in the scratch directory, outside the
/// kernel's HOME, so code in the kernel cannot rewrite what it is compared to.
pub(super) fn snapshot_worktree(task: &Task) -> Result<String, orcharness_kernel_git::GitError> {
    task.worktree.snapshot(&task.scratch.join("cells.index"))
}

/// What a cell's output held before it reached the engine: a secret of a known
/// format ([`crate::taint::tells_secret`]), values of the task's secret files. Either
/// taints its task, but for the files the task made itself.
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
impl Harness {
    /// Before a cell or a delegation decides anything from the task's secret files: read
    /// again (the kernel or the user may have rewritten one since), a changed one the user's
    /// again, and what the task no longer owns protected again, its commands that could
    /// write it stopped as at a change of mode. What the model is told of the restart.
    pub(super) fn prepare_secrets(&self, task: &mut Task) -> Result<Option<String>, HarnessError> {
        self.refresh_secrets(task, Look::Known)?;
        task.secrets.settle_own();
        let (reclaimed, restarted) = task.reclaim_created();
        if reclaimed {
            self.stop_rlm_jobs(task)?;
        }
        Ok(restarted)
    }

    /// The secret files the code of a cell names, as the task's cells, its sub-agents' and
    /// its reviewers' count them before they run: every name in a benchmark run
    /// (`HarnessConfig::baseline`), none otherwise. There the kernel reports what it opens
    /// and spawns while it runs ([`orcharness_kernel_python::ExecHandler::on_audit`]).
    pub(super) fn cell_names(&self, code: &str) -> Vec<String> {
        match self.config.baseline {
            true => crate::taint::named_secret_files(code),
            false => Vec::new(),
        }
    }
}

pub(super) fn engine_output(
    outcome: &ExecOutcome,
    output: &str,
    state_lost: bool,
    values: &SecretValues,
    baseline: bool,
) -> (Value, Held) {
    let mut value = serde_json::to_value(outcome).unwrap_or(Value::Null);
    // Why a stuck kernel was killed is for the journal (`kernel.result`), not the model.
    if let Some(fields) = value.as_object_mut() {
        fields.remove("killed");
    }
    value["stdout"] = json!(output);
    value["stateLost"] = json!(state_lost);
    let redacted = crate::taint::value_tells(&value, baseline);
    let cleaned = values.sanitize_value(&mut value);
    (
        value,
        Held {
            redacted,
            masked: cleaned.hits,
        },
    )
}

#[cfg(test)]
mod tests {
    use crate::engine::ScriptedEngine;
    use crate::harness::resume::tests::repo;
    use crate::harness::{EventSink, Harness, HarnessConfig, HarnessError, TurnControl};
    use crate::permissions::{Decision, StaticApprover};
    use orcharness_kernel_python::Interrupter;
    use orcharness_kernel_store::journal::Event;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct StopAtExec {
        stop: Mutex<Option<(TurnControl, Interrupter)>>,
        requested: Mutex<Option<Instant>>,
    }

    impl EventSink for StopAtExec {
        fn publish(&self, event: &Event) {
            if event.kind != "kernel.exec" {
                return;
            }
            if let Some((control, interrupter)) = self.stop.lock().unwrap().take() {
                // The window sees the running cell before Python has received its frame.
                *self.requested.lock().unwrap() = Some(Instant::now());
                assert!(control.stop_admitted("stopped by the user"));
                control.interrupt();
                assert!(!interrupter.interrupt());
            }
        }
    }

    #[test]
    fn stopping_the_first_cell_during_preparation_skips_its_code_and_keeps_the_kernel() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(StopAtExec::default());
        let h = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            sink.clone(),
        )
        .unwrap();
        let mut task = h
            .create_task(&repo(dir.path()), "stop-before-exec", "HEAD")
            .unwrap();
        let control = task.turn_control();
        for step in 0..2 {
            let admitted = control.admit();
            *sink.stop.lock().unwrap() = Some((control.clone(), task.interrupter()));
            let mut engine =
                ScriptedEngine::from_cells(&["import time\nunwanted = True\ntime.sleep(4)"]);
            let result = h.run_turn(&mut task, "Wait", &mut engine);
            let delay = sink.requested.lock().unwrap().take().unwrap().elapsed();
            drop(admitted);
            assert!(
                matches!(result, Err(HarnessError::Stopped(_))),
                "{result:?}"
            );
            assert!(delay < Duration::from_secs(3), "Stop took {delay:?}");
            let events = h.journal().task_events(&task.id).unwrap();
            let last = |kind: &str| {
                &events
                    .iter()
                    .rev()
                    .find(|e| e.kind == kind)
                    .unwrap()
                    .payload
            };
            assert_eq!(last("kernel.result")["outcome"]["status"], "interrupted");
            assert_eq!(last("turn.failed")["reason"], "interrupted");

            let _admitted = control.admit();
            let mut next = ScriptedEngine::from_cells(&[if step == 0 {
                "assert 'unwanted' not in globals()\nkept = 42"
            } else {
                "assert 'unwanted' not in globals() and kept == 42"
            }]);
            h.run_turn(&mut task, "Continue", &mut next).unwrap();
            let events = h.journal().task_events(&task.id).unwrap();
            let result = events
                .iter()
                .rev()
                .find(|e| e.kind == "kernel.result")
                .unwrap();
            assert_eq!(result.payload["outcome"]["status"], "ok", "{result:?}");
            assert_eq!(
                events.iter().filter(|e| e.kind == "kernel.started").count(),
                1
            );
        }
        h.close_task(task).unwrap();
    }
}
