//! Declared agents (DEV-ESC-70): a reviewer, a tester or an explorer, written once in a
//! Markdown file whose front matter gives its name, description, model, rights, skills
//! and MCP servers, and whose body is its instructions. The task's model runs one by its
//! name, `delegate(agent=…)`, whatever the engine it was declared on.
//!
//! - From the task's folder, `.termorcharness/agents/*.md` (termorcharness's format) and `.claude/agents/*.md`
//!   (Claude Code's, [`file`]), from its root down to the folder of the session, only what
//!   the user trusted ([`crate::harness::Harness::trusted_declarations`]), each file read
//!   again and checked against the digest it was trusted with.
//! - From the user's folder, `$XDG_CONFIG_HOME/termorcharness/agents` or `~/.config/termorcharness/agents`,
//!   read on the host (`user_agents` of [`crate::harness::HarnessConfig`]).
//! - Shipped with termorcharness, in its binary: `codex-review`, the « codex review ».
//!
//! On a name used twice, the deepest project folder wins, `.termorcharness` before `.claude`, then
//! the user's, then termorcharness's. An agent never gets more than its task: its skills and MCP
//! servers are among the task's, and it is read-only like every sub-agent.
mod catalog;
mod declare;
mod file;
mod model;
#[cfg(test)]
mod tests;

pub use catalog::{AgentOrigin, AgentWarning, DeclaredAgent, DeclaredAgents, AGENTS_LIMIT};
pub(crate) use declare::AGENT_DIRS;
pub use model::{Resolved, Role};

use super::agents::AgentSource;
use super::rules::user_config_dir;
use super::systems::BoundSystem;
use super::{Declaration, Harness, HarnessError, Skills, Task};
use catalog::Context;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The user's agents, for every project: `$XDG_CONFIG_HOME/termorcharness/agents`, else
/// `~/.config/termorcharness/agents`, beside the user's rules and skills.
pub fn user_agents_path() -> Option<PathBuf> {
    Some(user_config_dir()?.join("agents"))
}

pub(super) fn validate_system_agent(text: &str, name: &str) -> Result<(), String> {
    let parsed = file::parse(text, file::Format::Termorcharness)?;
    if parsed.name != name || !parsed.notes.is_empty() {
        return Err("nom ou paramètres invalides".into());
    }
    Ok(())
}

impl Harness {
    /// The agents of `task` as they are now; none without a source of sub-agents, as
    /// in the CLI and the bench, which cannot delegate.
    fn resolve_agents(&self, task: &Task) -> Result<DeclaredAgents, HarnessError> {
        let Some(source) = task.agents.as_deref() else {
            return Ok(DeclaredAgents::default());
        };
        let trusted = self.trusted_declarations(task)?;
        let mcp: Vec<String> = task
            .mcp
            .as_ref()
            .map(|hub| hub.servers().iter().map(|s| s.name.clone()).collect())
            .unwrap_or_default();
        let system = task.system.as_ref().filter(|_| task.system_ready);
        Ok(self.agents_in(
            &task.worktree.path,
            &trusted,
            &task.skills,
            &mcp,
            source,
            system,
        ))
    }

    /// The agents of a task in `root`: `trusted`, what the project's trust allows of it,
    /// the user's and termorcharness's, kept to the task's `skills` and `mcp` servers and
    /// resolved against its `source` of sub-agents.
    pub(super) fn agents_in(
        &self,
        root: &Path,
        trusted: &[Declaration],
        skills: &Skills,
        mcp: &[String],
        source: &dyn AgentSource,
        system: Option<&BoundSystem>,
    ) -> DeclaredAgents {
        DeclaredAgents::resolve(&Context {
            root,
            trusted,
            user: self.config.user_agents.as_deref(),
            skills,
            mcp,
            source,
            system,
        })
    }

    /// Resolves the agents of `task` again; journaled (`agents.loaded`) when they are
    /// not those of `before`, and told to the engine with the next message when `note`.
    fn take_agents(&self, task: &mut Task, before: &Value, note: bool) -> Result<(), HarnessError> {
        let agents = self.resolve_agents(task)?;
        if !agents.same_as(before) {
            self.record(&task.id, None, "agents.loaded", agents.journal())?;
            if note {
                task.add_note(agents.change_note());
            }
        }
        task.declared_agents = agents;
        Ok(())
    }

    /// Before the engine starts, once its source of sub-agents is set and the skills
    /// and MCP servers are loaded: the agents its instructions will list
    /// ([`Task::project_context`]). Compared with what the session last journaled, so a
    /// reopened session says nothing when nothing changed.
    pub fn load_agents(&self, task: &mut Task) -> Result<(), HarnessError> {
        let events = self.journal.task_events(&task.id)?;
        let before = events
            .iter()
            .rev()
            .find(|e| e.kind == "agents.loaded")
            .map_or(Value::Null, |e| e.payload.clone());
        self.take_agents(task, &before, false)
    }

    /// Before each turn, after the skills: agents that changed since the engine got them
    /// are journaled and come to the engine with the next message, if it `takes` them.
    pub(super) fn refresh_agents(&self, task: &mut Task, takes: bool) -> Result<(), HarnessError> {
        let before = task.declared_agents.journal();
        self.take_agents(task, &before, takes)
    }
}
