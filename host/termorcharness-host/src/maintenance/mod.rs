//! Who installed the program of an engine on this machine, its last published version,
//! and its update on demand, as T3 Code does it (DEV-ESC-82). Sole owner of the rule.
//!
//! - [`owner`]: the owner, proven by the path and where its links lead: the engine's own
//!   installer (Claude Code's, Codex standalone, OpenCode's), a global package of npm,
//!   bun, pnpm or yarn, a Homebrew formula or cask whose `brew --prefix` agrees, termorcharness's
//!   own copy (`runtime/` of its data), or the user's, updated by hand (mise, WinGet,
//!   Chocolatey, anything that proves nothing)
//! - [`action`]: the command that updates it, shown quoted, run without a shell
//! - [`latest`]: the last version, installer's channel first, npm next, cached an hour
//! - [`run`]: one update at a time per lock key, killed with its group at its deadline
//! - [`target`]: the version an update goes to, and what termorcharness runs after it: never a
//!   supported program updated out of termorcharness's reach without a word (DEV-ESC-99)
//!
//! termorcharness's copy is never updated here: its version follows termorcharness's. An update is
//! refused while a turn of the engine works on this machine, and no turn of it starts
//! until the update is over. Allowed on an SSH machine and in `termorcharnessd`, so that a
//! window, or a phone later, triggers it remotely.
mod action;
mod latest;
mod owner;
mod probe;
pub(crate) mod process;
mod products;
pub(crate) mod program;
mod run;
mod target;

pub use action::{manual_command, pins, update_action, UpdateAction};
pub use latest::Advisory;
pub use owner::{Located, ManualVia, Os, Owner};
pub use products::NativeInstaller;
pub use run::{UpdateOutcome, Updates};
pub use target::{Afterwards, Target};

use crate::engines::{descriptors, EngineChoice};
use crate::hub::TaskState;
use crate::HarnessHost;
use latest::LATEST;
use owner::Context;
use probe::{Probe, SystemProbe};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest update: within the 5 minutes a window waits for a call (`CALL_LIMIT`), so
/// that its answer arrives. T3 Code allows 30, a native `claude update` downloading
/// some 300 MB without a word; one killed midway may leave a truncated version.
pub const UPDATE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// What the window shows of the update of an engine, beside its compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateView {
    pub owner: Owner,
    /// The last version published where the owner takes it; `None` when unknown.
    pub latest_version: Option<String>,
    /// The installed version against it.
    pub status: Advisory,
    /// Where the update goes and what termorcharness runs after it (DEV-ESC-99).
    pub target: Target,
    /// What `harness_engine_update` runs, quoted for a terminal: to [`Target::version`]
    /// when pinned, else to the latest.
    pub update_command: Option<String>,
    pub can_update: bool,
    /// An update of this engine runs on this machine now.
    pub updating: bool,
    /// The command the user runs by hand when termorcharness does not; never executed.
    pub manual_command: Option<String>,
    /// Why no update is offered though the installer could run one: the version it would
    /// install is broken or unsupported for this termorcharness (as T3 Code withholds it).
    pub blocked: Option<String>,
    /// What the last update of this engine on this machine did, since termorcharness started.
    pub last: Option<UpdateOutcome>,
}

fn name_of(engine: EngineChoice) -> &'static str {
    descriptors()
        .iter()
        .find(|entry| entry.id == engine.id())
        .map_or(engine.id(), |entry| entry.name)
}

/// The program as found and where its links lead; a bare name is looked up along the
/// PATH of the login shell.
pub fn locate(program: &Path) -> Option<Located> {
    let resolved = match program.parent().is_some_and(|p| !p.as_os_str().is_empty()) {
        true => program.to_path_buf(),
        false => SystemProbe::new().find(program.to_str()?)?,
    };
    let real = std::fs::canonicalize(&resolved).ok()?;
    Some(Located { resolved, real })
}

/// The engine's program of this machine, as the user's terminal finds it: along the
/// login PATH (Claude Code's shell wrappers skipped, as termorcharness does), else where its
/// installer puts it. Never termorcharness's copy, which is not on the PATH.
pub fn machine_program(engine: EngineChoice) -> Option<PathBuf> {
    let product = products::of(engine.id());
    let path = termorcharness_platform::shell_path::login_path();
    let found = termorcharness_platform::shell_path::find_all(product.binary, &path);
    let usable = |found: &Path| match product.native {
        Some(products::NativeInstaller::Claude) => {
            termorcharness_engine_claude::usable_program(found)
        }
        _ => Some(found.to_path_buf()),
    };
    found.iter().find_map(|found| usable(found)).or_else(|| {
        let home = termorcharness_platform::home_dir()?;
        products::usual_places(&product, &home)
            .into_iter()
            .find(|place| place.is_file())
    })
}

