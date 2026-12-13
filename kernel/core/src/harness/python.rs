//! Which Python runs a task's kernel, and what its engine is told of it
//! (DEV-ESC-83). In order: `HarnessConfig::python`, then what `locate_python`
//! finds when it is not the machine's own (`ORCHARNESS_KERNEL_PYTHON`, an activated
//! environment, a container's), then orcharness's environment once it is prepared
//! (flag `kernel.python_env`), else the machine's Python as found.
//!
//! The environment is prepared out of any turn ([`Harness::prepare_python_env`]):
//! by the host when it opens, in the background, and by `orcharness
//! python-env prepare`. A task created meanwhile keeps the machine's Python for
//! its life, and its engine is told so: never a package list that is not there.
//!
//! An environment that changed since it was made (DEV-ESC-95) is never taken: the
//! task gets the machine's Python, as when there is none, and the environment is
//! made again on a thread of its own ([`Harness::kernel_python`]).

use super::{Harness, HarnessError};
use crate::flags::Flag;
use orcharness_kernel_python::python_env::{self, EnvError, Lookup, ManagedEnv, Prepared};
use orcharness_kernel_python::{KernelError, Located};
use orcharness_kernel_store::journal::{Journal, JournalError};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

type Rebuild = Box<dyn FnOnce() + Send>;
type RebuildScheduler = Arc<dyn Fn(Rebuild) -> Result<(), String> + Send + Sync>;
static REBUILD_SCHEDULERS: Mutex<Vec<(Weak<Harness>, RebuildScheduler)>> = Mutex::new(Vec::new());

/// Discovery source that selected a task's Python interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PythonSource {
    /// `HarnessConfig::python`, set by the driver.
    Configured,
    /// `ORCHARNESS_KERNEL_PYTHON`.
    Explicit,
    /// An activated virtual or conda environment.
    Environment,
    /// The container made for the run (bench): its prompt stays as it is.
    Container,
    /// orcharness's environment, prepared from the machine's Python.
    Managed,
    /// The machine's Python, orcharness's environment being off, not ready or impossible.
    Machine,
}

/// The interpreter of a task's kernel, chosen when the task is opened.
#[derive(Debug, Clone)]
pub struct KernelPython {
    /// Executable initially chosen to run the task kernel.
    pub path: PathBuf,
    /// Configuration or discovery source of the executable.
    pub source: PythonSource,
    /// `3.14.0`, when the interpreter said it.
    pub version: Option<String>,
    /// Managed environment attached to the interpreter when available.
    pub env: Option<ManagedEnv>,
}

impl KernelPython {
    /// What `task.created` keeps of it.
    pub fn journal(&self) -> Value {
        let env = self.env.as_ref();
        json!({
            "executable": self.path,
            "source": self.source,
            "version": self.version,
            "env": env.map(|env| &env.manifest.fingerprint),
            "packages": env.map(|env| &env.manifest.packages),
        })
    }

    /// One sentence for the engine, from what was really chosen; `None` in a
    /// container made for the run, whose instructions say all.
    pub fn note(&self) -> Option<String> {
        let python = match &self.version {
            Some(version) => format!("Python {version}"),
            None => "Python 3".to_owned(),
        };
        match (self.source, &self.env) {
            (PythonSource::Container, _) => None,
            (PythonSource::Managed, Some(env)) => Some(format!(
                "The kernel runs {python} with {} installed. In a subprocess, `python` and `python3` \
                 are this same interpreter. Every task shares these packages and none can change \
                 them; with full access, `python -m pip install` adds a package for this task only.",
                env.packages_phrase()
            )),
            (PythonSource::Machine | PythonSource::Managed, _) => Some(format!(
                "The kernel runs the machine's {python}, with only the packages installed there: \
                 import a package before relying on it (pandas, numpy or matplotlib may be \
                 missing). In a subprocess, run Python as `sys.executable`: a bare `python` may \
                 not exist."
            )),
            (PythonSource::Configured | PythonSource::Explicit | PythonSource::Environment, _) => {
                Some(format!(
                    "The kernel runs {python} from an interpreter the user chose: import a package \
                     before relying on it, and in a subprocess run Python as `sys.executable`."
                ))
            }
        }
    }
}

/// What [`Harness::prepare_python_env`] did.
#[derive(Debug, Clone)]
pub enum PythonEnvOutcome {
    /// The environment kernels take from now on, made now or already there.
    Ready(Box<Prepared>),
    /// Not for this machine or this run, and why.
    Skipped(String),
}

