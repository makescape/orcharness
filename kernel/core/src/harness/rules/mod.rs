//! The project rules: `AGENTS.md` or `CLAUDE.md` at the root of the task's folder
//! and in each folder down to the one the session was opened on, after the user's
//! files: the one each engine reads natively (Claude Code's `CLAUDE.md`, Codex's
//! `AGENTS.override.md` or `AGENTS.md`) when it is there, else orcharness's. Orcharness reads them and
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

/// The user's rules, for every project: `$XDG_CONFIG_HOME/orcharness/AGENTS.md`, else
/// `~/.config/orcharness/AGENTS.md`, on every system (as OpenCode keeps its own).
pub fn user_rules_path() -> Option<PathBuf> {
    Some(user_config_dir()?.join("AGENTS.md"))
}

/// The user's file of an agent, read for that agent only (`HarnessConfig::native_user_rules`):
/// the first of `candidates` that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeUserRules {
    /// Engine audience that uses this user's native rules.
    pub audience: Audience,
    /// Ordered paths to try before choosing the first existing file.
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

/// The user's rules files: orcharness's `own`, then each agent's native file. An
/// agent whose native file is there gets it in place of orcharness's, as it would
/// natively; one without gets orcharness's. Only a file `engine` reads stops the
/// task when it does not read: another engine's is left out, and its own turns say so.
fn user_files(
    own: Option<&Path>,
    natives: &[NativeUserRules],
    engine: RulesFor,
) -> Result<Vec<UserRules>, RulesError> {
    let mut found = Vec::new();
    let mut unread = Vec::new();
    for native in natives {
        for candidate in &native.candidates {
            match read_user(Some(candidate)) {
                Ok(Some(file)) => {
                    found.push(file.for_engines(native.audience));
                    break;
                }
                Ok(None) => {}
                Err(error) if native.audience.reaches(engine) => return Err(error),
                Err(error) => {
                    unread.push(UserRules::unread(&error, native.audience));
                    break;
                }
            }
        }
    }
    let missing = |audience| !found.iter().any(|f: &UserRules| f.audience() == audience);
    let shared = Audience::others_and(missing(Audience::Claude), missing(Audience::Codex));
    let own = match read_user(own) {
        Ok(file) => file,
        Err(error) if shared.reaches(engine) => return Err(error),
        Err(error) => {
            unread.push(UserRules::unread(&error, shared));
            None
        }
    };
    let mut files: Vec<UserRules> = own
        .map(|file| file.for_engines(shared))
        .into_iter()
        .collect();
    files.extend(found);
    files.extend(unread);
    Ok(files)
}

/// An agent's own folder of the user's: `$var` when absolute, else `~/<default>`.
pub(super) fn agent_home(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| orcharness_kernel_platform::home_dir().map(|home| home.join(default)))
}

