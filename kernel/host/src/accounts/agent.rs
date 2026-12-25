//! An ACP agent whose entry says how to set it up (OpenCode): its program, and the
//! connections of its providers, as its own `auth list` gives them. It has no account of
//! orcharness's: it is connected once one of its providers is. No quota windows: an agent
//! says nothing of a subscription.
use super::{AccountView, ConfiguredView, RuntimeView};
use crate::programs::Choice;
use orcharness_kernel_engine_acp::setup::VersionError;
use orcharness_kernel_engine_acp::{AcpAgent, AcpConfig};
use std::path::Path;

/// `program`: the agent's program on this machine (`programs`), looked for again when
/// none was found; `None` for an agent whose entry finds its own (tests).
pub fn agent(agent: &'static AcpAgent, data_dir: &Path, program: Option<&Choice>) -> AccountView {
    let base = |runtime: RuntimeView, error: Option<String>| AccountView {
        error,
        runtime,
        connections: Some(Vec::new()),
        ..AccountView::failed(agent.id, String::new())
    };
    let (config, runtime) = match program {
        Some(program) => {
            let runtime = RuntimeView::chosen(program);
            match crate::engines::acp_config(agent, data_dir, Some(program)) {
                Ok(config) => (config, runtime),
                // None that orcharness runs: the card offers to install the validated one.
                Err(_) => return base(runtime, None),
            }
        }
        None => {
            let config = AcpConfig::new(agent, data_dir);
            match config.installed_version() {
                Ok(found) => (config, RuntimeView::found(found, agent.version)),
                Err(VersionError::Missing) => {
                    return base(RuntimeView::missing(agent.version), None)
                }
                Err(VersionError::Failed(error)) => {
                    return base(RuntimeView::found(None, agent.version), Some(error))
                }
            }
        }
    };
    let providers = match config.providers() {
        Ok(providers) => providers,
        Err(error) => return base(runtime, Some(error)),
    };
    let connected: Vec<_> = providers
        .into_iter()
        .filter(|provider| !provider.connections.is_empty())
        .collect();
    // A local model works without any connection: the agent is ready with it too.
    let (configured, error) = match config.configured_providers() {
        Ok(found) => (
            found.map(|(ids, file)| ConfiguredView {
                providers: ids
                    .into_iter()
                    .filter(|id| !connected.iter().any(|provider| &provider.id == id))
                    .collect(),
                file: file.display().to_string(),
            }),
            None,
        ),
        Err(error) => (None, Some(error)),
    };
    let reachable = configured.as_ref().is_some_and(|c| !c.providers.is_empty());
    AccountView {
        connected: !connected.is_empty() || reachable,
        observed_at_ms: Some(super::now_ms()),
        live: true,
        connections: Some(connected),
        configured,
        ..base(runtime, error)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use orcharness_kernel_engine_acp::setup::{AgentAuth, AgentSetup, ConfiguredProviders};

    /// An agent whose program is a script printing its version and its connections.
    fn agent_printing(list: &'static str) -> &'static AcpAgent {
        agent_with(list, None)
    }

    fn agent_with(
        list: &'static str,
        configured: Option<ConfiguredProviders>,
    ) -> &'static AcpAgent {
        let setup: &'static AgentSetup = Box::leak(Box::new(AgentSetup {
            command: "essai",
            program_env: "ORCHARNESS_KERNEL_ESSAI",
            release: || None,
            version_args: &["-c", "echo essai v1.0.0"],
            auth: AgentAuth {
                list: Box::leak(Box::new(["-c", list])),
                parse: orcharness_kernel_engine_acp::opencode::parse_providers,
                login: &[],
                logout: |_, _| Vec::new(),
                configured,
            },
        }));
        Box::leak(Box::new(AcpAgent {
            found: None,
            id: "essai",
            name: "Essai",
            logo: "",
            program: |_| "/bin/sh".into(),
            args: &[],
            agent_name: "essai",
            version: "1.0.0",
            env: orcharness_kernel_engine_acp::no_env,
            loopback: false,
            setup: Some(setup),
        }))
    }

    #[test]
    fn an_agent_is_connected_once_one_of_its_providers_is() {
        let dir = tempfile::tempdir().unwrap();
        let none = super::agent(agent_printing("echo '[]'"), dir.path(), None);
        assert_eq!((none.provider, none.connected), ("essai", false));
        assert_eq!(none.runtime.state, "ready");
        assert_eq!(none.connections, Some(Vec::new()));
        let listed = r#"echo '[{"id":"anthropic","name":"Anthropic","connections":[{"type":"credential","id":"cred_1","label":"Anthropic","method":"key"}]},{"id":"vide","name":"Vide","connections":[]}]'"#;
        let one = super::agent(agent_printing(listed), dir.path(), None);
        assert!(one.connected && one.error.is_none());
        let connections = one.connections.unwrap();
        assert_eq!(connections.len(), 1, "{connections:?}");
        assert_eq!(connections[0].connections[0].id, "cred_1");
        let broken = super::agent(agent_printing("echo oups >&2; exit 3"), dir.path(), None);
        assert!(!broken.connected);
        assert!(broken.error.unwrap().contains("oups"));
    }

    #[test]
    fn a_provider_of_its_configuration_makes_it_ready_without_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let models = ConfiguredProviders {
            list: &[
                "-c",
                "echo ollama/qwen3; echo anthropic/x; echo opencode/free",
            ],
            parse: orcharness_kernel_engine_acp::opencode::configured_providers,
            file: "config.json",
        };
        let listed = r#"echo '[{"id":"anthropic","name":"Anthropic","connections":[{"type":"credential","id":"cred_1","label":"Anthropic","method":"key"}]}]'"#;
        let view = super::agent(agent_with(listed, Some(models)), dir.path(), None);
        let configured = view.configured.unwrap();
        // Anthropic is connected: listed once, with its connection.
        assert_eq!(configured.providers, ["ollama"]);
        assert!(configured.file.ends_with("config.json"));
        assert!(view.connected && view.error.is_none());
        let local_only = ConfiguredProviders {
            list: &["-c", "echo ollama/qwen3"],
            parse: orcharness_kernel_engine_acp::opencode::configured_providers,
            file: "config.json",
        };
        let view = super::agent(agent_with("echo '[]'", Some(local_only)), dir.path(), None);
        assert!(view.connected, "a local model is enough");
        let broken = ConfiguredProviders {
            list: &["-c", "echo panne >&2; exit 2"],
            parse: orcharness_kernel_engine_acp::opencode::configured_providers,
            file: "config.json",
        };
        let view = super::agent(agent_with("echo '[]'", Some(broken)), dir.path(), None);
        assert!(!view.connected && view.error.unwrap().contains("panne"));
    }
}
