//! Auxiliary inference shares the task budget but never its writable kernel.
use super::super::{cell::engine_output, Harness, HarnessError, Task};
use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
use crate::taint::TaintSource;
use escape_kernel::{ExecHandler, KernelSupervisor};
use escape_protocol::Stream;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const OUTPUT_LIMIT: usize = 256 * 1024;
struct Reader {
    output: String,
}
impl ExecHandler for Reader {
    fn on_output(&mut self, _: Stream, text: &str) {
        let room = OUTPUT_LIMIT.saturating_sub(self.output.len());
        self.output.extend(text.chars().scan(0, |used, c| {
            *used += c.len_utf8();
            (*used <= room).then_some(c)
        }));
    }
    fn on_host_call(&mut self, method: &str, _: &Value) -> Result<Value, String> {
        match method {
            "env.info" => Ok(json!({"readOnly":true,"auxiliary":true})),
            _ => Err("This read-only verification kernel has no host actions; use Python to inspect files.".into()),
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
        let refused =
            "les sessions auxiliaires exigent un kernel réellement isolé en lecture seule";
        // The bench container (`tbench` build) confines this kernel alone, without
        // namespaces; checked before any engine starts. `host` never does.
        let container = escape_sandbox::backend() == Some(escape_sandbox::CONTAINER);
        if escape_sandbox::backend().is_none() || (escape_sandbox::unwrapped() && !container) {
            return Err(EngineError(refused.into()).into());
        }
        if container {
            if let Err(reason) = escape_sandbox::container_read_only() {
                return Err(EngineError(format!("{refused} : {reason}")).into());
            }
        }
        self.budget_left(task)?;
        let instructions = "You are an independent read-only verifier. Use only the kernel tools. \
            Do not delegate, write files, contact services or request permissions. Report only evidence you observed.";
        let (mut engine, reviewer) = match review {
            Some(config) => {
                let instructions = if config.instructions.is_empty() {
                    instructions.to_owned()
                } else {
                    format!(
                        "{instructions}\n\nReview focus supplied by the caller:\n{}",
                        config.instructions
                    )
                };
                super::review::connect(task, parent, config, &instructions)?
            }
            None => (
                parent.auxiliary(instructions)?,
                json!({"kind":"inherit","engine":parent.id()}),
            ),
        };
        if engine.uses_native_tools() {
            return Err(EngineError(
                "le relecteur doit utiliser les outils du kernel, pas des outils natifs".into(),
            )
            .into());
        }
        engine.set_mode(crate::permissions::PermissionMode::Plan)?;
        let mut config = task.kernel.config.clone();
        config.task_id = format!("{}-{role}", task.id);
        config.scratch_dir = task.scratch.join("runtime").join(role);
        config.sandboxed = true;
        config.read_only = true;
        config.confined_in_container = true;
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
        let different_engine = engine.id() != parent.id();
        // Lend before waiting on another driver: two cross-reviews must not hold
        // each other's last place. Restore on success, error and interruption.
        let lent = if different_engine {
            self.lend_place(task)
        } else {
            None
        };
        let outcome = (|| {
            if task.agents_stop.load(Ordering::SeqCst) {
                return Err(EngineError("vérification interrompue".into()).into());
            }
            let _place = if different_engine {
                Some(self.take_place(task, task.turn, engine.id())?)
            } else {
                None
            };
            engine.start_turn(prompt)?;
            task.spend.start_turn();
            loop {
                if task.agents_stop.load(Ordering::SeqCst) {
                    engine.abandon_turn("interrupted");
                    return Err(HarnessError::Engine(EngineError(
                        "vérification interrompue".into(),
                    )));
                }
                match engine.next(last.take())? {
                    EngineStep::Done => break,
                    EngineStep::Say { text } => {
                        if text.len() > OUTPUT_LIMIT {
                            return Err(EngineError("rapport auxiliaire trop long".into()).into());
                        }
                        said = Some(text);
                    }
                    EngineStep::Usage(usage) => {
                        let output_tokens: u64 = usage.iter().map(|u| u.output).sum();
                        if let Some(stop) = self.engine_usage(task, task.turn, &usage)? {
                            engine.abandon_turn("budget");
                            return Err(stop);
                        }
                        if role == "summary" && output_tokens > 8000 {
                            engine.abandon_turn("summary token limit");
                            return Err(EngineError("résumé au-delà de 8000 jetons".into()).into());
                        }
                    }
                    EngineStep::Delta { .. } => {}
                    EngineStep::Event { kind, payload } => {
                        self.record(
                            &task.id,
                            Some(task.turn),
                            "runtime.auxiliary_event",
                            json!({"role":role,"kind":kind,"payload":payload}),
                        )?;
                    }
                    EngineStep::NativePermission { .. } | EngineStep::NativeTool { .. } => {
                        return Err(
                            EngineError("outil natif interdit en vérification".into()).into()
                        )
                    }
                    EngineStep::UseTool { id, name, input } => {
                        if cells >= cells_limit {
                            engine.abandon_turn("verification cell limit");
                            return Err(EngineError(
                                "limite de cellules de vérification atteinte".into(),
                            )
                            .into());
                        }
                        cells += 1;
                        let code = input["code"]
                            .as_str()
                            .filter(|_| name == "run_code")
                            .ok_or_else(|| EngineError("outil auxiliaire inconnu".into()))?;
                        for path in crate::taint::named_secret_files(code) {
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
                        let mut reader = Reader {
                            output: String::new(),
                        };
                        let result = kernel.exec(code, &mut reader)?;
                        let (output, held) =
                            engine_output(&result, &reader.output, false, &task.secrets.values());
                        for source in held.sources("verification") {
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
            said.ok_or_else(|| EngineError("aucun rapport auxiliaire".into()).into())
        })();
        kernel.shutdown();
        self.take_back_place(task, lent);
        self.record(
            &task.id,
            Some(task.turn),
            "runtime.auxiliary_finished",
            json!({"role":role,"ok":outcome.is_ok(),"cells":cells}),
        )?;
        outcome
    }
}