/// Orcharness's folder of the user's configuration: `$XDG_CONFIG_HOME/orcharness`, else
/// `~/.config/orcharness`, on every system. Its rules and its skills live there.
pub(super) fn user_config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| orcharness_kernel_platform::home_dir().map(|home| home.join(".config")))?;
    Some(config.join("orcharness"))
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
    /// The user's rules files, read before anything of the task is made ([`user_files`]).
    /// One that `engine` needs and that does not read stops the task there.
    pub(super) fn user_rules(&self, engine: RulesFor) -> Result<Vec<UserRules>, HarnessError> {
        Ok(user_files(
            self.config.user_rules.as_deref(),
            &self.config.native_user_rules,
            engine,
        )?)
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
        // The engine of this turn: another one since the last turn reads its own
        // user files from now on, its MCP servers before this message.
        if task.engine != engine {
            task.engine = engine;
            self.refresh_mcp(task)?;
        }
        let user = self.user_rules(engine)?;
        let rules = Rules::read(&task.worktree.path, &task.rules.dir, &user);
        // The same files: nothing to journal nor to tell, but what does not read may
        // have changed (`Rules::check`), so the state in memory is this read's.
        if rules.same_as(&task.rules.journal()) {
            task.rules = rules;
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

    #[test]
    fn a_file_that_does_not_read_stops_only_the_engines_that_read_it() {
        let dir = tempfile::tempdir().unwrap();
        // Folders where files are expected: there, and unreadable.
        let (claude, own) = (
            dir.path().join("claude/CLAUDE.md"),
            dir.path().join("own/AGENTS.md"),
        );
        std::fs::create_dir_all(&claude).unwrap();
        let natives = [NativeUserRules {
            audience: Audience::Claude,
            candidates: vec![claude.clone()],
        }];
        assert!(user_files(None, &natives, RulesFor::Claude).is_err());
        // Read for Codex: the task starts, and a Claude sub-agent gets the error, never
        // another file in place of the one Claude reads.
        let codex = user_files(None, &natives, RulesFor::Codex).unwrap();
        let rules = Rules::read(dir.path(), "", &codex);
        assert!(rules.block(RulesFor::Claude).is_none());
        assert!(rules.check(RulesFor::Codex).is_ok());
        assert!(rules
            .check(RulesFor::Claude)
            .unwrap_err()
            .contains("unreadable user rules"));
        assert!(user_files(None, &natives, RulesFor::Other).is_ok());
        // orcharness's file broken: no stop for an engine with its own file.
        std::fs::remove_dir(&claude).unwrap();
        std::fs::write(&claude, "Claude rule.").unwrap();
        std::fs::create_dir_all(&own).unwrap();
        let read = user_files(Some(&own), &natives, RulesFor::Claude).unwrap();
        let rules = Rules::read(dir.path(), "", &read);
        assert!(rules
            .block(RulesFor::Claude)
            .unwrap()
            .contains("Claude rule."));
        assert!(rules.check(RulesFor::Claude).is_ok());
        // A Codex sub-agent of that session would have read orcharness's file: its error.
        assert!(rules.check(RulesFor::Codex).is_err());
        assert!(user_files(Some(&own), &natives, RulesFor::Codex).is_err());
    }

    /// The files read stay the same while Codex's own starts, then stops, not reading:
    /// each refresh says it, in both directions.
    #[test]
    fn a_refresh_keeps_what_does_not_read_current() {
        use crate::harness::{HarnessConfig, Identity, NullSink};
        use crate::permissions::{Decision, PermissionMode, StaticApprover};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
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
        let codex = dir.path().join("codex/AGENTS.md");
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.native_user_rules = vec![NativeUserRules {
            audience: Audience::Codex,
            candidates: vec![codex.clone()],
        }];
        let approver = std::sync::Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, std::sync::Arc::new(NullSink)).unwrap();
        let identity = Identity {
            engine: Some("claude".into()),
            ..Identity::default()
        };
        let mut task = harness
            .create_task_as(&repo, "refresh-1", "HEAD", PermissionMode::Auto, identity)
            .unwrap();
        assert!(task.rules.check(RulesFor::Codex).is_ok());
        std::fs::create_dir_all(&codex).unwrap();
        harness
            .refresh_rules(&mut task, false, RulesFor::Claude)
            .unwrap();
        assert!(task.rules.check(RulesFor::Codex).is_err());
        std::fs::remove_dir(&codex).unwrap();
        harness
            .refresh_rules(&mut task, false, RulesFor::Claude)
            .unwrap();
        assert!(task.rules.check(RulesFor::Codex).is_ok());
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_native_user_file_replaces_orcharness_kernel_s_for_its_engine_only() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let (claude, codex) = (dir.path().join("claude"), dir.path().join("codex"));
        let natives = [
            NativeUserRules {
                audience: Audience::Claude,
                candidates: vec![claude.join("CLAUDE.md")],
            },
            NativeUserRules {
                audience: Audience::Codex,
                candidates: vec![codex.join("AGENTS.override.md"), codex.join("AGENTS.md")],
            },
        ];
        let own = dir.path().join("orcharness/AGENTS.md");
        write("orcharness/AGENTS.md", "Own rule.");
        let blocks = || {
            let users = user_files(Some(&own), &natives, RulesFor::Other).unwrap();
            let rules = Rules::read(dir.path(), "", &users);
            RulesFor::ALL.map(|engine| rules.block(engine).unwrap_or_default().to_owned())
        };
        // No native file: orcharness's serves every engine.
        assert!(blocks().iter().all(|block| block.contains("Own rule.")));
        write("claude/CLAUDE.md", "Claude rule.");
        let [claude_block, codex_block, other] = blocks();
        assert!(claude_block.contains("Claude rule.") && !claude_block.contains("Own rule."));
        assert!(codex_block.contains("Own rule.") && !codex_block.contains("Claude rule."));
        assert!(other.contains("Own rule.") && !other.contains("Claude rule."));
        // Codex's override wins over its AGENTS.md, as Codex reads them.
        write("codex/AGENTS.md", "Codex rule.");
        write("codex/AGENTS.override.md", "Codex override.");
        let [claude_block, codex_block, other] = blocks();
        assert!(codex_block.contains("Codex override.") && !codex_block.contains("Codex rule."));
        assert!(!codex_block.contains("Own rule.") && !claude_block.contains("Codex"));
        assert!(other.contains("Own rule.") && !other.contains("Codex"));
    }
}
