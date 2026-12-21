//! The program of each engine on this machine (DEV-ESC-82), chosen as T3 Code chooses Codex
//! (`CodexInstallation.ts` of pingdotgg/t3code). The only owner of that choice: sessions,
//! catalogs, accounts and « Réglages » all ask [`choose`].
//!
//! - an engine orcharness installs (Codex, an ACP agent with a release): the machine's program,
//!   along the PATH of the login shell, if the compatibility manifest (`compat/`) says its
//!   version is `supported`, or if it is newer than the validated one and the manifest
//!   neither refuses nor excludes it (`unknown`, `graceful`: the user keeps the latest
//!   version, run without guarantee, decision of 11/11/2026); else orcharness's copy of the
//!   validated version, in `runtime/<engine>/` of the data directory, if it is there;
//!   else none, to install;
//! - an engine orcharness does not install (Claude Code): the machine's, whatever its version,
//!   the manifest only advising, as T3 Code does;
//! - the variable that names a program (`ORCHARNESS_KERNEL_CODEX`, `ORCHARNESS_KERNEL_OPENCODE`, `ORCHARNESS_KERNEL_CLAUDE`)
//!   comes first, as in the CLI and the contract tests.
//!
//! The engine then accepts the version chosen alone (`accepted_versions` of its config): a
//! program replaced between the choice and its start is refused, never run unchecked.
mod discovery;
mod runtime;
pub(crate) use discovery::codex_on_machine;
pub mod version;
mod view;

pub use runtime::{prune, remove, root};
pub use view::{EngineMaintenance, ManagedView, ManifestView, ProgramView};

use crate::compat::{self, Compatibility, Manifest, Status};
use orcharness_kernel_core::engine_program::{self, Word};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Where the machine's program of an engine is looked for, after its variable.
pub enum Machine {
    /// Places of its own, in preference order.
    Find(fn() -> Vec<PathBuf>),
    /// Its name along the PATH of the login shell.
    OnPath(&'static str),
}

/// orcharness's copy of an engine's validated version, if orcharness installs one.
pub enum Managed {
    /// orcharness installs nothing: the machine's program runs whatever its version.
    None,
    /// Where the copy's program is, or would be, on this machine.
    At(fn(&Path) -> Option<PathBuf>),
    /// An ACP agent's release (`setup` of its entry).
    Release(fn() -> Option<orcharness_kernel_engine_acp::setup::Release>),
}

/// How an engine of the registry finds its program.
pub struct ProgramSpec {
    /// The variable that names it, first.
    pub env: &'static str,
    /// Lookup rule for executables already installed on the machine.
    pub machine: Machine,
    /// Location rule for the copy managed by orcharness.
    pub managed: Managed,
    /// The version its contract test validated: the one of orcharness's copy.
    pub validated: &'static str,
    /// The model-free test suite this driver uses to validate an exact local version.
    pub contract: Option<&'static crate::compat::contracts::Contract>,
}

impl ProgramSpec {
    pub(crate) fn managed_program(&self, data_dir: &Path) -> Option<PathBuf> {
        match self.managed {
            Managed::None => None,
            Managed::At(at) => at(data_dir),
            Managed::Release(release) => release().map(|release| release.program(data_dir)),
        }
    }

    fn machine_programs(&self) -> Vec<PathBuf> {
        match self.machine {
            Machine::Find(find) => find(),
            Machine::OnPath(name) => {
                let path = orcharness_kernel_platform::shell_path::login_path();
                orcharness_kernel_platform::shell_path::find_all(name, &path)
                    .into_iter()
                    .take(1)
                    .collect()
            }
        }
    }
}

pub use orcharness_rpc::programs::Source;

/// A program seen on the machine, and how its version stands.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// Executable associated with this candidate.
    pub path: PathBuf,
    /// Version reported by the executable, if it answered.
    pub version: Option<String>,
    /// Policy decision for this version on this host.
    pub compatibility: Compatibility,
}

