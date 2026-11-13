//! Host calls of a running cell (`escape.write_file`, `escape.info`,
//! `escape.grep`, `escape.skill`, `escape.show`): each one journaled, authorized, executed by
//! the harness, and its result journaled (in summary when it is file content).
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
use escape_kernel::ExecHandler;
use escape_protocol::Stream;
use escape_sandbox as sandbox;
use escape_search::WorktreeSearch;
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
    pub mcp: Option<&'a mut escape_mcp::Hub>,
    /// What `escape.skill` may load: the skills the engine was given.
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
}

/// What a host method returns to the kernel, and what the journal keeps of
/// it when the full value is content (search results) rather than an effect.
pub(super) struct Reply {
    pub(super) value: Value,
    journal: Option<Value>,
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
    /// Restarts and disablings of stdio MCP servers (`mcp.restarted`, `mcp.disabled`).
    fn record_mcp_events(&mut self) {
        let events = self
            .mcp
            .as_deref_mut()
            .map(escape_mcp::Hub::take_events)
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

    fn execute(&mut self, method: &str, params: &Value) -> Result<Reply, String> {
        match method {
            "env.info" => Ok(json!({
                "taskId": self.task_id, "turn": self.turn,
                "worktree": self.worktree, "sandbox": sandbox::backend(),
            })
            .into()),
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
                    .ok_or("escape.grep is off: it needs the flag search.grep")?;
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
                let mut journal = escape_mcp::journal_summary(&value);
                if let Some(images) = value.get("escapeImages") {
                    journal["escapeImages"] = images.clone();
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
/// marked secret from `escape.grep`, a value the redaction would remove, or a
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
    let text = without_image_data(value);
    if crate::taint::value_holds_secret(&text) {
        sources.push(TaintSource::redacted("host.result", Some(method)));
    }
    for hit in values.find_in_value(&text) {
        sources.push(TaintSource::masked("host.result", Some(method), &hit));
    }
    sources
}

/// `escape.skill(name)`, for a task's cell and a sub-agent's alike.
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
    fn on_output(&mut self, stream: Stream, text: &str) {
        // At once, for a host call later in this cell. A secret cut between two
        // chunks is found in the whole output, once the cell returns.
        if crate::taint::holds_secret(text) {
            self.taint(TaintSource::redacted("cell", None));
        }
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
        self.secrets.wake_in()
    }

    fn on_wake(&mut self) {
        self.look();
    }

    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        // What the journal, the scan and the policy see of an image: never its bytes.
        let seen = match method {
            "image.show" => show_params_summary(params),
            _ => params.clone(),
        };
        // The output that came before the call is published before it. A secret
        // file the cell wrote is masked from the call and its card, and the
        // value `escape.write_file` writes is known before the call is journaled.
        self.look();
        if method == "fs.write" {
            let field = |name: &str| params.get(name).and_then(Value::as_str);
            if let (Some(path), Some(text)) = (field("path"), field("text")) {
                if crate::taint::is_secret_path(path) && self.secrets.written(path, text) {
                    self.use_values();
                }
            }
        }
        if !self.record(
            "host.call",
            json!({ "method": method, "params": journal_preview(&seen) }),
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
        let request = PermissionRequest {
            kind: RequestKind::HostCall,
            name: method.into(),
            input: seen,
        };
        let authorized = self.harness.authorize(
            &self.task_id,
            self.turn,
            self.mode,
            self.taint.sources(),
            request,
        );
        let decision = match authorized {
            Ok(decision) => decision,
            Err(error) => {
                self.failure = Some(error);
                return Err("journal unavailable: call refused".into());
            }
        };
        let result = match decision {
            Decision::Deny { reason } => Err(reason),
            Decision::Allow => self.execute(method, params),
        };
        if let Ok(reply) = &result {
            for source in result_taint(method, &reply.value, self.secrets.values()) {
                self.taint(source);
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
            Err(error) => json!({ "method": method, "ok": false, "error": error }),
        };
        if !self.record("host.result", payload) {
            return Err("journal unavailable: result not recorded".into());
        }
        result.map(|reply| reply.value)
    }
}
