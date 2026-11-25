//! The project rules: what the user writes once for every agent, `AGENTS.md`
//! (else `CLAUDE.md`) at the root of the task's folder and in each folder down
//! to the one the session was opened on, plus one file of the user's. Codeharness
//! reads them and gives the same block to every engine (`compose_instructions`),
//! whose own reading is off: Codex by `project_doc_max_bytes=0`, Claude Code by
//! `--setting-sources=` and `--safe-mode`.
//!
//! Files of the folder are read beneath it without following any link, and so are
//! their `@path` inclusions; the user's file is read on the host, outside the sandbox.
mod block;
mod include;

pub(super) use block::folders;
pub use block::{read_user, Origin, RuleFile, Rules, RulesError, Skipped, UserRules, RULES_LIMIT};

use super::{Harness, HarnessError, Task};
use std::path::{Path, PathBuf};

/// The user's rules, for every project: `$XDG_CONFIG_HOME/codeharness/AGENTS.md`, else
/// `~/.config/codeharness/AGENTS.md`, on every system (as OpenCode keeps its own).
pub fn user_rules_path() -> Option<PathBuf> {
    Some(user_config_dir()?.join("AGENTS.md"))
}

/// Codeharness's folder of the user's configuration: `$XDG_CONFIG_HOME/codeharness`, else
/// `~/.config/codeharness`, on every system. Its rules and its skills live there.
pub(super) fn user_config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| codeharness_platform::home_dir().map(|home| home.join(".config")))?;
    Some(config.join("codeharness"))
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
    /// The user's rules file, read before anything of the task is made: an unreadable
    /// one stops the task there.
    pub(super) fn user_rules(&self) -> Result<Option<UserRules>, HarnessError> {
        Ok(read_user(self.config.user_rules.as_deref())?)
    }

    /// Before each turn: rules that changed since the engine got them are journaled
    /// (`task.rules_changed`) and come to the engine with the next message, if it
    /// `takes` them (`Engine::takes_rules`).
    pub(super) fn refresh_rules(&self, task: &mut Task, takes: bool) -> Result<(), HarnessError> {
        let user = self.user_rules()?;
        let rules = Rules::read(&task.worktree.path, &task.rules.dir, user.as_ref());
        if rules.same_as(&task.rules.journal()) {
            return Ok(());
        }
        self.record(&task.id, None, "task.rules_changed", rules.journal())?;
        if takes {
            task.add_note(rules.change_note());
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
