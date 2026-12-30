//! Auxiliary inference shares the task budget but never its writable kernel.
use super::super::messages::{
    CONTINUE_REVIEW_AFTER_CUT, CONTINUE_REVIEW_AFTER_FAILURE, CONTINUE_SUMMARY_AFTER_CUT,
    CONTINUE_SUMMARY_AFTER_FAILURE,
};
use super::super::turn::{MAX_CONTINUED, MAX_CONTINUED_AFTER_CUT};
use super::super::{cell::engine_output, Harness, HarnessError, Task};
use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
use crate::taint::TaintSource;
use orcharness_kernel_frames::Stream;
use orcharness_kernel_python::{ExecHandler, KernelSupervisor};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const OUTPUT_LIMIT: usize = 256 * 1024;
/// Calls refused past the cell limit before the auxiliary session is stopped.
const MAX_DENIED_AFTER_LIMIT: usize = 3;
struct Reader<'a> {
    output: String,
    /// The reviewer's own catalog, for `orcharness.skill`.
    skills: &'a crate::harness::Skills,
    /// The task's secret files, and the folder: what its kernel reads of them taints the
    /// task (`read`) once the cell is over, this kernel having no way out meanwhile.
    view: &'a crate::harness::secrets::SecretView,
    worktree: &'a std::path::Path,
    read: Vec<String>,
}
impl ExecHandler for Reader<'_> {
    fn on_output(&mut self, _: Stream, text: &str) {
        let room = OUTPUT_LIMIT.saturating_sub(self.output.len());
        self.output.extend(text.chars().scan(0, |used, c| {
            *used += c.len_utf8();
            (*used <= room).then_some(c)
        }));
    }
    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "env.info" => Ok(json!({"readOnly":true,"auxiliary":true})),
            "skill.load" => {
                crate::harness::host::load_skill(self.skills, params).map(|reply| reply.value)
            }
            _ => Err("This read-only verification kernel has no host actions; use Python to inspect files.".into()),
        }
    }
    fn on_audit(&mut self, method: &str, params: &Value) {
        for path in self.view.audited(method, params, self.worktree) {
            if !self.read.contains(&path) {
                self.read.push(path);
            }
        }
    }
}

impl Harness {
    pub(super) fn runtime_auxiliary(
        &self,
        task: &mut Task,
        parent: &dyn Engine,
        role: &str,
        prompt: &str,
        cells_limit: usize,
    ) -> Result<String, HarnessError> {
        self.drive_auxiliary(task, parent, role, prompt, cells_limit, None)
    }

    pub(super) fn runtime_review(
        &self,
        task: &mut Task,
        parent: &dyn Engine,
        prompt: &str,
        config: &super::ReviewConfig,
    ) -> Result<String, HarnessError> {
        self.drive_auxiliary(
            task,
            parent,
            "review",
            prompt,
            usize::from(config.max_cells),
            Some(config),
        )
    }

