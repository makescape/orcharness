//! The agents of the Agent Client Protocol, one registry entry each: what the window
//! shows of them comes from their [`AcpAgent`], and they connect like any engine, with
//! the task's capabilities, rules, notes and engine sandbox. An agent keeps its own
//! login: it has no account of orcharness's, its provider is itself.
use super::{Connection, Driver, Entry, TokenReport, TURN_TIMEOUT};
use crate::programs::{Choice, Machine, Managed, ProgramSpec};
use orcharness_kernel_core::engine::{Engine, ModelInfo};
use orcharness_kernel_engine_acp::engine::AcpEngine;
use orcharness_kernel_engine_acp::{catalog, AcpAgent, AcpConfig};
use std::path::Path;

/// The entry of `agent`. Its journal events are `engine.<id>.…`, its usage too.
pub(super) fn entry(agent: &'static AcpAgent) -> Entry {
    // Built once per agent, when the registry is.
    let usage: &'static str = Box::leak(format!("engine.{}.usage", agent.id).into_boxed_str());
    Entry {
        id: agent.id,
        name: agent.name,
        logo: agent.logo,
        provider: agent.id,
        provider_name: agent.name,
        accounts: None,
        // Its providers are its own, connected in its terminal; its folder is its home.
        instances: super::InstanceSpec {
            home: Box::leak(format!("acp/{}", agent.id).into_boxed_str()),
            borrowed_login: false,
            auth: &[crate::providers::AuthMethod::AgentProviders],
            env: &[],
            endpoints: &[],
        },
        mode_names: &[],
        usage: TokenReport::PerTurn {
            kind: usage,
            tokens: "/usage/totalTokens",
        },
        native: false,
        trial: true,
        driver: Driver::Acp(agent),
        // An agent orcharness sets up has its program chosen like Codex's (DEV-ESC-82).
        program: agent.setup.map(|setup| ProgramSpec {
            env: setup.program_env,
            machine: Machine::OnPath(setup.command),
            managed: Managed::Release(setup.release),
            validated: agent.version,
            contract: match agent.id {
                "opencode" => Some(&crate::compat::contracts::OPENCODE),
                _ => None,
            },
        }),
    }
}

/// The agent as the app runs it: the program chosen on this machine, at its version only.
/// An agent without a program of its own here (a scripted one) keeps its entry's.
pub(crate) fn config(
    agent: &'static AcpAgent,
    data_dir: &Path,
    program: Option<&Choice>,
) -> Result<AcpConfig, String> {
    let config = AcpConfig::new(agent, data_dir);
    match program {
        Some(program) => {
            let (path, accepted) = program.require()?;
            Ok(config.with_program(path.into_os_string(), accepted))
        }
        None => Ok(config),
    }
}

/// The program of `agent` on this machine, when its entry has one.
pub(crate) fn program(agent: &'static AcpAgent, data_dir: &Path) -> Option<Choice> {
    super::ENGINES
        .iter()
        .find(|entry| entry.id == agent.id && matches!(entry.driver, Driver::Acp(_)))
        .and_then(|entry| super::EngineChoice(entry).program(data_dir))
}

pub(super) fn connect(
    agent: &'static AcpAgent,
    at: Connection<'_>,
) -> Result<Box<dyn Engine>, String> {
    let config = config(agent, at.data_dir, at.program.as_ref())?;
    connect_with(config, at)
}

/// The agent of `config`, for the task of `at`.
pub(super) fn connect_with(
    mut config: AcpConfig,
    at: Connection<'_>,
) -> Result<Box<dyn Engine>, String> {
    let apart = config.apart();
    config.capabilities = at.capabilities;
    config.sandbox = at.sandbox.map(|mut sandbox| {
        if apart {
            keep_apart(&mut sandbox, at.worktree);
        }
        sandbox
    });
    config.extra_instructions = at.notes;
    config.rules = at.rules;
    let mut engine = AcpEngine::connect(config, TURN_TIMEOUT).map_err(|e| e.0)?;
    engine.set_cwd(at.worktree.to_path_buf());
    Ok(Box::new(engine))
}

