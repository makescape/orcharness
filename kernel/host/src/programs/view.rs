//! What a machine says of an engine's program (`harness_engine_maintenance`): the one it
//! runs, its compatibility, orcharness's copy and the manifest in use. Read on the machine of
//! the session (Ce PC, `orcharness-kerneld` or `orcharness-kernel-server`), never on the window's: the same view
//! serves any window, a phone's included. Removing orcharness's copy is
//! `harness_engine_runtime_remove`.
use super::{Choice, Program, Source};
use crate::compat::{self, Compatibility, Status};
use crate::engines::EngineChoice;
use crate::hub::TaskState;
use crate::HarnessHost;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

pub use orcharness_rpc::programs::{ManagedView, ManifestView, ProgramView};

/// `harness_engine_maintenance`: the program of an engine on this machine.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineMaintenance {
    /// Engine ID whose maintenance controls this describes.
    pub engine: &'static str,
    /// Origin of the program selected to run.
    pub source: Source,
    /// The program orcharness runs; `None` when [`Source::Missing`].
    pub path: Option<String>,
    /// Version reported by the selected executable, if known.
    pub version: Option<String>,
    /// Of the program orcharness runs; when none, of the machine's if one was seen.
    pub compatibility: Compatibility,
    /// The machine's program, run or passed over for its version.
    pub machine: Option<ProgramView>,
    /// Availability and location of the orcharness-managed copy.
    pub managed: ManagedView,
    /// Manifest version and origin used for compatibility.
    pub manifest: ManifestView,
    /// The update of the machine's program (`maintenance/`): who installed it, its last
    /// version, the command orcharness runs. `None` when the machine has none of its own.
    pub update: Option<crate::maintenance::UpdateView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Diagnostic from checking the machine-installed candidate, if one failed.
    pub machine_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Whether an update of this engine is in progress, when tracked.
    pub updating: Option<bool>,
}

fn program_view(program: &Program) -> ProgramView {
    ProgramView {
        path: program.path.display().to_string(),
        version: program.version.clone(),
        compatibility: compat::wire(&program.compatibility),
    }
}

impl EngineMaintenance {
    /// Builds the client maintenance view from a program selection and its manifest.
    pub fn of(choice: &Choice, manifest: &compat::Current) -> Self {
        let chosen = choice.chosen.as_ref();
        let compatibility = chosen
            .or(choice.machine.as_ref())
            .map(|program| program.compatibility.clone())
            .unwrap_or_else(|| {
                let policy = manifest
                    .manifest
                    .policy(choice.engine, orcharness_kernel_core::VERSION);
                Compatibility {
                    status: Status::Unknown,
                    message: Some(format!("{} is not installed on this machine.", choice.name)),
                    recommended_version: policy.and_then(|p| p.recommended_version.clone()),
                    recommended_range: policy.and_then(|p| p.recommended_range.clone()),
                }
            });
        Self {
            engine: choice.engine,
            source: choice.source,
            path: chosen.map(|p| p.path.display().to_string()),
            version: chosen.and_then(|p| p.version.clone()),
            compatibility,
            machine: choice.machine.as_ref().map(program_view),
            managed: ManagedView {
                available: choice.managed.is_some(),
                installed: choice.managed.as_ref().is_some_and(|p| p.is_file()),
                version: choice
                    .managed
                    .is_some()
                    .then(|| choice.validated.to_owned()),
                path: choice.managed.as_ref().map(|p| p.display().to_string()),
            },
            manifest: ManifestView {
                version: manifest.manifest.version,
                updated_at: manifest.manifest.updated_at.clone(),
                origin: manifest.origin,
            },
            update: None,
            machine_error: None,
            updating: None,
        }
    }
}

impl HarnessHost {
    /// The program of `engine` on this machine.
    pub fn engine_maintenance(&self, engine: EngineChoice) -> Result<EngineMaintenance, String> {
        let engine = engine.runtime();
        let ready = self.ready_ref()?;
        let manifest = compat::current(&ready.data_dir);
        let mut choice = engine
            .program_rechecked(&ready.data_dir)
            .ok_or_else(|| format!("{} has no program orcharness reads", engine.name()))?;
        choice.machine = crate::maintenance::program::for_update(engine, &choice, &ready.data_dir)?;
        let mut view = EngineMaintenance::of(&choice, &manifest);
        if let Some(machine) = &choice.machine {
            view.update = Some(self.engine_update_view(
                engine,
                Some(&machine.path),
                machine.version.as_deref(),
            )?);
        }
        Ok(view)
    }

