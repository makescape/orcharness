//! The project rules: `AGENTS.md` or `CLAUDE.md` at the root of the task's folder
//! and in each folder down to the one the session was opened on, after the user's
//! files: termorcharness's, for every engine, then the one the engine reads natively
//! (Claude Code's `CLAUDE.md`, Codex's `AGENTS.md`). Termorcharness reads them and
//! gives each engine its block (`compose_instructions`), whose own reading is off:
//! Codex by `project_doc_max_bytes=0`, Claude Code by `--setting-sources=` and
//! `--safe-mode`.
//!
//! Files of the folder are read beneath it without following any link, and so are
//! their `@path` inclusions; the user's file is read on the host, outside the sandbox.
mod block;
mod include;

pub(super) use block::folders;
pub use block::{
    read_user, Audience, Origin, RuleFile, Rules, RulesError, RulesFor, Skipped, UserRules,
    RULES_LIMIT,
};

use super::{Harness, HarnessError, Task};
use std::path::{Path, PathBuf};

/// The user's rules, for every project: `$XDG_CONFIG_HOME/termorcharness/AGENTS.md`, else
/// `~/.config/termorcharness/AGENTS.md`, on every system (as OpenCode keeps its own).
pub fn user_rules_path() -> Option<PathBuf> {
    Some(user_config_dir()?.join("AGENTS.md"))
}

/// The user's file of an agent, read for that agent only (`HarnessConfig::native_user_rules`):
/// the first of `candidates` that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeUserRules {
    pub audience: Audience,
    pub candidates: Vec<PathBuf>,
}

/// The user's files Claude Code and Codex read natively, from the variables they read
/// too: `$CLAUDE_CONFIG_DIR/CLAUDE.md` (else `~/.claude/CLAUDE.md`), and in
/// `$CODEX_HOME` (else `~/.codex`) `AGENTS.override.md`, else `AGENTS.md`.
pub fn native_user_rules() -> Vec<NativeUserRules> {
    let dir = agent_home;
    let mut files = Vec::new();
    if let Some(claude) = dir("CLAUDE_CONFIG_DIR", ".claude") {
        files.push(NativeUserRules {
            audience: Audience::Claude,
            candidates: vec![claude.join("CLAUDE.md")],
        });
    }
    if let Some(codex) = dir("CODEX_HOME", ".codex") {
        files.push(NativeUserRules {
            audience: Audience::Codex,
            candidates: vec![codex.join("AGENTS.override.md"), codex.join("AGENTS.md")],
        });
    }
    files
}

/// An agent's own folder of the user's: `$var` when absolute, else `~/<default>`.
pub(super) fn agent_home(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| termorcharness_platform::home_dir().map(|home| home.join(default)))
}

/// Termorcharness's folder of the user's configuration: `$XDG_CONFIG_HOME/termorcharness`, else
/// `~/.config/termorcharness`, on every system. Its rules and its skills live there.
pub(super) fn user_config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| termorcharness_platform::home_dir().map(|home| home.join(".config")))?;
    Some(config.join("termorcharness"))
}

/// The folder of the session under the root of the task's folder, with `/`;
/// `""` when it is the root or not under it.
pub(super) fn relative_dir(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root)
        .map(|rel| {
            rel.components()
                .filter_map(|c| match c {
                    std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

impl Harness {
    /// The user's rules files, read before anything of the task is made: termorcharness's,
    /// then each agent's own. An unreadable one stops the task there.
    pub(super) fn user_rules(&self) -> Result<Vec<UserRules>, HarnessError> {
        let mut files: Vec<UserRules> = read_user(self.config.user_rules.as_deref())?
            .into_iter()
            .collect();
        for native in &self.config.native_user_rules {
            for candidate in &native.candidates {
                if let Some(file) = read_user(Some(candidate))? {
                    files.push(file.for_engines(native.audience));
                    break;
                }
            }
        }
        Ok(files)
    }

    /// Before each turn: rules that changed since the engine got them are journaled
    /// (`task.rules_changed`) and come to `engine` with the next message, if it
    /// `takes` them (`Engine::takes_rules`).
    pub(super) fn refresh_rules(
        &self,
        task: &mut Task,
        takes: bool,
        engine: RulesFor,
    ) -> Result<(), HarnessError> {
        let user = self.user_rules()?;
        let rules = Rules::read(&task.worktree.path, &task.rules.dir, &user);
        if rules.same_as(&task.rules.journal()) {
            return Ok(());
        }
        self.record(&task.id, None, "task.rules_changed", rules.journal())?;
        if takes {
            task.add_note(rules.change_note(engine));
        }
        task.rules = rules;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_folder_is_relative_to_the_root() {
        let root = Path::new("/r/repo");
        assert_eq!(relative_dir(root, Path::new("/r/repo/a/b")), "a/b");
        assert_eq!(relative_dir(root, root), "");
        assert_eq!(relative_dir(root, Path::new("/elsewhere")), "");
    }
}