/// Who installed `program` of `engine` on this machine.
fn owner_of(engine: EngineChoice, program: Option<&Path>, data_dir: &Path) -> Owner {
    let Some(located) = program.and_then(locate) else {
        return Owner::Missing;
    };
    let chocolatey = std::env::var("ChocolateyInstall").ok();
    let ctx = Context {
        os: Os::current(),
        data_dir,
        chocolatey: chocolatey.as_deref(),
    };
    owner::owner(
        &products::of(engine.id()),
        &located,
        &ctx,
        &SystemProbe::new(),
    )
}

/// Why termorcharness does not update an install of `owner`, said to the user.
fn refusal(engine: EngineChoice, owner: &Owner) -> String {
    let name = name_of(engine);
    match owner {
        Owner::Missing => format!("{name} n’est pas installé sur cette machine"),
        Owner::Termorcharness { .. } => {
            format!("la copie de {name} installée par termorcharness suit la version de termorcharness : elle ne se met pas à jour ici")
        }
        Owner::Manual {
            via: Some(ManualVia::Mise),
            ..
        } => format!("{name} est géré par mise : mets-le à jour avec mise"),
        Owner::Manual {
            via: Some(ManualVia::Winget),
            ..
        } => format!("{name} a été installé par WinGet : mets-le à jour avec WinGet"),
        Owner::Manual {
            via: Some(ManualVia::Chocolatey),
            ..
        } => format!(
            "{name} a été installé par Chocolatey : lance choco upgrade claude-code dans un terminal administrateur"
        ),
        Owner::Manual { path, via: None } => format!(
            "rien ne dit qui a installé {path} : mets {name} à jour avec l’outil qui l’a installé"
        ),
        other => match manual_command(other, Os::current(), None) {
            Some(command) => format!("termorcharness ne lance pas cette mise à jour : lance {command} dans un terminal"),
            None => format!("{name} ne se met pas à jour depuis termorcharness"),
        },
    }
}

impl HarnessHost {
    /// What the window shows of the update of `engine`: `program` is the one termorcharness
    /// runs (the machine's, or its own copy), `None` to look it up on the machine
    /// ([`machine_program`]); `installed`, its version if already read, else read here.
    /// The last version is waited for 4 s at most, then comes at a next read.
    pub fn engine_update_view(
        &self,
        engine: EngineChoice,
        program: Option<&Path>,
        installed: Option<&str>,
    ) -> Result<UpdateView, String> {
        self.read_engine_update(engine, program, installed, latest::LATEST_TIMEOUT)
    }

    pub(crate) fn read_engine_update(
        &self,
        engine: EngineChoice,
        program: Option<&Path>,
        installed: Option<&str>,
        wait: Duration,
    ) -> Result<UpdateView, String> {
        let ready = self.ready_ref()?;
        let program = program
            .map(Path::to_path_buf)
            .or_else(|| machine_program(engine));
        let owner = owner_of(engine, program.as_deref(), &ready.data_dir);
        let product = products::of(engine.id());
        let sources = latest::sources(&owner, &product, latest::machine_claude_channel);
        let latest_version = LATEST.of(&sources, wait);
        let installed = match installed {
            Some(version) => Some(version.to_owned()),
            None if owner != Owner::Missing && !wait.is_zero() => program
                .as_deref()
                .and_then(|path| run::installed_version(engine.id(), path)),
            None => None,
        };
        let os = Os::current();
        let (target, blocked) = target_of(
            engine,
            &owner,
            &ready.data_dir,
            installed.as_deref(),
            latest_version.as_deref(),
        );
        let pin = target.pinned.then_some(target.version.as_deref()).flatten();
        let action = update_action(&owner, os, pin);
        Ok(UpdateView {
            status: latest::advisory(installed.as_deref(), latest_version.as_deref()),
            update_command: action.as_ref().map(|action| action.command.clone()),
            can_update: action.is_some() && blocked.is_none(),
            updating: ready.updates.updating(engine.id()),
            manual_command: manual_command(&owner, os, pin),
            target,
            last: ready.updates.last(engine.id()),
            latest_version,
            blocked,
            owner,
        })
    }