/// The program of an engine on this machine, and what was seen to choose it.
#[derive(Debug, Clone)]
pub struct Choice {
    /// Stable ID of the engine whose programs were considered.
    pub engine: &'static str,
    /// Display name used in program diagnostics.
    pub name: &'static str,
    /// Where the selected executable came from, or why there is none.
    pub source: Source,
    /// Named by its variable, not looked for.
    pub named: bool,
    /// Program selected by the version and installation policy, when any is runnable.
    pub chosen: Option<Program>,
    /// The first program of the machine, chosen or not.
    pub machine: Option<Program>,
    /// orcharness's copy on this machine, where it is or would be; `None`: orcharness installs none.
    pub managed: Option<PathBuf>,
    /// Version this driver validated and ships when it manages a copy.
    pub validated: &'static str,
    /// The engine checks no version (Claude Code): the manifest only advises.
    pub any_version: bool,
}

impl Choice {
    /// The program, and the versions the engine may then accept: the one chosen.
    /// Refused when none runs here, saying what was found.
    pub fn require(&self) -> Result<(PathBuf, Vec<String>), String> {
        if let Some(chosen) = &self.chosen {
            let accepted = match &chosen.version {
                Some(version) if runs(chosen, self.validated) => vec![version.clone()],
                // Named by its variable in another version: the validated one alone.
                _ => vec![self.validated.to_owned()],
            };
            return Ok((chosen.path.clone(), accepted));
        }
        let found = match &self.machine {
            Some(Program {
                version: Some(version),
                ..
            }) => format!(
                " ({} {version} found, not checked with orcharness)",
                self.name
            ),
            _ => String::new(),
        };
        Err(format!(
            "{} is not installed on this machine in a version orcharness runs{found}: \
             install version {} from the {} page of the settings",
            self.name, self.validated, self.name
        ))
    }

    /// `engine.<id>.program`: where it comes from, its path, version and status. No secret.
    pub fn journal(&self) -> Value {
        let chosen = self.chosen.as_ref();
        json!({
            "source": self.source,
            "named": self.named,
            "path": chosen.map(|p| p.path.display().to_string()),
            "version": chosen.and_then(|p| p.version.clone()),
            "status": chosen.map(|p| p.compatibility.status),
            "machine": self.machine.as_ref().map(|p| json!({
                "path": p.path.display().to_string(),
                "version": p.version,
                "status": p.compatibility.status,
            })),
        })
    }
}

/// A private folder of orcharness's where programs read their version.
fn scratch(data_dir: &Path) -> PathBuf {
    data_dir.join("programs")
}

/// The program of `engine` (named `name` to the user) on this machine, with the manifest
/// in use there. Runs `--version` of the programs it weighs, at most once per file.
pub fn choose(
    engine: &'static str,
    name: &'static str,
    spec: &ProgramSpec,
    data_dir: &Path,
) -> Choice {
    let scratch = scratch(data_dir);
    choose_reading(engine, name, spec, data_dir, |path| {
        version::read_engine(engine, path, &scratch, false)
    })
}

pub(crate) fn choose_reading(
    engine: &'static str,
    name: &'static str,
    spec: &ProgramSpec,
    data_dir: &Path,
    read: impl Fn(&Path) -> Result<Option<String>, String>,
) -> Choice {
    let named = std::env::var_os(spec.env)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let manifest = compat::current(data_dir).manifest;
    let candidates = match named {
        Some(_) => Vec::new(),
        None => spec.machine_programs(),
    };
    choose_with(
        Weigh {
            engine,
            name,
            validated: spec.validated,
            any_version: matches!(spec.managed, Managed::None),
            named,
            machine: candidates,
            managed: spec.managed_program(data_dir),
        },
        &manifest,
        read,
    )
}

/// What [`choose`] weighs, found on the machine.
struct Weigh {
    engine: &'static str,
    name: &'static str,
    validated: &'static str,
    any_version: bool,
    named: Option<PathBuf>,
    machine: Vec<PathBuf>,
    managed: Option<PathBuf>,
}

