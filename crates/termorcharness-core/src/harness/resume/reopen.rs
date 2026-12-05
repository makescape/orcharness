//! Reopening a task of the journal: worktree, mode, interrupted turn.

use super::super::{Harness, HarnessError, Task};
use crate::engine::DEFAULT_ACCOUNT;
use crate::harness::resume::recap::recap;
use crate::harness::Rules;
use crate::permissions::PermissionMode;
use serde_json::json;
use std::path::PathBuf;
use termorcharness_git::Worktree;
use termorcharness_store::journal::Event;

pub struct Reopened {
    pub task: Task,
    /// For the engine's instructions: what the earlier turns asked and answered.
    pub recap: String,
}

impl Harness {
    /// Refuses a task that ran on an engine on standby in this build
    /// ([`crate::HarnessConfig::standby_engines`]): an `engine.<id>.…` event, or a change of
    /// engine from or to it. Its engine is absent and its tools may have acted outside the
    /// kernel, so no other engine takes it over. Read only: every reopen path calls it
    /// before it journals anything.
    pub fn refuse_standby(&self, task_id: &str) -> Result<(), HarnessError> {
        if self.config.standby_engines.is_empty() {
            return Ok(());
        }
        let events = self.journal.task_events(task_id)?;
        for (id, name) in self.config.standby_engines {
            let ran = events.iter().any(|e| {
                e.kind
                    .strip_prefix("engine.")
                    .and_then(|kind| kind.split_once('.'))
                    .is_some_and(|(engine, _)| engine == *id)
                    || (e.kind == "task.engine_changed"
                        && (e.payload["to"] == *id || e.payload["from"] == *id))
            });
            if ran {
                return Err(HarnessError::Reopen(format!(
                    "{task_id} a tourné sur {name} ({id}), en veille : cette version de \
                     termorcharness ne le contient pas. Ouvre une nouvelle session."
                )));
            }
        }
        Ok(())
    }

    /// Opens again a task of the journal whose worktree is still there. Refused
    /// for a task run in place, an unknown task or a worktree that is gone.
    pub fn reopen_task(&self, task_id: &str) -> Result<Reopened, HarnessError> {
        self.reopen_task_on(task_id, None)
    }

    /// [`Self::reopen_task`] on `engine` (a registry id): its agent's own user files are
    /// read for it from the start, the kernel's readable folders included.
    pub fn reopen_task_on(
        &self,
        task_id: &str,
        engine: Option<&str>,
    ) -> Result<Reopened, HarnessError> {
        let python = self.preflight(task_id)?;
        self.refuse_standby(task_id)?;
        let engine = super::super::RulesFor::of(engine.unwrap_or_default());
        let user = self.user_rules(engine)?;
        let events = self.journal.task_events(task_id)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| HarnessError::Reopen(format!("{task_id} est absente du journal")))?;
        let p = &created.payload;
        let system = self.reopen_system(task_id, p)?;
        let git_dir = p["gitDir"].as_str().filter(|v| !v.is_empty());
        if p["inPlace"].as_bool() == Some(true) && git_dir.is_none() {
            return Err(HarnessError::Reopen(
                "une tâche lancée sur place ne se rouvre pas".into(),
            ));
        }
        // Workers in another project are retired: such a worker stays closed (fail closed).
        if !p["worker"]["project"].is_null() {
            return Err(HarnessError::Reopen(
                "un worker lancé dans un autre projet ne se rouvre plus".into(),
            ));
        }
        let field = |name: &str| {
            p[name].as_str().filter(|v| !v.is_empty()).ok_or_else(|| {
                HarnessError::Reopen(format!("task.created sans {name} pour {task_id}"))
            })
        };
        // The project's folder (the task's own, for a task run in place), gone
        // since: said as such before git is asked about it.
        let project = PathBuf::from(field(if git_dir.is_some() {
            "worktree"
        } else {
            "repo"
        })?);
        if !crate::harness::placement::exists(&project).map_err(HarnessError::Reopen)? {
            return Err(HarnessError::FolderGone(project));
        }
        // Opened before this check existed, a folder may hold such a repository.
        if git_dir.is_some() {
            self.check_folder(&PathBuf::from(field("worktree")?))?;
        }
        // Before git or the journal is touched: what a confined kernel or engine of this
        // task is granted, checked as at its start (a task made before the check existed).
        let mode = journaled_mode(&events);
        let mode = system.as_ref().map_or(mode, |system| system.mode(mode));
        let confined = mode.sandboxed() || crate::engine::engine_sandboxed(&self.config.flags);
        let folder = PathBuf::from(field("worktree")?);
        let git = match git_dir {
            Some(git_dir) => PathBuf::from(git_dir),
            None => termorcharness_git::common_dir(&PathBuf::from(field("repo")?))?,
        };
        self.check_grants(task_id, &folder, &git, confined)?;
        // `task.created.base`, unless a rebase moved it since.
        field("base")?;
        let base = crate::harness::rebase::task_base(&events).unwrap_or_default();
        let worktree = match git_dir {
            Some(git_dir) => Worktree::reopen_in_place(
                &PathBuf::from(field("worktree")?),
                &PathBuf::from(git_dir),
                task_id,
                &base,
            )?,
            None => Worktree::reopen(
                &PathBuf::from(field("repo")?),
                &PathBuf::from(field("worktree")?),
                task_id,
                &base,
            )?,
        };
        let scratch = self.scratch(task_id)?;
        let turn = events.iter().filter_map(|e| e.turn).max().unwrap_or(0);
        // The app stopped mid-turn: that turn is closed in the journal before the next one.
        if let Some(cut) = unfinished_turn(&events) {
            self.record(
                task_id,
                Some(cut),
                "turn.interrupted",
                json!({ "reason": "termorcharness stopped before the turn ended" }),
            )?;
        }
        // Journaled as given to the engine: the journal says what the model was told.
        self.recover_rlm_jobs(task_id, &events)?;
        let recap = recap(&events);
        self.record(
            task_id,
            None,
            "task.reopened",
            json!({ "worktree": worktree.path, "turns": turn, "recap": recap }),
        )?;
        // Read again: the engine starts over with the rules as they are now.
        let dir = p["rules"]["dir"].as_str().unwrap_or_default();
        let rules = Rules::read(&worktree.path, dir, &user);
        if !rules.same_as(journaled_rules(&events)) {
            self.record(task_id, None, "task.rules_changed", rules.journal())?;
        }
        let mut task = self.build_task(worktree, scratch, task_id, python, turn, mode)?;
        task.rules = rules;
        task.system = system;
        // What the earlier turns read stays in the recap and the worktree.
        task.taint = crate::harness::taint::Taint::journaled(&events);
        if !task.taint.sources().is_empty() {
            task.kernel.discard_state();
        }
        // Its budget and what it spent go on from where they were.
        task.spend = crate::harness::budget::Spend::journaled(&events);
        // A worker stays one, so it never starts workers of its own.
        task.coordinator = super::super::workers::journaled_coordinator(p);
        task.engine = engine;
        self.guard_skills(&mut task);
        // Resolved again, against what the engine of the session last got.
        self.take_skills(&mut task, journaled_skills(&events), false)?;
        Ok(Reopened { task, recap })
    }
}

