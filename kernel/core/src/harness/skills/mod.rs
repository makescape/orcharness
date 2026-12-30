//! Skills (DEV-ESC-63), as Agent Skills writes them (https://agentskills.io/specification):
//! a folder with a `SKILL.md` whose front matter gives `name` and `description`, maybe
//! `scripts/` and `references/`. Orcharness lists them in the instructions of every engine,
//! name, description and folder, and the model loads one when it applies, in the kernel:
//! `orcharness.skill("name")` returns its `SKILL.md` and its files. Its scripts run in the
//! kernel, under the policy and the cards as any command.
//!
//! - From the task's folder, `.agents/skills` and `.claude/skills` from its root down to
//!   the folder of the session, only what the user trusted ([`Harness::trusted_declarations`]),
//!   each skill read again and checked against the digest it was trusted with.
//! - From the user's folder of the session's engine, read on the host: Claude Code's
//!   `$CLAUDE_CONFIG_DIR/skills` (else `~/.claude/skills`), Codex's `$CODEX_HOME/skills`
//!   (else `~/.codex/skills`), as their agents read them natively
//!   (`native_user_skills` of [`crate::harness::HarnessConfig`]); for another engine, or
//!   one whose folder is not there, orcharness's, `$XDG_CONFIG_HOME/orcharness/skills`
//!   or `~/.config/orcharness/skills` (`user_skills`).
//!
//! - From the extensions the user installed for the project ([`crate::harness::extensions`]), last
//!   and under names of their own, their commands (`commands/*.md`) being skills only the user
//!   calls.
//!
//! The kernel reads a skill's folder and never writes it: the skill folders of the task's
//! folder are denied to its writes, as the protected paths are, and `orcharness.write_file`
//! asks a card there; the user's folder is readable only.
mod catalog;
pub(in crate::harness) mod frontmatter;

pub use catalog::{Skill, SkillOrigin, SkillWarning, Skills, SKILLS_LIMIT};

use super::extensions::{self, Loaded};
use super::rules::{agent_home, folders, user_config_dir, RulesFor};
use super::systems::BoundSystem;
use super::trust::declare::SKILL_DIRS;
use super::{Declaration, Harness, HarnessError, Task};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The user's skills, for every project: `$XDG_CONFIG_HOME/orcharness/skills`, else
/// `~/.config/orcharness/skills`, beside the user's rules.
pub fn user_skills_path() -> Option<PathBuf> {
    Some(user_config_dir()?.join("skills"))
}

/// The user's skills folder an agent reads natively, for that engine only
/// (`HarnessConfig::native_user_skills`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeUserSkills {
    /// Engine whose native skill discovery uses this directory.
    pub engine: RulesFor,
    /// Native user skills directory inspected for that engine.
    pub dir: PathBuf,
}