impl Harness {
    /// Lets the host admit rebuilds through its background job registry.
    /// Standalone harnesses still run rebuilds on their own thread.
    pub fn schedule_python_env_rebuilds(
        self: &Arc<Self>,
        schedule: impl Fn(Rebuild) -> Result<(), String> + Send + Sync + 'static,
    ) {
        let mut schedulers = REBUILD_SCHEDULERS.lock().unwrap_or_else(|p| p.into_inner());
        schedulers.retain(|(harness, _)| {
            harness.strong_count() > 0 && !std::ptr::eq(harness.as_ptr(), self.as_ref())
        });
        schedulers.push((Arc::downgrade(self), Arc::new(schedule)));
    }

    /// The interpreter a kernel opened now runs, as [`KernelPython`] says. An
    /// environment found altered is not taken: journaled, and made again on a
    /// thread of its own, once per process.
    pub fn kernel_python(&self) -> Result<KernelPython, HarnessError> {
        self.choose_python(true)
    }

    /// The interpreter a task opened now would most likely run, for `harness_status`:
    /// the managed environment as its manifest records it when the base identity is
    /// cached, otherwise the discovered machine Python. Status never launches Python.
    /// Opening a task checks the managed environment through [`Self::kernel_python`],
    /// and falls back on the machine's interpreter if it was altered.
    pub fn shown_python(&self) -> Option<PathBuf> {
        if let Some(path) = &self.config.python {
            return Some(path.clone());
        }
        match orcharness_kernel_python::locate_python()? {
            Located::Explicit(path) | Located::Environment(path) | Located::Container(path) => {
                Some(path)
            }
            Located::Machine(base) => {
                if !self.config.flags.on(Flag::PythonEnv) {
                    return Some(base);
                }
                let managed = python_env::cached_probe(&base).and_then(|probe| {
                    python_env::recorded(&self.config.data_dir, &probe, self.config.python_env.lock)
                });
                Some(managed.unwrap_or(base))
            }
        }
    }

    fn choose_python(&self, rebuild: bool) -> Result<KernelPython, HarnessError> {
        if let Some(path) = &self.config.python {
            return Ok(self.described(path.clone(), PythonSource::Configured, None));
        }
        let located = orcharness_kernel_python::locate_python().ok_or(KernelError::NoPython)?;
        let base = match located {
            Located::Explicit(path) => {
                return Ok(self.described(path, PythonSource::Explicit, None));
            }
            Located::Environment(path) => {
                return Ok(self.described(path, PythonSource::Environment, None));
            }
            Located::Container(path) => {
                return Ok(KernelPython {
                    path,
                    source: PythonSource::Container,
                    version: None,
                    env: None,
                });
            }
            Located::Machine(path) => path,
        };
        let probe = python_env::probe(&base).ok();
        let lookup = probe
            .as_ref()
            .filter(|_| self.config.flags.on(Flag::PythonEnv))
            .map(|probe| {
                python_env::find(&self.config.data_dir, probe, self.config.python_env.lock)
            });
        let env = match lookup {
            Some(Lookup::Ready(env)) => Some(*env),
            Some(Lookup::Altered { dir, reason }) if rebuild => {
                self.rebuild_python_env(&base, &dir, &reason);
                None
            }
            _ => None,
        };
        Ok(match env {
            Some(env) => KernelPython {
                path: env.python.clone(),
                source: PythonSource::Managed,
                version: Some(env.manifest.base.version.clone()),
                env: Some(env),
            },
            None => KernelPython {
                path: base,
                source: PythonSource::Machine,
                version: probe.map(|probe| probe.version),
                env: None,
            },
        })
    }

    fn described(
        &self,
        path: PathBuf,
        source: PythonSource,
        env: Option<ManagedEnv>,
    ) -> KernelPython {
        let version = python_env::probe(&path).ok().map(|probe| probe.version);
        KernelPython {
            path,
            source,
            version,
            env,
        }
    }

