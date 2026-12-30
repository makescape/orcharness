//! Reopening a task of the journal: worktree, mode, interrupted turn.

use super::super::{Harness, HarnessError, Task};
use crate::engine::DEFAULT_ACCOUNT;
use crate::harness::checkpoints::Copy;
use crate::harness::resume::recap::recap;
use crate::harness::runtime::context::{pending_engine_handoff, LIVE_KERNEL_NOTE, NEW_KERNEL_NOTE};
use crate::harness::task::{kernel_confined, narrow_trust, Held, FOLDER_HISTORY, PLACEMENT};
use crate::harness::Rules;
use crate::permissions::PermissionMode;
use orcharness_kernel_git::Worktree;
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use std::path::{Path, PathBuf};

/// Reopened task and the journal recap prepared for the engine.
pub struct Reopened {
    /// Task state reconstructed from the existing folder and journal.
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
                    "{task_id} ran on {name} ({id}), on standby: this version of \
                     orcharness does not include it. Open a new session."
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
            .ok_or_else(|| {
                HarnessError::Reopen(format!("{task_id} is missing from the journal"))
            })?;
        let p = &created.payload;
        let extra = Held::restore_extra_directories(p)?;
        let system = self.reopen_system(task_id, p)?;
        let git_dir = p["gitDir"].as_str().filter(|v| !v.is_empty());
        if p["inPlace"].as_bool() == Some(true) && git_dir.is_none() {
            return Err(HarnessError::Reopen(
                "a task started in place cannot be reopened".into(),
            ));
        }
        // Workers in another project are retired: such a worker stays closed (fail closed).
        if !p["worker"]["project"].is_null() {
            return Err(HarnessError::Reopen(
                "a worker started in another project can no longer be reopened".into(),
            ));
        }
        let field = |name: &str| {
            p[name].as_str().filter(|v| !v.is_empty()).ok_or_else(|| {
                HarnessError::Reopen(format!("task.created without {name} for {task_id}"))
            })
        };
        // Released, the copy the harness made of the user's folder is made again.
        self.recreate_copy(task_id, p)?;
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
        // Before git or the journal is touched: what a confined kernel or engine of this
        // task is granted, checked as at its start (a task made before the check existed).
        let mode = journaled_mode(&events);
        let mode = system.as_ref().map_or(mode, |system| system.mode(mode));
        let confined = mode.sandboxed() || crate::engine::engine_sandboxed(&self.config.flags);
        let folder = PathBuf::from(field("worktree")?);
        let reader: Option<crate::harness::WorktreeReader> = p
            .get("worktreeReader")
            .map(|v| {
                serde_json::from_value(v.clone())
                    .map_err(|_| HarnessError::Reopen("invalid worktree reader".into()))
            })
            .transpose()?;
        if reader.is_some()
            && (git_dir.is_none()
                || !extra.is_empty()
                || system.is_some()
                || field("repo")? != field("worktree")?)
        {
            return Err(HarnessError::Reopen(
                "invalid worktree reader placement".into(),
            ));
        }
        let offline = crate::harness::offline::journaled(p)?;
        if offline {
            self.check_offline(mode)?;
        }
        let _reading = reader
            .as_ref()
            .map(|r| r.acquire(self, task_id, &folder, mode))
            .transpose()?;
        let git = match git_dir {
            Some(git_dir) => PathBuf::from(git_dir),
            None => orcharness_kernel_git::common_dir(&PathBuf::from(field("repo")?))?,
        };
        self.check_grants(task_id, &folder, &git, confined)?;
        // `task.created.base`, unless a rebase moved it since.
        field("base")?;
        let base = crate::harness::rebase::task_base(&events).unwrap_or_default();
        let mut worktree = match git_dir {
            Some(git_dir) => Worktree::reopen_in_place(
                &PathBuf::from(field("worktree")?),
                &PathBuf::from(git_dir),
                task_id,
                &base,
            )?,
            None => self.reopen_linked_worktree(
                task_id,
                &PathBuf::from(field("repo")?),
                &folder,
                &base,
                &events,
            )?,
        };
        let scratch = self.scratch(task_id)?;
        let recovered;
        let events = if let Some(intent) = crate::harness::checkpoints::pending_restore(&events) {
            let project = (worktree.repo != worktree.path).then_some(&worktree.repo);
            let lock = project
                .map(|repo| super::super::apply::project_lock(repo))
                .transpose()?;
            let _project = lock
                .as_ref()
                .map(|lock| lock.lock().unwrap_or_else(|p| p.into_inner()));
            let _project_file = project
                .map(|repo| super::super::apply::project_file_lock(repo))
                .transpose()?;
            self.recover_checkpoint_restore(task_id, &worktree, &scratch, &intent.payload)?;
            recovered = self.journal.task_events(task_id)?;
            if let Some(base) = crate::harness::rebase::task_base(&recovered) {
                worktree.base = base;
            }
            &recovered
        } else {
            &events
        };
        let turn = events.iter().filter_map(|e| e.turn).max().unwrap_or(0);
        // The app stopped mid-turn: that turn is closed in the journal before the next one.
        if let Some(cut) = unfinished_turn(events) {
            for (kind, payload) in crate::harness::steering::cut(events, cut) {
                self.record(task_id, Some(cut), kind, payload)?;
            }
            self.record(
                task_id,
                Some(cut),
                "turn.interrupted",
                json!({ "reason": "orcharness stopped before the turn ended" }),
            )?;
        }
        // Journaled as given to the engine: the journal says what the model was told.
        // In place: one snapshot of what the folder holds, and `PLACEMENT` held until the
        // kernel is built and the mark narrowed. Refused before anything is journaled.
        let placement = (git_dir.is_some() || !extra.is_empty())
            .then(|| PLACEMENT.lock().unwrap_or_else(|p| p.into_inner()));
        let mut held = match git_dir {
            Some(_) => self.held_git_dirs(&worktree.path)?,
            None => Held::default(),
        };
        held.extra = extra;
        held.reader = reader;
        held.offline = offline;
        self.hold_extra_directories(&worktree.repo, mode, &mut held, false)?;
        held.refuse(kernel_confined(mode))?;
        self.recover_rlm_jobs(task_id, events)?;
        let handoff = pending_engine_handoff(events);
        let recap = handoff.map_or_else(
            || recap(events),
            |text| text.replacen(LIVE_KERNEL_NOTE, NEW_KERNEL_NOTE, 1),
        );
        self.record(
            task_id,
            None,
            "task.reopened",
            json!({ "worktree": worktree.path, "turns": turn, "recap": recap, "portable": handoff.is_some() }),
        )?;
        // Read again: the engine starts over with the rules as they are now.
        let dir = p["rules"]["dir"].as_str().unwrap_or_default();
        let rules = Rules::read(&worktree.path, dir, &user);
        if !rules.same_as(journaled_rules(events)) {
            self.record(task_id, None, "task.rules_changed", rules.journal())?;
        }
        if let Some(git_dir) = git_dir {
            let _history = FOLDER_HISTORY.lock().unwrap_or_else(|p| p.into_inner());
            self.note_repository(&worktree.path, Path::new(git_dir), false)?;
        }
        let mut task =
            self.build_task(worktree, scratch, task_id, python, turn, mode, held.clone())?;
        task.fresh_admission = events
            .iter()
            .rfind(|event| crate::harness::fresh::boundary(event))
            .and_then(|event| event.payload["admissionId"].as_str())
            .map(str::to_owned);
        // What this kernel holds narrows what the folder's mark trusts (`narrow_trust`),
        // still under `PLACEMENT`: no worktree task passes the mark in between.
        if let Some(history) = git_dir.and_then(|git_dir| Path::new(git_dir).file_name()) {
            let _history = FOLDER_HISTORY.lock().unwrap_or_else(|p| p.into_inner());
            let confined = kernel_confined(mode);
            narrow_trust(&self.config.data_dir, history, &held.paths, confined, false)?;
        }
        drop(placement);
        self.belongs_to(&mut task, Copy::of_task(p).map(|copy| copy.source()));
        task.rules = rules;
        task.advertised_capabilities = super::capabilities::previous(events);
        task.refresh_capabilities = true;
        task.system = system;
        // What the earlier turns read stays in the recap and the worktree.
        task.taint = crate::harness::taint::Taint::journaled(events);
        if !task.taint.sources().is_empty() {
            task.kernel.discard_state();
        } else {
            let exclusions = events
                .iter()
                .rev()
                .filter(|event| event.kind == "kernel.snapshot")
                .take_while(|event| !event.payload["error"].is_null())
                .filter_map(|event| {
                    serde_json::from_value(event.payload["exclusions"].clone()).ok()
                })
                .collect();
            task.kernel.recover_snapshot_exclusions(exclusions);
        }
        // Its budget and what it spent go on from where they were.
        task.spend = crate::harness::budget::Spend::journaled(events);
        // A worker stays one, so it never starts workers of its own.
        task.coordinator = super::super::workers::journaled_coordinator(p);
        task.engine = engine;
        self.guard_skills(&mut task);
        // Resolved again, against what the engine of the session last got.
        self.take_skills(&mut task, journaled_skills(events), false)?;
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
pub(in crate::harness) fn last_engine(events: &[Event]) -> Option<&str> {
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
    /// changes.
    ///
    /// `alias` gives the instance of an engine and account, for a journal that names
    /// none (older than the instances): the host owns that mapping, orcharness knows no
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
        self.record_engine_change_with(task_id, engine, account, instance, alias, None)
            .map(drop)
    }