    /// Updates the program of `engine` the user's terminal runs ([`machine_program`]).
    /// `harness_engine_update`: starts the update of the machine's program of `engine`, the
    /// one the maintenance view shows, and returns that view at once, `updating` set. It
    /// runs in the background, [`UPDATE_TIMEOUT`] at most, longer than any call waits: a
    /// window or a phone reads the view again, and its `last` once done. `confirmed`: the
    /// user saw [`Target::note`] of an update that is no plain action ([`Target::confirm`]);
    /// without it such an update is refused, its note for reason.
    pub fn start_engine_update(
        &self,
        engine: EngineChoice,
        confirmed: bool,
    ) -> Result<crate::programs::EngineMaintenance, String> {
        let engine = engine.runtime();
        let program = self.update_target(engine)?;
        self.start_update_at(engine, &program, confirmed, UPDATE_TIMEOUT)?;
        self.engine_maintenance(engine)
    }

    /// Checks and holds the update of `program`, then runs it on a thread of its own.
    fn start_update_at(
        &self,
        engine: EngineChoice,
        program: &Path,
        confirmed: bool,
        timeout: Duration,
    ) -> Result<(), String> {
        let job = self.prepare_update(engine, program, confirmed)?;
        self.ready_ref()?
            .reset
            .spawn(
                &format!("termorcharness-update-{}", engine.id()),
                move |_| {
                    job.run(timeout);
                },
            )
            .map_err(|e| format!("mise à jour non lancée : {e}"))
    }

    /// The machine's program of `engine`, as the program choice saw it.
    fn update_target(&self, engine: EngineChoice) -> Result<PathBuf, String> {
        let ready = self.ready_ref()?;
        engine
            .program_rechecked(&ready.data_dir)
            .map(|choice| program::for_update(engine, &choice, &ready.data_dir))
            .transpose()?
            .flatten()
            .map(|program| program.path)
            .ok_or_else(|| format!("{} n’est pas installé sur cette machine", name_of(engine)))
    }

    /// Updates `program` of `engine` and waits for it; `confirmed` as in
    /// [`Self::start_engine_update`].
    pub fn update_engine_at(
        &self,
        engine: EngineChoice,
        program: &Path,
        confirmed: bool,
    ) -> Result<UpdateOutcome, String> {
        Ok(self
            .prepare_update(engine, program, confirmed)?
            .run(UPDATE_TIMEOUT))
    }

    /// Checks everything and takes the lock, so that a refusal is said at once; the update
    /// itself is [`Job::run`].
    fn prepare_update(
        &self,
        engine: EngineChoice,
        program: &Path,
        confirmed: bool,
    ) -> Result<Job, String> {
        let ready = self.ready_ref()?;
        // Proven again at the moment of the update: the program may have moved since the view.
        let owner = owner_of(engine, Some(program), &ready.data_dir);
        // Its tool and lock key; the version it goes to is weighed once the lock is held.
        let latest_action =
            update_action(&owner, Os::current(), None).ok_or_else(|| refusal(engine, &owner))?;
        let running = {
            // Under the lock of the sessions: no turn of it starts between the check and the hold.
            let sessions = self.sessions()?;
            let working = sessions
                .values()
                .map(|session| session.view())
                .filter(|view| {
                    engine.uses_runtime(view.engine)
                        && matches!(view.state, TaskState::Starting | TaskState::Running)
                })
                .count();
            if working > 0 {
                return Err(format!(
                    "{working} session(s) de {} travaille(nt) sur cette machine : attends la fin de leur tour",
                    name_of(engine)
                ));
            }
            ready.updates.begin(&latest_action.lock_key, engine.id())?
        };
        // After the turns: reading the last version runs the installer (`brew info`).
        let product = products::of(engine.id());
        let sources = latest::sources(&owner, &product, latest::machine_claude_channel);
        let latest = LATEST.of(&sources, latest::LATEST_TIMEOUT);
        let installed = run::installed_version(engine.id(), program);
        let (target, blocked) = target_of(
            engine,
            &owner,
            &ready.data_dir,
            installed.as_deref(),
            latest.as_deref(),
        );
        if let Some(reason) = blocked {
            return Err(reason);
        }
        // Weighed again now, as the view did: the user saw what termorcharness runs afterwards.
        if target.confirm && !confirmed {
            return Err(target.note.unwrap_or_else(|| {
                "cette mise à jour change le programme qu’termorcharness fait tourner : confirme-la".into()
            }));
        }
        // A pinned version runs the same tool; never the latest in its place, unsaid.
        let action = match target.pinned.then_some(target.version.as_deref()).flatten() {
            Some(pin) => update_action(&owner, Os::current(), Some(pin))
                .ok_or_else(|| refusal(engine, &owner))?,
            None => latest_action,
        };
        Ok(Job {
            engine: engine.id(),
            program: program.to_path_buf(),
            action,
            native_acp: matches!(
                owner,
                Owner::Native {
                    native: products::NativeInstaller::OpenCode,
                    ..
                }
            ),
            sources,
            updates: std::sync::Arc::clone(&ready.updates),
            running,
        })
    }

