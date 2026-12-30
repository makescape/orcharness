//! What a task started in a folder would get, before any task (`harness_catalog`): the
//! names and descriptions of its skills and declared agents, resolved by the very code a
//! task's [`Harness::load_skills`] and [`Harness::load_agents`] run, under the same trust.
//! Never a skill's body nor an agent's instructions.
use super::placement::{self, Placement};
use super::rules::{relative_dir, RulesFor};
use super::trust::Declarations;
use super::{AgentSource, Harness, HarnessError, SkillOrigin};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// One skill as the catalog lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogSkill {
    /// Skill name available to kernels and engines.
    pub name: String,
    /// Short explanation taken from the skill front matter.
    pub description: String,
    /// `user`, `project`, `system` or `extension`.
    pub source: SkillOrigin,
    /// Only the user calls it, with `/skill:name`: the model is not told of it.
    #[serde(rename = "userOnly", skip_serializing_if = "std::ops::Not::not")]
    pub user_only: bool,
}

/// One declared agent as the catalog lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogAgent {
    /// Name used when requesting the declared agent.
    pub name: String,
    /// Short description supplied by the agent declaration.
    pub description: String,
    /// The engine it runs on; `None` when it takes the task's own and none was named.
    pub engine: Option<String>,
    /// `read`, or `write` for one that may work as a worker.
    pub access: &'static str,
}

/// The skills and agents of a folder, each list sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FolderCatalog {
    /// Skills visible in this folder, sorted by name.
    pub skills: Vec<CatalogSkill>,
    /// Declared agents visible in this folder, sorted by name.
    pub agents: Vec<CatalogAgent>,
}

impl Harness {
    /// What a task started in `folder` on `engine` would list: its project's skills and
    /// agents only once the user trusted them as they are, the user's skills of that
    /// engine, the user's and orcharness's own agents, resolved against `agents`, its
    /// source of sub-agents; no agent without one, as a task that cannot delegate.
    /// Nothing is journaled, nothing started.
    ///
    /// The declarations are read in the folder's checkout, where a task in a worktree
    /// reads them in its own checkout of the same commit.
    pub fn folder_catalog(
        &self,
        folder: &Path,
        engine: RulesFor,
        agents: Option<&dyn AgentSource>,
    ) -> Result<FolderCatalog, HarnessError> {
        let (root, dir) = self.task_root(folder)?;
        let found = Declarations::read_down(&root, &dir);
        let trusted = self.trusted_of(found, || self.project_of_folder(folder))?;
        let project = self.memory_project(folder).ok().flatten();
        let extensions = self.extensions_of(project.as_deref()).unwrap_or_default();
        let skills = self.skills_in(&root, &trusted, None, engine, &extensions)?;
        let agents = agents
            .map(|source| self.agents_in(&root, &trusted, &skills, &[], source, None))
            .unwrap_or_default();
        let mut catalog = FolderCatalog {
            skills: skills
                .skills
                .into_iter()
                .map(|skill| CatalogSkill {
                    name: skill.name,
                    description: skill.description,
                    source: skill.origin,
                    user_only: skill.disable_model_invocation,
                })
                .collect(),
            agents: agents
                .agents
                .into_iter()
                .map(|agent| CatalogAgent {
                    name: agent.name,
                    description: agent.description,
                    engine: Some(agent.runs_on.engine).filter(|e| !e.is_empty()),
                    access: agent.access,
                })
                .collect(),
        };
        catalog.skills.sort_by(|a, b| a.name.cmp(&b.name));
        catalog.agents.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(catalog)
    }