/// The skills folders Claude Code and Codex read natively, from the variables they
/// read too: `$CLAUDE_CONFIG_DIR/skills` (else `~/.claude/skills`); for Codex, its
/// documented user folder `$HOME/.agents/skills`
/// (https://learn.chatgpt.com/docs/build-skills#where-to-save-skills), then
/// `$CODEX_HOME/skills` (else `~/.codex/skills`), which earlier Codex versions read.
pub fn native_user_skills() -> Vec<NativeUserSkills> {
    let home = orcharness_kernel_platform::home_dir();
    let claude = agent_home("CLAUDE_CONFIG_DIR", ".claude")
        .map(|dir| (RulesFor::Claude, dir.join("skills")));
    let agents = home.map(|home| (RulesFor::Codex, home.join(".agents").join("skills")));
    let codex = agent_home("CODEX_HOME", ".codex").map(|dir| (RulesFor::Codex, dir.join("skills")));
    [claude, agents, codex]
        .into_iter()
        .flatten()
        .map(|(engine, dir)| NativeUserSkills { engine, dir })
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
    /// The user's skills folders of `engine`, in order: its agent's own that are there,
    /// else orcharness's. Never another agent's.
    fn user_skills_of(&self, engine: RulesFor) -> Vec<&Path> {
        let native: Vec<&Path> = self
            .config
            .native_user_skills
            .iter()
            .filter(|native| native.engine == engine && native.dir.is_dir())
            .map(|native| native.dir.as_path())
            .collect();
        match native.is_empty() {
            true => self
                .config
                .user_skills
                .iter()
                .map(PathBuf::as_path)
                .collect(),
            false => native,
        }
    }

    /// The user's skills folders of every engine, resolved: where a link of one of them
    /// may lead (`catalog::followed_link`).
    fn linkable_skills_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let all = self
            .config
            .native_user_skills
            .iter()
            .map(|native| native.dir.as_path());
        for dir in all.chain(self.config.user_skills.as_deref()) {
            if let Ok(dir) = orcharness_kernel_platform::canonicalize(dir) {
                if dir.is_dir() && !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
        }
        dirs
    }

    /// The user's skills folders of `engine` as the kernel may read them: resolved, then
    /// each other skills folder one of their links leads to, so that a linked skill's
    /// scripts are readable too.
    fn user_skills_dirs(&self, engine: RulesFor) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .user_skills_of(engine)
            .into_iter()
            .filter_map(|dir| orcharness_kernel_platform::canonicalize(dir).ok())
            .filter(|dir| dir.is_dir())
            .collect();
        let linkable = self.linkable_skills_dirs();
        for dir in dirs.clone() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if let Some((target, _)) = catalog::followed_link(&dir, name, &linkable) {
                    if !dirs.contains(&target) {
                        dirs.push(target);
                    }
                }
            }
        }
        dirs
    }

    /// The kernel of a sub-agent or a reviewer on `engine` (a registry id; empty: the
    /// session's, `home`), from a copy of the session's `config`: the user's skills
    /// folders the session's kernel was given (`added`, [`Task::user_skill_roots`]) are
    /// taken out, whatever they point to now, then `engine`'s own put in.
    pub(super) fn skills_kernel(
        &self,
        config: &mut orcharness_kernel_python::KernelConfig,
        added: &[PathBuf],
        home: RulesFor,
        engine: &str,
    ) {
        let engine = match engine {
            "" => home,
            engine => RulesFor::of(engine),
        };
        config.readable_roots.retain(|root| !added.contains(root));
        config.write_denied.retain(|root| !added.contains(root));
        for user in self.user_skills_dirs(engine) {
            config.readable_roots.push(user.clone());
            config.write_denied.push(user);
        }
    }

    /// The kernel's side of the skills: it reads them, and writes none of their folders.
    /// Before its first cell, which starts it.
    pub(super) fn guard_skills(&self, task: &mut Task) {
        let roots = project_skill_dirs(&task.worktree.path, &task.rules.dir);
        let config = &mut task.kernel.config;
        config.write_denied.extend(roots);
        for user in self.user_skills_dirs(task.engine) {
            config.readable_roots.push(user.clone());
            config.write_denied.push(user.clone());
            task.user_skill_roots.push(user);
        }
        // The accepted copies of every extension, one installed later included: a kernel is given
        // its folders once. Not the list, nor what waits for the user's word.
        if self.extensions_enabled() {
            let copies = self
                .config
                .data_dir
                .join(extensions::DIR)
                .join(extensions::COPIES);
            let made = orcharness_kernel_platform::private_dir(&copies)
                .and_then(|()| orcharness_kernel_platform::canonicalize(&copies));
            if let Ok(copies) = made {
                config.readable_roots.push(copies.clone());
                config.write_denied.push(copies);
            }
        }
    }

    fn resolve_skills(&self, task: &mut Task) -> Result<Skills, HarnessError> {
        let trusted = self.trusted_declarations(task)?;
        let extensions = self.extensions_of_task(task)?;
        let system = task.system.as_ref().filter(|_| task.system_ready);
        self.skills_in(
            &task.worktree.path,
            &trusted,
            system,
            task.engine,
            &extensions,
        )
    }

    /// The skills of a task in `root` on `engine`: `trusted`, what the project's trust
    /// allows of it, the user's of that engine, those of its `extensions`, and those of its
    /// orchestration `system`, if bound and trusted.
    pub(super) fn skills_in(
        &self,
        root: &Path,
        trusted: &[Declaration],
        system: Option<&BoundSystem>,
        engine: RulesFor,
        extensions: &Loaded,
    ) -> Result<Skills, HarnessError> {
        let users = self.user_skills_of(engine);
        let skills = Skills::resolve(root, trusted, &users, &self.linkable_skills_dirs())
            .with_extensions(extensions);
        match system {
            Some(system) => skills.with_system(system).map_err(HarnessError::System),
            None => Ok(skills),
        }
    }

    /// The skills a sub-agent or a reviewer on `engine` (a registry id) may load: the
    /// session's when it runs on the session's engine (or names none), else resolved
    /// for that engine, its agent's own user skills and never the session's agent's.
    pub(super) fn skills_for(&self, task: &Task, engine: &str) -> Result<Skills, HarnessError> {
        let engine = match engine {
            "" => return Ok(task.skills.clone()),
            engine => RulesFor::of(engine),
        };
        if engine == task.engine {
            return Ok(task.skills.clone());
        }
        let trusted = self.trusted_declarations(task)?;
        let system = task.system.as_ref().filter(|_| task.system_ready);
        let project = self.memory_project_of_task(task);
        let extensions = self.extensions_of(project.as_deref()).unwrap_or_default();
        self.skills_in(&task.worktree.path, &trusted, system, engine, &extensions)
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
    fn each_engine_lists_its_agent_s_user_skills_else_orcharness_kernel_s() {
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
        write("orcharness/skills", "own");
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.user_skills = Some(dir.path().join("orcharness/skills"));
        config.native_user_skills = vec![
            NativeUserSkills {
                engine: RulesFor::Claude,
                dir: dir.path().join("claude-home/skills"),
            },
            NativeUserSkills {
                engine: RulesFor::Codex,
                dir: dir.path().join("home/.agents/skills"),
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
            let skills = harness
                .skills_in(&root, &[], None, engine, &Loaded::default())
                .unwrap();
            skills
                .skills
                .into_iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(RulesFor::Claude), ["x"]);
        assert_eq!(names(RulesFor::Codex), ["own"]);
        assert_eq!(names(RulesFor::Other), ["own"]);
        // Codex's documented user folder, then its older one; the first wins a name.
        write("home/.agents/skills", "a");
        write("home/.agents/skills", "c");
        write("codex-home/skills", "c");
        write("codex-home/skills", "old");
        assert_eq!(names(RulesFor::Codex), ["a", "c", "old"]);
        assert_eq!(names(RulesFor::Claude), ["x"]);
    }

    /// A task created and reopened on Claude may run the scripts of Claude's own
    /// user skills in its sandboxed kernel: the engine is known before the kernel's
    /// readable folders are.
    #[test]
    fn a_native_skill_is_readable_by_the_kernel_and_never_reaches_another_engine() {
        use crate::engine::ScriptedEngine;
        use crate::harness::{HarnessConfig, Identity, NullSink};
        use crate::permissions::{Decision, PermissionMode, StaticApprover};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("claude-home/skills");
        let script = native.join("x/scripts/run.py");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(
            native.join("x/SKILL.md"),
            "---\nname: x\ndescription: Does x.\n---\nRun scripts/run.py.\n",
        )
        .unwrap();
        std::fs::write(&script, "print('native-script-ok')\n").unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.native_user_skills = vec![NativeUserSkills {
            engine: RulesFor::Claude,
            dir: native.clone(),
        }];
        let approver = std::sync::Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, std::sync::Arc::new(NullSink)).unwrap();
        let read = format!(
            "print(open({:?}).read())",
            orcharness_kernel_platform::canonicalize(&script)
                .unwrap()
                .display()
                .to_string()
        );
        let printed = |task: &mut Task| {
            let mut engine = ScriptedEngine::from_cells(&[read.as_str()]);
            harness.run_turn(task, "Run", &mut engine).unwrap();
            let events = harness.journal().task_events(&task.id).unwrap();
            events
                .iter()
                .filter(|e| e.kind == "kernel.output" && e.turn == Some(task.turn()))
                .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
                .collect::<String>()
        };
        let identity = Identity {
            engine: Some("claude".into()),
            ..Identity::default()
        };
        let mut task = harness
            .create_task_as(&repo, "native-1", "HEAD", PermissionMode::Auto, identity)
            .unwrap();
        assert_eq!(task.skills.skills[0].name, "x");
        // A sub-agent or a reviewer on Codex resolves its own catalog: never Claude's skills.
        let names = |engine: &str| -> Vec<String> {
            let skills = harness.skills_for(&task, engine).unwrap();
            skills.skills.into_iter().map(|s| s.name).collect()
        };
        assert_eq!(names("claude"), ["x"]);
        assert_eq!(names(""), ["x"], "no engine named: the session's");
        assert!(names("codex").is_empty());
        let codex = harness.skills_for(&task, "codex").unwrap();
        assert!(codex.open("x").is_err() && codex.block().is_none());
        assert!(printed(&mut task).contains("native-script-ok"));
        harness.close_task(task).unwrap();
        let mut task = harness
            .reopen_task_on("native-1", Some("claude"))
            .unwrap()
            .task;
        assert!(printed(&mut task).contains("native-script-ok"));
        harness.close_task(task).unwrap();
    }

    /// The session's kernel was given Claude's skills folder through a link whose
    /// target then changes: a Codex sub-agent's kernel loses the folder it was given,
    /// not only the one the link points to now.
    #[cfg(unix)]
    #[test]
    fn another_engine_s_kernel_drops_the_folder_given_even_after_its_link_moved() {
        use crate::harness::{HarnessConfig, Identity, NullSink};
        use crate::permissions::{Decision, PermissionMode, StaticApprover};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let link = dir.path().join("claude-skills");
        std::os::unix::fs::symlink(&first, &link).unwrap();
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
                "i",
            ],
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.native_user_skills = vec![NativeUserSkills {
            engine: RulesFor::Claude,
            dir: link.clone(),
        }];
        let approver = std::sync::Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, std::sync::Arc::new(NullSink)).unwrap();
        let identity = Identity {
            engine: Some("claude".into()),
            ..Identity::default()
        };
        let task = harness
            .create_task_as(&repo, "link-1", "HEAD", PermissionMode::Auto, identity)
            .unwrap();
        let first = orcharness_kernel_platform::canonicalize(&first).unwrap();
        assert!(task.kernel.config.readable_roots.contains(&first));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        let mut codex = task.kernel.config.clone();
        harness.skills_kernel(&mut codex, &task.user_skill_roots, task.engine, "codex");
        let second = orcharness_kernel_platform::canonicalize(&second).unwrap();
        assert!(
            !codex.readable_roots.contains(&first),
            "{:?}",
            codex.readable_roots
        );
        assert!(!codex.readable_roots.contains(&second));
        harness.close_task(task).unwrap();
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