    /// An environment changed since it was made (a `pip install` outside the
    /// sandbox, a hand edit): journaled (`python.env`, `altered`), then made
    /// again out of any turn, on a thread of its own; meanwhile tasks take the
    /// machine's Python. Once per process: a failed rebuild is tried again when
    /// the host opens next, never in a loop.
    fn rebuild_python_env(&self, base: &Path, dir: &Path, reason: &str) {
        if self.python_env_rebuild.swap(true, Ordering::SeqCst) {
            return;
        }
        let journaled = self.journal.append(
            "",
            None,
            "python.env",
            json!({ "outcome": "altered", "env": dir, "reason": reason }),
        );
        if let Err(error) = journaled {
            eprintln!("[orcharness] python.env not journaled: {error}");
        }
        let journal = Arc::clone(&self.journal);
        let (data, base, recipe) = (
            self.config.data_dir.clone(),
            base.to_path_buf(),
            self.config.python_env.clone(),
        );
        let rebuild = move || {
            let prepared = python_env::prepare(&data, &base, &recipe);
            if let Err(error) = journal_prepared(&journal, &base, &prepared) {
                eprintln!("[orcharness] python.env not journaled: {error}");
            }
        };
        let scheduler = REBUILD_SCHEDULERS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(harness, _)| std::ptr::eq(harness.as_ptr(), self))
            .map(|(_, schedule)| Arc::clone(schedule));
        let spawned = match scheduler {
            Some(schedule) => schedule(Box::new(rebuild)),
            None => std::thread::Builder::new()
                .name("python-env".into())
                .spawn(rebuild)
                .map(|_| ())
                .map_err(|error| error.to_string()),
        };
        if let Err(error) = spawned {
            self.python_env_rebuild.store(false, Ordering::SeqCst);
            eprintln!("[orcharness] Python environment not rebuilt: {error}");
        }
    }

    /// Makes orcharness's environment from the machine's Python when kernels may take
    /// it, out of any turn: it downloads and installs (about 30 s). One at a time
    /// per data directory; a new, replaced or failed installation is journaled
    /// (`python.env`, without a task), an environment already there is not, unless
    /// its font cache had to be made again.
    pub fn prepare_python_env(&self) -> Result<PythonEnvOutcome, HarnessError> {
        if !self.config.flags.on(Flag::PythonEnv) {
            return Ok(PythonEnvOutcome::Skipped(
                "flag kernel.python_env off".into(),
            ));
        }
        // An altered environment is replaced right here, not on another thread.
        let chosen = self.choose_python(false)?;
        let base = match chosen.source {
            PythonSource::Machine => chosen.path,
            // Checked again under the installation lock, its font cache with it.
            PythonSource::Managed => chosen
                .env
                .map(|env| env.manifest.base.base)
                .ok_or(KernelError::NoPython)?,
            other => {
                return Ok(PythonEnvOutcome::Skipped(format!(
                    "the kernel takes {} ({})",
                    chosen.path.display(),
                    json!(other).as_str().unwrap_or("?")
                )))
            }
        };
        let prepared = python_env::prepare(&self.config.data_dir, &base, &self.config.python_env);
        journal_prepared(&self.journal, &base, &prepared)?;
        match prepared {
            Ok(prepared) => Ok(PythonEnvOutcome::Ready(Box::new(prepared))),
            Err(error) => Err(HarnessError::PythonEnv(error.to_string())),
        }
    }
}

