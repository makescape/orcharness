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
//! - From the user's folder of the session's engine, read on the host: Claude Code's
//!   `$CLAUDE_CONFIG_DIR/skills` (else `~/.claude/skills`), Codex's `$CODEX_HOME/skills`
//!   (else `~/.codex/skills`), as their agents read them natively
//!   (`native_user_skills` of [`crate::harness::HarnessConfig`]); for another engine, or
//!   one whose folder is not there, termorcharness's, `$XDG_CONFIG_HOME/termorcharness/skills`
//!   or `~/.config/termorcharness/skills` (`user_skills`).
//!
//! The kernel reads a skill's folder and never writes it: the skill folders of the task's
//! folder are denied to its writes, as the protected paths are, and `termorcharness.write_file`
//! asks a card there; the user's folder is readable only.
mod catalog;
pub(in crate::harness) mod frontmatter;

pub use catalog::{Skill, SkillOrigin, SkillWarning, Skills, SKILLS_LIMIT};

use super::rules::{agent_home, folders, user_config_dir, RulesFor};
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

/// The user's skills folder an agent reads natively, for that engine only
/// (`HarnessConfig::native_user_skills`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeUserSkills {
    pub engine: RulesFor,
    pub dir: PathBuf,
}

/// The skills folders Claude Code and Codex read natively, from the variables they
/// read too: `$CLAUDE_CONFIG_DIR/skills` (else `~/.claude/skills`) and
/// `$CODEX_HOME/skills` (else `~/.codex/skills`).
pub fn native_user_skills() -> Vec<NativeUserSkills> {
    [
        (RulesFor::Claude, "CLAUDE_CONFIG_DIR", ".claude"),
        (RulesFor::Codex, "CODEX_HOME", ".codex"),
    ]
    .into_iter()
    .filter_map(|(engine, var, default)| {
        Some(NativeUserSkills {
            engine,
            dir: agent_home(var, default)?.join("skills"),
        })
    })
    .collect()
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
    /// The user's skills folder of `engine`: its agent's own when it is there, else
    /// termorcharness's. Never another agent's.
    fn user_skills_of(&self, engine: RulesFor) -> Option<&Path> {
        self.config
            .native_user_skills
            .iter()
            .find(|native| native.engine == engine && native.dir.is_dir())
            .map(|native| native.dir.as_path())
            .or(self.config.user_skills.as_deref())
    }

    /// The user's skills folder of `engine` as the kernel may read it: resolved, if it is one.
    fn user_skills_dir(&self, engine: RulesFor) -> Option<PathBuf> {
        let dir = self.user_skills_of(engine)?;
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
        if let Some(user) = self.user_skills_dir(task.engine) {
            config.readable_roots.push(user.clone());
            config.write_denied.push(user);
        }
    }

    fn resolve_skills(&self, task: &Task) -> Result<Skills, HarnessError> {
        let trusted = self.trusted_declarations(task)?;
        let system = task.system.as_ref().filter(|_| task.system_ready);
        self.skills_in(&task.worktree.path, &trusted, system, task.engine)
    }

    /// The skills of a task in `root` on `engine`: `trusted`, what the project's trust
    /// allows of it, the user's of that engine, and those of its orchestration `system`,
    /// if bound and trusted.
    pub(super) fn skills_in(
        &self,
        root: &Path,
        trusted: &[Declaration],
        system: Option<&BoundSystem>,
        engine: RulesFor,
    ) -> Result<Skills, HarnessError> {
        let user = self.user_skills_of(engine);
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
    fn each_engine_lists_its_agent_s_user_skills_else_termorcharness_s() {
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, name: &str| {
            let path = dir.path().join(path).join(name).join("SKILL.md");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = format!("---\nname: {name}\ndescription: Does {name}.\n---\nBody.\n");
            std::fs::write(path, text).unwrap();
        };
        // A fake CLAUDE_CONFIG_DIR with a skill; Codex's folder is not there.
        write("claude-home/skills", "x");
        write("termorcharness/skills", "own");
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.user_skills = Some(dir.path().join("termorcharness/skills"));
        config.native_user_skills = vec![
            NativeUserSkills {
                engine: RulesFor::Claude,
                dir: dir.path().join("claude-home/skills"),
            },
            NativeUserSkills {
                engine: RulesFor::Codex,
                dir: dir.path().join("codex-home/skills"),
            },
        ];
        let approver = std::sync::Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, std::sync::Arc::new(NullSink)).unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let names = |engine| {
            let skills = harness.skills_in(&root, &[], None, engine).unwrap();
            skills
                .skills
                .into_iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(RulesFor::Claude), ["x"]);
        assert_eq!(names(RulesFor::Codex), ["own"]);
        assert_eq!(names(RulesFor::Other), ["own"]);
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