fn choose_with(
    weigh: Weigh,
    manifest: &Manifest,
    read: impl Fn(&Path) -> Result<Option<String>, String>,
) -> Choice {
    let seen = |path: PathBuf| -> Option<Program> {
        // A program that does not answer is not one orcharness runs.
        let version = read(&path).ok()?;
        let compatibility = manifest.resolve(weigh.engine, weigh.name, version.as_deref());
        let newer = newer_unrefused(version.as_deref(), compatibility.status, weigh.validated);
        Some(Program {
            path,
            version,
            compatibility: advise(compatibility, weigh.any_version || newer),
        })
    };
    let mut choice = Choice {
        engine: weigh.engine,
        name: weigh.name,
        source: Source::Missing,
        named: false,
        chosen: None,
        machine: None,
        managed: weigh.managed.clone(),
        validated: weigh.validated,
        any_version: weigh.any_version,
    };
    if let Some(named) = weigh.named {
        // Its version may not read: the engine checks it again at its start.
        let program = seen(named.clone()).unwrap_or_else(|| Program {
            path: named,
            version: None,
            compatibility: manifest.resolve(weigh.engine, weigh.name, None),
        });
        choice.machine = Some(program.clone());
        return Choice {
            source: Source::Machine,
            named: true,
            chosen: Some(program),
            ..choice
        };
    }
    for path in weigh.machine {
        let Some(program) = seen(path) else {
            continue;
        };
        choice.machine.get_or_insert_with(|| program.clone());
        if weigh.any_version || runs(&program, weigh.validated) {
            return Choice {
                source: Source::Machine,
                chosen: Some(program),
                ..choice
            };
        }
    }
    if let Some(copy) = weigh.managed.filter(|path| path.is_file()) {
        // Checked by its sha256 at its installation: the validated version.
        let version = weigh.validated.to_owned();
        return Choice {
            source: Source::Orcharness,
            chosen: Some(Program {
                path: copy,
                compatibility: manifest.resolve(weigh.engine, weigh.name, Some(&version)),
                version: Some(version),
            }),
            ..choice
        };
    }
    choice
}

/// A version orcharness runs: the manifest supports it, or it is newer than the validated
/// one and the manifest neither refuses nor excludes it (`orcharness_kernel_core::engine_program`,
/// the rule the CLI's Codex follows too).
fn runs(program: &Program, validated: &str) -> bool {
    engine_program::runs(
        program.version.as_deref(),
        validated,
        word(program.compatibility.status),
    )
}

/// Newer than `validated`, and only unchecked (`unknown`) or partly supported
/// (`graceful`): never a version the manifest says broken or out of range, never an
/// older one (orcharness's copy of the validated version is then taken).
fn newer_unrefused(version: Option<&str>, status: Status, validated: &str) -> bool {
    engine_program::runs_unchecked(version, validated, word(status))
}

/// The manifest's status, as far as running the version goes.
fn word(status: Status) -> Word {
    status.word()
}