/// `python.env`, without a task: an environment made (`installed`, with the
/// reason when it replaced an altered one), a font cache made again (`fonts`),
/// or a failure. Nothing for an environment already there and unchanged.
fn journal_prepared(
    journal: &Journal,
    base: &Path,
    prepared: &Result<Prepared, EnvError>,
) -> Result<(), JournalError> {
    let payload = match prepared {
        Ok(prepared) if prepared.installed => {
            let manifest = &prepared.env.manifest;
            json!({
                "outcome": "installed", "env": manifest.fingerprint,
                "executable": prepared.env.python, "base": manifest.base,
                "packages": manifest.packages, "replaced": prepared.replaced,
                "fonts": prepared.fonts.journal(),
                "durationMs": prepared.duration.as_millis() as u64,
            })
        }
        Ok(prepared) => match prepared.fonts.journal() {
            Some(fonts) => json!({
                "outcome": "fonts", "env": prepared.env.manifest.fingerprint, "fonts": fonts,
            }),
            None => return Ok(()),
        },
        Err(error) => json!({ "outcome": "failed", "base": base, "error": error.to_string() }),
    };
    journal.append("", None, "python.env", payload).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_python::python_env::{Manifest, Package, Probe};

    #[cfg(unix)]
    #[test]
    fn status_uses_cached_python_identity_without_probing() {
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};

        // Isolate PATH and the process-wide probe cache from other tests.
        const CHILD: &str = "ORCHARNESS_TEST_PYTHON_STATUS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().canonicalize().unwrap().join("bin");
            fs::create_dir(&bin).unwrap();
            let python = bin.join("python3.14");
            fs::write(
                &python,
                b"#!/bin/sh\n: > probe-ran\nprintf '%s\\n' \
                  '{\"implementation\":\"cpython\",\"version\":\"3.14.0\",\"minor\":\"3.14\",\"machine\":\"arm64\",\"inVenv\":false}'\n",
            )
            .unwrap();
            fs::set_permissions(&python, fs::Permissions::from_mode(0o700)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "harness::python::tests::status_uses_cached_python_identity_without_probing",
                ])
                .current_dir(dir.path())
                .env(CHILD, "1")
                .env("PATH", bin)
                .env_remove("ORCHARNESS_KERNEL_PYTHON")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}"
            );
            return;
        }

        let dir = std::env::current_dir().unwrap();
        let base = dir.join("bin/python3.14");
        let marker = dir.join("probe-ran");
        let config = HarnessConfig::new(dir.join("data"));
        let mut disabled = config.clone();
        disabled.flags = disabled.flags.without(Flag::PythonEnv);
        let open = |config| {
            Harness::open(
                config,
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let disabled = open(disabled);
        let enabled = open(config.clone());
        let show = |harness: &Harness| harness.status().python.map(PathBuf::from);
        for (harness, flag) in [(&disabled, "off"), (&enabled, "on")] {
            assert_eq!(show(harness).as_deref(), Some(base.as_path()));
            assert!(
                !marker.exists(),
                "status probed Python with kernel.python_env {flag}"
            );
        }

        let probe = python_env::probe(&base).unwrap();
        fs::remove_file(&marker).unwrap();
        let lock = config.python_env.lock;
        let fingerprint = python_env::fingerprint(&probe, lock);
        let managed = python_env::root(&config.data_dir).join(&fingerprint);
        let interpreter = python_env::interpreter(&managed);
        fs::create_dir_all(interpreter.parent().unwrap()).unwrap();
        fs::write(&interpreter, "").unwrap();
        python_env::seal(
            &managed,
            Manifest {
                fingerprint,
                lock_sha256: python_env::lock_sha256(lock),
                base: probe,
                ..env().manifest
            },
        )
        .unwrap();
        assert_eq!(show(&enabled).as_deref(), Some(interpreter.as_path()));
        assert_eq!(show(&disabled).as_deref(), Some(base.as_path()));
        assert!(!marker.exists(), "status probed Python with a warm cache");
        python_env::remove(&managed).unwrap();
    }

    fn env() -> ManagedEnv {
        let base = Probe {
            base: "/usr/bin/python3".into(),
            implementation: "cpython".into(),
            version: "3.14.0".into(),
            minor: "3.14".into(),
            machine: "arm64".into(),
            in_venv: false,
        };
        let package = |name: &str, version: &str| Package {
            name: name.into(),
            version: version.into(),
        };
        ManagedEnv {
            dir: "/data/runtime/python-env/f".into(),
            python: "/data/runtime/python-env/f/bin/python3".into(),
            manifest: Manifest {
                fingerprint: "f".into(),
                lock_sha256: "l".into(),
                base,
                packages: vec![package("pandas", "3.1.1"), package("numpy", "2.5.4")],
                prepared_at: 0,
                contents: None,
            },
        }
    }

    fn chosen(source: PythonSource, env: Option<ManagedEnv>) -> KernelPython {
        KernelPython {
            path: "/usr/bin/python3".into(),
            source,
            version: Some("3.14.0".into()),
            env,
        }
    }

    #[test]
    fn the_engine_is_told_the_packages_only_when_the_environment_is_taken() {
        let managed = chosen(PythonSource::Managed, Some(env())).note().unwrap();
        assert!(managed.starts_with(
            "The kernel runs Python 3.14.0 with pandas 3.1.1 and numpy 2.5.4 installed."
        ));
        assert!(managed.contains("`python` and `python3`"));
        assert!(managed.contains("with full access, `python -m pip install`"));
        let machine = chosen(PythonSource::Machine, None).note().unwrap();
        assert!(machine.contains("machine's Python 3.14.0"));
        assert!(!machine.contains("installed."));
        assert!(machine.contains("`sys.executable`"));
        let explicit = chosen(PythonSource::Explicit, None).note().unwrap();
        assert!(explicit.contains("the user chose"));
        // The bench in a container keeps its prompt as it was.
        assert_eq!(chosen(PythonSource::Container, None).note(), None);
        let journal = chosen(PythonSource::Managed, Some(env())).journal();
        assert_eq!(journal["source"], "managed");
        assert_eq!(journal["env"], "f");
        assert_eq!(journal["packages"][0]["name"], "pandas");
        for source in [
            PythonSource::Configured,
            PythonSource::Explicit,
            PythonSource::Environment,
            PythonSource::Managed,
            PythonSource::Machine,
        ] {
            for env in [None, Some(env())] {
                let note = chosen(source, env).note().unwrap();
                assert!(
                    crate::engine::orcharness_kernel_beside_sandbox(&note).is_empty(),
                    "{note}"
                );
                assert!(!note.to_lowercase().contains("orcharness"), "{note}");
            }
        }
    }
}
