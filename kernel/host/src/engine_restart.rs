//! The engine of a session, started again when its process ended (DEV-ESC-100).
//!
//! An engine's process may quit between two turns or during one: a crash, a kill, an
//! update of its program, the machine asleep, out of memory. The turn it was in fails
//! with the cause; the next one starts a new engine, its program chosen again. An engine
//! that keeps its sessions ([`Engine::loads_sessions`]: an ACP agent declaring
//! `loadSession`, Claude Code) loads its own back, as a reopened task does
//! (`orcharness_kernel_core::harness::native_session`); otherwise, or when it refuses, the new
//! engine starts from a recap of the journal. Codex threads stay `ephemeral`: a resumed
//! thread cannot have its tool list checked. The kernel stays: only the engine is new.
//! At most [`MAX_RESTARTS`] in [`RESTART_WINDOW`]; a stop for a cap does not count. The
//! same code runs in the app, `orcharness-kerneld` and `orcharness-kernel-server`, and for workers.
use crate::engines::{self, EngineChoice};
use crate::maintenance::Updates;
use crate::providers::{self, Bound};
use crate::session::engine_notes;
use orcharness_kernel_core::engine::{Engine, ModelChoice};
use orcharness_kernel_core::engine_exit::{
    EngineExit, RestartBudget, MAX_RESTARTS, RESTART_WINDOW,
};
use orcharness_kernel_core::flags::Flags;
use orcharness_kernel_core::harness::native_session;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::{Harness, HarnessError, Task};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod adopted;

/// Longest wait for an update of the engine's program before starting it again: an
/// update is refused during a turn and a turn during an update, so this only covers
/// one begun between the two checks.
const UPDATE_WAIT: Duration = crate::maintenance::UPDATE_TIMEOUT;

/// A reopened task, or an engine started again, on an engine that keeps its sessions goes
/// on in its own: the one it last opened (`native_session`), with the notes its
/// instructions were built with (what removed features left behind added) and its
/// journaled cost as where the next one counts from. One attempt; none, or one refused,
/// leaves the recap the engine was connected with. Says whether it loaded.
fn resume_natively(
    harness: &Harness,
    task: &Task,
    engine_id: &str,
    engine: &mut dyn Engine,
) -> bool {
    let events = match harness.journal().task_events(&task.id) {
        Ok(events) => events,
        Err(error) => {
            eprintln!("[orcharness] native resume not read: {error}");
            return false;
        }
    };
    let Some(native) = native_session(&events, engine_id) else {
        return false;
    };
    // Given before the load, whichever component loads: the only one it gets.
    if let Some(usd) = native.cost {
        engine.set_session_cost(usd);
    }
    let left = orcharness_kernel_core::harness::left_behind(&events);
    let notes = match (native.notes, left.trim()) {
        (notes, "") => notes,
        (Some(notes), left) => Some(format!("{notes}\n\n{left}")),
        (None, left) => Some(left.to_owned()),
    };
    engine.set_loaded_notes(notes);
    // Settled before the engine starts on its session: the SDK bridge reads whether
    // orcharness compacts (`runtime.context`) once, as it starts.
    if task.runtime_options().context && engine.supports_runtime() {
        if let Err(error) = engine.enable_runtime(&task.id) {
            eprintln!("[orcharness] native resume refused: {error}");
            return false;
        }
    }
    if let Err(error) = engine.restore_session(&native.id) {
        eprintln!("[orcharness] native resume refused: {error}");
        return false;
    }
    if let Err(error) = harness.record_engine_session(&task.id, engine) {
        eprintln!("[orcharness] session not journaled: {error}");
    }
    let fact = serde_json::json!({ "sessionId": native.id, "sessionUsd": native.cost });
    if let Err(error) = harness.record_engine_fact(&task.id, engine_id, "resume", fact) {
        eprintln!("[orcharness] native resume not journaled: {error}");
    }
    true
}