/// An engine that runs whatever its version says so beside the manifest's word.
fn advise(mut compatibility: Compatibility, any_version: bool) -> Compatibility {
    if any_version && compatibility.status != Status::Supported {
        compatibility.message = compatibility
            .message
            .map(|message| format!("{message} orcharness runs it anyway, without guarantee."));
    }
    compatibility
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::programs::version::tests::fake;

    fn manifest() -> Manifest {
        Manifest::parse(
            json!({ "version": 2, "compatibility": [
                { "engine": "codex", "orcharnessRange": ">=0.0.1", "recommendedVersion": "0.164.0",
                  "ranges": [{ "range": ">=0.164.0 <0.170.0", "status": "supported" }, { "range": "<0.150.0", "status": "broken" }, { "range": ">=0.180.0", "status": "broken" }] },
                { "engine": "claude", "orcharnessRange": ">=0.0.1", "ranges": [{ "range": "=2.1.319", "status": "supported" }] },
            ]})
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    fn weigh(engine: &'static str, machine: Vec<PathBuf>, managed: Option<PathBuf>) -> Weigh {
        Weigh {
            engine,
            name: if engine == "claude" {
                "Claude Code"
            } else {
                "Codex"
            },
            validated: if engine == "claude" {
                "2.1.319"
            } else {
                "0.164.0"
            },
            any_version: engine == "claude",
            named: None,
            machine,
            managed,
        }
    }

    fn read(path: &Path) -> Result<Option<String>, String> {
        let dir = path.parent().unwrap().join("scratch");
        version::read_engine("codex", path, &dir, false)
    }

    #[test]
    fn a_newer_cli_runs_unchecked_and_a_locally_validated_one_runs_supported() {
        let dir = tempfile::tempdir().unwrap();
        let current = fake(dir.path(), "current", "echo 'codex-cli 0.167.0'");
        let retained = fake(dir.path(), "retained", "echo 'codex-cli 0.164.0'");
        let weigh = || weigh("codex", vec![current.clone(), retained.clone()], None);
        let choice = choose_with(weigh(), &Manifest::embedded(), read);
        // Newer than the validated version and not refused: the user's latest runs.
        assert_eq!(
            choice.require().unwrap(),
            (current.clone(), vec!["0.167.0".into()])
        );
        let chosen = choice.chosen.unwrap();
        assert_eq!(chosen.compatibility.status, Status::Unknown);
        assert!(chosen
            .compatibility
            .message
            .unwrap()
            .contains("without guarantee"));
        crate::compat::validation::save(
            dir.path(),
            crate::compat::validation::result("0.167.0".into()).unwrap(),
        )
        .unwrap();
        let manifest = crate::compat::current(dir.path()).manifest;
        let choice = choose_with(weigh(), &manifest, read);
        assert_eq!(choice.require().unwrap(), (current, vec!["0.167.0".into()]));
    }

    #[test]
    fn the_machines_program_runs_when_its_version_is_supported() {
        let dir = tempfile::tempdir().unwrap();
        let machine = fake(dir.path(), "codex", "echo 'codex-cli 0.164.0'");
        let copy = fake(dir.path(), "copie", "echo 'codex-cli 0.164.0'");
        let choice = choose_with(
            weigh("codex", vec![machine.clone()], Some(copy.clone())),
            &manifest(),
            read,
        );
        assert_eq!(choice.source, Source::Machine);
        let (program, accepted) = choice.require().unwrap();
        assert_eq!((program, accepted), (machine, vec!["0.164.0".to_owned()]));
        assert_eq!(choice.journal()["status"], "supported");
        // A newer version runs, unchecked, before orcharness's copy.
        let newer = fake(dir.path(), "codex-neuf", "echo 'codex-cli 0.166.0'");
        let choice = choose_with(
            weigh("codex", vec![newer.clone()], Some(copy.clone())),
            &manifest(),
            read,
        );
        assert_eq!(choice.source, Source::Machine);
        assert_eq!(choice.require().unwrap(), (newer, vec!["0.166.0".into()]));
    }

    #[test]
    fn a_newer_version_the_manifest_says_broken_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        let broken = fake(dir.path(), "codex", "echo 'codex-cli 0.181.0'");
        let copy = fake(dir.path(), "copie", "echo 'codex-cli 0.164.0'");
        let choice = choose_with(
            weigh("codex", vec![broken], Some(copy.clone())),
            &manifest(),
            read,
        );
        assert_eq!(choice.source, Source::Orcharness);
        assert_eq!(choice.require().unwrap(), (copy, vec!["0.164.0".into()]));
        assert_eq!(choice.machine.unwrap().compatibility.status, Status::Broken);
    }

    #[test]
    fn an_older_version_gives_way_to_orcharness_kernel_s_copy_or_to_an_installation() {
        let dir = tempfile::tempdir().unwrap();
        let machine = fake(dir.path(), "codex", "echo 'codex-cli 0.160.0'");
        let copy = fake(dir.path(), "copie", "exit 9");
        let choice = choose_with(
            weigh("codex", vec![machine.clone()], Some(copy.clone())),
            &manifest(),
            read,
        );
        assert_eq!(choice.source, Source::Orcharness);
        // The copy is the validated version, checked at its installation: never run to tell.
        assert_eq!(
            choice.require().unwrap(),
            (copy, vec!["0.164.0".to_owned()])
        );
        let seen = choice.machine.as_ref().unwrap();
        assert_eq!(
            (seen.path.clone(), seen.compatibility.status),
            (machine.clone(), Status::Unknown)
        );
        assert_eq!(choice.journal()["machine"]["version"], "0.160.0");
        // Without the copy: none, to install, and the error says what is there.
        let none = choose_with(
            weigh("codex", vec![machine], Some(dir.path().join("absente"))),
            &manifest(),
            read,
        );
        assert_eq!(none.source, Source::Missing);
        let error = none.require().unwrap_err();
        assert!(
            error.contains("0.160.0") && error.contains("install version 0.164.0"),
            "{error}"
        );
        // Nothing on the machine either.
        let nothing = choose_with(weigh("codex", Vec::new(), None), &manifest(), read);
        assert!(nothing.machine.is_none() && nothing.require().is_err());
    }

    #[test]
    fn a_broken_or_silent_program_is_passed_over_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let old = fake(dir.path(), "vieux", "echo 0.140.0");
        let silent = fake(dir.path(), "muet", "exit 1");
        let pinned = fake(dir.path(), "epingle", "echo 0.164.0");
        let choice = choose_with(
            weigh("codex", vec![silent, old.clone(), pinned.clone()], None),
            &manifest(),
            read,
        );
        assert_eq!(choice.chosen.unwrap().path, pinned);
        let first = choice.machine.unwrap();
        assert_eq!(
            (first.path, first.compatibility.status),
            (old, Status::Broken)
        );
    }

    #[test]
    fn claude_runs_whatever_its_version_with_the_manifests_word() {
        let dir = tempfile::tempdir().unwrap();
        let claude = fake(dir.path(), "claude", "echo '2.1.400 (Claude Code)'");
        let choice = choose_with(
            weigh("claude", vec![claude.clone()], None),
            &manifest(),
            read,
        );
        assert_eq!(choice.source, Source::Machine);
        let chosen = choice.chosen.as_ref().unwrap();
        assert_eq!(
            (chosen.path.clone(), chosen.compatibility.status),
            (claude, Status::Unknown)
        );
        assert!(chosen
            .compatibility
            .message
            .as_deref()
            .unwrap()
            .contains("anyway"));
        assert!(choice.require().is_ok());
        let missing = choose_with(weigh("claude", Vec::new(), None), &manifest(), read);
        assert_eq!(missing.source, Source::Missing);
    }

    /// The machine's latest Claude Code, newer than the one the embedded manifest
    /// supports: it runs, journaled as unchecked, never as `supported`.
    #[test]
    fn the_latest_claude_runs_journaled_as_unchecked_by_the_embedded_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let latest = fake(dir.path(), "claude", "echo '2.1.322 (Claude Code)'");
        let choice = choose_with(
            weigh("claude", vec![latest.clone()], None),
            &Manifest::embedded(),
            read,
        );
        assert_eq!(
            choice.require().unwrap(),
            (latest.clone(), vec!["2.1.322".into()])
        );
        let journal = choice.journal();
        assert_eq!(
            (&journal["path"], &journal["version"], &journal["status"]),
            (
                &json!(latest.display().to_string()),
                &json!("2.1.322"),
                &json!("unknown")
            )
        );
        assert!(choice
            .chosen
            .unwrap()
            .compatibility
            .message
            .unwrap()
            .contains("without guarantee"));
    }

    #[test]
    fn the_program_named_by_its_variable_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let named = fake(dir.path(), "nomme", "echo 0.160.0");
        let machine = fake(dir.path(), "codex", "echo 0.164.0");
        let mut weighed = weigh("codex", vec![machine], None);
        weighed.named = Some(named.clone());
        let choice = choose_with(weighed, &manifest(), read);
        assert!(choice.named && choice.source == Source::Machine);
        // An older version than a supported one: the validated one alone passes the engine.
        assert_eq!(
            choice.require().unwrap(),
            (named, vec!["0.164.0".to_owned()])
        );
        // Even a name that does not run stays the program: the engine says why it fails.
        let mut weighed = weigh("codex", Vec::new(), None);
        weighed.named = Some(dir.path().join("absent"));
        let choice = choose_with(weighed, &manifest(), read);
        assert_eq!(choice.chosen.unwrap().version, None);
    }
}
