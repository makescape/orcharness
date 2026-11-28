//! Host calls of a running cell (`codeharness.write_file`, `codeharness.info`,
//! `codeharness.grep`, `codeharness.skill`, `codeharness.show`): journaled, authorized and executed by
//! the harness. Unchanged job status replies reuse the previously authorized and journaled result.
use super::authorize::journal_preview;
use super::fs::write_beneath;
use super::images::{show_params_summary, without_image_data, CellImages, ImageBudget};
use super::search::grep;
use super::secret_watch::CellSecrets;
use super::taint::Taint;
use super::{Harness, HarnessError, Skills};
use crate::image::ToolImage;
use crate::permissions::{Decision, PermissionMode, PermissionRequest, RequestKind};
use crate::secret_values::{SecretValues, StreamMasker};
use crate::taint::TaintSource;
use codeharness_kernel::ExecHandler;
use codeharness_protocol::Stream;
use codeharness_sandbox as sandbox;
use codeharness_search::WorktreeSearch;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const NO_MCP: &str = "this task has no MCP server (harness option --mcp)";

/// The engine cuts again for the model; this only bounds memory.
const ENGINE_OUTPUT_LIMIT: usize = 256 * 1024;

pub(super) struct TurnHandler<'a> {
    pub harness: &'a Harness,
    pub task_id: String,
    pub turn: u32,
    pub mode: PermissionMode,
    pub tool_id: String,
    pub worktree: PathBuf,
    /// stdout + stderr of the cell, masked, capped, returned to the engine.
    pub output: String,
    /// First journal failure; the turn aborts once the cell returns.
    pub failure: Option<HarnessError>,
    /// `None` when neither `search.grep` nor `search.index` is on.
    pub search: Option<&'a WorktreeSearch>,
    /// `None` when the task has no MCP server.
    pub mcp: Option<&'a mut codeharness_mcp::Hub>,
    /// What `codeharness.skill` may load: the skills the engine was given.
    pub skills: &'a Skills,
    /// The task's contamination, which this cell may add to.
    pub taint: &'a mut Taint,
    /// Where the images shown to the model are kept (`scratch/images`).
    pub images_dir: PathBuf,
    /// Images already attached in this turn.
    pub image_budget: &'a mut ImageBudget,
    /// Images of this cell, for the engine.
    pub images: Vec<ToolImage>,
    /// The secrets this cell met and the images it showed (DEV-ESC-88).
    pub cell_images: CellImages,
    /// The task's secret files while the cell runs, and their values, masked in
    /// the output as it comes (DEV-ESC-94).
    pub secrets: CellSecrets<'a>,
    /// The end of the output that may still be the start of a value.
    pub stream: StreamMasker,
    pub rlm: &'a mut super::rlm::Runtime,
    pub scratch: &'a std::path::Path,
    pub job_config: Option<codeharness_kernel::KernelConfig>,
    pub query: Option<super::agents::QueryCell<'a>>,
    pub engine: Option<&'a dyn crate::engine::Engine>,
    pub spend: &'a mut super::budget::Spend,
    pub coordinator: Option<&'a str>,
    pub turn_control: &'a super::TurnControl,
    pub messages: Option<&'a mut super::messages::ExplicitMessages>,
    pub cell_final: Option<String>,
    /// Something of this cell's output was redacted or masked: the copy the
    /// kernel kept of it is deleted, never kept (`kernel-python.md`).
    pub withheld: bool,
    /// The end of each stream, for a secret format cut between two chunks.
    pub tails: [String; 2],
    /// The variables of the cell's final result, unchecked (`rlm::variables` checks them).
    pub variables: Option<Value>,
}

/// Longer than any token format the redaction knows.
const TAIL_BYTES: usize = 1024;

/// The largest char boundary of `text` at or before `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0)
}

/// The smallest char boundary of `text` at or after `at`.
fn ceil_boundary(text: &str, at: usize) -> usize {
    (at..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len())
}

