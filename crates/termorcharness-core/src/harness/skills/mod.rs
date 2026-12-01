//! Skills (DEV-ESC-63), as Agent Skills writes them (https://agentskills.io/specification):
//! a folder with a `SKILL.md` whose front matter gives `name` and `description`, maybe
//! `scripts/` and `references/`. Termorcharness lists them in the instructions of every engine,
//! name, description and folder, and the model loads one when it applies, in the kernel:
//! `termorcharness.skill("name")` returns its `SKILL.md` and its files. Its scripts run in the
//! kernel, under the policy and the cards as any command.
//!
//! - From the task's folder, `.agents/skills` and `.claude/skills` from its root down to
//!   the folder of the session, only what the user trusted ([`Harness::trusted_declarations`]),
//!   each skill read again and checked against the digest it was trusted with.
//! - From the user's folder, `$XDG_CONFIG_HOME/termorcharness/skills` or `~/.config/termorcharness/skills`,
//!   read on the host (`user_skills` of [`crate::harness::HarnessConfig`]).
//!
//! The kernel reads a skill's folder and never writes it: the skill folders of the task's
//! folder are denied to its writes, as the protected paths are, and `termorcharness.write_file`
//! asks a card there; the user's folder is readable only.
mod catalog;
pub(in crate::harness) mod frontmatter;

pub use catalog::{Skill, SkillOrigin, SkillWarning, Skills, SKILLS_LIMIT};

use super::rules::{folders, user_config_dir};
use super::systems::BoundSystem;
use super::trust::declare::SKILL_DIRS;
use super::{Declaration, Harness, HarnessError, Task};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The user's skills, for every project: `$XDG_CONFIG_HOME/termorcharness/skills`, else
/// `~/.config/termorcharness/skills`, beside the user's rules.
pub fn user_skills_path() -> Option<PathBuf> {
    Some(user_config_dir()?.join("skills"))
}

/// Whether `path`, `a/b` relative to the task's folder, is in a skill folder of any
/// folder: `.agents/skills/…` or `.claude/skills/…`, at any depth. Case is ignored
/// conservatively on every platform, whose directories may treat names as aliases.
pub fn is_skill_path(path: &str) -> bool {
    let names: Vec<String> = Path::new(path)
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    names.windows(2).any(|pair| {
        SKILL_DIRS.iter().any(|dir| {
            dir.split_once('/').is_some_and(|(root, skills)| {
                crate::permissions::protected_component_eq(&pair[0], root)
                    && crate::permissions::protected_component_eq(&pair[1], skills)
            })
        })
    })
}

/// The skill folders of the task's folder `root` that its skills may come from, root
/// down to `dir`, whether they exist yet or not: never written by the kernel.
fn project_skill_dirs(root: &Path, dir: &str) -> Vec<PathBuf> {
    folders(dir)
        .iter()
        .flat_map(|folder| {
            SKILL_DIRS.map(|skills| {
                let parts = folder.split('/').chain(skills.split('/'));
                parts
                    .filter(|p| !p.is_empty())
                    .fold(root.to_path_buf(), |path, p| path.join(p))
            })
        })
        .collect()
}

impl Harness {
    /// The user's skills folder as the kernel may read it: resolved, if it is one.
    fn user_skills_dir(&self) -> Option<PathBuf> {
        let dir = self.config.user_skills.as_deref()?;
        termorcharness_platform::canonicalize(dir)
            .ok()
            .filter(|dir| dir.is_dir())
    }

    /// The kernel's side of the skills: it reads them, and writes none of their folders.
    /// Before its first cell, which starts it.
    pub(super) fn guard_skills(&self, task: &mut Task) {
        let roots = project_skill_dirs(&task.worktree.path, &task.rules.dir);
        let config = &mut task.kernel.config;
        config.write_denied.extend(roots);
        if let Some(user) = self.user_skills_dir() {
            config.readable_roots.push(user.clone());
            config.write_denied.push(user);
        }
    }

    fn resolve_skills(&self, task: &Task) -> Result<Skills, HarnessError> {
        let trusted = self.trusted_declarations(task)?;
        let system = task.system.as_ref().filter(|_| task.system_ready);
        self.skills_in(&task.worktree.path, &trusted, system)
    }

    /// The skills of a task in `root`: `trusted`, what the project's trust allows of it,
    /// the user's, and those of its orchestration `system`, if bound and trusted.
    pub(super) fn skills_in(
        &self,
        root: &Path,
        trusted: &[Declaration],
        system: Option<&BoundSystem>,
    ) -> Result<Skills, HarnessError> {
        let user = self.config.user_skills.as_deref();
        let skills = Skills::resolve(root, trusted, user);
        match system {
            Some(system) => skills.with_system(system).map_err(HarnessError::System),
            None => Ok(skills),
        }
    }

    /// Resolves the skills of `task` again; journaled (`skills.loaded`) when they are not
    /// those of `before`, and told to the engine with the next message when `note`.
    pub(super) fn take_skills(
        &self,
        task: &mut Task,
        before: &Value,
        note: bool,
    ) -> Result<(), HarnessError> {
        let skills = self.resolve_skills(task)?;
        if !skills.same_as(before) {
            self.record(&task.id, None, "skills.loaded", skills.journal())?;
            if note {
                task.add_note(skills.change_note());
            }
        }
        task.skills = skills;
        Ok(())
    }

    /// Before the engine starts, once the project's trust is settled: the skills its
    /// instructions will list ([`Task::project_context`]).
    pub fn load_skills(&self, task: &mut Task) -> Result<(), HarnessError> {
        let before = task.skills.journal();
        self.take_skills(task, &before, false)
    }

    /// Before each turn: skills that changed since the engine got them are journaled
    /// and come to the engine with the next message, if it `takes` them.
    pub(super) fn refresh_skills(&self, task: &mut Task, takes: bool) -> Result<(), HarnessError> {
        let before = task.skills.journal();
        self.take_skills(task, &before, takes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skill_folder_is_known_at_any_depth() {
        for path in [
            ".claude/skills/review/SKILL.md",
            ".agents/skills/x",
            "app/web/.claude/skills/x/scripts/run.py",
            ".claude/skills",
        ] {
            assert!(is_skill_path(path), "{path}");
        }
        for path in [
            ".claude/settings.json",
            "skills/x",
            ".claude/other/skills",
            "a.claude/skills",
        ] {
            assert!(!is_skill_path(path), "{path}");
        }
        assert!(is_skill_path(".CLAUDE/Skills/x"));
        assert!(is_skill_path(".agentſ/ſkillſ/x"));
    }

    #[test]
    fn the_folders_denied_go_down_to_the_session_folder() {
        let root = Path::new("/w");
        let dirs = project_skill_dirs(root, "app/web");
        assert_eq!(dirs.len(), 6);
        assert_eq!(dirs[0], root.join(".agents").join("skills"));
        let deepest = ["app", "web", ".claude", "skills"]
            .iter()
            .fold(root.to_path_buf(), |p, n| p.join(n));
        assert_eq!(dirs[5], deepest);
    }
}