    fn drive_auxiliary(
        &self,
        task: &mut Task,
        parent: &dyn Engine,
        role: &str,
        prompt: &str,
        cells_limit: usize,
        review: Option<&super::ReviewConfig>,
    ) -> Result<String, HarnessError> {
        let refused = "auxiliary sessions require a truly isolated read-only kernel";
        // The bench container (`tbench` build) confines this kernel alone, without
        // namespaces; checked before any engine starts. `host` never does.
        let container =
            orcharness_kernel_sandbox::backend() == Some(orcharness_kernel_sandbox::CONTAINER);
        if orcharness_kernel_sandbox::backend().is_none()
            || (orcharness_kernel_sandbox::unwrapped() && !container)
        {
            return Err(EngineError(refused.into()).into());
        }
        if container {
            if let Err(reason) = orcharness_kernel_sandbox::container_read_only() {
                return Err(EngineError(format!("{refused}: {reason}")).into());
            }
        }
        self.budget_left(task)?;
        if review.is_none() {
            self.org_engine(parent)?;
        }
        // Confined read-only whatever the task's mode, its kernel inherits the task's
        // folder: checked before any engine of it connects (a second app-server, its
        // catalog written), never after.
        let git = task.worktree.common_dir()?;
        self.check_grants(&task.id, &task.worktree.path, &git, true)?;
        let instructions = "You are an independent read-only verifier. Use only the kernel tools. \
            Do not delegate, write files, contact services or request permissions. Report only evidence you observed.";
        let (mut engine, reviewer, skills) = match review {
            Some(config) => {
                let instructions = if config.instructions.is_empty() {
                    instructions.to_owned()
                } else {
                    format!(
                        "{instructions}\n\nReview focus supplied by the caller:\n{}",
                        config.instructions
                    )
                };
                let skills_of = |engine: &str| {
                    self.skills_for(task, engine)
                        .map_err(|error| EngineError(error.to_string()))
                };
                super::review::connect(task, parent, config, &instructions, &skills_of)?
            }
            None => (
                parent.auxiliary(instructions)?,
                json!({"kind":"inherit","engine":parent.id()}),
                task.skills.clone(),
            ),
        };
        if engine.uses_native_tools() {
            return Err(EngineError(
                "the reviewer must use the kernel's tools, not native tools".into(),
            )
            .into());
        }
        // A reviewer may be another engine: what it says of itself, before it is asked anything.
        self.org_engine(engine.as_ref())?;
        engine.set_mode(crate::permissions::PermissionMode::Plan)?;
        if role == "handoff" {
            // The caller is waiting to admit the switch request. Stop well before
            // the normal turn timeout so a slow handoff cannot outlive that RPC.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
            let stop = task.agents_stop();
            engine.watch_stop(crate::engine::StopProbe::new(move || {
                if stop.load(Ordering::SeqCst) {
                    Some("Engine handoff interrupted".to_owned())
                } else {
                    (std::time::Instant::now() >= deadline)
                        .then(|| "Engine handoff timed out; no engine change was made".to_owned())
                }
            }));
        }
        let mut config = task.kernel.config.clone();
        config.task_id = format!("{}-{role}", task.id);
        config.scratch_dir = task.scratch.join("runtime").join(role);
        config.sandboxed = true;
        config.read_only = true;
        config.confined_in_container = true;
        // Only the task's own cells keep a long output (`kernel-python.md`).
        config.retained_outputs = None;
        config
            .helpers
            .retain(|helper| !matches!(helper.as_str(), "say" | "web"));
        // The reviewer's own engine: its user skills folders and its catalog.
        let reviewer_engine = reviewer["engine"].as_str().unwrap_or_default().to_owned();
        self.skills_kernel(
            &mut config,
            &task.user_skill_roots,
            task.engine,
            &reviewer_engine,
        );
        let mut kernel = KernelSupervisor::new(config);
        self.record(
            &task.id,
            Some(task.turn),
            "runtime.auxiliary_started",
            json!({"role":role,"reviewer":reviewer}),
        )?;
        let mut last = None;
        let mut said = None;
        let mut cells = 0;
        let mut denied = 0;
        let mut continued = 0;
        let mut continued_after_cut = 0;
        let different_engine = engine.id() != parent.id();
        // Lend before waiting on another driver: two cross-reviews must not hold
        // each other's last place. Restore on success, error and interruption.
        let lent = if different_engine {
            self.lend_place(task)
        } else {
            None
        };
        let mut started = false;
        let outcome = (|| {
            if task.agents_stop.load(Ordering::SeqCst) {
                return Err(EngineError("verification interrupted".into()).into());
            }
            let _place = if different_engine {
                Some(self.take_place(task, task.turn, engine.id())?)
            } else {
                None
            };
            self.budget_left(task)?;
            engine.start_turn(prompt)?;
            started = true;
            task.spend.start_turn();
            loop {
                if task.agents_stop.load(Ordering::SeqCst) {
                    return Err(HarnessError::Engine(EngineError(
                        "verification interrupted".into(),
                    )));
                }
                let step = match engine.next(last.take()).map_err(HarnessError::from) {
                    // A cut or overloaded answer leaves the session usable: the review goes on
                    // instead of ending the turn without a verdict, at most as often as a turn.
                    Err(HarnessError::Engine(error))
                        if role != "handoff" && engine.continuable_failure() =>
                    {
                        let output_cut = engine.output_cut_before_answer();
                        let (attempt, max) = if output_cut {
                            (&mut continued_after_cut, MAX_CONTINUED_AFTER_CUT)
                        } else {
                            (&mut continued, MAX_CONTINUED)
                        };
                        if *attempt >= max {
                            return Err(error.into());
                        }
                        self.turn_measured(task, task.turn, engine.name())?;
                        self.budget_left(task)?;
                        if task.agents_stop.load(Ordering::SeqCst) {
                            return Err(EngineError("verification interrupted".into()).into());
                        }
                        let prompt = match (role, output_cut) {
                            ("summary", true) => CONTINUE_SUMMARY_AFTER_CUT,
                            ("summary", false) => CONTINUE_SUMMARY_AFTER_FAILURE,
                            (_, true) => CONTINUE_REVIEW_AFTER_CUT,
                            (_, false) => CONTINUE_REVIEW_AFTER_FAILURE,
                        };
                        *attempt += 1;
                        self.record(
                            &task.id,
                            Some(task.turn),
                            "runtime.auxiliary_continued",
                            json!({
                                "role": role,
                                "error": error.to_string(),
                                "attempt": *attempt,
                                "max": max,
                                "cause": if output_cut { "output_cut" } else { "failure" },
                            }),
                        )?;
                        engine.continue_turn(prompt)?;
                        task.spend.start_turn();
                        continue;
                    }
                    step => step?,
                };
                match step {
                    EngineStep::Done => {
                        self.turn_measured(task, task.turn, engine.name())?;
                        break;
                    }
                    EngineStep::Say { text } => {
                        if text.len() > OUTPUT_LIMIT {
                            return Err(EngineError("auxiliary report too long".into()).into());
                        }
                        said = Some(text);
                    }
                    EngineStep::Usage(usage) => {
                        let output_tokens: u64 = usage.iter().map(|u| u.output).sum();
                        if let Some(stop) =
                            self.engine_usage(task, task.turn, engine.name(), &usage)?
                        {
                            return Err(stop);
                        }
                        if matches!(role, "summary" | "handoff") && output_tokens > 8000 {
                            return Err(EngineError("summary over 8000 tokens".into()).into());
                        }
                    }
                    EngineStep::Question { id, .. }
                    | EngineStep::Plan {
                        tool_id: Some(id), ..
                    } => {
                        last = Some(ToolResult::Denied {
                            id,
                            reason: "Interactive tools are unavailable in this run.".into(),
                        });
                    }
                    EngineStep::Plan { tool_id: None, .. } => {}
                    EngineStep::Delta { .. } | EngineStep::ToolRefused { .. } => {}
                    EngineStep::Event { kind, payload } => {
                        self.record(
                            &task.id,
                            Some(task.turn),
                            "runtime.auxiliary_event",
                            json!({"role":role,"kind":kind,"payload":payload}),
                        )?;
                    }
                    EngineStep::ToolPermission { .. }
                    | EngineStep::NativePermission { .. }
                    | EngineStep::NativeTool { .. } => {
                        return Err(
                            EngineError("native tool forbidden during verification".into()).into(),
                        )
                    }
                    EngineStep::UseTool { id, name, input } => {
                        // Past the limit the reviewer is asked for its report, as a sub-agent is:
                        // ending the session there left the task without any review (Terminal-Bench,
                        // 20/11/2026: 33 of 63 tasks). Only a reviewer that keeps calling is stopped.
                        if cells >= cells_limit {
                            denied += 1;
                            if denied > MAX_DENIED_AFTER_LIMIT {
                                return Err(
                                    EngineError("verification cell limit reached".into()).into()
                                );
                            }
                            let reason = format!(
                                "limit of {cells_limit} verification cells reached: write your report now"
                            );
                            self.record(
                                &task.id,
                                Some(task.turn),
                                "runtime.auxiliary_denied",
                                json!({"role":role,"toolId":id,"reason":reason}),
                            )?;
                            last = Some(ToolResult::Denied { id, reason });
                            continue;
                        }
                        cells += 1;
                        let code = input["code"]
                            .as_str()
                            .filter(|_| name == "run_code")
                            .ok_or_else(|| EngineError("unknown auxiliary tool".into()))?;
                        for path in self.cell_names(code) {
                            if !task.contaminated_by(&TaintSource::File { path: path.clone() }) {
                                continue;
                            }
                            self.taint(
                                &task.id,
                                task.turn,
                                &mut task.taint,
                                TaintSource::File { path },
                                &id,
                            )?;
                        }
                        self.record(
                            &task.id,
                            Some(task.turn),
                            "runtime.auxiliary_cell",
                            json!({"role":role,"toolId":id,"code":code}),
                        )?;
                        kernel.ensure_started()?;
                        let view = task.secret_view();
                        let mut reader = Reader {
                            output: String::new(),
                            skills: &skills,
                            view: &view,
                            worktree: &task.kernel.config.worktree,
                            read: Vec::new(),
                        };
                        let result = kernel.exec(code, &mut reader)?;
                        for path in std::mem::take(&mut reader.read) {
                            let source = TaintSource::File { path };
                            self.taint(&task.id, task.turn, &mut task.taint, source, &id)?;
                        }
                        let (output, held) = engine_output(
                            &result,
                            &reader.output,
                            false,
                            &task.secrets.values(),
                            self.config.baseline,
                        );
                        for source in held.sources("verification") {
                            if !task.contaminated_by(&source) {
                                continue;
                            }
                            self.taint(&task.id, task.turn, &mut task.taint, source, &id)?;
                        }
                        self.record(
                            &task.id,
                            Some(task.turn),
                            "runtime.auxiliary_result",
                            json!({"role":role,"toolId":id,"output":output}),
                        )?;
                        last = Some(ToolResult::Completed {
                            id,
                            output,
                            images: Vec::new(),
                        });
                    }
                }
            }
            said.ok_or_else(|| EngineError("no auxiliary report".into()).into())
        })();
        kernel.shutdown();
        let receipt = match &outcome {
            Err(error) if started => {
                self.settle_stopped_usage(task, engine.as_mut(), &error.to_string(), role)
            }
            _ => Ok(()),
        };
        self.take_back_place(task, lent);
        receipt?;
        self.record(
            &task.id,
            Some(task.turn),
            "runtime.auxiliary_finished",
            json!({"role":role,"ok":outcome.is_ok(),"cells":cells}),
        )?;
        outcome
    }
}