    /// Refresh local discovery without waiting for published-version requests.
    /// Explicit refresh also rereads the login shell when an older CLI is still available.
    pub(crate) fn refresh_engine_program(
        &self,
        engine: EngineChoice,
        reload_path: bool,
    ) -> Result<EngineMaintenance, String> {
        let ready = self.ready_ref()?;
        let data_dir = &ready.data_dir;
        if reload_path {
            orcharness_kernel_platform::shell_path::refresh_login_path();
        }
        let engine = engine.runtime();
        let manifest = compat::current(data_dir);
        let scratch = super::scratch(data_dir);
        let reads =
            std::cell::RefCell::new(HashMap::<PathBuf, Result<Option<String>, String>>::new());
        let read = |path: &Path| {
            let key = orcharness_kernel_platform::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf());
            reads
                .borrow_mut()
                .entry(key)
                .or_insert_with(|| super::version::read_engine(engine.id(), path, &scratch, true))
                .clone()
        };
        let mut choice = engine
            .program_reading(data_dir, read)
            .ok_or_else(|| format!("{} has no program orcharness reads", engine.name()))?;
        let needs_path = !choice.named
            && choice.machine.as_ref().is_none_or(|program| {
                engine.id() == "codex"
                    && orcharness_kernel_engine_codex::standalone_program().as_ref()
                        == Some(&program.path)
            });
        if !reload_path && needs_path {
            orcharness_kernel_platform::shell_path::refresh_login_path();
            if let Some(rechecked) = engine.program_reading(data_dir, read) {
                choice = rechecked;
            }
        }
        let error = match crate::maintenance::program::for_refresh(engine, &choice, data_dir, read)
        {
            Ok(machine) => {
                choice.machine = machine;
                None
            }
            Err(error) => Some(error),
        };
        let mut view = EngineMaintenance::of(&choice, &manifest);
        view.machine_error = error;
        view.updating = Some(ready.updates.updating(engine.id()));
        if let (None, Some(machine)) = (&view.machine_error, &choice.machine) {
            let mut update = self.read_engine_update(
                engine,
                Some(&machine.path),
                machine.version.as_deref(),
                Duration::ZERO,
            )?;
            if update.latest_version.is_none() {
                update.can_update = false;
                update.update_command = None;
                update.manual_command = None;
            }
            view.updating = Some(update.updating);
            view.update = Some(update);
        }
        Ok(view)
    }

    /// Removes orcharness's copy of `engine`, `runtime/<engine>/` of the data directory, and
    /// returns what the machine runs then. Refused for an engine orcharness does not install,
    /// during an installation, while a session of this engine is open or any session
    /// works (its sub-agents may start any engine), and during a sign-in to its provider.
    pub fn remove_engine_runtime(&self, engine: EngineChoice) -> Result<EngineMaintenance, String> {
        self.remove_runtime(engine)?;
        self.engine_maintenance(engine)
    }

    /// The removal alone; `false` when there was no copy.
    pub(crate) fn remove_runtime(&self, engine: EngineChoice) -> Result<bool, String> {
        let engine = engine.runtime();
        let ready = self.ready_ref()?;
        if !engine.has_managed_program() {
            return Err(format!(
                "orcharness does not install {}: nothing to remove",
                engine.name()
            ));
        }
        // Held across the removal: no installation starts meanwhile.
        if ready.installing.swap(true, Ordering::SeqCst) {
            return Err("an installation is running: try again once it is done".into());
        }
        let removed = self
            .refuse_removal_while_used(engine)
            .and_then(|()| super::remove(&ready.data_dir, engine.id()));
        ready.installing.store(false, Ordering::SeqCst);
        removed
    }

    /// Why orcharness's copy of `engine` may not go now: an open session of it, a turn that
    /// may start a sub-agent on it, an operation on an account of its provider.
    pub(crate) fn refuse_removal_while_used(&self, engine: EngineChoice) -> Result<(), String> {
        let open = |state: TaskState| !matches!(state, TaskState::Closed | TaskState::Failed);
        let views: Vec<_> = self.sessions()?.values().map(|s| s.view()).collect();
        let own = views
            .iter()
            .filter(|view| engine.uses_runtime(view.engine) && open(view.state))
            .count();
        if own > 0 {
            return Err(format!(
                "{own} open session(s) of {}: close them before removing its copy",
                engine.name()
            ));
        }
        if views
            .iter()
            .any(|view| matches!(view.state, TaskState::Starting | TaskState::Running))
        {
            return Err(format!(
                "a session is working and may start a subagent on {}: try again at the end of its turn",
                engine.name()
            ));
        }
        if self.provider_busy(engine.provider())? {
            return Err(format!(
                "a sign-in to {} is in progress: finish it or cancel it first",
                engine.name()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::{Manifest, Origin};
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn embedded() -> compat::Current {
        compat::Current {
            manifest: Arc::new(Manifest::embedded()),
            origin: Origin::Embedded,
        }
    }

    /// The window reads this shape (`isEngineMaintenance` of `platform/harness.ts`).
    #[test]
    fn the_window_reads_the_program_its_copy_and_the_manifest() {
        let manifest = embedded();
        let machine = Program {
            path: PathBuf::from("/opt/bin/codex"),
            version: Some("0.171.0".into()),
            compatibility: manifest.manifest.resolve("codex", "Codex", Some("0.171.0")),
        };
        let copy = PathBuf::from("/data/runtime/codex/0.164.0-x/bin/codex");
        let choice = Choice {
            engine: "codex",
            name: "Codex",
            source: Source::Orcharness,
            named: false,
            chosen: Some(Program {
                path: copy.clone(),
                version: Some("0.164.0".into()),
                compatibility: manifest.manifest.resolve("codex", "Codex", Some("0.164.0")),
            }),
            machine: Some(machine),
            managed: Some(copy),
            validated: "0.164.0",
            any_version: false,
        };
        let view = serde_json::to_value(EngineMaintenance::of(&choice, &manifest)).unwrap();
        assert_eq!(
            view,
            json!({
                "engine": "codex",
                "source": "orcharness",
                "path": "/data/runtime/codex/0.164.0-x/bin/codex",
                "version": "0.164.0",
                "compatibility": { "status": "supported", "message": null, "recommendedVersion": "0.164.0", "recommendedRange": "=0.164.0 || =0.179.0" },
                "machine": {
                    "path": "/opt/bin/codex",
                    "version": "0.171.0",
                    "compatibility": {
                        "status": "unknown",
                        "message": "Codex 0.171.0 was not checked with this version of orcharness. Recommended version: 0.164.0.",
                        "recommendedVersion": "0.164.0",
                        "recommendedRange": "=0.164.0 || =0.179.0",
                    },
                },
                "managed": { "available": true, "installed": false, "version": "0.164.0", "path": "/data/runtime/codex/0.164.0-x/bin/codex" },
                "manifest": { "version": manifest.manifest.version, "updatedAt": manifest.manifest.updated_at, "origin": "embedded" },
                // Filled by `HarnessHost::engine_maintenance` from `maintenance/`.
                "update": null,
            })
        );
    }

    #[test]
    fn a_missing_program_says_so_with_the_recommended_version() {
        use orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION;
        let manifest = embedded();
        let choice = Choice {
            engine: "opencode",
            name: "OpenCode",
            source: Source::Missing,
            named: false,
            chosen: None,
            machine: None,
            managed: None,
            validated: OPENCODE_VERSION,
            any_version: false,
        };
        let view = EngineMaintenance::of(&choice, &manifest);
        assert_eq!((view.path, view.version), (None, None));
        assert_eq!(view.compatibility.status, Status::Unknown);
        assert_eq!(
            view.compatibility.recommended_version.as_deref(),
            Some(OPENCODE_VERSION)
        );
        assert!(view
            .compatibility
            .message
            .unwrap()
            .contains("not installed"));
        assert!(!view.managed.available && !view.managed.installed);
    }

    #[test]
    fn orcharness_kernel_copy_goes_whole_and_only_for_an_engine_it_installs() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let codex = EngineChoice::parse("codex").unwrap();
        let copy = crate::programs::root(dir.path(), "codex").join("0.164.0-x/bin/codex");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, "").unwrap();
        let claude = EngineChoice::parse("claude").unwrap();
        let refused = host.remove_runtime(claude).unwrap_err();
        assert!(refused.contains("does not install"), "{refused}");
        // Not during an installation, which writes the same folder.
        let ready = host.ready_ref().unwrap();
        ready.installing.store(true, Ordering::SeqCst);
        assert!(host
            .remove_runtime(codex)
            .unwrap_err()
            .contains("installation"));
        assert!(copy.is_file());
        ready.installing.store(false, Ordering::SeqCst);
        assert_eq!(host.remove_runtime(codex), Ok(true));
        assert!(!crate::programs::root(dir.path(), "codex").exists());
        assert_eq!(host.remove_runtime(codex), Ok(false));
        // Free again: an installation may start.
        assert!(!ready.installing.load(Ordering::SeqCst));
    }
}