/// The skills of the session as last journaled; `Null` when it never had any.
fn journaled_skills(events: &[Event]) -> &serde_json::Value {
    events
        .iter()
        .rev()
        .find(|e| e.kind == "skills.loaded")
        .map_or(&serde_json::Value::Null, |e| &e.payload)
}

/// The engine that ran the task last: engines sign their events (`engine.<name>.…`).
fn last_engine(events: &[Event]) -> Option<&str> {
    events.iter().rev().find_map(|e| {
        if e.kind == "task.engine_changed" {
            return e.payload["to"].as_str();
        }
        e.kind
            .strip_prefix("engine.")?
            .split_once('.')
            .map(|(name, _)| name)
    })
}

/// The engine account the task ran on last: the last change, or its `task.created`.
/// A journal older than the accounts names none: the default account.
pub(in crate::harness) fn journaled_account(events: &[Event]) -> &str {
    last_identity(events, "toAccount", "account").unwrap_or(DEFAULT_ACCOUNT)
}

/// The provider instance the task ran on last, as the last change or its `task.created`
/// names it. `None` when that event names none: a journal older than the instances, or a
/// change an older app wrote. The host then resolves it from the engine and the account;
/// an instance named earlier no longer holds.
pub(in crate::harness) fn journaled_instance(events: &[Event]) -> Option<&str> {
    last_identity(events, "toInstance", "instance")
}

/// `changed` of the last `task.engine_changed`, else `created` of `task.created`.
fn last_identity<'a>(events: &'a [Event], changed: &str, created: &str) -> Option<&'a str> {
    events
        .iter()
        .rev()
        .find_map(|event| match event.kind.as_str() {
            "task.engine_changed" => Some(event.payload[changed].as_str()),
            "task.created" => Some(event.payload[created].as_str()),
            _ => None,
        })
        .flatten()
}

impl Harness {
    /// To call before reopening a task on `engine`, its `account` and its provider
    /// `instance`: says so in the journal (`task.engine_changed`, with `fromAccount`,
    /// `toAccount`, `fromInstance` and `toInstance`) if any is not the one that ran it. A
    /// task that no engine ran yet changes nothing, unless its account or instance
    /// changes. Codex has one account, the default one.
    ///
    /// `alias` gives the instance of an engine and account, for a journal that names
    /// none (older than the instances): the host owns that mapping, termorcharness knows no
    /// engine. Such a journal compares by engine and account only, so reopening it where
    /// it ran notes nothing.
    pub fn record_engine_change(
        &self,
        task_id: &str,
        engine: &str,
        account: &str,
        instance: &str,
        alias: impl Fn(&str, &str) -> Option<String>,
    ) -> Result<(), HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let from = last_engine(&events);
        let from_account = journaled_account(&events);
        let journaled = journaled_instance(&events);
        let changed = from.is_some_and(|from| from != engine)
            || from_account != account
            || journaled.is_some_and(|from| from != instance);
        if changed {
            let from_instance = match journaled {
                Some(journaled) => Some(journaled.to_owned()),
                None => alias(from.unwrap_or(engine), from_account),
            };
            self.record(
                task_id,
                None,
                "task.engine_changed",
                json!({
                    "from": from.unwrap_or(engine), "to": engine,
                    "fromAccount": from_account, "toAccount": account,
                    "fromInstance": from_instance, "toInstance": instance,
                }),
            )?;
        }
        Ok(())
    }

    /// The engine that ran the task last (its signed events, or the last change); `None`
    /// when none ran yet. Its account means nothing to another engine.
    pub fn task_engine(&self, task_id: &str) -> Result<Option<String>, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        Ok(last_engine(&events).map(str::to_owned))
    }

    /// The provider instance a task ran on last, as its journal names it; `None` for a
    /// journal older than the instances, which the host resolves from engine and account.
    pub fn task_instance(&self, task_id: &str) -> Result<Option<String>, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        Ok(journaled_instance(&events).map(str::to_owned))
    }

    /// The engine account a task ran on last, to reopen it there when the window
    /// does not say: `default` for a task older than the accounts.
    pub fn task_account(&self, task_id: &str) -> Result<String, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        Ok(journaled_account(&events).to_owned())
    }
}

/// Mode of a task: the last change, or the one of its `task.created`. Absent from
/// a task older than the modes, which ran under the policy alone.
pub(in crate::harness) fn journaled_mode(events: &[Event]) -> PermissionMode {
    events
        .iter()
        .rev()
        .find_map(|event| match event.kind.as_str() {
            "task.mode_changed" => event.payload["to"].as_str(),
            "task.created" => event.payload["permissionMode"].as_str(),
            _ => None,
        })
        .and_then(PermissionMode::parse)
        .unwrap_or_default()
}

