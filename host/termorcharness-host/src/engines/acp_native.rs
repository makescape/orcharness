//! The native ACP agents (`termorcharness_engine_acp::native`, `docs/agents/acp-native-agents.md`):
//! one registry entry each, `native` and on trial. Its tools are its own, behind the harness's
//! cards; it runs on its user's own profile and login, outside the engine sandbox, and keeps its
//! own sign-in: termorcharness has no account for it and never reads its credentials.
use super::{Connection, Driver, EngineChoice, EngineIdentity, Entry, TURN_TIMEOUT};
use crate::programs::{Machine, Managed, ProgramSpec};
use std::path::Path;
use termorcharness_core::engine::{Engine, ModelInfo};
use termorcharness_core::flags::Flag;
use termorcharness_core::permissions::PermissionMode;
use termorcharness_engine_acp::native::{self, agy::AGY, NativeAcpEngine};
use termorcharness_engine_acp::AcpAgent;

/// The entries of the native agents, after every other engine.
pub(super) fn entries() -> Vec<Entry> {
    vec![entry(
        &AGY,
        "TERMORCHARNESS_AGY",
        "agy",
        |at| connect(&AGY, at),
        |_, data_dir| models(&AGY, data_dir),
    )]
}

fn entry(
    agent: &'static AcpAgent,
    variable: &'static str,
    command: &'static str,
    connect: fn(Connection<'_>) -> Result<Box<dyn Engine>, String>,
    models: fn(&EngineIdentity, &Path) -> Result<Vec<ModelInfo>, String>,
) -> Entry {
    debug_assert!(native::agent(agent.id).is_some());
    let mut entry = super::acp::entry(agent);
    entry.native = true;
    entry.trial = true;
    // On standby: never run on an account yet, so off unless the machine opens it.
    entry.gate = Some(Flag::EnginesAgy);
    entry.driver = Driver::Native {
        connect,
        models,
        // Installed by its own official installer only.
        install: None,
    };
    // The machine's program, whatever its version: `initialize` must then report the
    // version `--version` read (`Choice::require`).
    entry.program = Some(ProgramSpec {
        env: variable,
        machine: Machine::OnPath(command),
        managed: Managed::None,
        validated: agent.version,
        contract: Some(&crate::compat::contracts::AGY),
    });
    entry
}

/// The operator note without the permission mode notes, which describe the kernel.
fn native_notes(notes: Option<&str>) -> Option<String> {
    let modes = [
        PermissionMode::Plan,
        PermissionMode::Ask,
        PermissionMode::Auto,
        PermissionMode::Full,
    ];
    let kept: Vec<&str> = notes?
        .lines()
        .filter(|line| !modes.iter().any(|mode| *line == mode.engine_note()))
        .collect();
    let kept = kept.join("\n");
    (!kept.trim().is_empty()).then_some(kept)
}

fn config(
    agent: &'static AcpAgent,
    data_dir: &Path,
) -> Result<termorcharness_engine_acp::AcpConfig, String> {
    let program = EngineChoice::parse(agent.id)?.program(data_dir);
    super::acp::config(agent, data_dir, program.as_ref())
}

fn connect(agent: &'static AcpAgent, at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let config = match at.program.as_ref() {
        Some(program) => super::acp::config(agent, at.data_dir, Some(program))?,
        None => config(agent, at.data_dir)?,
    };
    let notes = native_notes(at.notes.as_deref());
    let mut engine = NativeAcpEngine::connect(config, notes, TURN_TIMEOUT).map_err(|e| e.0)?;
    engine.set_cwd(at.worktree.to_path_buf());
    Ok(Box::new(engine))
}

fn models(agent: &'static AcpAgent, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    native::models(&config(agent, data_dir)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::Isolation;

    #[test]
    fn a_native_agent_is_native_on_trial_and_never_offered_to_a_kernel_session() {
        let agy = EngineChoice::parse("agy").unwrap();
        assert!(agy.is_native());
        assert_eq!(agy.isolation(), Isolation::Native);
        let codex = EngineChoice::parse("codex").unwrap();
        assert!(!codex.agent_engines().contains(&"agy"));
        assert!(agy.agent_setup().is_err());
    }

    /// No engine on trial starts without a switch on the machine it runs on.
    #[test]
    fn every_engine_on_trial_has_a_gate() {
        for entry in super::super::ENGINES.iter().filter(|entry| entry.trial) {
            assert!(entry.gate.is_some(), "{}", entry.id);
        }
    }

    /// `engines.agy` off: agy is neither listed nor started, and the refusal names the flag.
    /// On: the same name resolves and the window lists it.
    #[test]
    fn agy_waits_behind_its_flag() {
        let host = |flags: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("flags.json"), flags).unwrap();
            let host = crate::HarnessHost::open(dir.path().to_path_buf());
            (dir, host)
        };
        let listed = |host: &crate::HarnessHost| {
            host.engine_descriptors()
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["id"] == "agy")
        };
        let (dir, off) = host("{}");
        let refused = crate::rpc::dispatch(
            &off,
            "harness_start",
            serde_json::json!({
                "taskId": "desk-agy-1",
                "repo": dir.path(),
                "engine": "agy",
                "placement": "folder",
                "permissionMode": "ask",
                "consigne": "bonjour",
                "attachments": [],
            }),
        )
        .unwrap_err();
        assert!(
            refused.contains("moteur Antigravity") && refused.contains("engines.agy"),
            "{refused}"
        );
        assert!(!listed(&off));
        assert!(off.engine_named("codex").is_ok());

        let (_dir, on) = host(r#"{ "engines.agy": true }"#);
        assert_eq!(on.engine_named("agy").unwrap().id(), "agy");
        assert!(listed(&on));
    }

    #[test]
    fn the_operator_note_reaches_it_without_the_kernel_mode_notes() {
        let ask = PermissionMode::Ask.engine_note();
        assert_eq!(
            native_notes(Some(&format!("{ask}\nRécap : tâche rouverte."))),
            Some("Récap : tâche rouverte.".into())
        );
        assert_eq!(native_notes(Some(ask)), None);
        assert_eq!(native_notes(None), None);
    }
}