/// A conversation an earlier version opened on the CLI's borrowed login goes on with the same
/// subscription only, now signed in to an account of its own. Another one, never chosen for
/// it, gets nothing of the old conversation, native or reconstructed.
fn require_original_account(
    events: &[orcharness_kernel_store::journal::Event],
    engine: &dyn Engine,
) -> Result<(), String> {
    let previous = events
        .iter()
        .rev()
        .take_while(|event| event.kind != "task.engine_changed")
        .find(|event| event.kind == "engine.claude.session")
        .and_then(|event| event.payload["accountBinding"].as_str());
    if previous.is_some_and(|before| engine.native_session_identity().as_deref() != Some(before)) {
        return Err("This conversation belongs to another Claude account. Sign that one in, or explicitly choose another account.".into());
    }
    Ok(())
}

/// What starting the engine of a session takes, kept to start it again.
pub(crate) struct Launch {
    pub engine: EngineChoice,
    /// The provider instance it runs on: its secret values are read again at every start.
    pub bound: Bound,
    pub data_dir: PathBuf,
    pub flags: Flags,
    pub delegates: bool,
    pub workers: bool,
    /// What a worker's engine reads first, its coordinator's note: kept ahead of a recap.
    pub worker_notes: Option<String>,
    pub updates: Arc<Updates>,
}

impl Launch {
    /// Chooses its program again (an update may have changed it), says which, connects.
    /// The instance's secret values are read from the vault and made known to the
    /// harness for `task` first: masked from the engine's first event on.
    fn connect(
        &self,
        harness: &Harness,
        task: &mut Task,
        recap: Option<String>,
        ahead: bool,
    ) -> Result<Box<dyn Engine>, String> {
        harness
            .check_conversation(task)
            .map_err(|e| e.to_string())?;
        let (identity, resolved) = self.bound.identity(&self.data_dir)?;
        providers::mask(harness, task, &self.bound, &resolved)?;
        if self.engine.is_native() && !task.kernel_config().extra_directories.is_empty() {
            return Err("This native engine cannot enforce the session's extraDirectories".into());
        }
        if task.system_binding().is_some() && self.engine.is_native() {
            return Err(
                "This native engine cannot enforce the restrictions of the orchestration system"
                    .into(),
            );
        }
        if task.system_binding().is_some() {
            harness
                .settle_trust(task)
                .map_err(|error| error.to_string())?;
        }
        // Which program runs the engine, said before it starts (DEV-ESC-82): it may be the
        // machine's in a version other than the validated one, or orcharness's copy.
        let program = self.engine.program(&self.data_dir);
        if let Some(program) = &program {
            let journaled = harness.record_engine_fact(
                &task.id,
                self.engine.id(),
                "program",
                program.journal(),
            );
            if let Err(error) = journaled {
                eprintln!("[orcharness] engine program not journaled: {error}");
            }
        }
        // `runtime.context` restores the history itself, which never holds what removed
        // features left behind: the engine reads that here, as it would in the recap.
        let recap = match recap.filter(|text| !text.is_empty()) {
            Some(_) if task.runtime_options().context => {
                let events = harness
                    .journal()
                    .task_events(&task.id)
                    .map_err(|e| e.to_string())?;
                Some(format!(
                    "Conversation history is restored separately. The Python kernel may be new: inspect its state before relying on earlier variables. Never replay past actions to recreate variables.{}",
                    orcharness_kernel_core::harness::left_behind(&events)
                ))
            }
            recap => recap,
        };
        let notes = match (&self.worker_notes, recap) {
            (Some(notes), Some(recap)) => Some(format!("{notes}\n\n{recap}")),
            (notes, recap) => recap.or_else(|| notes.clone()),
        };
        // Each engine with the rules it reads natively (its user file, its project file).
        let rules_for = orcharness_kernel_core::harness::RulesFor::of(self.engine.id());
        let context = match self.engine.id() == "claude" && engines::short_prompt(&self.flags) {
            true => task.short_context(rules_for),
            false => task.project_context(rules_for),
        };
        // Servers with `codemode: false` are reached now: their tools are the engine's own.
        let mcp_tools = harness.native_mcp_tools(task).map_err(|e| e.to_string())?;
        #[cfg(feature = "orchestration")]
        let mcp_tools = {
            let mut tools = mcp_tools;
            tools.extend(
                harness
                    .mission_report_tool(&task.id)
                    .map_err(|e| e.to_string())?,
            );
            tools
        };
        let mut engine = engines::connect_ahead(
            self.engine,
            &identity,
            &self.data_dir,
            &self.flags,
            &task.worktree.path,
            engine_notes(
                notes,
                task.worktree.repo == task.worktree.path && !task.in_repository(),
                task.mode(),
            ),
            context,
            self.delegates,
            self.workers,
            task.has_mcp(),
            task.host_command_available(task.mode()),
            mcp_tools,
            program,
            ahead,
            true,
            // The task's own searches go through the harness, which may ask.
            false,
        )?;
        // Where its model acts, checked against the engine itself, then journaled at every
        // start beside its program (`engine.<id>.isolation`): a mismatch refuses the
        // session before any turn, never labels a native one kernel-isolated.
        let isolation = self.engine.confirm_isolation(engine.uses_native_tools())?;
        harness
            .record_engine_fact(
                &task.id,
                self.engine.id(),
                "isolation",
                serde_json::json!({ "isolation": isolation }),
            )
            .map_err(|e| e.to_string())?;
        engine.bind_task(&task.id).map_err(|e| e.to_string())?;
        for secret in engine.known_secrets() {
            harness
                .add_known_secrets(task, "native runtime", std::iter::once(&secret))
                .map_err(|e| e.to_string())?;
        }
        Ok(engine)
    }
}