    /// The root a task on `folder` works in, and the folder of the session within it,
    /// as its placement decides: the repository's checkout for a worktree, the folder
    /// itself otherwise.
    pub(super) fn task_root(&self, folder: &Path) -> Result<(PathBuf, String), HarnessError> {
        let folder = orcharness_kernel_platform::canonicalize(folder)?;
        match placement::placement(&self.config.data_dir, &folder).map_err(HarnessError::Trust)? {
            Placement::Worktree => {
                let root = orcharness_kernel_git::repository_root(&folder)?;
                let dir = relative_dir(&root, &folder);
                Ok((root, dir))
            }
            Placement::Folder => Ok((folder, String::new())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    /// A task on Claude that may delegate to Claude and Codex; no catalog of models.
    struct Source;

    impl AgentSource for Source {
        fn connect(
            &self,
            _: &str,
            _: &Path,
            _: &str,
            _: Option<&str>,
        ) -> Result<Box<dyn Engine>, String> {
            Err("unused".into())
        }
        fn home_engine(&self) -> &str {
            "claude"
        }
        fn engines(&self) -> Vec<String> {
            vec!["claude".into(), "codex".into()]
        }
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn front(name: &str, more: &str) -> String {
        format!("---\nname: {name}\ndescription: The {name}.\n{more}---\nSecret body of {name}.\n")
    }

    fn names<T>(list: &[T], name: impl Fn(&T) -> &str) -> Vec<&str> {
        list.iter().map(name).collect()
    }

    #[test]
    fn a_folder_lists_what_its_task_would_get_the_project_s_once_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let (project, user) = (dir.path().join("project"), dir.path().join("user"));
        write(
            &project,
            ".claude/skills/review/SKILL.md",
            &front("review", ""),
        );
        write(
            &project,
            ".orcharness/agents/tester.md",
            &front("tester", "model: codex:default\n"),
        );
        // On an engine the task cannot delegate to: a task leaves it out, so does the list.
        write(
            &project,
            ".orcharness/agents/far.md",
            &front("far", "model: opencode:default\n"),
        );
        write(&user, "skills/zeta/SKILL.md", &front("zeta", ""));
        write(&user, "skills/alpha/SKILL.md", &front("alpha", ""));
        write(
            &user,
            "agents/writer.md",
            &front("writer", "access: write\n"),
        );
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.user_skills = Some(user.join("skills"));
        config.user_agents = Some(user.join("agents"));
        let approver = Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, Arc::new(NullSink)).unwrap();

        // Untrusted: the user's and orcharness's only.
        let catalog = harness
            .folder_catalog(&project, RulesFor::Claude, Some(&Source))
            .unwrap();
        assert_eq!(names(&catalog.skills, |s| &s.name), ["alpha", "zeta"]);
        assert!(catalog.skills.iter().all(|s| s.source == SkillOrigin::User));
        assert_eq!(
            names(&catalog.agents, |a| &a.name),
            ["codex-review", "writer"]
        );
        let writer = &catalog.agents[1];
        assert_eq!(writer.description, "The writer.");
        assert_eq!(writer.engine.as_deref(), Some("claude"));

        // Trusted as they are: the project's too, every list by name.
        let read = harness.project_trust(&project).unwrap();
        let digests: Vec<String> = read.declarations.iter().map(|d| d.sha256.clone()).collect();
        harness.trust_project(&project, &digests).unwrap();
        let catalog = harness
            .folder_catalog(&project, RulesFor::Claude, Some(&Source))
            .unwrap();
        assert_eq!(
            names(&catalog.skills, |s| &s.name),
            ["alpha", "review", "zeta"]
        );
        assert_eq!(catalog.skills[1].source, SkillOrigin::Project);
        assert_eq!(
            names(&catalog.agents, |a| &a.name),
            ["codex-review", "tester", "writer"]
        );
        assert_eq!(catalog.agents[1].engine.as_deref(), Some("codex"));
        assert_eq!(catalog.agents[1].access, "read");
        let value = serde_json::to_value(&catalog).unwrap();
        assert_eq!(value["skills"][1]["source"], "project");
        assert_eq!(value["agents"][2]["access"], "write");
        assert!(!value.to_string().contains("Secret body"));

        // Changed since: asked again, so none of the project's.
        write(
            &project,
            ".claude/skills/review/SKILL.md",
            &front("review", "x: 1\n"),
        );
        let catalog = harness
            .folder_catalog(&project, RulesFor::Claude, Some(&Source))
            .unwrap();
        assert_eq!(names(&catalog.skills, |s| &s.name), ["alpha", "zeta"]);

        // No source of sub-agents, no agent; a folder that is not there, refused.
        assert!(harness
            .folder_catalog(&project, RulesFor::Claude, None)
            .unwrap()
            .agents
            .is_empty());
        assert!(harness
            .folder_catalog(&dir.path().join("absent"), RulesFor::Claude, Some(&Source))
            .is_err());
    }

    /// The user's skills are those of the engine the session runs on: Claude Code's
    /// folder for Claude, Codex's for Codex, each name once, orcharness's for another
    /// engine. (Issue #102: every engine got orcharness's, so none of the user's.)
    #[test]
    fn the_user_s_skills_are_those_of_the_session_s_engine() {
        use crate::harness::NativeUserSkills;
        let dir = tempfile::tempdir().unwrap();
        let (project, home) = (dir.path().join("project"), dir.path().join("home"));
        std::fs::create_dir_all(&project).unwrap();
        write(&home, ".claude/skills/pdf/SKILL.md", &front("pdf", ""));
        write(
            &home,
            ".agents/skills/deploy/SKILL.md",
            &front("deploy", ""),
        );
        write(&home, ".codex/skills/deploy/SKILL.md", &front("deploy", ""));
        write(&home, ".codex/skills/review/SKILL.md", &front("review", ""));
        write(
            &home,
            ".config/orcharness/skills/own/SKILL.md",
            &front("own", ""),
        );
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.user_skills = Some(home.join(".config/orcharness/skills"));
        config.native_user_skills = [
            (RulesFor::Claude, ".claude/skills"),
            (RulesFor::Codex, ".agents/skills"),
            (RulesFor::Codex, ".codex/skills"),
        ]
        .into_iter()
        .map(|(engine, path)| NativeUserSkills {
            engine,
            dir: home.join(path),
        })
        .collect();
        let approver = Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, Arc::new(NullSink)).unwrap();
        let skills = |engine| {
            let catalog = harness.folder_catalog(&project, engine, None).unwrap();
            catalog
                .skills
                .into_iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(skills(RulesFor::Claude), ["pdf"]);
        assert_eq!(skills(RulesFor::Codex), ["deploy", "review"]);
        assert_eq!(skills(RulesFor::Other), ["own"]);
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    /// In a repository, a session on a subfolder gets the skills from the root down to
    /// it, as its task in a worktree reads them, and none of a sibling folder.
    #[test]
    fn a_subfolder_of_a_repository_gets_the_skills_of_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, ".agents/skills/root/SKILL.md", &front("root", ""));
        write(&repo, "app/.claude/skills/app/SKILL.md", &front("app", ""));
        write(&repo, "web/.claude/skills/web/SKILL.md", &front("web", ""));
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let approver = Arc::new(StaticApprover(Decision::Allow));
        let config = HarnessConfig::new(dir.path().join("data"));
        let harness = Harness::open(config, approver, Arc::new(NullSink)).unwrap();
        let app = repo.join("app");
        let read = harness.project_trust(&app).unwrap();
        let digests: Vec<String> = read.declarations.iter().map(|d| d.sha256.clone()).collect();
        harness.trust_project(&app, &digests).unwrap();
        let catalog = harness.folder_catalog(&app, RulesFor::Other, None).unwrap();
        assert_eq!(names(&catalog.skills, |s| &s.name), ["app", "root"]);
        assert!(catalog.agents.is_empty());
    }
}