/// The own tools of an agent are not known: the project is the kernel's to read. No folder that
/// holds it stays readable either, that of every worktree first: a profile that grants a folder
/// around a denied one is refused, and the agent would never start.
fn keep_apart(sandbox: &mut orcharness_kernel_engine_acp::EngineSandbox, worktree: &Path) {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let project = real(worktree);
    (sandbox.readable).retain(|path| !project.starts_with(real(path)));
    sandbox.denied.push(worktree.to_path_buf());
}

pub(super) fn models(agent: &'static AcpAgent, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    let mut config = config(agent, data_dir, program(agent, data_dir).as_ref())?;
    if agent.found.is_some() {
        // No contract test of ours ran it: confined even for its list.
        config.sandbox = Some(orcharness_kernel_engine_acp::EngineSandbox {
            writable: Vec::new(),
            readable: Vec::new(),
            denied: vec![data_dir.to_path_buf()],
        });
    }
    models_for(&config)
}

fn models_for(config: &AcpConfig) -> Result<Vec<ModelInfo>, String> {
    let models = catalog::models(config)?;
    if config.agent.id == "opencode" && models.iter().any(|m| m.id.starts_with("opencode/")) {
        if let Ok(providers) = config.providers() {
            return Ok(orcharness_kernel_engine_acp::opencode::usable_models(
                models, &providers,
            ));
        }
    }
    Ok(models)
}

/// The flags of a data directory whose tests run [`scripted`] (kept in its `flags.json`,
/// read again by a [`crate::HarnessHost`] opened after): `engine.sandbox` off. The agent is
/// a script of this repository and logs into a temporary folder, which the engine profile
/// cannot read (both under denied roots); `orcharness-kernel-engine-acp` tests the agent under it.
#[cfg(all(test, unix))]
pub(crate) fn unsandboxed(data_dir: &Path) -> orcharness_kernel_core::flags::Flags {
    use orcharness_kernel_core::flags::{write_file, Flag, Flags};
    write_file(data_dir, Flag::EngineSandbox, Some(false)).unwrap();
    Flags::load(data_dir, None, &[]).unwrap()
}

/// The scripted agent of `orcharness-kernel-engine-acp` as an engine of the registry, for the tests
/// of this crate: `turn` is its `FAKE_TURN`, and every message it gets is logged to `log`.
/// It writes its pid to `<log>.pid`, and dies at its start while `<log>.broken` exists.
#[cfg(all(test, unix))]
pub(crate) fn scripted(turn: &str, log: &Path) -> super::EngineChoice {
    scripted_with(turn, log, &[])
}