/// The model choice last journaled (`task.model_selected`) for `engine`, if any and not
/// refused since (`engine.<id>.model_not_restored`: back to the engine's defaults).
pub(crate) fn journaled_model(
    events: &[orcharness_kernel_store::journal::Event],
    engine: &str,
) -> Result<Option<ModelChoice>, String> {
    let refused = format!("engine.{engine}.model_not_restored");
    let Some(event) = events.iter().rev().find(|e| {
        e.kind == refused || (e.kind == "task.model_selected" && e.payload["engine"] == engine)
    }) else {
        return Ok(None);
    };
    if event.kind == refused {
        return Ok(None);
    }
    serde_json::from_value(event.payload.clone())
        .map(Some)
        .map_err(|e| format!("journaled model unreadable: {e}"))
}

/// The model a session's turns run on, decided in [`LiveEngine::run_turn`] or on a restart.
/// A choice the engine refuses, journaled or named,
/// never stays the session's: it goes back to the engine's defaults.
struct Models {
    /// The engine's id in the journal (`task.model_selected`, `engine.<id>.*`).
    id: &'static str,
    /// What a turn that names no model runs on: the last one journaled for this engine
    /// (`task.model_selected`), or named since; `None`: the engine's defaults.
    session: Option<ModelChoice>,
    /// What the running engine was last set to.
    applied: Option<ModelChoice>,
}

impl Models {
    /// Sets `engine` to `choice`; what it runs on is unknown until that succeeds.
    fn apply(&mut self, engine: &mut dyn Engine, choice: &ModelChoice) -> Result<(), String> {
        if !choice.model_context.is_default() && !matches!(self.id, "codex" | "claude") {
            return Err("this engine has no configurable context".into());
        }
        self.applied = None;
        engine.set_model(choice).map_err(|e| e.to_string())?;
        self.applied = Some(choice.clone());
        Ok(())
    }