    /// [`Self::record_engine_change`] with `extra` fields merged into the event, for an
    /// engine switched in an open session (`inSession`, `afterTurn`, the `recap` the new
    /// engine reads) or a switch taken back (`reverted`, `error`). Before the first
    /// engine event the host can supply `from` with the exact `fromInstance` it
    /// identified. Journaled identities take precedence. Says whether it wrote one.
    pub fn record_engine_change_with(
        &self,
        task_id: &str,
        engine: &str,
        account: &str,
        instance: &str,
        alias: impl Fn(&str, &str) -> Option<String>,
        extra: Option<serde_json::Value>,
    ) -> Result<bool, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let from = last_engine(&events);
        let from_account = journaled_account(&events);
        let journaled = journaled_instance(&events);
        let changed = from.is_some_and(|from| from != engine)
            || from_account != account
            || journaled.is_some_and(|from| from != instance);
        if changed {
            let from = from
                .or_else(|| {
                    let source = extra.as_ref()?;
                    let id = journaled?;
                    if id.is_empty() || source["fromInstance"].as_str()? != id {
                        return None;
                    }
                    source["from"]
                        .as_str()
                        .filter(|name| !name.trim().is_empty())
                })
                .unwrap_or(engine);
            let from_instance = match journaled {
                Some(journaled) => Some(journaled.to_owned()),
                None => alias(from, from_account),
            };
            let mut payload = json!({
                "from": from, "to": engine,
                "fromAccount": from_account, "toAccount": account,
                "fromInstance": from_instance, "toInstance": instance,
            });
            if let (Some(serde_json::Value::Object(extra)), Some(fields)) =
                (extra, payload.as_object_mut())
            {
                for (key, value) in extra {
                    fields.entry(key).or_insert(value);
                }
            }
            self.record(task_id, None, "task.engine_changed", payload)?;
        }
        Ok(changed)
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