/// [`scripted`] with more `KEY=VALUE` settings of the agent (`FAKE_MODELS=1`).
#[cfg(all(test, unix))]
pub(crate) fn scripted_with(turn: &str, log: &Path, settings: &[&str]) -> super::EngineChoice {
    let leak = |value: String| -> &'static str { Box::leak(value.into_boxed_str()) };
    let mut args = vec![
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../kernel/engine-acp/tests/fake_acp.py"
        ),
        leak(format!("FAKE_TURN={turn}")),
        leak(format!("FAKE_LOG={}", log.display())),
        leak(format!("FAKE_PID={}.pid", log.display())),
        leak(format!("FAKE_BROKEN={}.broken", log.display())),
    ];
    args.extend(settings.iter().map(|setting| leak((*setting).to_owned())));
    let args: &'static [&'static str] = Box::leak(args.into_boxed_slice());
    let agent: &'static AcpAgent = Box::leak(Box::new(AcpAgent {
        found: None,
        id: "scripted",
        name: "Scripted agent",
        logo: "scripted",
        program: |_| {
            orcharness_kernel_python::find_python()
                .map_or_else(|| "python3".into(), |p| p.into_os_string())
        },
        args,
        agent_name: "fake-acp",
        version: "1.0.0",
        env: orcharness_kernel_engine_acp::no_env,
        loopback: false,
        setup: None,
    }));
    super::EngineChoice(Box::leak(Box::new(entry(agent))))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{connect, models, EngineChoice, EngineIdentity};
    use super::*;
    use orcharness_kernel_core::permissions::{Decision, StaticApprover};
    use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
    use serde_json::json;
    use std::process::Command;
    use std::sync::Arc;

    /// The scripted agent of `orcharness-kernel-engine-acp`, told its turn by its arguments.
    static SCRIPTED: AcpAgent = AcpAgent {
        found: None,
        id: "scripted",
        name: "Scripted agent",
        logo: "scripted",
        program: |_| {
            orcharness_kernel_python::find_python()
                .map_or_else(|| "python3".into(), |p| p.into_os_string())
        },
        args: &[
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../kernel/engine-acp/tests/fake_acp.py"
            ),
            "FAKE_TURN=tool",
        ],
        agent_name: "fake-acp",
        version: "1.0.0",
        env: orcharness_kernel_engine_acp::no_env,
        loopback: false,
        setup: None,
    };

    fn choice() -> EngineChoice {
        EngineChoice(Box::leak(Box::new(entry(&SCRIPTED))))
    }

    #[test]
    fn the_opencode_catalog_requires_a_connection_before_listing_zen_models() {
        use orcharness_kernel_engine_acp::opencode::{OPENCODE, OPENCODE_VERSION};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip("Python unavailable for the fake ACP catalog");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("opencode");
        let auth = dir.path().join("auth-list");
        crate::executable_fixture::write(
            &program,
            format!("#!/bin/sh\nif [ \"$1\" = auth ]; then exec /bin/cat {:?}; fi\nexec {python:?} {:?} FAKE_NAME=OpenCode FAKE_VERSION={OPENCODE_VERSION} FAKE_ZEN_MODELS=1 \"$@\"\n",
                auth, concat!(env!("CARGO_MANIFEST_DIR"), "/../engine-acp/tests/fake_acp.py")),
            0o755,
        );
        let config = AcpConfig::new(&OPENCODE, dir.path())
            .with_program(program.into_os_string(), vec![OPENCODE_VERSION.into()]);
        let ids = || {
            models_for(&config)
                .unwrap()
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        };
        for disconnected in ["[]", r#"[{"id":"opencode","connections":[]}]"#] {
            std::fs::write(&auth, disconnected).unwrap();
            assert_eq!(ids(), ["openrouter/other/model"]);
        }
        std::fs::write(&auth, r#"[{"id":"opencode","connections":[{"id":"zen"}]}]"#).unwrap();
        assert_eq!(ids(), ["opencode/savant-free", "openrouter/other/model"]);
        std::fs::write(&auth, "unreadable").unwrap();
        assert_eq!(ids(), ["opencode/savant-free", "openrouter/other/model"]);
    }

    /// OpenCode starts from the registry like any kernel engine: the program chosen for it,
    /// over ACP, its model acting through `run_code` only (a scripted agent answering as
    /// Scripted OpenCode stands for it; the real one is `orcharness-kernel-engine-acp`'s contract).
    #[test]
    fn opencode_starts_from_the_registry_as_a_kernel_engine() {
        use crate::programs::{Program, Source};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        // `opencode acp`, as the registry starts it: the scripted agent, named OpenCode.
        let program = dir.path().join("opencode");
        crate::executable_fixture::write(
            &program,
            format!(
                "#!/bin/sh\nexec {:?} {:?} FAKE_NAME=OpenCode FAKE_VERSION={version} FAKE_TURN=tool \"$@\"\n",
                python,
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../kernel/engine-acp/tests/fake_acp.py"
                ),
                version = orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION,
            ),
            0o755,
        );
        let chosen = Choice {
            engine: "opencode",
            name: "OpenCode",
            source: Source::Machine,
            named: true,
            chosen: Some(Program {
                path: program,
                version: None,
                compatibility: orcharness_kernel_core::compat::Manifest::embedded()
                    .resolve("opencode", "OpenCode", None),
            }),
            machine: None,
            managed: None,
            validated: orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION,
            any_version: false,
        };
        let harness = Harness::open(
            HarnessConfig::new(data.clone()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness.create_task(&repo, "acp-opencode", "HEAD").unwrap();
        let opencode = EngineChoice::parse("opencode").unwrap();
        let mut engine = connect(
            opencode,
            &EngineIdentity::default(),
            &data,
            &unsandboxed(&data),
            &task.worktree.path,
            None,
            None,
            false,
            false,
            false,
            Vec::new(),
            Some(chosen),
        )
        .unwrap();
        assert_eq!(engine.name(), "orcharness-opencode");
        assert!(!engine.uses_native_tools());
        assert_eq!(
            opencode.confirm_isolation(engine.uses_native_tools()),
            Ok(super::super::Isolation::Kernel)
        );
        let summary = harness
            .run_turn(&mut task, "Compute", engine.as_mut())
            .unwrap();
        assert_eq!((summary.executed, summary.denied), (1, 0));
        assert!(task.worktree.path.join("hello.txt").exists());
        let kinds: Vec<String> = harness
            .journal()
            .events("acp-opencode", 0, 1000)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        for expected in [
            "engine.opencode.init",
            "permission.decided",
            "kernel.result",
            "turn.finished",
        ] {
            assert!(
                kinds.iter().any(|k| k == expected),
                "{expected} : {kinds:?}"
            );
        }
    }

    #[test]
    fn an_acp_agent_reaches_the_window_on_trial_without_accounts() {
        let entry = entry(&SCRIPTED);
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            json!({ "id": "scripted", "name": "Scripted agent", "logo": "scripted",
                    "provider": "scripted", "providerName": "Scripted agent", "accounts": false,
                    "modeNames": {}, "trial": true, "isolation": "kernel", "apiEndpoints": [] })
        );
        assert_eq!(entry.usage.kind(), "engine.scripted.usage");
        assert!(!choice().has_accounts());
    }

    /// The registry's own path, `connect` then a turn: a cell, its card, a checkpoint.
    #[test]
    fn the_registry_connects_an_acp_agent_that_runs_a_whole_turn() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let harness = Harness::open(
            HarnessConfig::new(data.clone()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness.create_task(&repo, "acp-host", "HEAD").unwrap();
        let flags = unsandboxed(&data);
        let mut engine = connect(
            choice(),
            &EngineIdentity::default(),
            &data,
            &flags,
            &task.worktree.path,
            None,
            Some("# Project rules\nUse tabs.".into()),
            false,
            false,
            false,
            Vec::new(),
            None,
        )
        .unwrap();
        assert_eq!(engine.name(), "orcharness-scripted");
        let summary = harness
            .run_turn(&mut task, "Compute", engine.as_mut())
            .unwrap();
        assert_eq!((summary.executed, summary.denied), (1, 0));
        assert!(task.worktree.path.join("hello.txt").exists());
        let kinds: Vec<String> = harness
            .journal()
            .events("acp-host", 0, 1000)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        for expected in [
            "engine.scripted.init",
            "permission.decided",
            "kernel.result",
            "engine.scripted.usage",
            "checkpoint.created",
            "turn.finished",
        ] {
            assert!(
                kinds.iter().any(|k| k == expected),
                "{expected} : {kinds:?}"
            );
        }
        // Its catalog: the agent's own choice, since the script declares no model.
        let catalog = models(choice(), &EngineIdentity::default(), &data).unwrap();
        assert_eq!(catalog[0].id, "default");
    }

    /// Grok and the agents of the machine never read the project, in a worktree of the data folder
    /// as in the folder itself, and their profile is one the sandbox accepts.
    #[test]
    fn an_agent_kept_apart_starts_in_a_worktree_too() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let worktree = data.join("worktrees/desk-1");
        let folder = dir.path().join("project");
        for path in [&worktree, &folder] {
            std::fs::create_dir_all(path).unwrap();
        }
        for project in [&worktree, &folder] {
            let mut sandbox = orcharness_kernel_engine_acp::EngineSandbox {
                writable: Vec::new(),
                readable: vec![data.join("worktrees"), folder.clone()],
                denied: vec![data.clone()],
            };
            keep_apart(&mut sandbox, project);
            for path in &sandbox.readable {
                orcharness_kernel_sandbox::refuse_around(path, std::slice::from_ref(project))
                    .unwrap();
            }
            assert!(sandbox.denied.contains(project));
            // What does not hold the project stays.
            assert_eq!(sandbox.readable.len(), 1);
        }
    }
}
