//! The engine of a session, started again when its process ended (DEV-ESC-100).
//!
//! An engine's process may quit between two turns or during one: a crash, a kill, an
//! update of its program, the machine asleep, out of memory. The turn it was in fails
//! with the cause; the next one starts a new engine, its program chosen again, from a
//! recap of the journal. No engine can take its conversation back natively: termorcharness
//! starts Codex threads `ephemeral`, Claude Code with `--no-session-persistence`, and
//! an ACP agent in a new session. The kernel stays: only the engine is new.
//! At most [`MAX_RESTARTS`] in [`RESTART_WINDOW`]; a stop for a cap does not count. The
//! same code runs in the app, `termorcharnessd` and `termorcharness-server`, and for workers.
use crate::engines::{self, EngineChoice};
use crate::maintenance::Updates;
use crate::providers::{self, Bound};
use crate::session::engine_notes;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use termorcharness_core::engine::{Engine, ModelChoice};
use termorcharness_core::engine_exit::{EngineExit, RestartBudget, MAX_RESTARTS, RESTART_WINDOW};
use termorcharness_core::flags::Flags;
use termorcharness_core::{Harness, Task};

/// Longest wait for an update of the engine's program before starting it again: an
/// update is refused during a turn and a turn during an update, so this only covers
/// one begun between the two checks.
const UPDATE_WAIT: Duration = crate::maintenance::UPDATE_TIMEOUT;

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
        let (identity, resolved) = self.bound.identity(&self.data_dir)?;
        providers::mask(harness, task, &self.bound, &resolved)?;
        if task.system_binding().is_some() && self.engine.is_native() {
            return Err(
                "Ce moteur natif ne peut pas appliquer les restrictions du système d’orchestration"
                    .into(),
            );
        }
        if task.system_binding().is_some() {
            harness
                .settle_trust(task)
                .map_err(|error| error.to_string())?;
        }
        if self.engine.is_native() {
            let settings = crate::opencode_native::settings::load(&self.data_dir)?;
            for (name, value) in
                crate::opencode_native::settings::secrets(&self.data_dir, &settings)?
            {
                harness
                    .add_known_secrets(task, &name, std::iter::once(&value))
                    .map_err(|e| e.to_string())?;
            }
        }
        // Which program runs the engine, said before it starts (DEV-ESC-82): it may be the
        // machine's in a version other than the validated one, or termorcharness's copy.
        let program = self.engine.program(&self.data_dir);
        if let Some(program) = &program {
            let journaled = harness.record_engine_fact(
                &task.id,
                self.engine.id(),
                "program",
                program.journal(),
            );
            if let Err(error) = journaled {
                eprintln!("[termorcharness] programme du moteur non journalisé : {error}");
            }
        }
        // `runtime.context` restores the history itself, which never holds what removed
        // features left behind: the engine reads that here, as it would in the recap.
        let recap = match recap {
            Some(_)
                if self
                    .flags
                    .on(termorcharness_core::flags::Flag::RuntimeContext) =>
            {
                let events = harness
                    .journal()
                    .task_events(&task.id)
                    .map_err(|e| e.to_string())?;
                Some(format!(
                    "Conversation history is restored separately. The Python kernel may be new: inspect its state before relying on earlier variables. Never replay past actions to recreate variables.{}",
                    termorcharness_core::harness::left_behind(&events)
                ))
            }
            recap => recap,
        };
        let notes = match (&self.worker_notes, recap) {
            (Some(notes), Some(recap)) => Some(format!("{notes}\n\n{recap}")),
            (notes, recap) => recap.or_else(|| notes.clone()),
        };
        // Each engine with the rules it reads natively (its user file, its project file).
        let rules_for = termorcharness_core::harness::RulesFor::of(self.engine.id());
        let context = task.project_context(rules_for);
        let mut engine = engines::connect_ahead(
            self.engine,
            &identity,
            &self.data_dir,
            &self.flags,
            &task.worktree.path,
            engine_notes(notes, task.worktree.repo == task.worktree.path, task.mode()),
            context,
            self.delegates,
            self.workers,
            task.has_mcp(),
            program,
            ahead,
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

/// The model choice last journaled (`task.model_selected`) for `engine`, if any.
pub(crate) fn journaled_model(
    events: &[termorcharness_store::journal::Event],
    engine: &str,
) -> Result<Option<ModelChoice>, String> {
    let Some(event) = events
        .iter()
        .rev()
        .find(|e| e.kind == "task.model_selected" && e.payload["engine"] == engine)
    else {
        return Ok(None);
    };
    let field = |name: &str| {
        serde_json::from_value(event.payload[name].clone())
            .map_err(|e| format!("modèle journalisé illisible : {e}"))
    };
    Ok(Some(ModelChoice {
        model: field("model")?,
        effort: field("effort")?,
        fast: field("fast")?,
    }))
}

/// The model a session's turns run on, decided here alone ([`LiveEngine::choose_model`],
/// [`LiveEngine::run_turn`], a restart).
struct Models {
    /// What a turn that names no model runs on: the last one journaled for this engine
    /// (`task.model_selected`), or named since; `None`: the engine's defaults.
    session: Option<ModelChoice>,
    /// `session` is the journaled choice and no message ran on it yet: a refusal of it
    /// falls back once to the engine's defaults ([`Models::fall_back`]).
    unproven: bool,
    /// What the running engine was last set to.
    applied: Option<ModelChoice>,
}

impl Models {
    /// Sets `engine` to `choice`; what it runs on is unknown until that succeeds.
    fn apply(&mut self, engine: &mut dyn Engine, choice: &ModelChoice) -> Result<(), String> {
        self.applied = None;
        engine.set_model(choice).map_err(|e| e.to_string())?;
        self.applied = Some(choice.clone());
        Ok(())
    }

    /// Puts `engine` on the session's model, for a turn that names none. A refusal of the
    /// journaled one never blocks the session: it falls back.
    fn apply_session(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        engine: &mut dyn Engine,
    ) -> Result<(), String> {
        let Some(choice) = self.session.clone() else {
            return Ok(());
        };
        if self.applied.as_ref() != Some(&choice) {
            if let Err(error) = self.apply(engine, &choice) {
                if !self.unproven {
                    return Err(error);
                }
                return self.fall_back(harness, task, engine, &error);
            }
        }
        task.set_model(&choice);
        Ok(())
    }

    /// The journaled model or effort refused (a model gone from the engine's catalog, an
    /// effort it does not expose), at its setting or before the message was sent: the
    /// engine goes back to its defaults for both, even after accepting one of them, and
    /// `engine.<id>.model_not_restored` says what was refused and what is kept.
    fn fall_back(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        engine: &mut dyn Engine,
        error: &str,
    ) -> Result<(), String> {
        let refused = self.session.take().unwrap_or_default();
        self.unproven = false;
        let kept = ModelChoice::default();
        self.apply(engine, &kept)?;
        task.set_model(&kept);
        harness
            .record_engine_fact(
                &task.id,
                engine.id(),
                "model_not_restored",
                serde_json::json!({"model": refused.model, "effort": refused.effort,
                    "fast": refused.fast, "error": error,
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
        let engine = launch.connect(harness, task, recap, ahead)?;
        // A reopened session goes on with the model and effort last chosen on this
        // engine, set with its first turn that names none.
        let events = harness
            .journal()
            .task_events(&task.id)
            .map_err(|e| e.to_string())?;
        let session = journaled_model(&events, launch.engine.id())?;
        Ok(Self {
            launch,
            engine: Some(engine),
            ended: None,
            budget: RestartBudget::default(),
            models: Models {
                unproven: session.is_some(),
                session,
                applied: None,
            },
        })
    }

    /// For a session prepared ahead of its first message (`harness_prepare`): the engine
    /// starts what it can without a prompt ([`Engine::warm`]). A failure is only logged:
    /// the first turn starts the engine as it always did, and says why if it cannot.
    pub fn warm(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            if let Err(error) = engine.warm() {
                eprintln!(
                    "[termorcharness] {} non démarré d’avance : {error}",
                    self.launch.engine.name()
                );
            }
        }
    }

    /// The engine for the next turn: a new one, from a recap, when the process of the
    /// last one ended, within the budget. Refused: a message that says what to do.
    pub fn ready(&mut self, harness: &Harness, task: &mut Task) -> Result<&mut dyn Engine, String> {
        if let Some(exit) = self.engine.as_mut().and_then(|engine| engine.exited()) {
            self.ended(harness, task, None, exit);
        }
        if self.engine.is_none() {
            self.restart(harness, task)?;
        }
        Ok(self
            .engine
            .as_deref_mut()
            .expect("an engine runs or the restart failed"))
    }

    /// The model of the next turn, after [`Self::ready`]: `named`, the one the turn names,
    /// for it and the next ones, journaled; otherwise the session's own. Kept even when
    /// the running engine refuses it: an engine started again takes it.
    pub fn choose_model(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        named: Option<ModelChoice>,
    ) -> Result<(), String> {
        let Some(engine) = self.engine.as_deref_mut() else {
            return Err("aucun moteur ne tourne".into());
        };
        let Some(choice) = named else {
            return self.models.apply_session(harness, task, engine);
        };
        self.models.session = Some(choice.clone());
        self.models.unproven = false;
        self.models.apply(engine, &choice)?;
        // Kept by the task too: its workers and sub-agents on this engine run on the
        // same model and effort unless they name another.
        task.set_model(&choice);
        harness
            .journal()
            .append(
                &task.id,
                None,
                "task.model_selected",
                serde_json::json!({"engine": self.launch.engine.id(), "model": choice.model,
                    "effort": choice.effort, "fast": choice.fast}),
            )
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// The model the composer shows, for a session prepared ahead of its first message:
    /// the engine starts on it, and the turns that name none go on with it.
    pub fn prepare_model(&mut self, choice: &ModelChoice) -> Result<(), String> {
        self.models.session = Some(choice.clone());
        self.models.unproven = false;
        match self.engine.as_deref_mut() {
            Some(engine) => self.models.apply(engine, choice),
            None => Ok(()),
        }
    }

    /// Runs `prompt` as the next turn. When the engine refused the journaled model before
    /// the message was sent ([`Task::message_sent`]), it falls back to its defaults and
    /// the same turn runs again, once.
    pub fn run_turn(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        prompt: &str,
        admission: Option<&str>,
    ) -> Result<(), String> {
        let ran = self.run_once(harness, task, prompt, admission);
        let unproven = std::mem::replace(&mut self.models.unproven, false);
        match ran {
            Err(error) if unproven && task.message_sent() == Some(false) => {
                let Some(engine) = self.engine.as_deref_mut() else {
                    return Err(error);
                };
                self.models.fall_back(harness, task, engine, &error)?;
                self.run_once(harness, task, prompt, admission)
            }
            // Not sent: the journaled model is still to be tried.
            ran => {
                self.models.unproven = unproven && task.message_sent().is_none();
                ran
            }
        }
    }

    fn run_once(
        &mut self,
        harness: &Harness,
        task: &mut Task,
        prompt: &str,
        admission: Option<&str>,
    ) -> Result<(), String> {
        let engine = self.ready(harness, task)?;
        harness
            .run_admitted_turn(task, prompt, engine, admission)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// After a failed turn: when the engine's process ended during it, the turn's error
    /// names the cause and the restart to come. The journal says it too.
    pub fn failed_turn(&mut self, harness: &Harness, task: &Task, error: String) -> String {
        let Some(exit) = self.engine.as_mut().and_then(|engine| engine.exited()) else {
            return error;
        };
        let summary = exit.summary();
        // Stopped by termorcharness (a cap, a refusal): the turn's error already says why.
        let by_termorcharness = exit.code.is_none() && exit.signal.is_none();
        self.ended(harness, task, Some(task.turn()), exit);
        if by_termorcharness {
            return if self.launch.engine.is_native() {
                format!("{error} ({summary})")
            } else {
                error
            };
        }
        format!(
            "{} s’est arrêté pendant le tour ({summary}). Le prochain message le relance, \
             avec un résumé des tours précédents.",
            self.launch.engine.name()
        )
    }

    /// The process ended: said once in the journal, and nothing is left of it.
    fn ended(&mut self, harness: &Harness, task: &Task, turn: Option<u32>, exit: EngineExit) {
        let engine = self.launch.engine.id();
        if let Err(error) = harness.record_engine_exit(&task.id, turn, engine, &exit) {
            eprintln!("[termorcharness] fin du moteur non journalisée : {error}");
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
                    eprintln!("[termorcharness] relance refusée non journalisée : {error}");
                }
                return Err(format!(
                    "{name} a déjà été relancé {recent} fois en {minutes} min : termorcharness ne le \
                     relance plus pour l’instant. Réessaie dans quelques minutes, ou choisis un \
                     autre moteur ou compte dans le sélecteur de modèle (reprise avec résumé)."
                ));
            }
        };
        let recap = harness
            .engine_restart_recap(&task.id)
            .map_err(|e| e.to_string())?;
        self.models.applied = None;
        let started = self
            .launch
            .connect(harness, task, Some(recap.clone()), false)
            .and_then(|mut engine| {
                self.models
                    .apply_session(harness, task, engine.as_mut())
                    .map(|()| engine)
            });
        match started {
            Ok(engine) => {
                if let Err(error) = harness.record_engine_restart(&task.id, id, &restart, &recap) {
                    eprintln!("[termorcharness] relance du moteur non journalisée : {error}");
                }
                self.engine = Some(engine);
                self.ended = None;
                Ok(())
            }
            Err(error) => {
                if let Err(journal) =
                    harness.record_engine_restart_failure(&task.id, id, &restart, &error)
                {
                    eprintln!("[termorcharness] relance manquée non journalisée : {journal}");
                }
                self.ended = Some(EngineExit::stopped(&error, false));
                Err(format!(
                    "{name} n’a pas pu être relancé ({error}). Le prochain message réessaie, \
                     au plus {MAX_RESTARTS} fois en {minutes} min."
                ))
            }
        }
    }

    /// An update of the engine's program runs: the new engine waits for its program.
    fn wait_for_update(&self) -> Result<(), String> {
        let (id, deadline) = (
            self.launch.engine.runtime().id(),
            Instant::now() + UPDATE_WAIT,
        );
        while self.launch.updates.updating(id) {
            if Instant::now() >= deadline {
                return Err(format!(
                    "la mise à jour de {} dure encore : réessaie une fois finie",
                    self.launch.engine.name()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests;