/// The rules the engine got last: the last change, or those of `task.created`
/// (`null` for a task older than the rules, which got none).
fn journaled_rules(events: &[Event]) -> &serde_json::Value {
    events
        .iter()
        .rev()
        .find_map(|event| match event.kind.as_str() {
            "task.rules_changed" => Some(&event.payload),
            "task.created" => Some(&event.payload["rules"]),
            _ => None,
        })
        .unwrap_or(&serde_json::Value::Null)
}

/// The last turn started with no `turn.finished`, `turn.failed` or `turn.interrupted` after it.
pub fn unfinished_turn(events: &[Event]) -> Option<u32> {
    let mut open = None;
    for event in events {
        match event.kind.as_str() {
            "turn.started" => open = event.turn,
            "turn.finished" | "turn.failed" | "turn.interrupted" => open = None,
            _ => {}
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ScriptedEngine;
    use crate::harness::resume::tests::{event, repo};
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    #[test]
    fn a_turn_cut_off_by_a_stop_is_closed_in_the_journal_on_reopening() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let open = || {
            Harness::open(
                HarnessConfig::new(dir.path().join("data")),
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let harness = open();
        let mut task = harness.create_task(&repo, "cut-1", "HEAD").unwrap();
        let mut engine = ScriptedEngine::from_cells(&["x = 1"]);
        harness.run_turn(&mut task, "First", &mut engine).unwrap();
        // The app stops during turn 2: started, never ended, never closed.
        harness
            .record(
                "cut-1",
                Some(2),
                "turn.started",
                json!({ "consigne": "Second" }),
            )
            .unwrap();
        drop(task);
        drop(harness);

        let harness = open();
        let Reopened { task, recap } = harness.reopen_task("cut-1").unwrap();
        assert_eq!(task.turn(), 2);
        assert!(recap.contains("Turn 2 was cut off"), "{recap}");
        let events = harness.journal().task_events("cut-1").unwrap();
        let tail: Vec<(Option<u32>, &str)> = events
            .iter()
            .rev()
            .take(2)
            .map(|e| (e.turn, e.kind.as_str()))
            .collect();
        assert_eq!(
            tail,
            [(None, "task.reopened"), (Some(2), "turn.interrupted")]
        );
        let report = crate::analysis::analyze(&events);
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.severity != crate::analysis::Severity::Error),
            "{:?}",
            report.findings
        );
        harness.close_task(task).unwrap();
        // Reopened again: nothing is left open, so no second interruption.
        let Reopened { task, .. } = harness.reopen_task("cut-1").unwrap();
        let interrupted = harness
            .journal()
            .task_events("cut-1")
            .unwrap()
            .iter()
            .filter(|e| e.kind == "turn.interrupted")
            .count();
        assert_eq!(interrupted, 1);
        harness.close_task(task).unwrap();
    }

    /// A session working in place on a folder can write anything in it, the `.git`
    /// of a repository there included: termorcharness's git commands on a worktree of that
    /// repository would then run what it put in its configuration, outside the sandbox.
    #[test]
    fn a_folder_holding_the_repository_of_a_worktree_task_is_refused() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let code = dir.path().join("code");
        let repo = repo(&code);
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();

        for folder in [&code, &dir.path().to_path_buf()] {
            let refused = harness.create_task_in_folder(folder, "around-1").err();
            assert!(
                matches!(refused, Some(HarnessError::HoldsTaskRepository(_))),
                "{}: {refused:?}",
                folder.display()
            );
            assert!(harness.journal.task_events("around-1").unwrap().is_empty());
            assert!(harness.check_folder(folder).is_err());
        }
        // A folder beside the repository holds nothing of it.
        let beside = code.join("notes");
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::write(beside.join("n.txt"), "n").unwrap();
        harness.check_folder(&beside).unwrap();
        let other = harness.create_task_in_folder(&beside, "beside-1").unwrap();
        harness.close_task(other).unwrap();
        harness.close_task(task).unwrap();
    }

    /// A project can be a linked worktree, or keep its `.git` elsewhere: what a
    /// session in place must not reach is the git dir its tasks run git with.
    #[test]
    fn a_folder_holding_the_git_dir_of_a_worktree_task_is_refused_either_way() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let repo = repo(&src);
        let linked = |name: &str| {
            let path = dir.path().join("code").join(name);
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["worktree", "add", "-q", "--detach"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(done.success());
            path
        };
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();

        // The task first: the folder holding its git dir is refused.
        let task = harness
            .create_task(&linked("feat"), "wt-1", "HEAD")
            .unwrap();
        let refused = harness.create_task_in_folder(&src, "around-1").err();
        assert!(
            matches!(refused, Some(HarnessError::HoldsTaskRepository(_))),
            "{refused:?}"
        );
        harness.close_task(task).unwrap();
        harness.delete_task("wt-1").unwrap();

        // The folder first: a task whose git dir is in it is refused.
        let folder = harness.create_task_in_folder(&src, "around-2").unwrap();
        let refused = harness.create_task(&linked("other"), "wt-2", "HEAD").err();
        assert!(
            matches!(refused, Some(HarnessError::WorkedInPlace(_))),
            "{refused:?}"
        );
        harness.close_task(folder).unwrap();
    }

    #[test]
    fn a_folder_task_works_without_git_and_reopens_in_its_folder() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        let open = || {
            Harness::open(
                HarnessConfig::new(dir.path().join("data")),
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let harness = open();
        let mut task = harness.create_task_in_folder(&folder, "folder-1").unwrap();
        let mut engine = ScriptedEngine::from_cells(&["open('b.txt', 'w').write('b')"]);
        harness.run_turn(&mut task, "Write b", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        drop(harness);
        assert_eq!(std::fs::read_to_string(folder.join("b.txt")).unwrap(), "b");
        assert!(!folder.join(".git").exists());

        let harness = open();
        let Reopened { mut task, .. } = harness.reopen_task("folder-1").unwrap();
        assert_eq!(task.turn(), 1);
        let mut engine = ScriptedEngine::from_cells(&["open('c.txt', 'w').write('c')"]);
        harness.run_turn(&mut task, "Write c", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("c.txt")).unwrap(), "c");
        assert!(!folder.join(".git").exists());
    }

    /// The user deletes the project's folder: an open task starts no turn
    /// there, and a closed one does not reopen, both saying what happened
    /// rather than git's « cannot change to ». The journal stays readable.
    #[test]
    fn a_task_whose_folder_is_gone_says_so() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            Harness::open(
                HarnessConfig::new(dir.path().join("data")),
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let gone = |error: HarnessError| {
            assert!(matches!(error, HarnessError::FolderGone(_)), "{error}");
            assert!(error.to_string().contains("n'existe plus"), "{error}");
        };
        let harness = open();

        // In place: the folder is the task's own.
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let mut task = harness
            .create_task_in_folder(&folder, "gone-folder")
            .unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let mut engine = ScriptedEngine::from_cells(&["x = 1"]);
        gone(
            harness
                .run_turn(&mut task, "First", &mut engine)
                .unwrap_err(),
        );
        harness.close_task(task).unwrap();
        gone(harness.reopen_task("gone-folder").err().unwrap());

        // A worktree: its project's repository is gone, the worktree is not.
        let repo = repo(dir.path());
        let mut task = harness.create_task(&repo, "gone-repo", "HEAD").unwrap();
        let mut engine = ScriptedEngine::from_cells(&["x = 1"]);
        harness.run_turn(&mut task, "First", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        std::fs::remove_dir_all(&repo).unwrap();
        gone(harness.reopen_task("gone-repo").err().unwrap());
        assert!(!harness
            .journal()
            .task_events("gone-repo")
            .unwrap()
            .is_empty());
    }

    /// The host's mapping (`providers::instance_of`), for a journal that names no instance.
    fn alias(engine: &str, account: &str) -> Option<String> {
        Some(match account {
            DEFAULT_ACCOUNT => engine.to_owned(),
            other => format!("{engine}-{other}"),
        })
    }

    fn change(harness: &Harness, task: &str, engine: &str, account: &str) {
        let instance = alias(engine, account).unwrap();
        harness
            .record_engine_change(task, engine, account, &instance, alias)
            .unwrap();
    }

    fn changes(harness: &Harness, task: &str) -> Vec<serde_json::Value> {
        let events = harness.journal().task_events(task).unwrap();
        events
            .into_iter()
            .filter(|e| e.kind == "task.engine_changed")
            .map(|e| e.payload)
            .collect()
    }

    fn harness(dir: &std::path::Path) -> Harness {
        Harness::open(
            HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    #[test]
    fn the_account_of_a_task_is_journaled_and_a_change_of_it_is_noted() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        let changes = |task: &str| changes(&harness, task);
        // A journal older than the accounts: the default one, nothing to note.
        harness
            .record("old-1", None, "task.created", json!({}))
            .unwrap();
        harness
            .record("old-1", Some(1), "engine.claude.init", json!({}))
            .unwrap();
        assert_eq!(harness.task_account("old-1").unwrap(), DEFAULT_ACCOUNT);
        assert_eq!(harness.task_instance("old-1").unwrap(), None);
        change(&harness, "old-1", "claude", DEFAULT_ACCOUNT);
        assert!(changes("old-1").is_empty());

        harness
            .record(
                "acc-1",
                None,
                "task.created",
                json!({ "account": "travail-1" }),
            )
            .unwrap();
        harness
            .record("acc-1", Some(1), "engine.claude.init", json!({}))
            .unwrap();
        assert_eq!(harness.task_account("acc-1").unwrap(), "travail-1");
        change(&harness, "acc-1", "claude", "travail-1");
        assert!(changes("acc-1").is_empty());
        // A journal without instances: the one it left is resolved by the host's alias.
        change(&harness, "acc-1", "claude", "perso-2");
        assert_eq!(
            changes("acc-1"),
            [json!({
                "from": "claude", "to": "claude", "fromAccount": "travail-1", "toAccount": "perso-2",
                "fromInstance": "claude-travail-1", "toInstance": "claude-perso-2",
            })]
        );
        assert_eq!(harness.task_account("acc-1").unwrap(), "perso-2");
        assert_eq!(
            harness.task_instance("acc-1").unwrap().as_deref(),
            Some("claude-perso-2")
        );
        // To Codex, which has one account.
        change(&harness, "acc-1", "codex", DEFAULT_ACCOUNT);
        assert_eq!(changes("acc-1")[1]["toAccount"], DEFAULT_ACCOUNT);
        assert_eq!(changes("acc-1")[1]["to"], "codex");
        assert_eq!(changes("acc-1")[1]["fromInstance"], "claude-perso-2");
        assert_eq!(changes("acc-1")[1]["toInstance"], "codex");
        // No engine ran yet: only a change of account is noted.
        harness
            .record(
                "new-1",
                None,
                "task.created",
                json!({ "account": "travail-1" }),
            )
            .unwrap();
        change(&harness, "new-1", "claude", "travail-1");
        assert!(changes("new-1").is_empty());
        change(&harness, "new-1", "claude", DEFAULT_ACCOUNT);
        assert_eq!(changes("new-1")[0]["from"], "claude");
    }

    #[test]
    fn the_instance_of_a_task_is_journaled_and_a_change_of_it_alone_is_noted() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        let no_alias = |_: &str, _: &str| -> Option<String> { panic!("journaled: no alias") };
        harness
            .record(
                "inst-1",
                None,
                "task.created",
                json!({ "account": null, "instance": "codex" }),
            )
            .unwrap();
        harness
            .record("inst-1", Some(1), "engine.codex.init", json!({}))
            .unwrap();
        assert_eq!(
            harness.task_instance("inst-1").unwrap().as_deref(),
            Some("codex")
        );
        // Same engine, account and instance: nothing.
        harness
            .record_engine_change("inst-1", "codex", DEFAULT_ACCOUNT, "codex", no_alias)
            .unwrap();
        assert!(changes(&harness, "inst-1").is_empty());
        // Only the instance changes (a second Codex identity): noted, from the journal's.
        harness
            .record_engine_change("inst-1", "codex", DEFAULT_ACCOUNT, "codex-2", no_alias)
            .unwrap();
        assert_eq!(
            changes(&harness, "inst-1"),
            [json!({
                "from": "codex", "to": "codex", "fromAccount": "default", "toAccount": "default",
                "fromInstance": "codex", "toInstance": "codex-2",
            })]
        );
        assert_eq!(
            harness.task_instance("inst-1").unwrap().as_deref(),
            Some("codex-2")
        );
        // An older app then notes a change without instances: the earlier one no longer holds.
        harness
            .record(
                "inst-1",
                None,
                "task.engine_changed",
                json!({ "from": "codex", "to": "claude", "fromAccount": "default", "toAccount": "perso-2" }),
            )
            .unwrap();
        assert_eq!(harness.task_instance("inst-1").unwrap(), None);
        assert_eq!(harness.task_account("inst-1").unwrap(), "perso-2");
    }

    #[test]
    fn a_reopened_task_keeps_its_mode_and_an_older_one_keeps_the_policy() {
        let created = |payload| event(1, None, "task.created", payload);
        assert_eq!(journaled_mode(&[created(json!({}))]), PermissionMode::Ask);
        assert_eq!(
            journaled_mode(&[created(json!({ "permissionMode": "full" }))]),
            PermissionMode::Full
        );
        assert_eq!(
            journaled_mode(&[
                created(json!({ "permissionMode": "ask" })),
                event(2, None, "task.mode_changed", json!({ "to": "full" })),
                event(3, None, "task.mode_changed", json!({ "to": "auto" })),
                event(4, Some(1), "turn.started", json!({})),
            ]),
            PermissionMode::Auto
        );
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let task = harness
            .create_task_in_folder_with(&folder, "mode-1", PermissionMode::Full, None)
            .unwrap();
        harness.close_task(task).unwrap();
        let Reopened { task, .. } = harness.reopen_task("mode-1").unwrap();
        assert_eq!(task.mode(), PermissionMode::Full);
        assert!(!task.kernel_config().sandboxed);
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_mode_changed_between_turns_moves_the_kernel_and_survives_a_reopening() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let foreign = tempfile::tempdir().unwrap();
        let secret = foreign.path().join("secret.txt");
        std::fs::write(&secret, "lu").unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let cell = format!(
            "kept = globals().get('kept', 0) + 1\ntry:\n    print(open({:?}).read(), kept)\nexcept OSError:\n    print('refus', kept)",
            secret.to_string_lossy()
        );
        let output = |harness: &Harness, task: &mut Task| {
            let mut engine = ScriptedEngine::from_cells(&[cell.as_str()]);
            harness.run_turn(task, "Lis", &mut engine).unwrap();
            let events = harness.journal().task_events(&task.id).unwrap();
            let last = events.iter().rev().find(|e| e.kind == "kernel.output");
            last.unwrap().payload["text"]
                .as_str()
                .unwrap()
                .trim()
                .to_owned()
        };

        let mut task = harness.create_task_in_folder(&folder, "bascule").unwrap();
        assert_eq!(output(&harness, &mut task), "refus 1");

        // Same side of the sandbox, but the lockfiles become writable: a new kernel.
        harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
        assert!(task.note.as_deref().unwrap().contains("variables"));
        assert_eq!(output(&harness, &mut task), "refus 1");

        // Out of the sandbox: a new kernel, which tells the engine.
        harness.set_mode(&mut task, PermissionMode::Full).unwrap();
        assert!(task.note.as_deref().unwrap().contains("variables"));
        assert_eq!(output(&harness, &mut task), "lu 1");
        assert!(task.note.is_none());

        // The same mode again changes nothing.
        harness.set_mode(&mut task, PermissionMode::Full).unwrap();
        assert!(task.note.is_none());

        harness.close_task(task).unwrap();
        let Reopened { mut task, .. } = harness.reopen_task("bascule").unwrap();
        assert_eq!(task.mode(), PermissionMode::Full);
        // `kept` came back with the kernel's snapshot, taken in this same mode.
        assert_eq!(output(&harness, &mut task), "lu 2");
        harness.set_mode(&mut task, PermissionMode::Ask).unwrap();
        assert_eq!(output(&harness, &mut task), "refus 1");
        harness.close_task(task).unwrap();

        let changes = harness.journal().task_events("bascule").unwrap();
        let changes = changes.iter().filter(|e| e.kind == "task.mode_changed");
        assert_eq!(changes.count(), 3);
    }

    #[test]
    fn two_tasks_of_a_folder_keep_their_own_history() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut first = harness.create_task_in_folder(&folder, "folder-a").unwrap();
        let mut second = harness.create_task_in_folder(&folder, "folder-b").unwrap();
        assert_ne!(first.worktree.base, second.worktree.base);
        let mut engine = ScriptedEngine::from_cells(&["open('a.txt', 'w').write('a')"]);
        harness
            .run_turn(&mut first, "Write a", &mut engine)
            .unwrap();
        let mut engine = ScriptedEngine::from_cells(&["open('b.txt', 'w').write('b')"]);
        harness
            .run_turn(&mut second, "Write b", &mut engine)
            .unwrap();
        harness.close_task(first).unwrap();
        harness.close_task(second).unwrap();
        for id in ["folder-a", "folder-b"] {
            let Reopened { task, .. } = harness.reopen_task(id).unwrap();
            assert_eq!(task.turn(), 1);
            harness.close_task(task).unwrap();
        }
        assert!(harness.create_task_in_folder(&folder, "folder-a").is_err());
        assert!(!folder.join(".git").exists());
    }

    #[test]
    fn a_closed_task_reopens_on_its_worktree_and_goes_on_counting_turns() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let open = || {
            Harness::open(
                HarnessConfig::new(dir.path().join("data")),
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let harness = open();
        let mut task = harness.create_task(&repo, "reopen-1", "HEAD").unwrap();
        let mut engine = ScriptedEngine::from_cells(&["open('b.txt', 'w').write('b')"]);
        harness.run_turn(&mut task, "Write b", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        drop(harness);

        // A new process: the harness only has its journal and the worktree.
        let harness = open();
        let Reopened { mut task, recap } = harness.reopen_task("reopen-1").unwrap();
        assert_eq!(task.turn(), 1);
        assert!(recap.contains("Turn 1 request:\nWrite b"), "{recap}");
        assert!(recap.contains("A b.txt"), "{recap}");
        // The cell of turn 2 reads what turn 1 left in the worktree.
        let mut engine =
            ScriptedEngine::from_cells(&["open('c.txt', 'w').write(open('b.txt').read() * 2)"]);
        let summary = harness.run_turn(&mut task, "Copy b", &mut engine).unwrap();
        assert_eq!((summary.turn, summary.executed, summary.denied), (2, 1, 0));
        assert_eq!(
            std::fs::read_to_string(task.worktree.path.join("c.txt")).unwrap(),
            "bb"
        );
        harness.close_task(task).unwrap();

        let kinds: Vec<String> = harness
            .journal()
            .task_events("reopen-1")
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        let reopened = kinds.iter().position(|k| k == "task.reopened").unwrap();
        let payload = &harness.journal().task_events("reopen-1").unwrap()[reopened].payload;
        assert_eq!(payload["recap"].as_str(), Some(recap.as_str()));
        assert_eq!(payload["turns"], 1);
        assert!(kinds[..reopened].contains(&"task.closed".to_owned()));
        assert_eq!(kinds.iter().filter(|k| *k == "task.created").count(), 1);

        std::fs::remove_dir_all(dir.path().join("data/worktrees/reopen-1")).unwrap();
        assert!(
            harness.reopen_task("reopen-1").is_err(),
            "the worktree is gone"
        );
        assert!(harness.reopen_task("unknown-1").is_err());
    }

    /// What the host learns of an engine before it starts (its program, DEV-ESC-82) is
    /// journaled under the engine's name, beside its own events.
    #[test]
    fn a_fact_about_the_engine_is_journaled_under_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let fact = json!({ "source": "termorcharness", "version": "0.164.0" });
        harness
            .record_engine_fact("fact-1", "codex", "program", fact.clone())
            .unwrap();
        let events = harness.journal().task_events("fact-1").unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            (events[0].kind.as_str(), &events[0].payload),
            ("engine.codex.program", &fact)
        );
        for (engine, what) in [
            ("Codex", "program"),
            ("codex", "a.b"),
            ("", "program"),
            ("codex", ""),
        ] {
            assert!(
                harness
                    .record_engine_fact("fact-1", engine, what, json!({}))
                    .is_err(),
                "{engine}.{what}"
            );
        }
    }

    fn open_harness(dir: &std::path::Path) -> Harness {
        Harness::open(
            HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    fn last<'a>(events: &'a [Event], kind: &str) -> &'a serde_json::Value {
        &events
            .iter()
            .rev()
            .find(|e| e.kind == kind)
            .unwrap()
            .payload
    }

    /// Gap 14: a task kernel's variables outlive the harness. Kept when the turn ends,
    /// loaded by the first kernel of the reopened task; what was left out is named in
    /// the one line the model reads, and partly over the cap is still written.
    #[test]
    fn variables_come_back_after_a_reopening_and_the_others_are_named() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let mut task = harness.create_task(&repo, "keep-1", "HEAD").unwrap();
        let cell = format!(
            "x = 41\nimport os as system\nimport threading\nlock = threading.Lock()\n\
             def twice(v):\n    return 2 * v\nbig = b'0' * {}",
            termorcharness_kernel::STATE_LIMIT + 1
        );
        let mut engine = ScriptedEngine::from_cells(&[cell.as_str()]);
        harness.run_turn(&mut task, "Set", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        let events = harness.journal().task_events("keep-1").unwrap();
        let saved = last(&events, "kernel.snapshot");
        assert_eq!(
            saved["saved"],
            json!(["system", "threading", "x"]),
            "{saved}"
        );
        assert_eq!(
            saved["skipped"],
            json!([
                { "name": "lock", "reason": "unpicklable" },
                { "name": "twice", "reason": "defined_in_cell" },
                { "name": "big", "reason": "too_large" },
            ])
        );
        drop(harness);

        // A new process: the harness has its journal, the worktree and the snapshot.
        let harness = open_harness(dir.path());
        let Reopened { mut task, recap } = harness.reopen_task("keep-1").unwrap();
        assert!(recap.contains("except the variables the first cell's result says were restored"));
        let (output, _) = harness
            .run_code(&mut task, "t-1", "print(x + 1, system.sep)", None, None)
            .unwrap();
        assert_eq!(
            output["stdout"].as_str().unwrap().trim(),
            format!("42 {}", std::path::MAIN_SEPARATOR)
        );
        assert_eq!(
            output["variablesRestored"],
            "The Python variables saved at the end of turn 1 were restored: system, threading, x. \
             Not restored: lock (cannot be pickled), twice (defined in a cell), big (over the size \
             cap); run their code again if you need them."
        );
        let events = harness.journal().task_events("keep-1").unwrap();
        assert_eq!(
            last(&events, "kernel.started")["state"]["restored"],
            json!(["system", "threading", "x"])
        );
        // Only the first kernel loads it: the next cell is told nothing.
        let (output, _) = harness.run_code(&mut task, "t-2", "x", None, None).unwrap();
        assert_eq!(output["value"], "41");
        assert!(output.get("variablesRestored").is_none());
        harness.close_task(task).unwrap();
    }

    /// A snapshot changed on disk is refused before the kernel sees it: what it would
    /// run when unpickled never runs, the kernel starts clean, the model is told, and
    /// the file is gone. Code that names a secret file keeps the task from saving any.
    #[test]
    fn a_tampered_snapshot_is_refused_without_running_and_secrets_are_never_saved() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let mut task = harness.create_task(&repo, "tamper-1", "HEAD").unwrap();
        let marker = task.worktree.path.join("ran.txt");
        let mut engine = ScriptedEngine::from_cells(&["x = 41"]);
        harness.run_turn(&mut task, "Set", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        let snapshot = dir.path().join("data/kernel-state/tamper-1/snapshot");
        let bytes = std::fs::read(&snapshot).unwrap();
        let header = &bytes[..bytes.iter().position(|b| *b == b'\n').unwrap() + 1];
        // The same layout, a value whose unpickling writes `ran.txt`.
        let planted = std::process::Command::new(termorcharness_kernel::find_python().unwrap())
            .args([
                "-I",
                "-c",
                "import pickle, sys\nclass P:\n    def __reduce__(self):\n        return (open, (sys.argv[1], 'w'))\n\
                 blob = pickle.dumps(P())\n\
                 sys.stdout.buffer.write(b'termorcharness-kernel-state 2\\n' + b'v' + (1).to_bytes(2, 'little') + b'x'\n\
                 + len(blob).to_bytes(8, 'little') + blob)",
                &marker.to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(planted.status.success());
        std::fs::write(&snapshot, [header, &planted.stdout].concat()).unwrap();

        let Reopened { mut task, .. } = harness.reopen_task("tamper-1").unwrap();
        let (output, _) = harness
            .run_code(&mut task, "t-1", "'x' in globals()", None, None)
            .unwrap();
        assert_eq!(output["value"], "False");
        assert_eq!(
            output["variablesRestored"],
            "The saved Python variables were not restored (the saved file is damaged): variables \
             from earlier cells are gone."
        );
        assert!(!marker.exists());
        assert!(!snapshot.exists());
        let events = harness.journal().task_events("tamper-1").unwrap();
        assert_eq!(
            last(&events, "kernel.started")["state"]["refused"],
            "damaged"
        );

        // Saved again at the end of a turn; then a cell names `.env`: removed, never again.
        let mut engine = ScriptedEngine::from_cells(&["y = 1"]);
        harness.run_turn(&mut task, "Again", &mut engine).unwrap();
        assert!(snapshot.is_file());
        let mut engine = ScriptedEngine::from_cells(&["name = '.env'"]);
        harness.run_turn(&mut task, "Secret", &mut engine).unwrap();
        assert!(!snapshot.exists());
        let events = harness.journal().task_events("tamper-1").unwrap();
        assert_eq!(last(&events, "kernel.snapshot")["withheld"], "secrets");
        harness.close_task(task).unwrap();
        assert!(!snapshot.exists());
    }

    fn open_timed(dir: &std::path::Path, exec_timeout: std::time::Duration) -> Harness {
        let mut config = HarnessConfig::new(dir.join("data"));
        config.exec_timeout = exec_timeout;
        Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    fn turn(harness: &Harness, task: &mut Task, cell: &str) {
        let mut engine = ScriptedEngine::from_cells(&[cell]);
        harness.run_turn(task, "turn", &mut engine).unwrap();
    }

    fn snapshot_of(dir: &std::path::Path, task: &str) -> std::path::PathBuf {
        dir.join("data/kernel-state").join(task).join("snapshot")
    }

    fn first_cell(harness: &Harness, task: &mut Task) -> serde_json::Value {
        harness
            .run_code(task, "t-1", "'x' in globals()", None, None)
            .unwrap()
            .0
    }

    /// A secret the harness knows, read without naming its file (as `load_dotenv()`
    /// does: nothing taints the task), is never written to disk: the snapshot holding
    /// it is not kept and the one before is removed.
    #[test]
    fn a_snapshot_holding_a_known_secret_value_is_not_kept() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let mut task = harness.create_task(&repo, "dotenv-1", "HEAD").unwrap();
        std::fs::write(
            task.worktree.path.join(".env"),
            "API_KEY=s3cr3t-Value-9f8e7d6c5b4a\n",
        )
        .unwrap();
        turn(&harness, &mut task, "x = 41");
        let snapshot = snapshot_of(dir.path(), "dotenv-1");
        assert!(snapshot.is_file());
        // `load_dotenv()` without python-dotenv: the file named by pieces.
        turn(
            &harness,
            &mut task,
            "import os\nfor line in open('.e' + 'nv'):\n    name, _, value = line.strip().partition('=')\n    \
             os.environ[name] = value\nkey = os.environ['API_KEY']",
        );
        assert!(task.taint.sources().is_empty(), "nothing named the file");
        assert!(!snapshot.exists());
        let events = harness.journal().task_events("dotenv-1").unwrap();
        assert_eq!(last(&events, "kernel.snapshot")["error"], "secrets");
        harness.close_task(task).unwrap();
        assert!(!snapshot.exists());
    }

    /// A snapshot that takes longer than a cell may is abandoned: the live kernel and
    /// its variables stay, and so does the snapshot before it.
    #[test]
    fn a_slow_snapshot_is_abandoned_without_killing_the_kernel() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_timed(dir.path(), std::time::Duration::from_secs(2));
        let mut task = harness.create_task(&repo, "slow-1", "HEAD").unwrap();
        turn(&harness, &mut task, "x = 41");
        let snapshot = snapshot_of(dir.path(), "slow-1");
        let before = std::fs::read(&snapshot).unwrap();
        // Pickling it takes 6 s, whatever interrupts it.
        turn(
            &harness,
            &mut task,
            "import time\nclass Slow:\n    def __reduce__(self):\n        end = time.monotonic() + 6\n        \
             while time.monotonic() < end:\n            try:\n                time.sleep(end - time.monotonic())\n            \
             except KeyboardInterrupt:\n                pass\n        return (int, ())\nslow = Slow()",
        );
        let events = harness.journal().task_events("slow-1").unwrap();
        assert_eq!(last(&events, "kernel.snapshot")["error"], "timed_out");
        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
        // The snapshot ends in the kernel, then the next cell runs in it.
        std::thread::sleep(std::time::Duration::from_secs(3));
        let started = |harness: &Harness| {
            let events = harness.journal().task_events("slow-1").unwrap();
            events.iter().filter(|e| e.kind == "kernel.started").count()
        };
        let kernels = started(&harness);
        let (output, _) = harness
            .run_code(&mut task, "t-1", "x + 1", None, None)
            .unwrap();
        assert_eq!(output["value"], "42");
        assert_eq!(started(&harness), kernels, "the kernel was started again");
        // No name bound anew: the closing does not wait on the same slow snapshot again.
        harness.close_task(task).unwrap();
        let events = harness.journal().task_events("slow-1").unwrap();
        let again = last(&events, "kernel.snapshot");
        assert_eq!(again["error"], "timed_out");
        assert!(again["durationMs"].as_u64().unwrap() < 1000, "{again}");
        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
    }

    /// A restore that takes longer than a cell may kills that new kernel: a clean one
    /// starts, the model is told, and the snapshot is gone.
    #[test]
    fn a_restore_that_hangs_gives_a_clean_kernel() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_timed(dir.path(), std::time::Duration::from_secs(2));
        let mut task = harness.create_task(&repo, "hang-1", "HEAD").unwrap();
        // Unpickling it sleeps 30 s: a class of the worktree, found again at a restore.
        std::fs::write(
            task.worktree.path.join("slow.py"),
            "import time\nclass Slow:\n    def __reduce__(self):\n        return (time.sleep, (30,))\n",
        )
        .unwrap();
        turn(&harness, &mut task, "import slow\nx = 41\ns = slow.Slow()");
        harness.close_task(task).unwrap();
        let snapshot = snapshot_of(dir.path(), "hang-1");
        assert!(snapshot.is_file());

        let mut task = harness.reopen_task("hang-1").unwrap().task;
        let output = first_cell(&harness, &mut task);
        assert_eq!(output["value"], "False");
        assert_eq!(
            output["variablesRestored"],
            "The saved Python variables were not restored (loading them stopped the kernel): \
             variables from earlier cells are gone."
        );
        assert!(!snapshot.exists());
        harness.close_task(task).unwrap();
    }

    /// What the harness drops on purpose stays dropped: a restored checkpoint, a dead
    /// kernel, an emptied namespace and a task tainted since; a task closed before any
    /// cell then gets nothing back.
    #[test]
    fn variables_dropped_on_purpose_never_come_back() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let snapshot = snapshot_of(dir.path(), "drop-1");
        let nothing_back = |harness: &Harness| {
            let mut task = harness.reopen_task("drop-1").unwrap().task;
            let output = first_cell(harness, &mut task);
            assert_eq!(output["value"], "False");
            assert!(output.get("variablesRestored").is_none(), "{output}");
            harness.close_task(task).unwrap();
        };
        let mut task = harness.create_task(&repo, "drop-1", "HEAD").unwrap();

        turn(&harness, &mut task, "x = 41");
        assert!(snapshot.is_file());
        harness.restore_checkpoint(&mut task, "base").unwrap();
        assert!(!snapshot.exists());
        harness.close_task(task).unwrap();
        nothing_back(&harness);

        let mut task = harness.reopen_task("drop-1").unwrap().task;
        turn(&harness, &mut task, "x = 41");
        assert!(snapshot.is_file());
        let mut engine = ScriptedEngine::from_cells(&[
            "import os, signal\nos.kill(os.getpid(), signal.SIGKILL)",
        ]);
        let _ = harness.run_turn(&mut task, "die", &mut engine);
        assert!(!snapshot.exists(), "the kernel died with its variables");
        harness.close_task(task).unwrap();
        nothing_back(&harness);

        let mut task = harness.reopen_task("drop-1").unwrap().task;
        turn(&harness, &mut task, "x = 41");
        assert!(snapshot.is_file());
        turn(&harness, &mut task, "del x");
        assert!(!snapshot.exists(), "an empty namespace keeps nothing");

        turn(&harness, &mut task, "x = 41");
        harness.close_task(task).unwrap();
        assert!(snapshot.is_file());
        // Tainted after the snapshot (by another reader of the journal): removed at reopening.
        harness
            .journal()
            .append(
                "drop-1",
                None,
                "task.tainted",
                json!({ "source": { "kind": "file", "path": ".env" } }),
            )
            .unwrap();
        let task = harness.reopen_task("drop-1").unwrap().task;
        assert!(!task.taint.sources().is_empty());
        assert!(!snapshot.exists());
        harness.close_task(task).unwrap();
    }

    /// A snapshot is refused, and removed, when its header names another task, another
    /// interpreter or another mode than the kernel it would load into.
    #[test]
    fn a_snapshot_of_another_task_python_or_mode_is_refused() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none()
            || termorcharness_kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let snapshot = snapshot_of(dir.path(), "other-1");
        let mut task = harness.create_task(&repo, "other-1", "HEAD").unwrap();
        turn(&harness, &mut task, "x = 41");
        harness.close_task(task).unwrap();
        for (field, value, why) in [
            (
                "task",
                json!("another-1"),
                "the saved file belongs to another task",
            ),
            (
                "python",
                json!("/opt/other/python3"),
                "the Python interpreter changed since",
            ),
            (
                "version",
                json!("2.7"),
                "the Python interpreter changed since",
            ),
            ("sandboxed", json!(false), "the sandbox mode changed since"),
        ] {
            let bytes = std::fs::read(&snapshot).unwrap();
            let end = bytes.iter().position(|b| *b == b'\n').unwrap();
            let mut header: serde_json::Value = serde_json::from_slice(&bytes[..end]).unwrap();
            header["identity"][field] = value;
            let mut changed = serde_json::to_vec(&header).unwrap();
            changed.extend_from_slice(&bytes[end..]);
            std::fs::write(&snapshot, changed).unwrap();

            let mut task = harness.reopen_task("other-1").unwrap().task;
            let output = first_cell(&harness, &mut task);
            assert_eq!(output["value"], "False", "{field}");
            assert_eq!(
                output["variablesRestored"],
                format!(
                    "The saved Python variables were not restored ({why}): variables from earlier cells are gone."
                )
            );
            assert!(!snapshot.exists(), "{field}");
            // Saved again for the next case.
            turn(&harness, &mut task, "x = 41");
            harness.close_task(task).unwrap();
        }
    }
}
