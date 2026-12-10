//! The native ACP agents (`orcharness_kernel_engine_acp::native`, `docs/agents/acp-native-agents.md`):
//! one registry entry each, `native` and on trial. Its tools are its own, behind the harness's
//! cards; it runs on its user's own profile and login, outside the engine sandbox, and keeps its
//! own sign-in: orcharness has no account for it and never reads its credentials.
use super::{Connection, Driver, EngineChoice, EngineIdentity, Entry, TURN_TIMEOUT};
use crate::programs::{Machine, Managed, ProgramSpec};
use orcharness_kernel_core::engine::{Engine, ModelInfo};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_engine_acp::native::{self, agy::AGY, NativeAcpEngine};
use orcharness_kernel_engine_acp::AcpAgent;
use std::path::Path;

/// The entries of the native agents, after every other engine.
pub(super) fn entries() -> Vec<Entry> {
    vec![entry(
        &AGY,
        "ORCHARNESS_KERNEL_AGY",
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
) -> Result<orcharness_kernel_engine_acp::AcpConfig, String> {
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

    #[test]
    fn the_operator_note_reaches_it_without_the_kernel_mode_notes() {
        let ask = PermissionMode::Ask.engine_note();
        assert_eq!(
            native_notes(Some(&format!("{ask}\nRecap: task reopened."))),
            Some("Recap: task reopened.".into())
        );
        assert_eq!(native_notes(Some(ask)), None);
        assert_eq!(native_notes(None), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_host_chooses_agy_without_passing_unrelated_secrets_to_its_version_probe() {
        const CHILD: &str = "ORCHARNESS_KERNEL_TEST_AGY_PROBE_DATA";
        const TOKEN: &str = "CLOUDFLARE_API_TOKEN";
        if let Some(data) = std::env::var_os(CHILD) {
            assert_eq!(std::env::var(TOKEN).as_deref(), Ok("dummy"));
            let choice = EngineChoice::parse("agy")
                .unwrap()
                .program(Path::new(&data))
                .unwrap();
            assert_eq!(choice.chosen.unwrap().version.as_deref(), Some(AGY.version));
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("env-names");
        let program = crate::programs::version::tests::fake(
            dir.path(),
            "agy",
            &format!(
                "test \"$1\" = --version || exit 1\n\
                 if [ \"${{{TOKEN}+x}}\" ]; then echo '{TOKEN}'; fi > '{}'\n\
                 echo 'agy {}'",
                seen.display(),
                AGY.version
            ),
        );
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::the_host_chooses_agy_without_passing_unrelated_secrets_to_its_version_probe"
                )
                .split_once("::")
                .unwrap()
                .1,
            ])
            .env(CHILD, dir.path().join("data"))
            .env("ORCHARNESS_KERNEL_AGY", program)
            .env(TOKEN, "dummy")
            .status()
            .unwrap();
        assert!(status.success());
        let names = std::fs::read_to_string(seen).unwrap();
        assert!(!names.lines().any(|name| name == TOKEN));
    }
}
