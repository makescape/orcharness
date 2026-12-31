//! Host calls of a running cell (`orcharness.write_file`, `orcharness.info`,
//! `orcharness.grep`, `orcharness.skill`, `orcharness.show`): journaled, authorized and executed by
//! the harness. Unchanged job status replies reuse the previously authorized and journaled result.
use super::authorize::journal_preview;
use super::fs::write_beneath;
use super::images::{show_params_summary, without_image_data, CellImages, ImageBudget};
use super::outputs::Capture;
use super::search::grep;
use super::secret_watch::CellSecrets;
use super::taint::Taint;
use super::{Harness, HarnessError, Skills};
use crate::image::ToolImage;
use crate::permissions::{
    is_host_command, Decision, PermissionMode, PermissionRequest, RequestKind, DOCKER_COMMAND,
};
use crate::secret_values::{SecretValues, StreamMasker};
use crate::taint::TaintSource;
use orcharness_kernel_frames::Stream;
use orcharness_kernel_python::{ExecHandler, CELL_OUTPUT_LIMIT, HOST_OUTPUT_TRUNCATION};
use orcharness_kernel_sandbox as sandbox;
use orcharness_kernel_search::WorktreeSearch;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const NO_MCP: &str = "this task has no MCP server (harness option --mcp)";

/// The engine cuts again for the model; this only bounds memory.
const ENGINE_OUTPUT_LIMIT: usize = 256 * 1024;

/// A reported problem's `kind`: one word an operator or the bench groups by.
const REPORT_KIND_CHARS: usize = 32;
/// What `problem.reported` keeps of its `detail`: room for a path, the error line and why
/// it matters, as much as a goal claim keeps of its summary.
const REPORT_DETAIL_CHARS: usize = 2000;
/// `JournalEventView` replaces payloads over this many JSON characters.
const REPORT_PAYLOAD_CHARS: usize = 4 * 1024;

/// A cell can also call the host directly, without using the Python job handle.
fn check_job_tail(params: &Value, helpers: &[String]) -> Result<(), String> {
    match params.get("diagnostics") {
        None => Ok(()),
        Some(Value::Bool(true)) if helpers.iter().any(|name| name == "code_mode") => Ok(()),
        Some(Value::Bool(true)) => Err("job diagnostics require Code Mode".into()),
        Some(_) => Err("diagnostics must be true when supplied".into()),
    }
}

#[test]
fn code_mode_checks_direct_tail_requests_even_without_the_python_helper() {
    let ordinary = ["rlm_jobs".into()];
    let selected = ["rlm_jobs".into(), "code_mode".into()];
    let mut params = json!({"id":"1-1", "lines":20});
    check_job_tail(&params, &ordinary).unwrap();
    check_job_tail(&params, &selected).unwrap();
    params["diagnostics"] = json!(true);
    assert_eq!(
        check_job_tail(&params, &ordinary).unwrap_err(),
        "job diagnostics require Code Mode"
    );
    check_job_tail(&params, &selected).unwrap();
    for wrong in [json!("true"), Value::Null, json!(false), json!(1)] {
        params["diagnostics"] = wrong;
        assert!(check_job_tail(&params, &selected).is_err());
    }
}