/// What a host method returns to the kernel, and what the journal keeps of
/// it when the full value is content (search results) rather than an effect.
pub(super) struct Reply {
    pub(super) value: Value,
    pub(super) journal: Option<Value>,
}

impl From<Value> for Reply {
    fn from(value: Value) -> Self {
        Self {
            value,
            journal: None,
        }
    }
}

impl TurnHandler<'_> {
    fn query_request(&self, params: &Value) -> Result<super::agents::QueryRequest, String> {
        let adapter = self
            .query
            .as_ref()
            .ok_or("RLM subcalls are unavailable in this session")?;
        if self.spend.budget().tokens.is_none() {
            return Err("configure a token budget before making RLM subcalls".into());
        }
        if self.rlm.query_unmeasured {
            return Err("an earlier RLM subcall has unknown usage".into());
        }
        if self.rlm.query_turn == self.turn && self.rlm.query_count >= 4 {
            return Err("four RLM subcalls have already been attempted in this turn".into());
        }
        if let Some(crossing) = self.spend.exceeded() {
            return Err(crossing.describe());
        }
        self.harness
            .pool_left(self.coordinator.unwrap_or(&self.task_id))
            .map_err(|e| e.to_string())?;
        if sensitive_state(params, self.secrets.values()) {
            return Err("the RLM subcall contains sensitive data".into());
        }
        if self.turn_control.interrupted() || self.turn_control.stopped().is_some() {
            return Err("the task was interrupted".into());
        }
        let query = super::agents::QueryRequest::parse(params)?;
        adapter.validate(&query)?;
        Ok(query)
    }

    fn execute_query(&mut self, params: &Value) -> Result<Reply, String> {
        let query = self.query_request(params)?;
        if self.rlm.query_turn != self.turn {
            self.rlm.query_turn = self.turn;
            self.rlm.query_count = 0;
        }
        self.rlm.query_count += 1;
        let id = format!("{}-rlm-{}", self.tool_id, self.rlm.query_count);
        let mut result = self
            .query
            .as_ref()
            .ok_or("RLM subcalls are unavailable")?
            .run(
                self.harness,
                (&self.task_id, self.turn, &id),
                query,
                self.secrets.values(),
            )
            .map_err(|error| {
                self.failure = Some(error);
                "could not record the RLM subcall".to_owned()
            })?;
        for source in result.sources {
            self.taint(source);
        }
        for (_, usage) in &mut result.usages {
            if usage.as_ref().is_some_and(Vec::is_empty) {
                *usage = None;
            }
        }
        let measured = result.usages.iter().all(|(_, report)| report.is_some());
        self.rlm.query_unmeasured |= !measured;
        let ids = (&self.task_id[..], self.coordinator.unwrap_or(&self.task_id));
        match self
            .harness
            .count_agents(ids, self.spend, self.turn, &id, &result.usages)
        {
            Ok(Some(stop)) | Err(stop) => {
                // The result and usage must be committed before returning to the parent model.
                self.record(
                    "kernel.query_finished",
                    json!({"id": id, "status": result.value["status"], "measured": measured}),
                );
                self.failure.get_or_insert(stop);
                return Err("the RLM subcall exhausted or could not update the task budget".into());
            }
            Ok(None) => {}
        }
        if !self.record(
            "kernel.query_finished",
            json!({"id": id, "status": result.value["status"], "measured": measured}),
        ) {
            return Err("journal unavailable: query result not recorded".into());
        }
        if !result.restored_place {
            self.failure.get_or_insert(HarnessError::Stopped(
                "could not reacquire the parent engine place after RLM".into(),
            ));
            return Err("parent engine place unavailable".into());
        }
        Ok(Reply {
            value: result.value,
            journal: Some(json!({"id": id})),
        })
    }

    /// Restarts and disablings of stdio MCP servers (`mcp.restarted`, `mcp.disabled`).
    fn record_mcp_events(&mut self) {
        let events = self
            .mcp
            .as_deref_mut()
            .map(codeharness_mcp::Hub::take_events)
            .unwrap_or_default();
        for event in events {
            self.record(event.kind, event.payload);
        }
    }

    /// Looks at the secret files, then publishes the output that waited for it.
    /// A secret file changed since the last look: its values are masked in every
    /// event from now on, and the rest of the output waits for the end of the cell.
    fn look(&mut self) {
        if self.secrets.look() {
            self.use_values();
        }
        for (stream, text) in self.secrets.release() {
            self.publish(stream, &text);
        }
    }

    pub(super) fn use_values(&self) {
        let values = Arc::clone(self.secrets.values());
        self.harness.use_secret_values(&self.task_id, values);
    }

    /// A value of the task cut between two chunks waits for the next one:
    /// never published in part.
    fn publish(&mut self, stream: Stream, text: &str) {
        let index = usize::from(stream == Stream::Stderr);
        let (ready, hits) = self.stream.push(self.secrets.values(), index, text);
        self.published(stream, &ready, hits);
    }

    /// The output that waited at the end of the cell, masked and journaled:
    /// what was held back since a secret file changed, with the values of the
    /// files the cell wrote, read once its writes are over.
    pub(super) fn flush(&mut self) {
        let (changed, waiting) = self.secrets.finish();
        if changed {
            self.use_values();
        }
        for (stream, text) in waiting {
            self.publish(stream, &text);
        }
        for (stream, text, hits) in self.stream.finish(self.secrets.values()) {
            let stream = if stream == 0 {
                Stream::Stdout
            } else {
                Stream::Stderr
            };
            self.published(stream, &text, hits);
        }
    }

    /// Output masked by the values of the task: kept for the engine and journaled.
    fn published(&mut self, stream: Stream, text: &str, hits: Vec<crate::secret_values::Hit>) {
        self.withheld |= !hits.is_empty();
        for hit in &hits {
            self.taint(TaintSource::masked("cell", None, hit));
        }
        if text.is_empty() {
            return;
        }
        if self.output.len() < ENGINE_OUTPUT_LIMIT {
            self.output.push_str(text);
        }
        let tool_id = self.tool_id.clone();
        self.record(
            "kernel.output",
            json!({ "toolId": tool_id, "stream": stream, "text": text }),
        );
    }

    /// A journal failure is kept for the turn, like any other ([`Harness::taint`]).
    /// An image this cell showed is tied to what it meets ([`CellImages`]).
    pub(super) fn taint(&mut self, source: TaintSource) {
        self.cell_images.met(&source);
        let (harness, task_id, turn) = (self.harness, self.task_id.as_str(), self.turn);
        if let Err(error) = harness.taint(task_id, turn, self.taint, source, &self.tool_id) {
            self.failure.get_or_insert(error);
        }
        self.cell_image_due();
    }

    pub(super) fn record(&mut self, kind: &str, payload: Value) -> bool {
        if self.failure.is_some() {
            return false;
        }
        match self
            .harness
            .record(&self.task_id, Some(self.turn), kind, payload)
        {
            Ok(_) => true,
            Err(error) => {
                self.failure = Some(error);
                false
            }
        }
    }

    fn say(&mut self, params: &Value) -> Result<Reply, String> {
        let messages = self
            .messages
            .as_deref_mut()
            .ok_or("codeharness.say is unavailable in this cell")?;
        if self.turn_control.interrupted() || self.turn_control.stopped().is_some() {
            return Err("the turn was interrupted".into());
        }
        let text = params["text"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .ok_or("codeharness.say requires non-empty text")?;
        if text.len() > codeharness_store::transcript::MAX_TEXT {
            return Err(format!(
                "codeharness.say text exceeds {} bytes",
                codeharness_store::transcript::MAX_TEXT
            ));
        }
        let final_message = params["final"].as_bool().ok_or("final must be a boolean")?;
        if final_message {
            if self.cell_final.is_some() || messages.final_message.is_some() {
                return Err("a final message was already sent for this candidate".into());
            }
            self.cell_final = Some(super::messages::masked_message(text, self.secrets.values()));
        } else {
            let text = super::messages::masked_message(text, self.secrets.values());
            match self.harness.record(
                &self.task_id,
                Some(self.turn),
                "engine.message",
                json!({"text": text, "source": "codeharness.say", "final": false}),
            ) {
                Ok(event) => messages.progress.push(
                    event.payload["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                ),
                Err(error) => {
                    self.failure = Some(error);
                    return Err("journal unavailable: message not sent".into());
                }
            }
        }
        Ok(Value::Null.into())
    }

    fn execute(&mut self, method: &str, params: &Value) -> Result<Reply, String> {
        match method {
            "chat.say" => self.say(params),
            "env.info" => Ok(json!({
                "taskId": self.task_id, "turn": self.turn,
                "worktree": self.worktree, "sandbox": sandbox::backend(),
            })
            .into()),
            "rlm.job_start" => {
                if self.turn_control.interrupted() || self.turn_control.stopped().is_some() {
                    return Err("the task was interrupted".into());
                }
                let config = self
                    .job_config
                    .as_ref()
                    .ok_or("background jobs are unavailable")?;
                self.rlm
                    .jobs
                    .start(
                        self.harness,
                        config,
                        self.scratch,
                        (&self.task_id, self.turn),
                        self.turn_control,
                        params,
                    )
                    .map(Reply::from)
            }
            "rlm.job_status" | "rlm.job_wait" | "rlm.job_tail" | "rlm.job_cancel"
                if self.job_config.is_some() =>
            {
                let reply = self.rlm.jobs.operation(
                    self.harness,
                    &self.task_id,
                    method,
                    params,
                    self.secrets.values(),
                )?;
                for source in reply.sources {
                    self.taint(source);
                }
                Ok(Reply {
                    value: reply.value,
                    journal: Some(json!({"id": params["id"]})),
                })
            }
            "goal.get" | "goal.complete" | "goal.block" if self.harness.goal_enabled() => self
                .harness
                .goal_call(
                    &self.task_id,
                    self.turn,
                    self.mode.read_only(),
                    method,
                    params,
                )
                .map(Reply::from),
            "rlm.state_save" if self.harness.rlm_state_enabled() => {
                if !self.taint.sources().is_empty()
                    || sensitive_state(params, self.secrets.values())
                {
                    return Err("saving sensitive or tainted Python data is refused".into());
                }
                self.rlm.state.stage(params).map(Reply::from)
            }
            "rlm.state_load" if self.harness.rlm_state_enabled() => {
                let value = self.rlm.state.load_value(params)?;
                if sensitive_state(&value, self.secrets.values()) {
                    return Err("the saved value contains sensitive Python data".into());
                }
                Ok(Reply {
                    value,
                    journal: Some(json!({"name": params["name"]})),
                })
            }
            "rlm.llm_query" => self.execute_query(params),
            "fs.write" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or("missing `path` parameter")?;
                let text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or("missing `text` parameter")?;
                write_beneath(&self.worktree, path, text.as_bytes())
                    .map_err(|e| format!("writing {path}: {e}"))?;
                Ok(json!({ "path": path, "bytes": text.len() }).into())
            }
            "search.grep" => {
                let search = self
                    .search
                    .ok_or("codeharness.grep is off: it needs the flag search.grep")?;
                let (value, summary) = grep(search, params)?;
                Ok(Reply {
                    value,
                    journal: Some(summary),
                })
            }
            "skill.load" => load_skill(self.skills, params),
            "image.show" => self.show_image(params).map(Reply::from),
            "mcp.tools" => {
                let hub = self.mcp.as_deref_mut().ok_or(NO_MCP)?;
                let server = params.get("server").and_then(Value::as_str);
                let listing = hub.tools(server);
                self.record_mcp_events();
                Ok(listing?.into())
            }
            "mcp.call" => {
                let hub = self.mcp.as_deref_mut().ok_or(NO_MCP)?;
                let field = |name: &str| {
                    params
                        .get(name)
                        .and_then(Value::as_str)
                        .ok_or(format!("missing `{name}` parameter"))
                };
                let (server, tool) = (field("server")?, field("tool")?);
                let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                let named = crate::taint::secret_files_in_value(&arguments);
                let value = hub.call(server, tool, arguments);
                self.record_mcp_events();
                let mut value = value?;
                self.attach_mcp_images(server, tool, &mut value);
                self.taint_mcp_images(&named, &value);
                let mut journal = codeharness_mcp::journal_summary(&value);
                if let Some(images) = value.get("codeharnessImages") {
                    journal["codeharnessImages"] = images.clone();
                }
                Ok(Reply {
                    value,
                    journal: Some(journal),
                })
            }
            super::secret_broker::METHOD => {
                let (value, journal) = self.secret_call(params)?;
                Ok(Reply {
                    value,
                    journal: Some(journal),
                })
            }
            _ => Err(format!("unknown host method: {method}")),
        }
    }
}

/// What a host call handed to the kernel that taints its task: lines of a file
/// marked secret from `codeharness.grep`, a value the redaction would remove, or a
/// value of the task's secret files.
fn result_taint(method: &str, value: &Value, values: &SecretValues) -> Vec<TaintSource> {
    let mut sources: Vec<TaintSource> = Vec::new();
    if method == "search.grep" {
        let paths = value["matches"].as_array().into_iter().flatten();
        for path in paths.filter_map(|hit| hit["path"].as_str()) {
            if crate::taint::is_secret_path(path) {
                sources.push(TaintSource::File { path: path.into() });
            }
        }
    }
    // The base64 of an image is not text a secret could be read in.
    let text = if method == "mcp.call" {
        without_image_data(value)
    } else {
        value.clone()
    };
    if crate::taint::value_holds_secret(&text) {
        sources.push(TaintSource::redacted("host.result", Some(method)));
    }
    for hit in values.find_in_value(&text) {
        sources.push(TaintSource::masked("host.result", Some(method), &hit));
    }
    sources
}

/// `codeharness.skill(name)`, for a task's cell and a sub-agent's alike.
pub(super) fn load_skill(skills: &Skills, params: &Value) -> Result<Reply, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or("missing `name` parameter")?;
    let (value, summary) = skills.open(name)?;
    Ok(Reply {
        value,
        journal: Some(summary),
    })
}

