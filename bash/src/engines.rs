//! The engines of this harness, one list for its sessions, the daemon and `delegate`: Claude
//! Code, Codex, Grok and OpenCode, each with a backend of its own, then every ACP agent of the
//! machine (`acp`), those installed and those the user declares.

use crate::acp_agents::{Found, config_dir, found};
use crate::agent::{Backend, BackendKind, Config};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct Engine {
    pub id: String,
    pub name: String,
    /// Whose account it runs on: its id and its name.
    pub provider: (String, String),
    pub kind: BackendKind,
    /// Only for [`BackendKind::Acp`].
    pub agent: Option<Arc<Found>>,
}

const OWN: [(&str, &str, (&str, &str), BackendKind); 4] = [
    (
        "claude",
        "Claude Code",
        ("claude", "Claude"),
        BackendKind::Claude,
    ),
    ("codex", "Codex", ("chatgpt", "ChatGPT"), BackendKind::Codex),
    ("grok", "Grok", ("grok", "Grok"), BackendKind::Grok),
    (
        "opencode",
        "OpenCode",
        ("opencode", "OpenCode"),
        BackendKind::OpenCode,
    ),
];

/// Read at each call: an agent installed or declared since is there.
pub fn all() -> Vec<Engine> {
    let own = OWN
        .iter()
        .map(|(id, name, (provider, provider_name), kind)| Engine {
            id: (*id).into(),
            name: (*name).into(),
            provider: ((*provider).into(), (*provider_name).into()),
            kind: *kind,
            agent: None,
        });
    own.chain(agents().0).collect()
}

/// The ACP agents of this machine, and what is wrong with the user's file of them.
pub fn agents() -> (Vec<Engine>, Vec<String>) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let (agents, problems) = found(config_dir().as_deref(), &path);
    let engine = |found: Found| Engine {
        id: found.agent.id.clone(),
        name: found.agent.name.clone(),
        provider: (found.agent.id.clone(), found.agent.name.clone()),
        kind: BackendKind::Acp,
        agent: Some(Arc::new(found)),
    };
    (agents.into_iter().map(engine).collect(), problems)
}

pub fn named(id: &str) -> Option<Engine> {
    all().into_iter().find(|engine| engine.id == id)
}

/// The engines a run on `cfg` hands work to (`agent::delegate`): those ready on this machine. Its
/// own, when it has sub-agents of its own, only for those that work in a copy of the repository.
pub fn delegates(cfg: &Config) -> Vec<Engine> {
    let mut engines = all();
    engines.retain(|engine| {
        let connection = crate::org::connection(engine.kind, None);
        cfg.org.check_engine(&engine.id, connection).is_ok()
    });
    // Its own runs already, maybe on an account while its CLI is signed out.
    engines.retain(|engine| {
        let ready = engine.ready() || cfg.account_home.is_some() && engine.runs(cfg);
        ready && (!engine.has_agents_in(cfg) || copies(cfg))
    });
    engines
}

/// Whether the run may have a copy of a repository made (`copies`): not in Plan, which writes
/// nothing, nor where there is none.
fn copies(cfg: &Config) -> bool {
    let repository = |dir: &std::path::Path| crate::guards::exists(&dir.join(".git"));
    cfg.copies.is_some() && !cfg.read_only && cfg.workdir.ancestors().any(repository)
}

impl Engine {
    pub fn program(&self) -> std::io::Result<PathBuf> {
        match &self.agent {
            Some(found) => Ok(found.program.clone()),
            None => crate::native::engine_program(&self.id),
        }
    }

    /// Whether it is the engine of the run on `cfg`.
    pub fn runs(&self, cfg: &Config) -> bool {
        match &cfg.agent {
            Some(agent) => self.agent.as_ref() == Some(agent),
            None => self.kind == cfg.backend,
        }
    }

    /// Whether it is the engine of the run on `cfg`, with sub-agents of its own there.
    pub fn has_agents_in(&self, cfg: &Config) -> bool {
        cfg.subagents && self.runs(cfg)
    }

    /// Whether it may be given work: its program is there, and its sign-in where a file tells
    /// it. The others say it themselves when they start.
    fn ready(&self) -> bool {
        let signed_in = match self.kind {
            BackendKind::Codex | BackendKind::Grok => crate::native::signed_in(&self.id),
            _ => true,
        };
        signed_in && self.program().is_ok()
    }

    /// Whether it carries our images, its own web search and its own sub-agents.
    pub fn native(&self) -> bool {
        matches!(self.kind, BackendKind::Claude | BackendKind::Codex)
    }

    /// The model of a run that names none.
    pub fn default_model(&self) -> &'static str {
        match self.kind {
            BackendKind::Claude => "default",
            _ => "",
        }
    }

    /// `token`: Claude Code's, empty for the machine's login.
    pub fn backend(&self, token: &str) -> Box<dyn Backend> {
        match self.kind {
            BackendKind::Codex => Box::new(crate::native::Codex),
            BackendKind::Grok => Box::new(crate::native::Grok),
            BackendKind::OpenCode => Box::<crate::opencode::OpenCode>::default(),
            BackendKind::Acp => Box::new(crate::acp::Acp),
            BackendKind::Claude | BackendKind::Api => Box::new(crate::claude::Claude {
                token: token.into(),
            }),
        }
    }

    pub fn models(&self) -> Result<Vec<Value>, String> {
        match (self.kind, &self.agent) {
            (BackendKind::Codex, _) => crate::native::codex_models(),
            (BackendKind::Grok, _) => crate::native::grok_models(),
            (BackendKind::OpenCode, _) => crate::opencode::models(),
            (_, Some(found)) => crate::acp::models(found),
            _ => Ok([
                ("opus", "Claude Opus"),
                ("sonnet", "Claude Sonnet"),
                ("haiku", "Claude Haiku"),
            ]
            .into_iter()
            .map(|(id, name)| json!({"id": id, "name": name}))
            .collect()),
        }
    }
}