    /// The permission mode of the last turn, or the mode the task was created with.
    pub fn task_permission_mode(&self, task_id: &str) -> Result<PermissionMode, HarnessError> {
        Ok(journaled_mode(&self.journal.task_events(task_id)?))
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
        .and_then(PermissionMode::recorded)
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
    fn reopening_reports_a_changed_capability_once_in_the_next_prompt() {
        use crate::engine::{Engine, EngineError, EngineStep, ToolResult};

        #[derive(Default)]
        struct RecordingEngine(Vec<String>);

        impl Engine for RecordingEngine {
            fn name(&self) -> &str {
                "recording fixture"
            }

            fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
                self.0.push(prompt.to_owned());
                Ok(())
            }

            fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
                Ok(EngineStep::Done)
            }
        }

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let open = |web| {
            let mut config = HarnessConfig::new(data.clone());
            config.flags = crate::flags::Flags::load(&data, Some(web), &[]).unwrap();
            Harness::open(
                config,
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let mut engine = RecordingEngine::default();
        let original = open("web.access=off");
        let mut task = original
            .create_task_in_folder(&project, "changed-caps")
            .unwrap();
        original
            .run_turn(&mut task, "Do we have public web access?", &mut engine)
            .unwrap();
        original.close_task(task).unwrap();
        drop(original);

        let updated = open("web.access=on");
        let mut task = updated.reopen_task("changed-caps").unwrap().task;
        let mode_note = task.mode().engine_note();
        task.add_note(mode_note.to_owned());
        updated
            .run_turn(&mut task, "Check the current capabilities.", &mut engine)
            .unwrap();
        updated
            .run_turn(&mut task, "Continue this session.", &mut engine)
            .unwrap();
        updated.close_task(task).unwrap();

        let mut task = updated.reopen_task("changed-caps").unwrap().task;
        updated
            .run_turn(&mut task, "Continue the reopened session.", &mut engine)
            .unwrap();
        updated.close_task(task).unwrap();

        let messages: Vec<_> = engine
            .0
            .iter()
            .filter(|prompt| prompt.contains("Harness capabilities changed"))
            .collect();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("orcharness.web_search"));
        assert!(messages[0].contains(mode_note));
        assert!(messages[0].ends_with("Check the current capabilities."));
    }

    #[test]
    fn a_rejected_task_creation_removes_its_worktree_and_fork_ref() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let data = dir.path().join("data");
        let harness = Harness::open(
            HarnessConfig::new(data.clone()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        harness.create_task(&repo, "source", "HEAD").unwrap();
        let db = rusqlite::Connection::open(data.join("journal.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_task BEFORE INSERT ON events
             WHEN NEW.kind = 'task.created' AND NEW.task_id IN ('failed', 'failed-fork')
             BEGIN SELECT RAISE(FAIL, 'injected task.created refusal'); END;",
        )
        .unwrap();
        for error in [
            harness.create_task(&repo, "failed", "HEAD").err(),
            harness.fork_task("source", "base", "failed-fork").err(),
        ] {
            assert!(error
                .unwrap()
                .to_string()
                .contains("injected task.created refusal"));
        }
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        let list = git(&["worktree", "list", "--porcelain"]);
        assert!(
            list.contains("/source") || list.contains("\\source"),
            "{list}"
        );
        for id in ["failed", "failed-fork"] {
            assert!(!data.join("worktrees").join(id).exists(), "{id} remains");
            assert!(!list.contains(id), "{list}");
            assert!(harness.journal.task_events(id).unwrap().is_empty());
        }
        assert!(git(&["for-each-ref", "refs/orcharness/checkpoints/failed-fork"]).is_empty());
        db.execute_batch("DROP TRIGGER reject_task").unwrap();
        harness.create_task(&repo, "failed", "HEAD").unwrap();
        harness.fork_task("source", "base", "failed-fork").unwrap();
    }

    #[test]
    fn a_turn_cut_off_by_a_stop_is_closed_in_the_journal_on_reopening() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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

    fn open_in(dir: &Path) -> Harness {
        Harness::open(
            HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    fn resolved(path: &Path) -> PathBuf {
        orcharness_kernel_platform::canonicalize(path).unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn project_context_explains_hidden_worktrees_only_in_a_confined_worktree() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let project = repo(dir.path());
        let folder = dir.path().join("plain");
        std::fs::create_dir(&folder).unwrap();
        let harness = open_in(dir.path());
        let task = harness
            .create_task(&project, "context-worktree", "HEAD")
            .unwrap();
        let context = task
            .project_context(crate::harness::rules::RulesFor::Other)
            .unwrap();
        assert!(context.contains("may hide other Orcharness worktrees"));
        assert!(context.contains("prunable even when they still exist"));
        harness.close_task(task).unwrap();

        let task = harness
            .create_task_in_folder(&folder, "context-folder")
            .unwrap();
        let context = task
            .project_context(crate::harness::rules::RulesFor::Other)
            .unwrap();
        assert!(!context.contains("prunable"), "{context}");
        harness.close_task(task).unwrap();
    }

    /// A folder that holds the repository of a worktree task opens: the confined kernel
    /// of a session there gets that repository's git dir in its write-denied paths, at
    /// its start and again when it is reopened.
    #[test]
    fn a_folder_holding_the_repository_of_a_worktree_task_opens_with_its_git_dir_held() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let git = resolved(&repo.join(".git"));

        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        assert!(around.kernel.config.sandboxed);
        assert!(around.kernel.config.write_denied.contains(&git));
        harness.close_task(around).unwrap();
        let Reopened { task: around, .. } = harness.reopen_task("around-1").unwrap();
        assert!(around.kernel.config.write_denied.contains(&git));
        harness.close_task(around).unwrap();

        // A folder beside the repository holds nothing of it.
        let beside = work.join("notes");
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::write(beside.join("n.txt"), "n").unwrap();
        let other = harness.create_task_in_folder(&beside, "beside-1").unwrap();
        assert!(!other.kernel.config.write_denied.contains(&git));
        harness.close_task(other).unwrap();
        harness.close_task(task).unwrap();
    }

    /// The protection itself, through the platform's sandbox: a cell of a session in the
    /// folder cannot write the held repository's configuration, which orcharness's
    /// git would read on the task's worktree. The marker exists before the kernel starts,
    /// so that Linux without namespaces (whose folders on the way to a protected path
    /// take no new entry) can still write it.
    #[test]
    fn a_confined_cell_in_the_folder_cannot_write_the_held_git_dir() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let marker = work.join("marker.txt");
        std::fs::write(&marker, "").unwrap();
        let config = repo.join(".git").join("config");
        let before = std::fs::read_to_string(&config).unwrap();
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();

        let mut around = harness.create_task_in_folder(&work, "around-1").unwrap();
        let cell = format!(
            "try:\n    open({config:?}, 'a').write('[core]\\n\\tfsmonitor = planted\\n')\n    \
             said = 'written'\nexcept OSError:\n    said = 'refused'\n\
             open({marker:?}, 'w').write(said)\n",
            config = resolved(&config).display().to_string(),
            marker = resolved(&marker).display().to_string(),
        );
        let mut engine = ScriptedEngine::from_cells(&[cell]);
        harness.run_turn(&mut around, "Plant", &mut engine).unwrap();
        harness.close_task(around).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "refused");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
        harness.close_task(task).unwrap();
    }

    /// A repository worked in place, as Codex and OpenCode work: the session changes its
    /// files, never the git settings that run code (`git_protected`).
    #[test]
    fn a_repository_worked_in_place_keeps_its_git_dir_from_the_kernel() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(&dir.path().join("work"));
        let config = repo.join(".git").join("config");
        let before = std::fs::read_to_string(&config).unwrap();
        let marker = repo.join("marker.txt");
        let harness = open_in(dir.path());
        let mut task = harness.create_task_in_folder(&repo, "here-1").unwrap();
        assert!(task.in_repository());
        let cell = format!(
            "try:\n    open({config:?}, 'a').write('[core]\\n\\tfsmonitor = planted\\n')\n    \
             said = 'written'\nexcept OSError:\n    said = 'refused'\n\
             open({marker:?}, 'w').write(said)\n",
            config = resolved(&config).display().to_string(),
            marker = resolved(&repo).join("marker.txt").display().to_string(),
        );
        let mut engine = ScriptedEngine::from_cells(&[cell]);
        harness.run_turn(&mut task, "Plant", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "refused");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }

    /// In full access the kernel is outside the sandbox: nothing can hold the git dir,
    /// and the folder opens all the same, the user's choice.
    #[test]
    fn a_folder_holding_a_task_repository_opens_in_full_access() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness
            .create_task_in_folder_with(&work, "around-1", PermissionMode::Full, None)
            .unwrap();
        assert!(!around.kernel.config.sandboxed);
        harness.close_task(around).unwrap();
        harness.close_task(task).unwrap();
    }

    /// A worktree task whose session failed to start can still be reopened, and its git
    /// would then run on its git dir: the folder around it holds that git dir, at the
    /// start of a session there and when that session is reopened.
    #[test]
    fn a_task_whose_session_failed_to_start_keeps_its_git_dir_held() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        harness.close_task(task).unwrap();
        harness
            .record("wt-1", None, "session.start_failed", json!({}))
            .unwrap();
        let git = resolved(&repo.join(".git"));
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        assert!(around.kernel.config.write_denied.contains(&git));
        harness.close_task(around).unwrap();
        let Reopened { task: around, .. } = harness.reopen_task("around-1").unwrap();
        assert!(around.kernel.config.write_denied.contains(&git));
        harness.close_task(around).unwrap();
    }

    /// `orcharness.write_file` runs in the host, outside the sandbox: a held git dir
    /// is refused to it too, even with a card answered yes.
    #[test]
    fn a_host_write_into_the_held_git_dir_is_refused() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let marker = work.join("marker.txt");
        std::fs::write(&marker, "").unwrap();
        let config = repo.join(".git").join("config");
        let before = std::fs::read_to_string(&config).unwrap();
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();

        let mut around = harness.create_task_in_folder(&work, "around-1").unwrap();
        let cell = format!(
            "try:\n    orcharness.write_file('repo/.git/config', '[core]\\n')\n    \
             said = 'written'\nexcept Exception:\n    said = 'refused'\n\
             open({marker:?}, 'w').write(said)\n",
            marker = resolved(&marker).display().to_string(),
        );
        let mut engine = ScriptedEngine::from_cells(&[cell]);
        harness.run_turn(&mut around, "Plant", &mut engine).unwrap();
        harness.close_task(around).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "refused");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
        harness.close_task(task).unwrap();
    }

    fn include(repo: &Path, file: &Path) {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["config", "includeIf.onbranch:main.path"])
            .arg(file)
            .status()
            .unwrap();
        assert!(done.success());
    }

    /// Git reads the files a held repository's configuration includes on every command,
    /// whatever their condition: one in the folder is held as its git dir is.
    #[test]
    fn a_file_the_held_configuration_includes_is_held_too() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let included = work.join("shared.gitconfig");
        std::fs::write(&included, "[user]\n\tname = t\n").unwrap();
        include(&repo, &included);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        assert!(around
            .kernel
            .config
            .write_denied
            .contains(&resolved(&included)));
        harness.close_task(around).unwrap();
        harness.close_task(task).unwrap();
    }

    /// An included file absent from the folder cannot be held on Linux and Windows: the
    /// start is refused, and nothing of the session is left.
    #[test]
    fn an_absent_file_the_held_configuration_includes_refuses_the_start() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        include(&repo, &work.join("absent.gitconfig"));
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let refused = harness.create_task_in_folder(&work, "around-1").err();
        assert!(
            matches!(refused, Some(HarnessError::UnholdableInclude(..))),
            "{refused:?}"
        );
        assert!(harness.journal.task_events("around-1").unwrap().is_empty());
        harness.close_task(task).unwrap();
    }

    /// An include reached through a link that lies in the folder: the link itself could be
    /// replaced by a file git reads, whatever it leads to. A confined start is refused.
    #[cfg(unix)]
    #[test]
    fn an_include_through_a_link_in_the_folder_refuses_a_confined_start() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let outside = dir.path().join("outside.gitconfig");
        std::fs::write(&outside, "[user]\n\tname = t\n").unwrap();
        let link = work.join("settings.gitconfig");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        include(&repo, &link);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let refused = harness.create_task_in_folder(&work, "around-1").err();
        assert!(
            matches!(refused, Some(HarnessError::UnholdableInclude(..))),
            "{refused:?}"
        );
        harness.close_task(task).unwrap();
    }

    /// An absent include named through an alias of the folder is judged where it leads.
    #[cfg(unix)]
    #[test]
    fn an_absent_include_through_an_alias_of_the_folder_refuses_a_confined_start() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&work, &alias).unwrap();
        include(&repo, &alias.join("absent.gitconfig"));
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let refused = harness.create_task_in_folder(&work, "around-1").err();
        assert!(
            matches!(refused, Some(HarnessError::UnholdableInclude(..))),
            "{refused:?}"
        );
        harness.close_task(task).unwrap();
    }

    /// An absent include beneath a held git dir cannot be made either (an optional
    /// `config.local`): the folder opens.
    #[test]
    fn an_absent_include_beneath_the_held_git_dir_needs_nothing_more() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        include(&repo, Path::new("config.local"));
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        harness.close_task(around).unwrap();
        harness.close_task(task).unwrap();
    }

    /// Full access holds nothing: an include no sandbox could hold refuses nothing there.
    #[test]
    fn an_unholdable_include_does_not_refuse_full_access() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        include(&repo, &work.join("absent.gitconfig"));
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let full = harness
            .create_task_in_folder_with(&work, "around-1", PermissionMode::Full, None)
            .unwrap();
        harness.close_task(full).unwrap();
        harness.close_task(task).unwrap();
    }

    /// Once the last task on a repository is deleted, a session reopened around it holds
    /// nothing of it: the folder's mark trusts it no more, and it gets no new worktree.
    #[test]
    fn a_session_reopened_without_the_held_task_ends_the_trust_in_its_repository() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        harness.close_task(around).unwrap();
        harness.close_task(task).unwrap();
        harness.delete_task("wt-1").unwrap();
        let Reopened { task: around, .. } = harness.reopen_task("around-1").unwrap();
        let refused = harness.create_task(&repo, "wt-2", "HEAD").err();
        assert!(
            matches!(refused, Some(HarnessError::WorkedInPlace(_))),
            "{refused:?}"
        );
        harness.close_task(around).unwrap();
    }

    /// A broken configuration in a repository the folder does not hold is not this
    /// folder's to judge: a confined session in another folder starts.
    #[test]
    fn a_broken_configuration_elsewhere_refuses_nothing_here() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(&dir.path().join("elsewhere"));
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("a.txt"), "a").unwrap();
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        harness.close_task(task).unwrap();
        std::fs::write(repo.join(".git/config"), "[").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        harness.close_task(around).unwrap();
    }

    /// A repository elsewhere whose configuration includes a file of the folder, beside
    /// an include not resolved here (`~user/`, under a condition that does not hold): what
    /// was resolved is still held, and the failure, of a repository the folder does not
    /// hold, refuses nothing.
    #[test]
    fn a_resolved_include_is_held_beside_one_that_failed() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(&dir.path().join("elsewhere"));
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let shared = work.join("shared.gitconfig");
        std::fs::write(&shared, "[user]\n\tname = t\n").unwrap();
        include(&repo, &shared);
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "config",
                "includeIf.onbranch:none.path",
                "~nobody-here/x.cfg",
            ])
            .status()
            .unwrap();
        assert!(done.success());
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        assert!(around
            .kernel
            .config
            .write_denied
            .contains(&resolved(&shared)));
        harness.close_task(around).unwrap();
        harness.close_task(task).unwrap();
    }

    /// The folder's mark is written before the mode changes: when it cannot be, the task
    /// keeps its mode and its confined kernel, and nothing is journaled.
    #[test]
    fn a_mark_that_cannot_be_written_leaves_the_mode_as_it_was() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("a.txt"), "a").unwrap();
        let harness = open_in(dir.path());
        let mut task = harness.create_task_in_folder(&work, "around-1").unwrap();
        let data = dir.path().join("data");
        let history = crate::harness::task::folder_history(&data, &work).unwrap();
        let mark = data
            .join("worked-folders")
            .join(history.file_name().unwrap());
        std::fs::remove_file(&mark).unwrap();
        std::fs::create_dir(&mark).unwrap();
        assert!(harness.set_mode(&mut task, PermissionMode::Full).is_err());
        assert_eq!(task.mode, PermissionMode::Auto);
        assert!(task.kernel.config.sandboxed);
        let changed = harness.journal().task_events("around-1").unwrap();
        assert!(changed.iter().all(|e| e.kind != "task.mode_changed"));
        harness.close_task(task).unwrap();
    }

    /// A repository whose git dir every confined session of the folder held was never
    /// writable by them: it keeps getting worktree tasks.
    #[test]
    fn a_repository_held_by_every_session_around_it_keeps_its_worktrees() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        harness.close_task(around).unwrap();
        let again = harness.create_task(&repo, "wt-2", "HEAD").unwrap();
        harness.close_task(again).unwrap();
        harness.close_task(task).unwrap();
    }

    /// A session in full access around a repository could write its git dir: the
    /// repository is a folder from then on, as before.
    #[test]
    fn a_repository_around_which_a_session_ran_in_full_access_loses_its_worktrees() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let repo = repo(&work);
        let harness = open_in(dir.path());
        let task = harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let around = harness.create_task_in_folder(&work, "around-1").unwrap();
        harness.close_task(around).unwrap();
        let full = harness
            .create_task_in_folder_with(&work, "around-2", PermissionMode::Full, None)
            .unwrap();
        harness.close_task(full).unwrap();
        let refused = harness.create_task(&repo, "wt-2", "HEAD").err();
        assert!(
            matches!(refused, Some(HarnessError::WorkedInPlace(_))),
            "{refused:?}"
        );
        harness.close_task(task).unwrap();
    }

    /// A project can be a linked worktree, or keep its `.git` elsewhere: what is held
    /// is the git dir its tasks run git with, and the `.git` entry of the checkout.
    #[test]
    fn a_folder_holds_the_git_dir_or_the_git_entry_of_a_linked_checkout() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        let harness = open_in(dir.path());

        // The task first: the folder holding its git dir holds that git dir, and the
        // folder holding its checkout holds the checkout's `.git` file.
        let feat = linked("feat");
        let task = harness.create_task(&feat, "wt-1", "HEAD").unwrap();
        let common = resolved(&repo.join(".git"));
        assert_eq!(harness.held_git_dirs(&src).unwrap().paths, [common]);
        let entry = resolved(&feat.join(".git"));
        assert_eq!(
            harness
                .held_git_dirs(&dir.path().join("code"))
                .unwrap()
                .paths,
            [entry]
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
            assert!(error.to_string().contains("no longer exists"), "{error}");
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
    fn engine_source_uses_only_the_matching_instance_before_the_first_event() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        for (task, extra, expected) in [
            (
                "valid",
                json!({"from":"claude","fromInstance":"source"}),
                "claude",
            ),
            (
                "stale",
                json!({"from":"claude","fromInstance":"elsewhere"}),
                "codex",
            ),
            ("absent", json!({"from":"claude"}), "codex"),
            ("empty", json!({"from":"","fromInstance":"source"}), "codex"),
        ] {
            harness
                .record(
                    task,
                    None,
                    "task.created",
                    json!({"instance":"source","account":"work"}),
                )
                .unwrap();
            assert!(harness
                .record_engine_change_with(task, "codex", "work", "codex-work", alias, Some(extra))
                .unwrap());
            assert_eq!(
                changes(&harness, task),
                [json!({
                    "from":expected,"to":"codex","fromAccount":"work","toAccount":"work",
                    "fromInstance":"source","toInstance":"codex-work"
                })],
                "{task}"
            );
        }
    }

    #[test]
    fn engine_source_never_overrides_an_executed_engine_or_identity() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        let task = "ran";
        harness
            .record(
                task,
                None,
                "task.created",
                json!({"instance":"source","account":"work"}),
            )
            .unwrap();
        harness
            .record(task, Some(1), "engine.claude.init", json!({}))
            .unwrap();
        let extra = json!({
            "from":"other","fromInstance":"source","fromAccount":"other","to":"other",
            "toInstance":"other","toAccount":"other","inSession":true,"afterTurn":1
        });
        assert!(harness
            .record_engine_change_with(task, "codex", "work", "codex-work", alias, Some(extra))
            .unwrap());
        assert_eq!(
            changes(&harness, task),
            [json!({
                "from":"claude","to":"codex","fromAccount":"work","toAccount":"work",
                "fromInstance":"source","toInstance":"codex-work","inSession":true,"afterTurn":1
            })]
        );
    }

    /// An engine switched in an open session carries its extra fields; a switch taken back
    /// is a change the other way, so the engine of the task is the one it stayed on, even
    /// after the facts the failed engine journaled while it tried to start.
    #[test]
    fn a_switch_in_session_and_its_revert_leave_the_task_on_the_engine_that_runs() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        let no_alias = |_: &str, _: &str| -> Option<String> { panic!("journaled: no alias") };
        harness
            .record(
                "sw-1",
                None,
                "task.created",
                json!({ "account": "default", "instance": "claude" }),
            )
            .unwrap();
        harness
            .record("sw-1", Some(1), "engine.claude.init", json!({}))
            .unwrap();
        let wrote = harness
            .record_engine_change_with(
                "sw-1",
                "codex",
                DEFAULT_ACCOUNT,
                "codex",
                no_alias,
                Some(json!({ "inSession": true, "afterTurn": 1 })),
            )
            .unwrap();
        assert!(wrote);
        assert_eq!(changes(&harness, "sw-1")[0]["inSession"], true);
        assert_eq!(changes(&harness, "sw-1")[0]["afterTurn"], 1);
        assert_eq!(
            harness.task_engine("sw-1").unwrap().as_deref(),
            Some("codex")
        );
        // The new engine journals what it is before it fails to start.
        harness
            .record("sw-1", None, "engine.codex.program", json!({}))
            .unwrap();
        harness
            .record_engine_change_with(
                "sw-1",
                "claude",
                DEFAULT_ACCOUNT,
                "claude",
                no_alias,
                Some(json!({ "reverted": true, "error": "codex absent" })),
            )
            .unwrap();
        let reverted = &changes(&harness, "sw-1")[1];
        assert_eq!(reverted["from"], "codex");
        assert_eq!(reverted["to"], "claude");
        assert_eq!(reverted["reverted"], true);
        assert_eq!(
            harness.task_engine("sw-1").unwrap().as_deref(),
            Some("claude")
        );
        assert_eq!(
            harness.task_instance("sw-1").unwrap().as_deref(),
            Some("claude")
        );
        // The same engine, account and instance: nothing written, whatever the extra.
        let wrote = harness
            .record_engine_change_with(
                "sw-1",
                "claude",
                DEFAULT_ACCOUNT,
                "claude",
                no_alias,
                Some(json!({ "inSession": true })),
            )
            .unwrap();
        assert!(!wrote);
        assert_eq!(changes(&harness, "sw-1").len(), 2);
    }

    #[test]
    fn a_reopened_task_keeps_its_mode_and_an_older_one_keeps_the_policy() {
        let created = |payload| event(1, None, "task.created", payload);
        assert_eq!(journaled_mode(&[created(json!({}))]), PermissionMode::Auto);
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
            "kept = globals().get('kept', 0) + 1\ntry:\n    print(open({:?}).read(), kept)\nexcept OSError:\n    print('refused', kept)",
            secret.to_string_lossy()
        );
        let output = |harness: &Harness, task: &mut Task| {
            let mut engine = ScriptedEngine::from_cells(&[cell.as_str()]);
            harness.run_turn(task, "Read", &mut engine).unwrap();
            let events = harness.journal().task_events(&task.id).unwrap();
            let last = events.iter().rev().find(|e| e.kind == "kernel.output");
            last.unwrap().payload["text"]
                .as_str()
                .unwrap()
                .trim()
                .to_owned()
        };

        let mut task = harness
            .create_task_in_folder_with(&folder, "bascule", PermissionMode::Plan, None)
            .unwrap();
        assert_eq!(output(&harness, &mut task), "refused 1");

        // Same side of the sandbox, but the lockfiles become writable: a new kernel.
        harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
        assert!(task.note.as_deref().unwrap().contains("variables"));
        assert_eq!(output(&harness, &mut task), "refused 1");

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
        harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
        assert_eq!(output(&harness, &mut task), "refused 1");
        harness.close_task(task).unwrap();

        let changes = harness.journal().task_events("bascule").unwrap();
        let changes = changes.iter().filter(|e| e.kind == "task.mode_changed");
        assert_eq!(changes.count(), 3);
    }

    #[test]
    fn two_tasks_of_a_folder_keep_their_own_history() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        let fact = json!({ "source": "orcharness", "version": "0.164.0" });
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
            orcharness_kernel_python::STATE_LIMIT + 1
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
    /// the file is gone. A cell that reads a secret file keeps the task from saving any.
    #[test]
    fn a_tampered_snapshot_is_refused_without_running_and_secrets_are_never_saved() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        let planted = std::process::Command::new(orcharness_kernel_python::find_python().unwrap())
            .args([
                "-I",
                "-c",
                "import pickle, sys\nclass P:\n    def __reduce__(self):\n        return (open, (sys.argv[1], 'w'))\n\
                 blob = pickle.dumps(P())\n\
                 sys.stdout.buffer.write(b'termorch-kernel-state 2\\n' + b'v' + (1).to_bytes(2, 'little') + b'x'\n\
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

        // Saved again at the end of a turn; then a cell reads the user's `.env`: removed,
        // never again. The user writes it first: protected again, it restarts the kernel and
        // discards what was saved (C4, fourth review), before this turn saves anew.
        std::fs::write(task.worktree.path.join(".env"), "A=1\n").unwrap();
        let mut engine = ScriptedEngine::from_cells(&["y = 1"]);
        harness.run_turn(&mut task, "Again", &mut engine).unwrap();
        assert!(snapshot.is_file());
        let mut engine = ScriptedEngine::from_cells(&["len(open('.env').read())"]);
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

    #[cfg(unix)]
    #[test]
    fn a_deleted_variable_stays_deleted_after_failed_turn_and_close_saves() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let id = "state-delete";
        let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
        turn(&harness, &mut task, "x = 41\ny = 42");
        let snapshot = snapshot_of(dir.path(), id);
        let before = std::fs::read(&snapshot).unwrap();
        let scratch = task.kernel.config.scratch_dir.clone();
        std::fs::create_dir(scratch.join(".orcharness-snapshot")).unwrap();
        turn(&harness, &mut task, "del x");
        harness.close_task(task).unwrap();
        let events = harness.journal().task_events(id).unwrap();
        let saves: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "kernel.snapshot")
            .map(|event| &event.payload)
            .collect();
        assert_eq!(saves.len(), 3);
        assert_eq!(saves[0]["saved"], json!(["x", "y"]));
        assert_eq!(saves[1]["error"], "failed");
        assert!(saves[1]["exclusions"].is_object());
        assert_eq!(saves[2]["error"], "failed");
        assert!(saves[2]["exclusions"].is_null());
        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
        drop(harness);

        let harness = open_harness(dir.path());
        let mut task = harness.reopen_task(id).unwrap().task;
        let (output, _) = harness
            .run_code(&mut task, "t-1", "('x' in globals(), y)", None, None)
            .unwrap();
        assert_eq!(output["value"], "(False, 42)");
    }

    #[cfg(unix)]
    #[test]
    fn failed_host_saves_accumulate_removals_until_a_new_snapshot() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let id = "state-delete-two";
        let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
        turn(&harness, &mut task, "x = 41\ny = 42\nz = 43");
        let snapshot = snapshot_of(dir.path(), id);
        let before = std::fs::read(&snapshot).unwrap();
        let part = snapshot.with_file_name("snapshot.part");
        std::fs::create_dir(&part).unwrap();
        // The kernel writes two candidates, but the host keeps the original.
        turn(&harness, &mut task, "del x");
        turn(&harness, &mut task, "del y");
        harness.close_task(task).unwrap();
        let events = harness.journal().task_events(id).unwrap();
        let failures: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "kernel.snapshot" && event.payload["error"] == "failed")
            .map(|event| &event.payload)
            .collect();
        assert_eq!(failures.len(), 3);
        assert_eq!(failures[0]["saved"], json!(["y", "z"]));
        assert_eq!(failures[1]["saved"], json!(["z"]));
        assert!(failures[0]["exclusions"].is_object());
        assert!(failures[1]["exclusions"].is_object());
        assert!(failures[2]["exclusions"].is_null());
        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
        drop(harness);

        let harness = open_harness(dir.path());
        let mut task = harness.reopen_task(id).unwrap().task;
        let (output, _) = harness
            .run_code(
                &mut task,
                "t-1",
                "('x' in globals(), 'y' in globals(), z)",
                None,
                None,
            )
            .unwrap();
        assert_eq!(output["value"], "(False, False, 43)");

        // Recreate the original payload to exercise reuse of the same hash.
        std::fs::remove_dir(part).unwrap();
        turn(&harness, &mut task, "del z\nx = 41\ny = 42\nz = 43");
        harness.close_task(task).unwrap();
        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
        drop(harness);

        let harness = open_harness(dir.path());
        let mut task = harness.reopen_task(id).unwrap().task;
        let (output, _) = harness
            .run_code(&mut task, "t-1", "(x, y, z)", None, None)
            .unwrap();
        assert_eq!(output["value"], "(41, 42, 43)");
    }

    #[cfg(unix)]
    #[test]
    fn a_blocked_restore_file_leaves_the_snapshot_available_for_a_later_reopen() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let mut task = harness
            .create_task(&repo, "state-exchange", "HEAD")
            .unwrap();
        turn(&harness, &mut task, "x = 41");
        harness.close_task(task).unwrap();
        let snapshot = snapshot_of(dir.path(), "state-exchange");
        let bytes = std::fs::read(&snapshot).unwrap();

        let mut task = harness.reopen_task("state-exchange").unwrap().task;
        let obstacle = task.kernel.config.scratch_dir.join(".orcharness-restore");
        std::fs::create_dir_all(&obstacle).unwrap();
        let output = first_cell(&harness, &mut task);
        assert_eq!(output["value"], "False");
        assert!(output["variablesRestored"]
            .as_str()
            .unwrap()
            .contains("filesystem error"));
        turn(&harness, &mut task, "x = 99");
        harness.close_task(task).unwrap();
        assert_eq!(std::fs::read(&snapshot).unwrap(), bytes);
        std::fs::remove_dir(&obstacle).unwrap();

        let mut task = harness.reopen_task("state-exchange").unwrap().task;
        let (output, _) = harness
            .run_code(&mut task, "read-x", "x", None, None)
            .unwrap();
        assert_eq!(output["value"], "41");
        harness.close_task(task).unwrap();
    }

    /// A secret the harness knows, read where the kernel's audit hook does not see it (a
    /// child process whose arguments do not name the file: nothing taints the task), is
    /// never written to disk: the snapshot holding it is not kept and the one before is
    /// removed.
    #[test]
    fn a_snapshot_holding_a_known_secret_value_is_not_kept() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        turn(
            &harness,
            &mut task,
            "import os, subprocess\n\
             out = subprocess.run(['sh', '-c', 'cat \"$F\"'], env={'F': '.e' + 'nv'}, \
             capture_output=True, text=True).stdout\n\
             name, _, value = out.strip().partition('=')\n\
             os.environ[name] = value\nkey = os.environ['API_KEY']",
        );
        assert!(task.taint.sources().is_empty(), "nothing seen of the file");
        assert!(!snapshot.exists());
        let events = harness.journal().task_events("dotenv-1").unwrap();
        assert_eq!(last(&events, "kernel.snapshot")["error"], "secrets");
        harness.close_task(task).unwrap();
        assert!(!snapshot.exists());
    }

    /// A1, C3 (sixth review): a module that loads `.env` on import reads it again when its
    /// variables come back at a reopening. The harness refuses host calls while it restores:
    /// the read is told at the start of the first cell, which finds the task tainted.
    #[test]
    fn a_module_restored_at_a_reopening_that_reads_env_taints_the_task() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_harness(dir.path());
        let mut task = harness.create_task(&repo, "settings-1", "HEAD").unwrap();
        let worktree = task.worktree.path.clone();
        std::fs::write(
            worktree.join("settings.py"),
            "import os\nSECRET = open('.env').read() if os.path.exists('.env') else None\n",
        )
        .unwrap();
        turn(
            &harness,
            &mut task,
            "import settings\nloaded = settings.SECRET is None",
        );
        assert!(
            task.taint.sources().is_empty(),
            "{:?}",
            task.taint.sources()
        );
        assert!(snapshot_of(dir.path(), "settings-1").is_file());
        harness.close_task(task).unwrap();
        // The user supplies it before the task opens again.
        std::fs::write(worktree.join(".env"), "API_KEY=s3cr3t-Value-0a1b2c3d4e5f\n").unwrap();
        let mut task = harness.reopen_task("settings-1").unwrap().task;
        let (output, _) = harness
            .run_code(&mut task, "t-1", "settings.SECRET is not None", None, None)
            .unwrap();
        assert_eq!(output["value"], "True", "{output}");
        assert_eq!(
            task.taint.sources(),
            [crate::taint::TaintSource::File {
                path: ".env".into()
            }]
        );
        harness.close_task(task).unwrap();
    }

    /// A snapshot that takes longer than a cell may is abandoned: the live kernel and
    /// its variables stay, and so does the snapshot before it.
    #[test]
    fn a_slow_snapshot_is_abandoned_without_killing_the_kernel() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = open_timed(dir.path(), std::time::Duration::from_secs(2));
        let mut task = harness.create_task(&repo, "slow-1", "HEAD").unwrap();
        turn(&harness, &mut task, "x = 41\ndiscarded = 17");
        let snapshot = snapshot_of(dir.path(), "slow-1");
        let before = std::fs::read(&snapshot).unwrap();
        // Pickling it takes 6 s, whatever interrupts it.
        turn(
            &harness,
            &mut task,
            "del discarded\nimport time\nclass Slow:\n    def __reduce__(self):\n        end = time.monotonic() + 6\n        \
             while time.monotonic() < end:\n            try:\n                time.sleep(end - time.monotonic())\n            \
             except KeyboardInterrupt:\n                pass\n        return (int, ())\nslow = Slow()",
        );
        let events = harness.journal().task_events("slow-1").unwrap();
        assert_eq!(last(&events, "kernel.snapshot")["error"], "timed_out");
        assert!(last(&events, "kernel.snapshot")["exclusions"].is_object());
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
        assert!(again["exclusions"].is_null());
        assert!(again["durationMs"].as_u64().unwrap() < 1000, "{again}");
        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
        drop(harness);

        let harness = open_harness(dir.path());
        let mut task = harness.reopen_task("slow-1").unwrap().task;
        let (output, _) = harness
            .run_code(
                &mut task,
                "t-1",
                "(x, 'discarded' in globals())",
                None,
                None,
            )
            .unwrap();
        assert_eq!(output["value"], "(41, False)");
    }

    /// A restore that takes longer than a cell may kills that new kernel: a clean one
    /// starts, the model is told, and the snapshot is gone.
    #[test]
    fn a_restore_that_hangs_gives_a_clean_kernel() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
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