impl ExecHandler for TurnHandler<'_> {
    fn cancelled(&self) -> bool {
        self.turn_control.stopped().is_some()
    }

    fn on_variables(&mut self, values: Value) {
        self.variables = Some(values);
    }

    fn on_output(&mut self, stream: Stream, text: &str) {
        // At once, for a host call later in this cell. A secret cut between two
        // chunks is found in the whole output, once the cell returns.
        let redacted = crate::taint::holds_secret(text);
        if redacted {
            self.taint(TaintSource::redacted("cell", None));
        }
        // Where two chunks meet: the end of the last one and the start of this one.
        let index = usize::from(stream == Stream::Stderr);
        let head = &text[..floor_boundary(text, TAIL_BYTES)];
        let junction = format!("{}{head}", self.tails[index]);
        self.withheld |= redacted || crate::taint::holds_secret(&junction);
        let joined = if text.len() >= TAIL_BYTES {
            text
        } else {
            &junction
        };
        let start = ceil_boundary(joined, joined.len().saturating_sub(TAIL_BYTES));
        self.tails[index] = joined[start..].to_owned();
        // The cell may have just written a secret file it prints: published
        // only after a look at the secret files that started after it came
        // (at once, or within a few milliseconds while output pours), and held
        // to the end of the cell once one changed.
        self.secrets.push(stream, text);
        if self.secrets.due() {
            self.look();
        }
    }

    fn wake_in(&self) -> Option<Duration> {
        // A stop may have arrived before the kernel installed its interrupt
        // handle. Poll it even when a silent cell produces no frames.
        Some(
            self.secrets
                .wake_in()
                .unwrap_or(Duration::from_millis(100))
                .min(Duration::from_millis(100)),
        )
    }

    fn on_wake(&mut self) {
        if self.secrets.wake_in().is_some_and(|wait| wait.is_zero()) {
            self.look();
        }
    }

    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.process_host_call(method, params, &|| false)
    }

    fn on_interruptible_host_call(
        &mut self,
        method: &str,
        params: &Value,
        interrupted: &dyn Fn() -> bool,
    ) -> Option<Result<Value, String>> {
        let reply = self.process_host_call(method, params, interrupted);
        ((!super::is_web_method(method) && method != "rlm.job_wait") || !interrupted())
            .then_some(reply)
    }
}