pub(super) struct TurnHandler<'a> {
    /// The task's secret files as the cell found them: what its kernel opens or spawns is
    /// judged against them ([`ExecHandler::on_audit`]).
    pub view: super::secrets::SecretView,
    /// What the cell's kernel writes or a command it spawns names may become the task's own
    /// ([`CellSecrets::name`]); never for a command of the user's.
    pub naming: bool,
    pub host_command: bool,
    /// The session has no way out but its model ([`super::offline`]).
    pub offline: bool,
    /// The engine's own classifier judged this cell, in a session someone answers
    /// ([`crate::engine::Engine::judges_cells`], [`super::Task::set_attended`]).
    pub judged: bool,
    pub extra_directories: Vec<orcharness_kernel_python::DirectoryGrant>,
    /// What no process of the task writes, for the host writes in an additional folder.
    pub write_denied: Vec<PathBuf>,
    pub harness: &'a Harness,
    pub task_id: String,
    pub turn: u32,
    pub mode: PermissionMode,
    pub tool_id: String,
    pub worktree: PathBuf,
    pub placement: &'a orcharness_kernel_git::Worktree,
    /// The user's folder the task's is a copy of (`Task::copied_from`).
    pub copied_from: Option<&'a Path>,
    /// The git places of worktree tasks the folder holds (`Task::held`): never written.
    pub held: &'a [String],
    /// The protected paths the task may write (`Task::created`).
    pub created: &'a [PathBuf],
    /// stdout + stderr of the cell, masked, capped, returned to the engine.
    pub output: String,
    pub journal_output_bytes: usize,
    pub output_truncated: bool,
    /// First journal failure; the turn aborts once the cell returns.
    pub failure: Option<HarnessError>,
    /// `None` when neither `search.grep` nor `search.index` is on.
    pub search: Option<&'a WorktreeSearch>,
    /// `None` when the task has no MCP server.
    pub mcp: Option<&'a mut orcharness_kernel_mcp::Hub>,
    /// The user's MCP permission rules, in order ([`crate::mcp_permissions`]).
    pub mcp_rules: &'a [crate::mcp_permissions::McpRule],
    /// Every server declared for the task, on or off ([`crate::mcp_permissions::ambiguous`]).
    pub mcp_declared: &'a std::collections::BTreeSet<String>,
    /// What `orcharness.skill` may load: the skills the engine was given.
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
    pub job_config: Option<orcharness_kernel_python::KernelConfig>,
    pub engine: Option<&'a dyn crate::engine::Engine>,
    pub spend: &'a mut super::budget::Spend,
    pub turn_control: &'a super::TurnControl,
    pub messages: Option<&'a mut super::messages::ExplicitMessages>,
    pub cell_final: Option<String>,
    /// A value known during the cell was masked, even if it is now expired.
    pub withheld: bool,
    pub captured: Option<Capture>,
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
    /// Changes of status of MCP servers (`mcp.status`: connected, failed, needs_auth…).
    fn record_mcp_events(&mut self) {
        let events = match self.mcp.as_deref_mut() {
            Some(hub) => self.harness.shown_mcp_events(&self.task_id, hub),
            None => Vec::new(),
        };
        for (kind, payload) in events {
            self.record(kind, payload);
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
        if self.output_truncated {
            self.output.push_str(HOST_OUTPUT_TRUNCATION);
            self.record(
                "kernel.output",
                json!({"toolId": self.tool_id, "stream": Stream::Stderr, "text": HOST_OUTPUT_TRUNCATION}),
            );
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
        let room = ENGINE_OUTPUT_LIMIT.saturating_sub(self.output.len());
        self.output
            .push_str(&text[..text.floor_char_boundary(room.min(text.len()))]);
        let room = CELL_OUTPUT_LIMIT - self.journal_output_bytes;
        let end = text.floor_char_boundary(room.min(text.len()));
        self.output_truncated |= end < text.len();
        if end == 0 {
            return;
        }
        self.journal_output_bytes += end;
        let tool_id = self.tool_id.clone();
        self.record(
            "kernel.output",
            json!({ "toolId": tool_id, "stream": stream, "text": &text[..end] }),
        );
    }

    /// A journal failure is kept for the turn, like any other ([`Harness::taint`]).
    /// An image this cell showed is tied to what it meets ([`CellImages`]). A secret file
    /// the task made itself is no contamination.
    pub(super) fn taint(&mut self, source: TaintSource) {
        if !self.harness.config.baseline
            && source.file().is_some_and(|file| self.secrets.is_own(file))
        {
            return;
        }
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
            .ok_or("orcharness.say is unavailable in this cell")?;
        if self.turn_control.interrupted() || self.turn_control.stopped().is_some() {
            return Err("the turn was interrupted".into());
        }
        let text = params["text"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .ok_or("orcharness.say requires non-empty text")?;
        if text.len() > orcharness_kernel_store::transcript::MAX_TEXT {
            return Err(format!(
                "orcharness.say text exceeds {} bytes",
                orcharness_kernel_store::transcript::MAX_TEXT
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
                json!({"text": text, "source": "orcharness.say", "final": false}),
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

    /// `orcharness.report(kind, detail)`: an environment problem the model hit, kept
    /// for the operator as `problem.reported`. Masked whole, then cut, so no cut leaves part
    /// of a secret legible. Nothing is notified and the cell goes on.
    fn report(&mut self, params: &Value) -> Result<Reply, String> {
        let kind = params["kind"]
            .as_str()
            .map(str::trim)
            .filter(|kind| {
                (1..=REPORT_KIND_CHARS).contains(&kind.len())
                    && kind
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
            .ok_or(format!(
                "kind must be one short word (letters, digits, - or _, at most {REPORT_KIND_CHARS} characters), such as file, credential or tool"
            ))?;
        let detail = params["detail"]
            .as_str()
            .map(str::trim)
            .filter(|detail| !detail.is_empty())
            .ok_or("detail must say what failed")?;
        let mask = |text: &str| super::messages::masked_message(text, self.secrets.values());
        let mut payload = json!({"kind": mask(kind), "detail": ""});
        let room = REPORT_PAYLOAD_CHARS - payload.to_string().chars().count();
        let detail = mask(detail);
        let mut escaped = 0;
        let cut = detail
            .char_indices()
            .enumerate()
            .find_map(|(chars, (bytes, c))| {
                escaped += match c {
                    '"' | '\\' | '\u{08}' | '\u{0c}' | '\n' | '\r' | '\t' => 2,
                    '\0'..='\u{1f}' => 6,
                    _ => 1,
                };
                (chars == REPORT_DETAIL_CHARS || escaped >= room).then_some(bytes)
            });
        payload["detail"] = json!(match cut {
            Some(end) => format!("{}…", &detail[..end]),
            None => detail,
        });
        if !self.record("problem.reported", payload) {
            return Err("journal unavailable: problem not recorded".into());
        }
        Ok(Value::Null.into())
    }

    /// The place of an `fs.write` in an additional folder with rights of its own, if that is
    /// where it goes. A refusal costs no card.
    fn root_site(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Option<super::roots::RootSite>, String> {
        let Some(path) = (method == "fs.write")
            .then(|| params["path"].as_str())
            .flatten()
        else {
            return Ok(None);
        };
        let Some(site) = super::roots::RootSite::find(&self.extra_directories, path).transpose()?
        else {
            return Ok(None);
        };
        // The git places of other sessions beneath that folder, as in the project.
        let root = site.grant.path();
        let asked = self.harness.config.policy.write_protected(root, self.mode);
        let target = root.join(&site.path);
        if self
            .write_denied
            .iter()
            .any(|denied| !asked.contains(denied) && target.starts_with(denied))
        {
            return Err(format!(
                "{path}: git repository of another session, which this one cannot write"
            ));
        }
        Ok(Some(site))
    }

    /// The refusal of an `fs.write` beneath a held git place, compared as the policy
    /// compares its protected paths (case and Unicode aliases included). Checked when
    /// the write is authorized and again when it runs.
    fn held_write(&self, params: &Value) -> Option<String> {
        let path = params.get("path").and_then(Value::as_str)?;
        crate::permissions::starts_with_any(path, self.held).then(|| {
            format!("{path}: git repository of another session, which this one cannot write")
        })
    }

    /// `stopped` ends the wait of an MCP call (a Stop, the task or daemon closing).
    fn execute(
        &mut self,
        method: &str,
        params: &Value,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Reply, String> {
        match method {
            "chat.say" => self.say(params),
            "problem.report" => self.report(params),
            super::memory::propose::METHOD if self.harness.memory_enabled() => {
                self.propose_note(params)
            }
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
                if let ("rlm.job_tail", Some(config)) = (method, &self.job_config) {
                    check_job_tail(params, &config.helpers)?;
                }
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
                // The status a wait or a status read returned: an end the model knows
                // is not told again (`pending_jobs`).
                let mut journal = json!({"id": params["id"]});
                if let Some(status) = reply
                    .value
                    .get("status")
                    .filter(|_| method != "rlm.job_tail")
                {
                    journal["status"] = status.clone();
                }
                Ok(Reply {
                    value: reply.value,
                    journal: Some(journal),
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
            "fs.write" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or("missing `path` parameter")?;
                let text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or("missing `text` parameter")?;
                if let Some(refusal) = self.held_write(params) {
                    return Err(refusal);
                }
                write_beneath(&self.worktree, path, text.as_bytes())
                    .map_err(|e| format!("writing {path}: {e}"))?;
                Ok(json!({ "path": path, "bytes": text.len() }).into())
            }
            "search.grep" => {
                let search = self
                    .search
                    .ok_or("orcharness.grep is off: it needs the flag search.grep")?;
                let (value, summary) = grep(search, params)?;
                Ok(Reply {
                    value,
                    journal: Some(summary),
                })
            }
            "guide.read" => {
                let name = params["name"].as_str().unwrap_or_default();
                let text = crate::engine::guide(name)
                    .ok_or_else(|| format!("no guide {name:?}: {}", crate::engine::GUIDES))?;
                Ok(Reply {
                    value: json!({ "text": text }),
                    journal: Some(json!({ "name": name })),
                })
            }
            "skill.load" => load_skill(self.skills, params),
            "image.show" => self.show_image(params).map(Reply::from),
            "mcp.tools" => {
                let hub = self.mcp.as_deref_mut().ok_or(NO_MCP)?;
                let server = params.get("server").and_then(Value::as_str);
                let listing = hub.tools(server, stopped);
                self.record_mcp_events();
                let mut listing = listing?;
                // A tool whose OpenCode name another tool of this listing shares is said
                // so where it is listed.
                let pairs: Vec<(String, String)> = listing
                    .as_object()
                    .into_iter()
                    .flatten()
                    .flat_map(|(server, tools)| {
                        let names = tools.as_array().into_iter().flatten();
                        names.filter_map(|t| Some((server.clone(), t["name"].as_str()?.to_owned())))
                    })
                    .collect();
                let collided = crate::mcp_permissions::collisions(&pairs);
                for (server, tools) in listing.as_object_mut().into_iter().flatten() {
                    for tool in tools.as_array_mut().into_iter().flatten() {
                        let name = tool["name"].as_str().unwrap_or_default().to_owned();
                        if let Some(other) = collided.get(&(server.clone(), name.clone())) {
                            tool["collision"] =
                                json!(crate::mcp_permissions::collision_note(server, &name, other));
                        }
                    }
                }
                Ok(listing.into())
            }
            "mcp.resources" => {
                let hub = self.mcp.as_deref_mut().ok_or(NO_MCP)?;
                let server = params
                    .get("server")
                    .and_then(Value::as_str)
                    .ok_or("missing `server` parameter")?;
                let listing = hub.resources(server, stopped);
                self.record_mcp_events();
                Ok(listing?.into())
            }
            "mcp.read" => {
                let hub = self.mcp.as_deref_mut().ok_or(NO_MCP)?;
                let field = |name: &str| {
                    params
                        .get(name)
                        .and_then(Value::as_str)
                        .ok_or(format!("missing `{name}` parameter"))
                };
                let value = hub.read_resource(field("server")?, field("uri")?, stopped);
                self.record_mcp_events();
                // Masked, bounded and summarized once its taint is known (`mcp_reply`).
                Ok(value?.into())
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
                // Its client tells which of its tools change nothing: Plan calls no other.
                if self.mode.read_only()
                    && hub.held_by_client(server)
                    && !hub.read_only(server, tool, stopped)?
                {
                    return Err(format!(
                        "plan mode is read-only: {server}.{tool} acts and was not called"
                    ));
                }
                let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                let named = crate::taint::secret_files_in_value(&arguments);
                let watch = super::roots::Watch::open(&self.extra_directories);
                let value = hub.call(server, tool, arguments, stopped);
                self.record_mcp_events();
                // Failed or not: what it moved before it failed is there.
                for (kind, said) in watch.close(server, tool) {
                    self.record(kind, said);
                }
                let mut value = value?;
                self.attach_mcp_images(server, tool, &mut value);
                self.taint_mcp_images(&named, &value);
                // Masked, bounded and summarized once its taint is known (`mcp_reply`).
                Ok(value.into())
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

impl TurnHandler<'_> {
    /// A tool call's result (`mcp.call`) or a resource read (`mcp.read`) as the kernel and
    /// the journal get it, as a web page is: masked whole first (the task's secrets and the
    /// journal's redaction, on the server's real text, so a private key keeps its line
    /// breaks and no cut splits a secret), then refused when it would not fit the kernel's
    /// frame, then summarized for the journal.
    fn mcp_reply(&self, method: &str, mut reply: Reply) -> Result<Reply, String> {
        mask_mcp_text(self.secrets.values(), &mut reply.value);
        let bytes = serde_json::to_vec(&reply.value).map_or(0, |bytes| bytes.len());
        let limit = orcharness_kernel_frames::MAX_FRAME_BYTES - 1024;
        let what = if method == "mcp.read" {
            "resource"
        } else {
            "tool result"
        };
        if bytes > limit {
            return Err(format!(
                "MCP {what} of {bytes} bytes exceeds the kernel frame limit ({limit} bytes): it cannot reach the cell"
            ));
        }
        reply.journal = Some(if method == "mcp.read" {
            orcharness_kernel_mcp::resource_summary(&reply.value)
        } else {
            let mut journal = orcharness_kernel_mcp::journal_summary(&reply.value);
            if let Some(images) = reply.value.get("orcharnessImages") {
                journal["orcharnessImages"] = images.clone();
            }
            journal
        });
        Ok(reply)
    }
}

/// Masks an MCP result: every string with the task's secrets and the journal's redaction,
/// but the base64 fields where the MCP schema puts them (`data` of an image or audio part,
/// `blob` of a resource, [`mask_base64`]). In binary content there, only the task's known
/// values are masked, in every form they take (base64 included): the redaction of token
/// formats can match a run of base64 by chance (`AKIA…`) and corrupt an image.
fn mask_mcp_text(values: &SecretValues, value: &mut Value) {
    let Value::Object(map) = value else {
        values.sanitize_value(value);
        return;
    };
    for (key, field) in map.iter_mut() {
        match (key.as_str(), field) {
            // A tool result's parts, or a resource read's contents (each one a resource).
            (key @ ("content" | "contents"), Value::Array(parts)) => {
                for part in parts {
                    mask_mcp_part(values, part, key == "contents");
                }
            }
            (_, field) => {
                values.sanitize_value(field);
            }
        }
    }
}

/// One part of an MCP result; `resource` when it is a resource's contents, the only
/// place a `blob` belongs (a resource read's, or the `resource` of a tool result's part).
fn mask_mcp_part(values: &SecretValues, part: &mut Value, resource: bool) {
    let kind = part["type"].as_str().map(str::to_owned);
    let mime = part["mimeType"].as_str().map(str::to_owned);
    let Value::Object(map) = part else {
        values.sanitize_value(part);
        return;
    };
    for (name, item) in map.iter_mut() {
        match name.as_str() {
            "data" if matches!(kind.as_deref(), Some("image" | "audio")) && !resource => {
                mask_base64(values, true, item);
            }
            "blob" if resource => {
                // An SVG's `+xml` is text.
                let binary = mime.as_deref().is_some_and(|mime| {
                    ["image/", "audio/", "video/"]
                        .iter()
                        .any(|kind| mime.starts_with(kind))
                        && !mime.ends_with("+xml")
                });
                mask_base64(values, binary, item);
            }
            "resource" if kind.as_deref() == Some("resource") && !resource => {
                mask_mcp_part(values, item, true);
            }
            _ => {
                values.sanitize_value(item);
            }
        }
    }
}

/// Every base64 field of an MCP result: a resource's `blob`, an image or audio part's
/// `data` (`binary`, as a blob of an image, audio or video type). The known values are
/// searched first in the field as it is, then without its whitespace, then in the standard
/// base64 of its bytes decoded as a lenient decoder would ([`lenient_base64`]): a value that
/// is itself base64, or the base64 of one, spaced or URL-safe, is found whatever branch
/// follows. The first form holding one is what the cell gets, masked (`[secret expurgé]`
/// in place), no longer valid base64. Otherwise: text when it decodes to UTF-8 and is not
/// `binary`, masked whole and encoded again, valid base64; binary, masked as a plain string
/// too when the field is not the standard, padded base64 MCP specifies. A field that does
/// not decode is a plain string.
fn mask_base64(values: &SecretValues, binary: bool, item: &mut Value) {
    let Value::String(raw) = item else {
        values.sanitize_value(item);
        return;
    };
    let bytes = lenient_base64(raw);
    let compact: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let canonical = bytes.as_deref().map(crate::image::encode_base64);
    let forms = [
        Some(raw.as_str()),
        Some(compact.as_str()),
        canonical.as_deref(),
    ];
    let found = forms
        .into_iter()
        .flatten()
        .find_map(|form| values.mask(form).map(|(masked, _)| masked));
    if let Some(masked) = found {
        *raw = masked;
        return;
    }
    let strict = crate::image::decode_base64(raw).is_ok();
    let Some(bytes) = bytes else {
        values.sanitize_value(item);
        return;
    };
    match String::from_utf8(bytes) {
        Ok(text) if !binary => {
            let sanitized = values.sanitize(&text);
            if sanitized.redacted || !sanitized.hits.is_empty() {
                *raw = crate::image::encode_base64(sanitized.text.as_bytes());
            }
        }
        // Not the base64 MCP specifies: no image to corrupt, and a token of a known
        // format (`ghp_…` reads as URL-safe base64) stays masked.
        _ if !strict => {
            values.sanitize_value(item);
        }
        _ => {}
    }
}

/// The bytes of `text` as common decoders read base64 (Python's `b64decode` among them):
/// ASCII whitespace ignored, the standard or the URL-safe alphabet, padded or not.
fn lenient_base64(text: &str) -> Option<Vec<u8>> {
    let mut canonical: String = text
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        })
        .collect();
    let trimmed = canonical.trim_end_matches('=').len();
    if trimmed % 4 == 1 {
        return None;
    }
    canonical.truncate(trimmed);
    while !canonical.len().is_multiple_of(4) {
        canonical.push('=');
    }
    crate::image::decode_base64(&canonical).ok()
}

/// What a host call handed to the kernel that taints its task: lines of a file
/// marked secret from `orcharness.grep`, a value the redaction would remove, or a
/// value of the task's secret files.
pub(super) fn result_taint(
    method: &str,
    value: &Value,
    values: &SecretValues,
    baseline: bool,
) -> Vec<TaintSource> {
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
    if crate::taint::value_tells(&text, baseline) {
        sources.push(TaintSource::redacted("host.result", Some(method)));
    }
    for hit in values.find_in_value(&text) {
        sources.push(TaintSource::masked("host.result", Some(method), &hit));
    }
    sources
}

/// `orcharness.skill(name)`, for a task's cell and a sub-agent's alike.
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

    fn skip_cell(&self) -> bool {
        self.turn_control.turn_stopped().is_some()
    }

    fn on_output(&mut self, stream: Stream, text: &str) {
        // At once, for a host call later in this cell. A secret cut between two
        // chunks is found in the whole output, once the cell returns.
        if crate::taint::tells(text, self.harness.config.baseline) {
            self.taint(TaintSource::redacted("cell", None));
        }
        self.withheld |= crate::taint::holds_secret(text);
        if let Some(captured) = self.captured.as_mut() {
            captured.push(stream, text);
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

    fn on_output_truncated(&mut self) {
        self.output_truncated = true;
        self.captured = None;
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

    fn on_audit(&mut self, method: &str, params: &Value) {
        // What the cell wrote so far is known first: a file it made itself is its own.
        self.look();
        match method {
            "audit.open" if params["write"] == true && self.naming => {
                let path = params["path"].as_str().map(Path::new);
                if let Some(name) = path.and_then(|path| self.view.relative(path)) {
                    self.secrets.name(name);
                }
            }
            "audit.spawn" if self.naming => {
                let (args, cwd, shell) = super::secrets::audit_spawn(params, &self.worktree);
                self.name_spawned(&args, &cwd, shell);
            }
            _ => {}
        }
        for path in self.view.audited(method, params, &self.worktree) {
            self.taint(TaintSource::File { path });
        }
    }

    fn on_interruptible_host_call(
        &mut self,
        method: &str,
        params: &Value,
        interrupted: &dyn Fn() -> bool,
    ) -> Option<Result<Value, String>> {
        let reply = self.process_host_call(method, params, interrupted);
        // A web call or a job wait cut by the interruption gets no reply: the cell is
        // interrupted. An MCP call (`mcp.call`, `mcp.tools`) cut the same way
        // (`orcharness_kernel_mcp::Stop`) does get its reply, the interrupted error, so
        // that the kernel and the journal say it was stopped, not failed.
        ((!super::is_web_method(method) && method != "rlm.job_wait") || !interrupted())
            .then_some(reply)
    }
}

impl TurnHandler<'_> {
    /// The secret files a command the cell starts names may become the task's own, if the
    /// command makes them: its operands, read or written (`cp .env.example .env`, `> .env`),
    /// and any name in its arguments (`python -c "open('.env', 'w')…"`). Never a taint.
    fn name_spawned(&mut self, args: &[String], cwd: &Path, shell: bool) {
        let operands = crate::taint::spawned_operands(args, shell)
            .into_iter()
            .filter(|operand| !operand.pattern)
            .map(|operand| (super::secrets::resolve(cwd, &operand.dir), operand.name));
        let mentioned = args
            .iter()
            .flat_map(|arg| crate::taint::named_secret_files(arg))
            .map(|name| (cwd.to_owned(), name));
        for (dir, name) in operands.chain(mentioned) {
            if !crate::taint::is_secret_path(&name) {
                continue;
            }
            let path = super::secrets::resolve(&dir, &name);
            let named = self.view.relative(&path);
            self.secrets.name(named.unwrap_or(name));
        }
    }

    /// A command the cell starts through the host (`orcharness.run`, a host command), as
    /// one its kernel spawns (`audit.spawn`): each secret file it reads that exists and is
    /// not the task's own taints the task. One a background command makes stays the
    /// user's ([`super::secrets::SecretFiles::keep_own`]).
    fn spawned(&mut self, args: &[String], cwd: &Path, shell: bool) {
        let params = json!({ "args": args, "cwd": cwd, "shell": shell });
        for path in self.view.audited("audit.spawn", &params, &self.worktree) {
            self.taint(TaintSource::File { path });
        }
    }

    /// The user's word for each server this call would start and that can run the project's
    /// code ([`super::mcp_servers`], `starts`). Refused, the one server asked for ends the
    /// call; among all those listed, its entry says it did not start.
    fn allow_mcp_starts(
        &mut self,
        method: &str,
        params: &Value,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if !method.starts_with("mcp.") {
            return Ok(());
        }
        let server = params["server"].as_str();
        let waiting = match self.mcp.as_deref_mut() {
            Some(hub) => hub.waiting(server),
            None => return Ok(()),
        };
        for spec in waiting {
            let shown = spec.journal();
            let input = json!({ "server": spec.name, "command": shown["command"] });
            let decided = self.harness.authorize_mcp_start(
                &self.task_id,
                self.turn,
                self.mode,
                input,
                stopped,
            );
            match decided {
                Ok(Decision::Allow) => {
                    if let Some(hub) = self.mcp.as_deref_mut() {
                        hub.approve(&spec.name);
                    }
                }
                Ok(Decision::Deny { reason }) if server.is_some() => {
                    return Err(format!("MCP server {} not started: {reason}", spec.name));
                }
                Ok(Decision::Deny { .. }) => {}
                Err(error) => {
                    self.failure = Some(error);
                    return Err("journal unavailable: call refused".into());
                }
            }
        }
        Ok(())
    }

    fn process_host_call(
        &mut self,
        method: &str,
        params: &Value,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        // Asked by the host for a connection of the kernel or the start of an MCP server,
        // never by its code.
        if [super::CONNECTION, super::mcp_servers::MCP_START].contains(&method) {
            return Err(format!("unknown host method: {method}"));
        }
        // Whatever the kernel's code calls, with or without the helper it was not given.
        if self.offline && !super::offline::allows(method) {
            let error = super::offline::refusal(method);
            let refused = json!({ "method": method, "ok": false, "error": error });
            if !self.record("host.result", refused) {
                return Err("journal unavailable: call refused".into());
            }
            return Err(error);
        }
        // Before a card, a grant or a judgement of the engine, which would all be about a call
        // nobody here may allow.
        if let Err(refusal) = self.harness.org_call(method, params) {
            #[cfg(unix)]
            (self.harness).audit_refused(&self.task_id, self.turn, method, params);
            if !self.record("host.result", super::org::refused_call(method, &refusal)) {
                return Err("journal unavailable: call refused".into());
            }
            return Err(refusal.to_string());
        }
        // Whatever stops the cell stops its wait on an MCP server too, as for the web.
        let control = self.turn_control;
        let stopped = || interrupted() || control.interrupted() || control.stopped().is_some();
        let host_command = match is_host_command(method) {
            true if !self.host_command => {
                return Err("host commands are unavailable in this session".into())
            }
            true => Some(super::host_command::HostCommand::request(
                params,
                &self.worktree,
                self.scratch,
                &self.extra_directories,
                &|| {
                    let path = self.harness.config.host_path.clone();
                    path.unwrap_or_else(orcharness_kernel_platform::shell_path::login_path)
                },
            )?),
            false => None,
        };
        let root_site = self.root_site(method, params)?;
        // Docker is a method of its own, whatever name the cell called.
        let method = host_command
            .as_ref()
            .map_or(method, |command| command.method());
        // What the journal, the scan and the policy see of an image: never its bytes.
        let seen = match (&host_command, method) {
            (Some(command), _) => command.shown(),
            (None, "image.show") => show_params_summary(params),
            // The journal keeps no text of a note: the cell's own code still holds it.
            (None, super::memory::propose::METHOD) => super::memory::propose::seen(params),
            _ => params.clone(),
        };
        let seen = match &root_site {
            Some(site) => json!({
                "path": site.path, "text": params["text"], "rootId": site.name.id,
                "root": site.name.path,
            }),
            None => seen,
        };
        // A tool's or a resource's server and name or URI reach its card, its rule and the
        // journal: one that could hide or rewrite a line there is refused before any of them.
        let named = match method {
            "mcp.call" => Some(("tool call", ["server", "tool"])),
            "mcp.read" => Some(("resource", ["server", "uri"])),
            _ => None,
        };
        for (what, field) in named.into_iter().flat_map(|(what, f)| f.map(|f| (what, f))) {
            let text = params[field].as_str().unwrap_or_default();
            if orcharness_kernel_mcp::redact::printable(text) != text.replace('\\', "\\\\") {
                return Err(format!(
                    "MCP {what} refused: its {field} holds a control, format or line-separator character"
                ));
            }
        }
        // The output that came before the call is published before it. A secret
        // file the cell wrote is masked from the call and its card, and the
        // value `orcharness.write_file` writes is known before the call is journaled.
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
        // A method refused as unknown (one removed, such as `rlm.state_save`, or behind a
        // flag that is off) carries data nobody will act on: only its size is journaled.
        let unknown = !crate::permissions::HOST_METHODS.contains(&method)
            || self.harness.unknown_host_method(&PermissionRequest {
                kind: RequestKind::HostCall,
                name: method.into(),
                input: Value::Null,
            });
        let journal_params = match method {
            _ if unknown => json!({"bytes": seen.to_string().len()}),
            "chat.say" => {
                json!({"final":seen["final"].as_bool(), "bytes":seen["text"].as_str().map(str::len)})
            }
            _ => {
                let mut preview = seen.clone();
                self.secrets.values().sanitize_value(&mut preview);
                journal_preview(&preview)
            }
        };
        if !self.record(
            "host.call",
            json!({ "method": method, "params": journal_params }),
        ) {
            return Err("journal unavailable: call refused".into());
        }
        // What a command started through the host names counts before it is decided, as
        // one the kernel spawns itself (`audit.spawn`); a benchmark run counted the cell's text.
        if let (Some(command), false) = (&host_command, self.harness.config.baseline) {
            let (args, cwd) = (command.argv().to_vec(), command.cwd.clone());
            self.spawned(&args, &cwd, false);
        } else if method == "rlm.job_start" && !self.harness.config.baseline {
            // A command line runs in `/bin/sh`; a list of arguments as it is.
            let (args, shell) = match (params["argv"].as_array(), params["command"].as_str()) {
                (Some(argv), _) => (
                    argv.iter()
                        .filter_map(|arg| arg.as_str().map(str::to_owned))
                        .collect(),
                    false,
                ),
                (None, Some(command)) => (vec![command.to_owned()], true),
                (None, None) => (Vec::new(), false),
            };
            let cwd = self.worktree.clone();
            self.spawned(&args, &cwd, shell);
        }
        // A secret in what is about to leave taints the task before the decision: in what it
        // carries as given, which a Docker setting masked for display must not hide.
        let scanned = host_command.as_ref().map(|command| command.scanned());
        let scanned = scanned.as_ref().unwrap_or(&seen);
        if crate::taint::value_tells(scanned, self.harness.config.baseline) {
            self.taint(TaintSource::redacted("host.call", Some(method)));
        }
        for hit in self.secrets.values().find_in_value(scanned) {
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
        if method == "chat.say" && self.messages.is_none() {
            let error = "orcharness.say is unavailable in this cell";
            self.record(
                "host.result",
                json!({"method": method, "ok": false, "error": error}),
            );
            return Err(error.into());
        }
        if method.starts_with("rlm.job_") && self.job_config.is_none() {
            let error = "this kernel capability is unavailable in the current session";
            self.record(
                "host.result",
                json!({"method": method, "ok": false, "error": error}),
            );
            return Err(error.into());
        }
        let mut request = PermissionRequest {
            kind: RequestKind::HostCall,
            name: method.into(),
            input: seen,
        };
        // A Docker command carries passwords (`-e POSTGRES_PASSWORD=…`). Its card gives the
        // account's rights, not these exact arguments: masked, they are asked all the same.
        if method == DOCKER_COMMAND {
            self.secrets.values().sanitize_value(&mut request.input);
        }
        let unshowable = method == "command.once"
            && (crate::taint::value_holds_secret(&request.input)
                || !self
                    .secrets
                    .values()
                    .find_in_value(&request.input)
                    .is_empty());
        // The user's `PreToolUse` guards see a host command as Claude Code's `Bash`; one with
        // a secret never reaches them, it is refused before.
        let place = host_command.as_ref().map_or(&self.worktree, |c| &c.cwd);
        let guarded = match host_command.is_some() && !unshowable {
            true => match self.harness.guard_tool(
                super::hooks::ToolSite {
                    task_id: &self.task_id,
                    turn: self.turn,
                    cwd: place,
                    protected: [&self.worktree, &self.placement.repo, self.scratch],
                    opened: self.copied_from.unwrap_or(&self.placement.repo),
                    offline: self.offline,
                    control: Some(self.turn_control),
                    tool_use_id: Some(&self.tool_id),
                },
                &request,
            ) {
                Ok(guarded) => guarded,
                Err(error) => {
                    self.failure = Some(error);
                    return Err("journal unavailable: call refused".into());
                }
            },
            false => None,
        };
        let authorized = if unshowable {
            Ok(Decision::Deny {
                reason: "a host command must be displayable without redaction".into(),
            })
        } else if let Some(refusal) = guarded {
            Ok(refusal)
        } else if let Some(command) = &host_command {
            self.harness.authorize_command(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                command.grouping(self.taint.sources()),
                // As T3 Code runs it: what the classifier let through needs no card, unless the
                // task met a secret file of the user (D3').
                self.judged && command.grouping(self.taint.sources()) == command.grouping(&[]),
                &stopped,
            )
        } else if method == "rlm.job_start" {
            // The cell's approval cannot authorize the command it computes at runtime.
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
        } else if let Some(site) = &root_site {
            self.harness.authorize_write(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                super::authorize::WriteSite {
                    root: site.grant.path(),
                    created: &[],
                    asked: Some(site),
                },
            )
        } else if let Some(refusal) = (method == "fs.write")
            .then(|| self.held_write(params))
            .flatten()
        {
            Ok(Decision::Deny { reason: refusal })
        } else if method == "fs.write" {
            self.harness.authorize_write(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                super::authorize::WriteSite {
                    root: &self.worktree,
                    created: self.created,
                    asked: None,
                },
            )
        } else if method == "mcp.call" {
            let (server, tool) = (
                params["server"].as_str().unwrap_or_default(),
                params["tool"].as_str().unwrap_or_default(),
            );
            let action = crate::mcp_permissions::tool_name(server, tool);
            // Decided by the user's rules and the mode alone; what the server says of its
            // tools changes nothing. An action another declared server could also bear
            // takes no `allow` (a rule written for the other pair), its `deny` and `ask` only.
            let hub_names = self.mcp.as_deref().map_or(&[][..], |hub| hub.servers());
            let declared = self
                .mcp_declared
                .iter()
                .map(String::as_str)
                .chain(hub_names.iter().map(|spec| spec.name.as_str()));
            let ambiguous = crate::mcp_permissions::ambiguous(declared, server, tool)
                .map(|other| crate::mcp_permissions::ambiguity_note(server, tool, &other));
            let rule = match ambiguous {
                Some(_) => crate::mcp_permissions::narrowing(self.mcp_rules, &action),
                None => crate::mcp_permissions::matching(self.mcp_rules, &action),
            }
            .cloned();
            let project_rule = (self.mode == PermissionMode::Auto)
                .then(|| {
                    super::project_grants::candidate(
                        super::trust::project_of_copy(self.copied_from, self.placement).ok()?,
                        self.mcp.as_deref()?,
                        &request.input,
                    )
                })
                .flatten();
            self.harness.authorize_mcp_call(
                &self.task_id,
                self.turn,
                self.mode,
                request,
                super::authorize::McpVerdict {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                    action,
                    rule,
                    ambiguous,
                },
                project_rule,
            )
        } else if method == "mcp.read" {
            // As OpenCode asks it: its own action, the resource `<server>:<uri>`; a grant
            // covers that resource alone.
            let (server, uri) = (
                params["server"].as_str().unwrap_or_default(),
                params["uri"].as_str().unwrap_or_default(),
            );
            let rule = crate::mcp_permissions::resource_matching(self.mcp_rules, server, uri);
            self.harness.authorize_mcp_call(
                &self.task_id,
                self.turn,
                self.mode,
                request,
                super::authorize::McpVerdict {
                    server: server.to_owned(),
                    tool: uri.to_owned(),
                    action: crate::mcp_permissions::READ_RESOURCE.to_owned(),
                    rule: rule.cloned(),
                    ambiguous: None,
                },
                None,
            )
        } else {
            self.harness.authorize(
                &self.task_id,
                self.turn,
                self.mode,
                self.taint.sources(),
                request,
                None,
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
            Decision::Allow if root_site.is_some() => {
                let site = root_site.as_ref().expect("checked by the guard");
                let text = params["text"].as_str();
                match text.map(|text| {
                    self.harness
                        .write_in_root(&self.task_id, self.turn, &self.tool_id, site, text)
                }) {
                    None => Err("missing `text` parameter".into()),
                    Some(Ok(written)) => written.map(Reply::from),
                    Some(Err(error)) => {
                        let said = format!("{}: write not recorded: {error}", site.path);
                        self.failure = Some(error);
                        Err(said)
                    }
                }
            }
            Decision::Allow if host_command.is_some() => {
                let command = host_command.as_ref().expect("checked by the guard");
                let result = command.run(
                    &self.worktree,
                    self.scratch,
                    &self.extra_directories,
                    &stopped,
                );
                self.harness.observe_tool(
                    super::hooks::ToolSite {
                        task_id: &self.task_id,
                        turn: self.turn,
                        cwd: &command.cwd,
                        protected: [&self.worktree, &self.placement.repo, self.scratch],
                        opened: self.copied_from.unwrap_or(&self.placement.repo),
                        offline: self.offline,
                        control: Some(self.turn_control),
                        tool_use_id: Some(&self.tool_id),
                    },
                    "Bash",
                    result
                        .as_ref()
                        .is_ok_and(|reply| reply.value["exitCode"] == 0),
                );
                result
            }
            Decision::Allow if method == "rlm.job_wait" => {
                // A cell that waits already knows `job.wait()`: no reminder after it.
                self.rlm.job_wait_noticed = true;
                let control = self.turn_control;
                self.rlm
                    .jobs
                    .wait(params, &|| interrupted() || control.stopped().is_some())
                    .and_then(|()| self.execute(method, params, &stopped))
            }
            Decision::Allow if super::is_web_method(method) => {
                self.execute_web(method, params, interrupted, &mut answer_excerpt)
            }
            Decision::Allow => match self.allow_mcp_starts(method, params, &stopped) {
                Ok(()) => self.execute(method, params, &stopped),
                Err(refusal) => Err(refusal),
            },
        };
        if let Ok(reply) = &mut result {
            let baseline = self.harness.config.baseline;
            for source in result_taint(method, &reply.value, self.secrets.values(), baseline) {
                self.taint(source);
            }
        }
        if matches!(method, "mcp.call" | "mcp.read") {
            result = result.and_then(|reply| self.mcp_reply(method, reply));
        }
        // A server's own text (a listing's errors, its stderr in a refusal) is masked here,
        // on its real lines: the kernel quotes it on one line, which hides a private key's
        // line breaks from the journal's redaction (#134).
        if method.starts_with("mcp.") {
            match &mut result {
                // `mcp_reply` masked a call's or a read's result, base64 parts aside.
                Ok(_) if matches!(method, "mcp.call" | "mcp.read") => {}
                Ok(reply) => {
                    self.secrets.values().sanitize_value(&mut reply.value);
                }
                Err(error) => *error = self.secrets.values().sanitize(error).text,
            }
        }
        if host_command.is_some() {
            if let Ok(reply) = &mut result {
                self.secrets.values().sanitize_value(&mut reply.value);
            }
        }
        if super::is_web_method(method) {
            if let Err(error) = &result {
                let value = json!(error);
                let baseline = self.harness.config.baseline;
                for source in result_taint(method, &value, self.secrets.values(), baseline) {
                    self.taint(source);
                }
            }
            result = super::web::deliver(result, self.secrets.values());
        }
        let mut payload = match &result {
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
                // Told apart from a failure by the stop itself, never by the text,
                // which a server writes in part.
                if method.starts_with("mcp.") && stopped() {
                    payload["interrupted"] = json!(true);
                }
                payload
            }
        };
        if method == "mcp.tools" {
            if let Some(servers) = payload.get_mut("result").and_then(Value::as_object_mut) {
                let mut projected = serde_json::Map::new();
                for (name, tools) in std::mem::take(servers) {
                    let key = if super::shown::line(&name, Some(self.secrets.values())) != name {
                        super::mcp_servers::server_id(&name)
                    } else {
                        name
                    };
                    projected.insert(key, tools);
                }
                *servers = projected;
            }
        }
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