    /// The model of the next turn: `named`, the one the turn names, journaled once the
    /// engine accepts it, for it and the next ones; otherwise the session's own, whose
    /// refusal never blocks the turn: it runs on the engine's defaults. A named one the
    /// engine refuses fails the turn, and the session goes back to the defaults too.
    fn choose(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        engine: &mut dyn Engine,
        named: Option<ModelChoice>,
    ) -> Result<(), String> {
        let Some(choice) = named else {
            return self.apply_session(harness, task, engine);
        };
        if self.id == "claude"
            && self
                .applied
                .as_ref()
                .and_then(|applied| applied.model.as_deref())
                != choice.model.as_deref()
        {
            let name = choice.model.as_deref().unwrap_or("default");
            harness
                .note_claude_model_change(&task.id, name, engine.resolved_model(&choice).as_deref())
                .map_err(|error| error.to_string())?;
        }
        if let Err(error) = self.apply(engine, &choice) {
            self.refused(harness, task, engine, &choice, &error)?;
            return Err(error);
        }
        if engine.confirms_model_in_turn() {
            task.await_requested_model(choice);
            return Ok(());
        }
        self.session = Some(choice.clone());
        // Kept by the task too: its workers and sub-agents on this engine run on the
        // same model and effort unless they name another.
        task.set_model(&choice);
        harness
            .journal()
            .append(
                &task.id,
                None,
                "task.model_selected",
                choice.selection(self.id),
            )
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// Puts `engine` on the session's model, for a turn that names none.
    fn apply_session(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        engine: &mut dyn Engine,
    ) -> Result<(), String> {
        let choice = self.session.clone().unwrap_or_default();
        if (self.session.is_some() || self.applied.is_some())
            && self.applied.as_ref() != Some(&choice)
        {
            if let Err(error) = self.apply(engine, &choice) {
                return self.refused(harness, task, engine, &choice, &error);
            }
        }
        task.set_model(&choice);
        Ok(())
    }

    /// `choice` refused (a model gone from the engine's catalog, an effort it does not
    /// expose): the engine and the session go back to the defaults for model and effort,
    /// even after the engine accepted one of them, and `engine.<id>.model_not_restored`
    /// says what was refused and what is kept. A reopened session reads it as no choice.
    fn refused(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        engine: &mut dyn Engine,
        choice: &ModelChoice,
        error: &str,
    ) -> Result<(), String> {
        self.session = None;
        let kept = ModelChoice::default();
        self.apply(engine, &kept)?;
        task.set_model(&kept);
        harness
            .record_engine_fact(
                &task.id,
                self.id,
                "model_not_restored",
                serde_json::json!({"model": choice.model, "effort": choice.effort,
                    "fast": choice.fast, "error": error,
                    "kept": {"model": kept.model, "effort": kept.effort, "fast": kept.fast}}),
            )
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

/// The engine of one session, and the restarts it had.
pub(crate) struct LiveEngine {
    launch: Launch,
    engine: Option<Box<dyn Engine>>,
    /// Why a new engine is needed while none runs: the end of the last one, or the
    /// failure of its restart, which counts as a crash.
    ended: Option<EngineExit>,
    budget: RestartBudget,
    models: Models,
    /// The folder went back or moved under an open task ([`Self::end_conversation`]): the
    /// next turn starts a new engine from the recap, which is no restart.
    renew: bool,
    /// The mode a reopened Claude process was prepared in, until it sends its first turn.
    prepared_resume_mode: Option<PermissionMode>,
}

impl LiveEngine {
    /// The first engine of the session; `recap`: what came before, for a reopened task.
    /// `ahead`: the session is prepared ahead of its first message and [`Self::warm`]
    /// follows, so the engine may start that while it connects.
    pub fn start(
        harness: &Harness,
        task: &mut Task,
        launch: Launch,
        recap: Option<String>,
        ahead: bool,
    ) -> Result<Self, String> {
        let reopened = recap.is_some();
        if reopened {
            // Its close may not have ended (the app quit first): what it barred goes now.
            if let Err(error) = harness.forget_barred_sessions(&task.id) {
                eprintln!("[orcharness] transcripts not deleted: {error}");
            }
        }
        let adopted = adopted::connect(&launch, harness, task, recap.clone())?;
        let ordinary = adopted.is_none();
        let mut engine = match adopted {
            Some(adopted) => adopted.engine,
            // A session loaded again needs an engine that has started nothing yet.
            None => launch.connect(harness, task, recap, ahead && !reopened)?,
        };
        // A reopened session goes on with the model and effort last chosen on this
        // engine, set with its first turn that names none.
        let events = harness
            .journal()
            .task_events(&task.id)
            .map_err(|e| e.to_string())?;
        let id = launch.engine.id();
        let session = journaled_model(&events, id)?;
        if reopened {
            require_original_account(&events, engine.as_ref())?;
            if ordinary && engine.loads_sessions() {
                resume_natively(harness, task, id, engine.as_mut());
            }
        }
        let prepared_resume_mode =
            (reopened && id == "claude" && engine.loads_sessions()).then(|| task.mode());
        Ok(Self {
            launch,
            engine: Some(engine),
            ended: None,
            renew: false,
            prepared_resume_mode,
            budget: RestartBudget::default(),
            models: Models {
                id,
                session,
                applied: None,
            },
        })
    }

    /// For a session prepared ahead of its first message (`harness_prepare`): the engine
    /// starts what it can without a prompt ([`Engine::warm`]). A failure is only logged:
    /// the first turn starts the engine as it always did, and says why if it cannot.
    /// The session it opened is journaled now, whatever its first turn does.
    pub fn warm(&mut self, harness: &Harness, task: &Task) {
        if let Some(engine) = self.engine.as_mut() {
            if let Err(error) = engine.warm() {
                eprintln!(
                    "[orcharness] {} not started in advance: {error}",
                    self.launch.engine.name()
                );
            }
            if let Err(error) = harness.record_engine_session(&task.id, engine.as_ref()) {
                eprintln!("[orcharness] session not journaled: {error}");
            }
        }
    }

    /// The engine for the next turn: a new one, from a recap, when the process of the
    /// last one ended, within the budget. Refused: a message that says what to do.
    pub fn ready(&mut self, harness: &Harness, task: &mut Task) -> Result<&mut dyn Engine, String> {
        harness
            .check_conversation(task)
            .map_err(|e| e.to_string())?;
        if self
            .prepared_resume_mode
            .is_some_and(|mode| mode != task.mode())
        {
            // A recovered admission can run in a tighter mode than the resume request.
            // Discard the process prepared with the other mode's static system notes.
            self.end_conversation();
        }
        if let Some(exit) = self.engine.as_mut().and_then(|engine| engine.exited()) {
            self.ended(harness, task, None, exit);
        }
        if self.engine.is_none() && self.renew {
            self.renewed(harness, task)?;
        }
        if self.engine.is_none() {
            self.restart(harness, task)?;
        }
        Ok(self
            .engine
            .as_deref_mut()
            .expect("an engine runs or the restart failed"))
    }

    /// A checkpoint restored or a rebase on the open task: the conversation the engine holds
    /// has turns whose files are gone or moved. The engine ends now, with its native
    /// session, which the journal never offers again (`native_session`); the next turn
    /// starts a new one from the recap.
    pub fn end_conversation(&mut self) {
        self.prepared_resume_mode = None;
        self.engine = None;
        self.ended = None;
        self.renew = true;
    }

    pub(crate) fn execution_confirmed_stopped(&self) -> bool {
        self.engine
            .as_ref()
            .is_none_or(|engine| engine.execution_confirmed_stopped())
    }

    /// An edit between turns already dropped the previous process (`renew`).
    /// A process that disappeared for an unknown reason gives no such proof.
    pub(crate) fn supports_fresh(&self) -> bool {
        crate::session::fresh::supported(&self.launch.flags)
            && self.engine.as_ref().map_or(self.renew, |engine| {
                engine.supports_runtime() && !engine.uses_native_tools()
            })
    }

    /// The engine the session runs on now, and its provider instance.
    pub fn running(&self) -> (EngineChoice, &Bound) {
        (self.launch.engine, &self.launch.bound)
    }

    pub(crate) fn current(&self) -> Option<&dyn Engine> {
        self.engine.as_deref()
    }

    /// Whether the engine has the worker tools (`spawn_task`, `wait`, `result`).
    pub fn has_workers(&self) -> bool {
        self.launch.workers
    }

    /// Switches the session to `engine` on `bound` between two turns, in place: the task,
    /// its kernel, worktree, cards and budget stay; only the engine is new. The new one is
    /// connected first, from `recap`, and started (its process, its empty conversation:
    /// [`Engine::warm`], no model request) so that a missing program or a refused sign-in
    /// shows here; `model`, the one the switching message names, is handed to it before
    /// anything else, and its refusal refuses the switch. Only then does the old engine
    /// end (its process stopped by its drop), and the session's model become the last one
    /// journaled for the new engine, or its defaults. A failure leaves the old engine
    /// running, untouched.
    pub fn switch(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        engine: EngineChoice,
        bound: Bound,
        recap: String,
        model: Option<&ModelChoice>,
    ) -> Result<(), String> {
        let launch = Launch {
            engine,
            bound,
            data_dir: self.launch.data_dir.clone(),
            flags: self.launch.flags.clone(),
            delegates: self.launch.delegates,
            workers: self.launch.workers,
            worker_notes: self.launch.worker_notes.clone(),
            updates: Arc::clone(&self.launch.updates),
        };
        launch.wait_for_update()?;
        // `runtime.context` sets the engine up in its first turn: nothing started before it.
        let warm = !task.runtime_options().context;
        let mut next = launch.connect(harness, task, Some(recap), false)?;
        // Codex sets these limits at thread creation. Other engines must be
        // running to validate a requested effort before committing the switch.
        let early = engine.id() == "codex" && model.is_some_and(|c| !c.model_context.is_default());
        if let Some(choice) = model.filter(|_| early) {
            next.set_model(choice).map_err(|error| error.to_string())?;
        }
        if warm {
            next.warm().map_err(|e| e.to_string())?;
            if let Err(error) = harness.record_engine_session(&task.id, next.as_ref()) {
                eprintln!("[orcharness] session not journaled: {error}");
            }
        }
        if let Some(choice) = model.filter(|_| !early) {
            if !choice.model_context.is_default() && !matches!(engine.id(), "claude") {
                return Err("this engine has no configurable context".into());
            }
            next.set_model(choice).map_err(|error| {
                format!(
                    "{} refuses the chosen model or effort ({error}): choose one of this \
                     engine, or name none for its default settings",
                    engine.name()
                )
            })?;
        }
        let events = harness
            .journal()
            .task_events(&task.id)
            .map_err(|e| e.to_string())?;
        let session = journaled_model(&events, engine.id())?;
        // What its workers and sub-agents inherit: never a model of the engine before.
        let inherited = model
            .cloned()
            .or_else(|| session.clone())
            .unwrap_or_default();
        task.set_model(&inherited);
        // The old engine's process ends here, with its conversation.
        self.engine = Some(next);
        self.launch = launch;
        self.prepared_resume_mode = None;
        self.ended = None;
        self.renew = false;
        self.budget = RestartBudget::default();
        self.models = Models {
            id: engine.id(),
            session,
            applied: model.cloned(),
        };
        Ok(())
    }

    /// A prepared session whose first message turned off a server whose native tools its
    /// engine got (`mcpDisabled`): a new engine before that message, with nothing before
    /// it, that lists the tools again without them. Failed: the next turn starts one.
    pub fn start_over(&mut self, harness: &Harness, task: &mut Task) -> Result<(), String> {
        self.engine = None;
        self.models.applied = None;
        let mut engine = self.launch.connect(harness, task, None, false)?;
        self.models.apply_session(harness, task, engine.as_mut())?;
        self.engine = Some(engine);
        Ok(())
    }

    /// The engine after [`Self::end_conversation`]: a new session from the recap that says
    /// why, on the session's model. A failure is said and tried again at the next message.
    fn renewed(&mut self, harness: &Harness, task: &mut Task) -> Result<(), String> {
        let events = harness
            .journal()
            .task_events(&task.id)
            .map_err(|e| e.to_string())?;
        let recap = orcharness_kernel_core::harness::renewed_recap(&events);
        let fresh = recap.is_empty();
        self.models.applied = None;
        let mut engine = adopted::connect(&self.launch, harness, task, Some(recap.clone()))
            .and_then(|adopted| match adopted {
                Some(adopted) => Ok(adopted.engine),
                None => self.launch.connect(harness, task, Some(recap), false),
            })
            .map_err(|error| {
                if fresh {
                    return format!(
                        "{} could not start a fresh conversation ({error}). The next message tries again.",
                        self.launch.engine.name()
                    );
                }
                format!(
                    "{} could not start again after the folder restore ({error}). The \
                     next message tries again.",
                    self.launch.engine.name()
                )
            })?;
        require_original_account(&events, engine.as_ref())?;
        self.models.apply_session(harness, task, engine.as_mut())?;
        self.engine = Some(engine);
        self.renew = false;
        Ok(())
    }

    /// The model the composer shows, for a session prepared ahead of its first message:
    /// the engine starts on it, and the turns that name none go on with it.
    pub fn prepare_model(&mut self, choice: &ModelChoice) -> Result<(), String> {
        self.models.session = Some(choice.clone());
        match self.engine.as_deref_mut() {
            Some(engine) => self.models.apply(engine, choice),
            None => Ok(()),
        }
    }

    /// A Codex thread's limits are immutable. Keep the task, kernel and journal.
    /// Open its replacement before dropping the old engine. A rejected limit
    /// must leave the working conversation available for a corrected choice.
    fn prepare_context(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        choice: &ModelChoice,
    ) -> Result<(), String> {
        if !self
            .engine
            .as_ref()
            .is_some_and(|engine| engine.needs_context_restart(choice))
        {
            return Ok(());
        }
        let events = harness
            .journal()
            .task_events(&task.id)
            .map_err(|e| e.to_string())?;
        let recap =
            (task.turn() > 0).then(|| orcharness_kernel_core::harness::restart_recap(&events));
        self.launch.wait_for_update()?;
        // Its conversation goes with it, for a task that took one in.
        let mut next = match adopted::connect(&self.launch, harness, task, recap.clone())? {
            Some(adopted) => adopted.engine,
            None => self.launch.connect(harness, task, recap, false)?,
        };
        require_original_account(&events, next.as_ref())?;
        next.set_model(choice).map_err(|e| e.to_string())?;
        if !task.runtime_options().context {
            next.warm().map_err(|e| e.to_string())?;
        }
        harness
            .record_engine_fact(
                &task.id,
                self.models.id,
                "context_changed",
                serde_json::json!({"recap":task.turn()>0, "modelContext":choice.model_context}),
            )
            .map_err(|e| e.to_string())?;
        self.engine = Some(next);
        self.models.applied = Some(choice.clone());
        Ok(())
    }

    /// Runs the next turn, sent once, with the images the user joined to it
    /// (given to the engine and taken back when the turn fails, [`crate::session::run_with_images`]).
    /// When the engine refused its model as the turn started ([`HarnessError::ModelRefused`]), the
    /// turn fails saying so, and the session goes back to the engine's defaults: the next
    /// message without a model runs.
    pub fn run_turn(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        mut turn: crate::attachments::Turn,
        admission: Option<&str>,
        automatic: bool,
    ) -> Result<(), String> {
        self.ready(harness, task)?;
        if let Some(choice) = turn
            .model
            .as_ref()
            .or(self.models.session.as_ref())
            .cloned()
        {
            self.prepare_context(harness, task, &choice)?;
        }
        let engine = self.engine.as_deref_mut().expect("ready above");
        self.models
            .choose(harness, task, engine, turn.model.take())?;
        let ran =
            crate::session::run_with_images(harness, task, engine, turn, admission, automatic);
        self.prepared_resume_mode = None;
        if let Some(choice) = task.take_confirmed_model() {
            self.models.session = Some(choice);
        }
        let Err(error) = ran else {
            return Ok(());
        };
        if let HarnessError::ModelRefused { cause, .. } = &error {
            let engine = self.engine.as_deref_mut().expect("the engine ran");
            let refused = self.models.applied.clone().unwrap_or_default();
            self.models
                .refused(harness, task, engine, &refused, &cause.to_string())?;
        }
        Err(error.to_string())
    }

    pub fn compact(&mut self, harness: &Harness, task: &mut Task) -> Result<(), String> {
        let engine = self.ready(harness, task)?;
        harness
            .compact_idle_task(task, engine)
            .map_err(|error| error.to_string())
    }

    /// After a failed turn: when the engine's process ended during it, the turn's error
    /// names the cause and the restart to come. The journal says it too.
    pub fn failed_turn(&mut self, harness: &Harness, task: &Task, error: String) -> String {
        let Some(exit) = self.engine.as_mut().and_then(|engine| engine.exited()) else {
            return error;
        };
        let summary = exit.summary();
        // Stopped by orcharness (a cap, a refusal): the turn's error already says why.
        let by_orcharness = exit.code.is_none() && exit.signal.is_none();
        let loads = self.engine.as_ref().is_some_and(|e| e.loads_sessions());
        self.ended(harness, task, Some(task.turn()), exit);
        if by_orcharness {
            return if self.launch.engine.is_native() {
                format!("{error} ({summary})")
            } else {
                error
            };
        }
        let resume = if loads {
            "in its conversation, or with a summary of the previous turns if it cannot \
             resume it"
        } else {
            "with a summary of the previous turns"
        };
        format!(
            "{} stopped during the turn ({summary}). The next message starts it again, \
             {resume}.",
            self.launch.engine.name()
        )
    }

    /// The process ended: said once in the journal, and nothing is left of it.
    fn ended(&mut self, harness: &Harness, task: &Task, turn: Option<u32>, exit: EngineExit) {
        let engine = self.launch.engine.id();
        if let Err(error) = harness.record_engine_exit(&task.id, turn, engine, &exit) {
            eprintln!("[orcharness] engine end not journaled: {error}");
        }
        self.engine = None;
        self.ended = Some(exit);
    }

    fn restart(&mut self, harness: &Harness, task: &mut Task) -> Result<(), String> {
        let (id, name) = (self.launch.engine.id(), self.launch.engine.name());
        let minutes = RESTART_WINDOW.as_secs() / 60;
        self.wait_for_update()?;
        let exit = self.ended.clone().unwrap_or_default();
        let restart = match self.budget.admit(&exit, Instant::now()) {
            Ok(restart) => restart,
            Err(recent) => {
                if let Err(error) = harness.record_engine_restart_refusal(&task.id, id, recent) {
                    eprintln!("[orcharness] refused restart not journaled: {error}");
                }
                return Err(format!(
                    "{name} was already restarted {recent} times in {minutes} min: orcharness does not \
                     restart it for now. Try again in a few minutes, or choose another \
                     engine or account in the model picker (resume with a summary)."
                ));
            }
        };
        let recap = harness
            .engine_restart_recap(&task.id)
            .map_err(|e| e.to_string())?;
        self.models.applied = None;
        let started = adopted::connect(&self.launch, harness, task, Some(recap.clone()))
            .and_then(|adopted| match adopted {
                Some(adopted) => Ok((adopted.engine, Some(adopted.loaded))),
                None => self
                    .launch
                    .connect(harness, task, Some(recap.clone()), false)
                    .map(|engine| (engine, None)),
            })
            .and_then(|(mut engine, adopted)| {
                let events = harness
                    .journal()
                    .task_events(&task.id)
                    .map_err(|error| error.to_string())?;
                require_original_account(&events, engine.as_ref())?;
                let native = adopted.unwrap_or_else(|| {
                    engine.loads_sessions() && resume_natively(harness, task, id, engine.as_mut())
                });
                self.models
                    .apply_session(harness, task, engine.as_mut())
                    .map(|()| (engine, native))
            });
        match started {
            Ok((engine, native)) => {
                let recap = (!native).then_some(recap.as_str());
                if let Err(error) = harness.record_engine_restart(&task.id, id, &restart, recap) {
                    eprintln!("[orcharness] engine restart not journaled: {error}");
                }
                self.engine = Some(engine);
                self.ended = None;
                Ok(())
            }
            Err(error) => {
                if let Err(journal) =
                    harness.record_engine_restart_failure(&task.id, id, &restart, &error)
                {
                    eprintln!("[orcharness] failed restart not journaled: {journal}");
                }
                self.ended = Some(EngineExit::stopped(&error, false));
                Err(format!(
                    "{name} could not be restarted ({error}). The next message tries again, \
                     at most {MAX_RESTARTS} times in {minutes} min."
                ))
            }
        }
    }

    /// An update of the engine's program runs: the new engine waits for its program.
    fn wait_for_update(&self) -> Result<(), String> {
        self.launch.wait_for_update()
    }
}

impl Launch {
    /// An update of this engine's program runs: its start waits for the program.
    fn wait_for_update(&self) -> Result<(), String> {
        let (id, deadline) = (self.engine.runtime().id(), Instant::now() + UPDATE_WAIT);
        while self.updates.updating(id) {
            if Instant::now() >= deadline {
                return Err(format!(
                    "the update of {} is still running: try again once it is done",
                    self.engine.name()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests;