    pub(crate) fn refuse_during_update(&self, engine: &str) -> Result<(), String> {
        refuse_during(&self.ready_ref()?.updates, engine)
    }

    /// An engine's program updates on this host now: a host that is not ready runs none.
    pub fn updating_an_engine(&self) -> bool {
        self.ready_ref().is_ok_and(|ready| ready.updates.any())
    }
}

/// Where the update of the machine's program of `engine` goes ([`target`]), and why it
/// must not run from termorcharness: the last version published, unpinned, is broken or
/// unsupported with this termorcharness (a pinned version is supported).
fn target_of(
    engine: EngineChoice,
    owner: &Owner,
    data_dir: &Path,
    installed: Option<&str>,
    latest: Option<&str>,
) -> (Target, Option<String>) {
    let manifest = crate::compat::current(data_dir).manifest;
    let copy = engine.managed_copy(data_dir);
    let name = name_of(engine);
    let weigh = target::Weigh {
        installed,
        latest,
        // An engine termorcharness keeps no copy of runs the machine's program whatever its
        // version (Claude Code, the scripted engines of the tests).
        any_version: copy.is_none(),
        copy: copy.and_then(|(version, installed)| installed.then_some(version)),
        validated: copy.map(|(version, _)| version),
        ..target::Weigh::new(engine.id(), name, pins(owner))
    };
    let target = target::target(&manifest, &weigh);
    let blocked = target
        .version
        .as_deref()
        .filter(|_| !target.pinned)
        .map(|version| manifest.resolve(engine.id(), name, Some(version)))
        .filter(|compatibility| {
            matches!(
                compatibility.status,
                crate::compat::Status::Broken | crate::compat::Status::Unsupported
            )
        })
        .map(|compatibility| {
            format!(
                "la dernière version publiée ne marche pas avec cette version de termorcharness : {}",
                compatibility.message.unwrap_or_default()
            )
        });
    (target, blocked)
}

/// An update checked and holding its lock, to run here or on a thread of its own.
struct Job {
    engine: &'static str,
    program: PathBuf,
    action: UpdateAction,
    native_acp: bool,
    sources: Vec<latest::Source>,
    updates: std::sync::Arc<Updates>,
    running: run::Running,
}

impl Job {
    fn run(self, timeout: Duration) -> UpdateOutcome {
        let before = run::installed_version(self.engine, &self.program);
        let (ok, output, error) = run::run_update(&self.action, timeout, self.native_acp);
        LATEST.forget(&self.sources);
        let after = run::installed_version(self.engine, &self.program);
        let outcome = UpdateOutcome {
            ok,
            before,
            after,
            output,
            error,
        };
        self.updates.finished(self.engine, outcome.clone());
        drop(self.running);
        outcome
    }
}

/// Refuses a turn of `engine` while it updates.
pub(crate) fn refuse_during(updates: &Updates, engine: &str) -> Result<(), String> {
    let runtime = EngineChoice::parse(engine)
        .map(|engine| engine.runtime().id())
        .unwrap_or(engine);
    match updates.updating(runtime) {
        true => Err(
            "le programme de ce moteur est en cours de mise à jour : réessaie dans un instant"
                .into(),
        ),
        false => Ok(()),
    }
}

/// `harness_engine_update`, the same embedded and on a machine's RPC.
pub(crate) fn rpc(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Call {
        engine: String,
        /// The user saw what termorcharness runs after an update that is no plain action. An older
        /// window sends nothing: such an update is refused, never run unsaid.
        #[serde(default)]
        confirmed: bool,
    }
    let call: Call =
        serde_json::from_value(params).map_err(|e| format!("paramètres invalides : {e}"))?;
    let engine = EngineChoice::parse(&call.engine)?;
    match method {
        "harness_engine_update" => {
            serde_json::to_value(host.start_engine_update(engine, call.confirmed)?)
                .map_err(|e| e.to_string())
        }
        other => Err(format!("méthode inconnue : {other}")),
    }
}

#[cfg(all(test, unix))]
mod tests;