impl TurnHandler<'_> {
    fn process_host_call(
        &mut self,
        method: &str,
        params: &Value,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        // What the journal, the scan and the policy see of an image: never its bytes.
        let seen = match method {
            "image.show" => show_params_summary(params),
            _ => params.clone(),
        };
        // The output that came before the call is published before it. A secret
        // file the cell wrote is masked from the call and its card, and the
        // value `codeharness.write_file` writes is known before the call is journaled.
        self.look();
        if method == "rlm.job_status" && self.job_config.is_some() && self.failure.is_none() {
            if let Some(status) = self
                .rlm
                .jobs
                .reported_status(self.turn, params)
                .filter(|status| self.secrets.values().find_in_value(status).is_empty())
            {
                return Ok(status);
            }
        }
        if method == "fs.write" {
            let field = |name: &str| params.get(name).and_then(Value::as_str);
            if let (Some(path), Some(text)) = (field("path"), field("text")) {
                if crate::taint::is_secret_path(path) && self.secrets.written(path, text) {
                    self.use_values();
                }
            }
        }
        let journal_params = match method {
            "chat.say" => {
                json!({"final":seen["final"].as_bool(), "bytes":seen["text"].as_str().map(str::len)})
            }
            "rlm.state_save" | "rlm.state_load" => json!({"name": seen["name"]}),
            "rlm.llm_query" => json!({"agent": seen["agent"], "bytes": seen.to_string().len()}),
            _ => journal_preview(&seen),
        };
        if !self.record(
            "host.call",
            json!({ "method": method, "params": journal_params }),
        ) {
            return Err("journal unavailable: call refused".into());
        }
        // A secret in what is about to leave taints the task before the decision.
        if crate::taint::value_holds_secret(&seen) {
            self.taint(TaintSource::redacted("host.call", Some(method)));
        }
        for hit in self.secrets.values().find_in_value(&seen) {
            self.taint(TaintSource::masked("host.call", Some(method), &hit));
        }
        // A service call that cannot go is refused before its card. With the flag off
        // the policy refuses it as an unknown method, as before the broker existed.
        if method == super::secret_broker::METHOD
            && self
                .harness
                .config
                .flags
                .on(crate::flags::Flag::SecretsBroker)
        {
            if let Err(error) = self.secret_precheck(params) {
                let payload = json!({ "method": method, "ok": false, "error": error });
                if !self.record("host.result", payload) {
                    return Err("journal unavailable: result not recorded".into());
                }
                return Err(error);
            }
        }
        if method == "rlm.llm_query" {
            if let Err(error) = self.query_request(params) {
                self.record(
                    "host.result",
                    json!({"method": method, "ok": false, "error": error}),
                );
                return Err(error);
            }
        }
        if method == "chat.say" && self.messages.is_none() {
            let error = "codeharness.say is unavailable in this cell";
            self.record(
                "host.result",
                json!({"method": method, "ok": false, "error": error}),
            );
            return Err(error.into());
        }
        if (method.starts_with("rlm.job_") && self.job_config.is_none())
            || (method.starts_with("rlm.state_") && !self.harness.rlm_state_enabled())
        {
            let error = "this RLM capability is unavailable in the current session";
            self.record(
                "host.result",
                json!({"method": method, "ok": false, "error": error}),
            );
            return Err(error.into());
        }
        let request = PermissionRequest {
            kind: RequestKind::HostCall,
            name: method.into(),
            input: seen,
        };
        let authorized = if method == "rlm.llm_query" {
            let request = PermissionRequest {
                kind: RequestKind::Tool,
                name: "delegate".into(),
                input: json!({"rlm": true, "agents": [request.input]}),
            };
            self.harness.authorize_grouped(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                None,
                true,
                false,
            )
        } else if method == "rlm.job_start" {
            self.harness.authorize_grouped(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                None,
                false,
                false,
            )
        } else if super::is_web_method(method) && !self.harness.unknown_host_method(&request) {
            self.harness.authorize_grouped(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                Some(super::web::GRANT_KEY.into()),
                true,
                false,
            )
        } else {
            self.harness.authorize(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
            )
        };
        let decision = match authorized {
            Ok(decision) => decision,
            Err(error) => {
                self.failure = Some(error);
                return Err("journal unavailable: call refused".into());
            }
        };
        let mut answer_excerpt = None;
        let mut result = match decision {
            Decision::Deny { reason } => Err(reason),
            Decision::Allow if method == "rlm.job_wait" => {
                let control = self.turn_control;
                self.rlm
                    .jobs
                    .wait(params, &|| interrupted() || control.stopped().is_some())
                    .and_then(|()| self.execute(method, params))
            }
            Decision::Allow if super::is_web_method(method) => {
                self.execute_web(method, params, interrupted, &mut answer_excerpt)
            }
            Decision::Allow => self.execute(method, params),
        };
        if let Ok(reply) = &mut result {
            for source in result_taint(method, &reply.value, self.secrets.values()) {
                self.taint(source);
            }
        }
        if super::is_web_method(method) {
            match &mut result {
                Ok(reply) => {
                    codeharness_store::redact::redact_value(&mut reply.value);
                    self.secrets.values().mask_value(&mut reply.value);
                    reply.value["note"] = json!(super::web::UNTRUSTED);
                    // JSON escaping or masking can expand a body past the
                    // kernel's frame limit even when the HTTP bytes fit.
                    if serde_json::to_vec(&reply.value).is_ok_and(|bytes| {
                        bytes.len() > codeharness_protocol::MAX_FRAME_BYTES - 1024
                    }) {
                        result = Err("web response exceeds the kernel frame limit".into());
                    }
                }
                Err(error) => {
                    let value = json!(error);
                    for source in result_taint(method, &value, self.secrets.values()) {
                        self.taint(source);
                    }
                    *error = codeharness_store::redact::redact(error);
                    if let Some((masked, _)) = self.secrets.values().mask(error) {
                        *error = masked;
                    }
                    if error.len() > 2000 {
                        error.truncate(error.floor_char_boundary(2000));
                        error.push('…');
                    }
                }
            }
        }
        let payload = match &result {
            Ok(Reply {
                journal: Some(summary),
                ..
            }) => {
                json!({ "method": method, "ok": true, "summary": summary })
            }
            Ok(Reply { value, .. }) => json!({ "method": method, "ok": true, "result": value }),
            Err(error) => {
                let mut payload = json!({ "method": method, "ok": false, "error": error });
                if let Some(excerpt) = answer_excerpt {
                    payload["answerExcerpt"] = json!(excerpt);
                }
                payload
            }
        };
        // A budget stop from an auxiliary search is already queued for the
        // turn. Its HostCall still needs its terminal result in the journal.
        let recorded = if super::is_web_method(method) && self.failure.is_some() {
            self.harness
                .record(&self.task_id, Some(self.turn), "host.result", payload)
                .is_ok()
        } else {
            self.record("host.result", payload)
        };
        if !recorded {
            return Err("journal unavailable: result not recorded".into());
        }
        if method == "rlm.job_status" && result.is_ok() {
            self.rlm.jobs.mark_status_reported(self.turn, params);
        }
        result.map(|reply| reply.value)
    }
}

fn sensitive_state(value: &Value, secrets: &SecretValues) -> bool {
    // Include object keys as well as values in the check.
    let serialized = Value::String(value.to_string());
    crate::taint::value_holds_secret(&serialized)
        || !secrets.find_in_value(value).is_empty()
        || !secrets.find_in_value(&serialized).is_empty()
}
