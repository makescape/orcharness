//! The life of a task: start, resume, send, interrupt, close, delete.

use crate::attachments::Turn;
use crate::engines::AccountId;
use crate::engines::EngineChoice;
use crate::hub::TaskState;
use crate::providers::{self, InstanceId};
use crate::session::{journaled_alias, Origin, Session, Spec, TaskView};
use crate::workers::HostWorkers;
use crate::HarnessHost;
use escape_core::harness::placement as workspace;
use escape_core::harness::Applied;
use escape_core::permissions::PermissionMode;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Longest wait for a task being deleted to stop. An engine ends its turn only
/// when it answers: past this, the task closes by itself and a retry deletes it.
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// Why a task is held: until it is over, nothing starts, resumes or sends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    Deletion,
    /// Back to a checkpoint (DEV-ESC-81): its folder is being rewritten.
    Restore,
    /// A new task from one of its checkpoints (DEV-ESC-81).
    Fork,
    /// Its change replayed on the project's current commit (`changes.rebase`).
    Rebase,
}

impl Hold {
    pub(crate) fn refusal(self, task_id: &str) -> String {
        match self {
            Self::Deletion => format!("la tâche {task_id} est en cours de suppression"),
            Self::Restore => {
                format!("la tâche {task_id} revient à un checkpoint : réessaie dans un instant")
            }
            Self::Fork => {
                format!("la tâche {task_id} est en train d’être forkée : réessaie dans un instant")
            }
            Self::Rebase => format!(
                "la tâche {task_id} est rejouée sur le commit actuel du projet : réessaie dans un instant"
            ),
        }
    }
}

/// Holds a task, and frees it however the operation ends.
pub(crate) struct Held<'a> {
    tasks: &'a Mutex<HashMap<String, Hold>>,
    task_id: &'a str,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.remove(self.task_id);
    }
}

impl HarnessHost {
    pub(crate) fn sessions(&self) -> Result<MutexGuard<'_, HashMap<String, Session>>, String> {
        Ok(self
            .ready_ref()?
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner()))
    }

    fn held(&self) -> Result<MutexGuard<'_, HashMap<String, Hold>>, String> {
        Ok(self
            .ready_ref()?
            .held
            .lock()
            .unwrap_or_else(|p| p.into_inner()))
    }

    /// For `start`, `resume`, `send` and `apply_changes`, which call it with the sessions
    /// locked, as [`Self::hold`] does: a task is either running or held.
    pub(crate) fn refuse_held(&self, task_id: &str) -> Result<(), String> {
        match self.held()?.get(task_id) {
            Some(hold) => Err(hold.refusal(task_id)),
            None => Ok(()),
        }
    }

    /// Holds `task_id` for `hold` once `check` accepts what its session does, both under
    /// the lock of the sessions: no turn can start between the check and the hold.
    pub(crate) fn hold<'a>(
        &'a self,
        task_id: &'a str,
        hold: Hold,
        check: impl FnOnce(Option<&Session>) -> Result<(), String>,
    ) -> Result<Held<'a>, String> {
        let sessions = self.sessions()?;
        let mut held = self.held()?;
        if let Some(other) = held.get(task_id) {
            return Err(other.refusal(task_id));
        }
        check(sessions.get(task_id))?;
        held.insert(task_id.to_owned(), hold);
        Ok(Held {
            tasks: &self.ready_ref()?.held,
            task_id,
        })
    }

    fn reserve_deletion<'a>(&'a self, task_id: &'a str) -> Result<Held<'a>, String> {
        self.hold(task_id, Hold::Deletion, |_| Ok(()))
    }

    /// Where the workers of a coordinator on `home` run; `None` when only stopping them.
    fn host_workers(
        &self,
        home: Option<(EngineChoice, providers::Bound)>,
    ) -> Result<Arc<HostWorkers>, String> {
        let ready = self.ready_ref()?;
        Ok(Arc::new(HostWorkers {
            harness: Arc::clone(&ready.harness),
            hub: Arc::clone(&ready.hub),
            approver: Arc::clone(&ready.approver),
            sessions: Arc::clone(&ready.sessions),
            data_dir: ready.data_dir.clone(),
            flags: ready.flags.clone(),
            home,
            updates: Arc::clone(&ready.updates),
        }))
    }

    /// Stops the workers of `task_id` when it is interrupted, closed or deleted: their
    /// cards refused, their sessions closed after their turn. None is deleted; each
    /// stays a session the user resumes, applies or deletes.
    fn stop_workers(&self, task_id: &str, reason: &str) -> Result<(), String> {
        let workers = self.host_workers(None)?;
        self.ready_ref()?
            .harness
            .stop_workers(task_id, workers.as_ref(), reason)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// `workers`: the window turned the workers on (mode dev `workers`), and the engine
    /// gets `spawn_task`, `wait` and `result` when the task can have any.
    // One argument per thing the window decides.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        turn: Turn,
        workers: bool,
    ) -> Result<TaskView, String> {
        let ready = self.ready_ref()?;
        let mut sessions = self.sessions()?;
        self.refuse_held(&task_id)?;
        self.refuse_during_update(engine.id())?;
        // Sandbox before anything: no worktree, no engine without it.
        escape_sandbox::require().map_err(|e| e.to_string())?;
        if sessions.contains_key(&task_id) {
            return Err(format!("la tâche {task_id} existe déjà"));
        }
        // The instance named wins over the account; either must be ready, never replaced.
        let account = engine_account(engine, Some(account));
        let bound = self.bind_instance(engine, instance.as_ref(), &account)?;
        let placement = workspace::confirmed(&ready.data_dir, repo, expected)?;
        let workers = workers
            .then(|| self.host_workers(Some((engine, bound.clone()))))
            .transpose()?;
        let session = Session::spawn(
            Arc::clone(&ready.harness),
            Arc::clone(&ready.hub),
            Spec {
                task_id: task_id.clone(),
                placement,
                repo: repo.to_path_buf(),
                engine,
                bound,
                data_dir: ready.data_dir.clone(),
                flags: ready.flags.clone(),
                origin: Origin::New,
                permission_mode,
                worker: None,
                workers,
                updates: Arc::clone(&ready.updates),
            },
            turn,
        )?;
        let view = session.view();
        sessions.insert(task_id, session);
        Ok(view)
    }

    /// Reopens a task closed here or by an earlier launch of the app, on its
    /// worktree, and runs `turn` as its next one. A task still open, or one
    /// that never started, is refused. `account`: the Claude account to go on
    /// with; `None` keeps the one of the journal (an older window says none).
    /// Claude Code's own history stays in the folder of an account, so the
    /// engine always starts over from the recap, whichever account it was.
    pub fn resume(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
    ) -> Result<TaskView, String> {
        let ready = self.ready_ref()?;
        let mut sessions = self.sessions()?;
        self.refuse_held(&task_id)?;
        self.refuse_during_update(engine.id())?;
        escape_sandbox::require().map_err(|e| e.to_string())?;
        if let Some(state) = sessions.get(&task_id).map(|s| s.view().state) {
            match state {
                TaskState::Closed => {}
                TaskState::Failed => {
                    return Err("la tâche n'a pas démarré : ouvre une nouvelle session".into())
                }
                _ => return Err(format!("la tâche {task_id} est encore ouverte")),
            }
        }
        let repo = created_repo(ready.harness.journal(), &task_id)?;
        // The instance the window names, else the one of the journal on this engine, else
        // that of the account (named, or the journal's): an older journal maps to it.
        let instance = match (instance, &account) {
            (Some(instance), _) => Some(instance),
            (None, None) => resume_instance(&ready.harness, &task_id, engine)?,
            (None, Some(_)) => None,
        };
        let account = resume_account(&ready.harness, &task_id, engine, account)?;
        let account = engine_account(engine, account);
        // Checked before the journal says anything: a removed account or instance stops here.
        let bound = self.bind_instance(engine, instance.as_ref(), &account)?;
        ready
            .harness
            .record_engine_change(
                &task_id,
                engine.id(),
                bound.account.as_str(),
                bound.id.as_str(),
                journaled_alias,
            )
            .map_err(|e| e.to_string())?;
        let workers = workers
            .then(|| self.host_workers(Some((engine, bound.clone()))))
            .transpose()?;
        let session = Session::spawn(
            Arc::clone(&ready.harness),
            Arc::clone(&ready.hub),
            Spec {
                task_id: task_id.clone(),
                placement: workspace::Placement::Worktree,
                repo,
                engine,
                bound,
                data_dir: ready.data_dir.clone(),
                flags: ready.flags.clone(),
                origin: Origin::Reopen,
                permission_mode: PermissionMode::default(),
                worker: None,
                workers,
                updates: Arc::clone(&ready.updates),
            },
            turn,
        )?;
        let view = session.view();
        sessions.insert(task_id, session);
        Ok(view)
    }

    /// Brings the work of a task into its repository. The turn must be over: its
    /// last checkpoint is what the user read before deciding.
    pub fn apply_changes(&self, task_id: &str) -> Result<Applied, String> {
        let ready = self.ready_ref()?;
        let sessions = self.sessions()?;
        self.refuse_held(task_id)?;
        if let Some(TaskState::Running | TaskState::Starting) =
            sessions.get(task_id).map(|s| s.view().state)
        {
            return Err("l’agent travaille encore : attends la fin du tour".into());
        }
        ready
            .harness
            .apply_changes(task_id)
            .map_err(|e| e.to_string())
    }

    /// Publishes the work of a task as one commit on a new branch pushed to `origin`
    /// (flag `changes.publish`). Phase 1: no RPC method calls it yet. The turn must be
    /// over, as for [`Self::apply_changes`]; the sessions are not held during the
    /// push, whose turn check the harness repeats from the journal.
    pub fn publish_changes(
        &self,
        task_id: &str,
        request: &escape_core::harness::PublishRequest,
    ) -> Result<escape_core::harness::Published, String> {
        let harness = {
            let ready = self.ready_ref()?;
            let sessions = self.sessions()?;
            self.refuse_held(task_id)?;
            if let Some(TaskState::Running | TaskState::Starting) =
                sessions.get(task_id).map(|s| s.view().state)
            {
                return Err("l’agent travaille encore : attends la fin du tour".into());
            }
            Arc::clone(&ready.harness)
        };
        harness
            .publish_changes(task_id, request)
            .map_err(|e| e.to_string())
    }

    fn with_session<T>(&self, task_id: &str, act: impl FnOnce(&Session) -> T) -> Result<T, String> {
        let sessions = self.sessions()?;
        let session = sessions
            .get(task_id)
            .ok_or_else(|| format!("tâche {task_id} inconnue dans cette fenêtre de l'app"))?;
        Ok(act(session))
    }

    pub fn send(&self, task_id: &str, turn: Turn) -> Result<(), String> {
        let sessions = self.sessions()?;
        self.refuse_held(task_id)?;
        let session = sessions
            .get(task_id)
            .ok_or_else(|| format!("tâche {task_id} inconnue dans cette fenêtre de l'app"))?;
        self.refuse_during_update(session.view().engine)?;
        session.send(turn)
    }

    /// Refuses the waiting cards and stops the running cell, and the workers it started.
    pub fn interrupt(&self, task_id: &str) -> Result<bool, String> {
        let ready = self.ready_ref()?;
        ready
            .approver
            .deny_task(task_id, "the user interrupted the task");
        // An OpenCode server that does not answer must not keep the task from stopping
        // here: its turn is abandoned locally, and marked unconfirmed by the engine.
        let native = crate::opencode_native::forms::interrupt(&ready.data_dir, task_id);
        let interrupted =
            self.with_session(task_id, Session::interrupt)? || matches!(native, Ok(true));
        self.stop_workers(task_id, "interrompu")?;
        if let Err(error) = native {
            return Err(format!(
                "tâche arrêtée ici, mais le serveur OpenCode ne confirme pas l’interruption : {error}"
            ));
        }
        Ok(interrupted)
    }

    /// Its workers go on: a close is also how the window switches the engine of a task,
    /// and the coordinator reopened finds them in its journal.
    pub fn close(&self, task_id: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        ready.approver.deny_task(task_id, "the task was closed");
        native_interrupt(&ready.data_dir, task_id);
        self.with_session(task_id, |s| {
            s.interrupt();
            s.close();
        })
    }

    /// Stops the task if it runs, then removes all of it. A request the engine
    /// makes meanwhile is refused too: the task would wait for an answer. The
    /// task stays held throughout: another window cannot bring it back halfway.
    pub fn delete(&self, task_id: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _held = self.reserve_deletion(task_id)?;
        native_interrupt(&ready.data_dir, task_id);
        // A task of an earlier launch has no session here: it is already stopped.
        let _ = self.with_session(task_id, Session::close);
        // Its workers stop, and stay: deleting them is the user's choice, one by one.
        self.stop_workers(task_id, "supprimé")?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            ready.approver.deny_task(task_id, "the task was deleted");
            let stopped = self
                .with_session(task_id, |s| {
                    s.interrupt();
                    s.stopped()
                })
                .unwrap_or(true);
            if stopped {
                break;
            }
            if Instant::now() >= deadline {
                return Err("la session finit son tour : réessaie dans un instant".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        workspace::remove_session_folder(&ready.data_dir, task_id)?;
        ready
            .harness
            .delete_task(task_id)
            .map_err(|e| e.to_string())?;
        self.sessions()?.remove(task_id);
        Ok(())
    }

    pub fn answer(
        &self,
        card_id: &str,
        answer: escape_core::permissions::Answer,
    ) -> Result<(), String> {
        self.ready_ref()?.approver.answer(card_id, answer)
    }
}

/// The account a task runs on: an engine without accounts has one, the default one.
/// Whether it still exists is the binding's check (`bind_instance`).
fn engine_account(engine: EngineChoice, account: Option<AccountId>) -> AccountId {
    if !engine.has_accounts() {
        return AccountId::default();
    }
    account.unwrap_or_default()
}

/// The instance [`HarnessHost::resume`] binds, resolved as it does: named, else the
/// journal's on this engine, else its account's. The quota fallback reads it first.
pub(crate) fn resume_target(
    harness: &escape_core::harness::Harness,
    task_id: &str,
    engine: EngineChoice,
    account: &Option<AccountId>,
    instance: &Option<InstanceId>,
) -> Result<InstanceId, String> {
    if let Some(instance) = instance {
        return Ok(instance.clone());
    }
    if account.is_none() {
        if let Some(journaled) = resume_instance(harness, task_id, engine)? {
            return Ok(journaled);
        }
    }
    let account = resume_account(harness, task_id, engine, account.clone())?;
    Ok(providers::instance_of(
        engine,
        &engine_account(engine, account),
    ))
}

/// The instance the journal names for a reopened task on `engine`, when that engine ran
/// it last (or none did): an instance is one engine's. `None`: a journal older than
/// the instances, whose account says it.
fn resume_instance(
    harness: &escape_core::harness::Harness,
    task_id: &str,
    engine: EngineChoice,
) -> Result<Option<InstanceId>, String> {
    let ran = harness.task_engine(task_id).map_err(|e| e.to_string())?;
    if ran.is_some_and(|ran| ran != engine.id()) {
        return Ok(None);
    }
    let journaled = harness.task_instance(task_id).map_err(|e| e.to_string())?;
    journaled.as_deref().map(InstanceId::parse).transpose()
}

/// The account a reopened task goes on with: the one the window names to switch to,
/// else the last one of the journal, a change of account included. The window does not
/// name it otherwise: what it keeps may lag behind the journal. An account is one
/// engine's: towards another engine, its default one, never a homonym of the other's.
fn resume_account(
    harness: &escape_core::harness::Harness,
    task_id: &str,
    engine: EngineChoice,
    account: Option<AccountId>,
) -> Result<Option<AccountId>, String> {
    match account {
        Some(account) => Ok(Some(account)),
        None if engine.has_accounts() => {
            let ran = harness.task_engine(task_id).map_err(|e| e.to_string())?;
            if ran.is_some_and(|ran| ran != engine.id()) {
                return Ok(Some(AccountId::default()));
            }
            let journaled = harness.task_account(task_id).map_err(|e| e.to_string())?;
            Ok(Some(
                AccountId::parse(&journaled).map_err(|e| e.to_string())?,
            ))
        }
        None => Ok(None),
    }
}

/// The repository a task was created on, from its `task.created` event.
fn created_repo(
    journal: &escape_store::journal::Journal,
    task_id: &str,
) -> Result<PathBuf, String> {
    journal
        .task_events(task_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|e| e.kind == "task.created")
        .and_then(|e| e.payload["repo"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("la tâche {task_id} est absente du journal"))
}

/// Asks the OpenCode server to stop the task's turn, if one runs there. A server that
/// does not answer is logged and never blocks a close or deletion: the local turn is
/// abandoned anyway, and the engine journals the stop as unconfirmed.
fn native_interrupt(data_dir: &std::path::Path, task_id: &str) {
    if let Err(error) = crate::opencode_native::forms::interrupt(data_dir, task_id) {
        eprintln!("[escape] interruption OpenCode non confirmée pour {task_id} : {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(name: &str) -> EngineChoice {
        EngineChoice::parse(name).unwrap()
    }

    #[test]
    fn a_task_of_an_earlier_launch_is_deleted_without_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let folder = workspace::session_folder(dir.path(), "desk-earlier-1").unwrap();
        host.delete("desk-earlier-1").unwrap();
        assert!(!folder.exists());
        // Asked again, it has nothing left to do.
        host.delete("desk-earlier-1").unwrap();
    }

    /// An OpenCode server that does not answer never keeps a task from being closed,
    /// interrupted or deleted here.
    #[test]
    fn an_unreachable_opencode_server_does_not_block_a_stop_or_a_deletion() {
        use std::sync::{atomic::AtomicBool, Arc};
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "desk-native-1";
        let server = crate::opencode_native::server::Server::unreachable(dir.path());
        let bind = || {
            crate::opencode_native::forms::bind(
                dir.path(),
                task,
                "ses_dead",
                &server,
                Arc::new(AtomicBool::new(true)),
                Arc::new(AtomicBool::new(false)),
            )
        };
        bind();
        let interrupted = host.interrupt(task).unwrap_err();
        // The local stop ran first: the window hears of this task, not of the server.
        assert!(interrupted.contains("inconnue"), "{interrupted}");
        bind();
        let closed = host.close(task).unwrap_err();
        assert!(closed.contains("inconnue"), "{closed}");
        bind();
        host.delete(task).unwrap();
    }

    #[test]
    fn a_task_being_deleted_cannot_start_or_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "desk-race-1";
        let turn = || Turn {
            runtime: None,
            review: None,
            request_review: false,
            consigne: "suite".into(),
            attachments: Vec::new(),
            model: None,
            permission_mode: None,
        };
        let resume = || host.resume(task.into(), engine("codex"), None, None, turn(), false);
        let held = Hold::Deletion.refusal(task);

        let deletion = host.reserve_deletion(task).unwrap();
        assert_eq!(resume().unwrap_err(), held);
        let start = host.start(
            task.into(),
            dir.path(),
            engine("codex"),
            AccountId::default(),
            None,
            workspace::Placement::Folder,
            PermissionMode::default(),
            turn(),
            false,
        );
        assert_eq!(start.unwrap_err(), held);
        assert_eq!(host.delete(task).unwrap_err(), held);

        // Freed when the deletion ends, even by a failure.
        drop(deletion);
        assert_ne!(resume().unwrap_err(), held);
        host.delete(task).unwrap();
        assert_ne!(resume().unwrap_err(), held);
    }

    /// Created on one account, switched to another, closed, then reopened by a window
    /// that names none (one that imported the task from the machine): the switch holds.
    #[test]
    fn a_reopened_task_goes_on_with_the_account_it_was_switched_to() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let harness = &host.ready_ref().unwrap().harness;
        let task = "desk-switched-1";
        let journal = harness.journal();
        journal
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({ "account": "travail-1" }),
            )
            .unwrap();
        journal
            .append(task, Some(1), "engine.claude.init", serde_json::json!({}))
            .unwrap();
        harness
            .record_engine_change(task, "claude", "perso-2", "claude-perso-2", journaled_alias)
            .unwrap();
        journal
            .append(task, None, "task.closed", serde_json::json!({}))
            .unwrap();
        let account = |named: Option<&str>, engine| {
            resume_account(
                harness,
                task,
                engine,
                named.map(|id| AccountId::parse(id).unwrap()),
            )
            .unwrap()
            .map(|id| id.to_string())
        };
        assert_eq!(account(None, engine("claude")).as_deref(), Some("perso-2"));
        // A switch chosen in the window names its account, which wins.
        assert_eq!(
            account(Some("equipe-3"), engine("claude")).as_deref(),
            Some("equipe-3")
        );
        // Another engine never takes this one's account, even one of the same name.
        let other = account(None, engine("codex"));
        assert!(other.is_none_or(|id| id == AccountId::default().to_string()));
        // A journal older than the accounts: the default one.
        journal
            .append("desk-old-1", None, "task.created", serde_json::json!({}))
            .unwrap();
        let old = resume_account(harness, "desk-old-1", engine("claude"), None).unwrap();
        assert!(old.unwrap().is_default());
    }

    /// A task journaled on an instance goes on with it, not with the one its account would
    /// map to; another engine never takes it.
    #[test]
    fn a_reopened_task_keeps_its_journaled_instance_on_its_engine() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let harness = &host.ready_ref().unwrap().harness;
        let task = "desk-key-2";
        harness
            .journal()
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({ "account": "claude-cle", "instance": "claude-cle" }),
            )
            .unwrap();
        harness
            .journal()
            .append(task, Some(1), "engine.claude.init", serde_json::json!({}))
            .unwrap();
        let kept = resume_instance(harness, task, engine("claude")).unwrap();
        assert_eq!(kept.as_ref().map(InstanceId::as_str), Some("claude-cle"));
        assert_eq!(
            resume_instance(harness, task, engine("codex")).unwrap(),
            None
        );
        // A journal older than the instances names none: its account decides.
        harness
            .journal()
            .append("desk-old-3", None, "task.created", serde_json::json!({}))
            .unwrap();
        assert_eq!(
            resume_instance(harness, "desk-old-3", engine("claude")).unwrap(),
            None
        );
        // Resumed on it: the instance is gone here, refused with why, nothing journaled.
        let refused = host
            .bind_instance(engine("claude"), kept.as_ref(), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("claude-cle"), "{refused}");
    }

    /// A journal older than the instances goes on with the one its engine and account
    /// map to, and the switch notes both sides of it; an older app's reader skips them.
    #[test]
    fn an_old_journal_resumes_on_the_instance_of_its_engine_and_account() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let harness = &host.ready_ref().unwrap().harness;
        let journal = harness.journal();
        let task = "desk-old-2";
        journal
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({ "account": "travail-1" }),
            )
            .unwrap();
        journal
            .append(task, Some(1), "engine.claude.init", serde_json::json!({}))
            .unwrap();
        assert_eq!(harness.task_instance(task).unwrap(), None);
        let resumed = |engine| {
            let account = resume_account(harness, task, engine, None)
                .unwrap()
                .unwrap_or_default();
            providers::instance_of(engine, &account).to_string()
        };
        assert_eq!(resumed(engine("claude")), "claude-travail-1");
        assert_eq!(resumed(engine("codex")), "codex");
        // Reopened where it ran: nothing to note, the old journal stays as it was.
        harness
            .record_engine_change(
                task,
                "claude",
                "travail-1",
                "claude-travail-1",
                journaled_alias,
            )
            .unwrap();
        let changes = || {
            journal
                .task_events(task)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == "task.engine_changed")
                .map(|e| e.payload)
                .collect::<Vec<_>>()
        };
        assert!(changes().is_empty());
        // To Codex: the side it leaves is resolved from engine and account.
        harness
            .record_engine_change(task, "codex", "default", "codex", journaled_alias)
            .unwrap();
        assert_eq!(
            changes(),
            [serde_json::json!({
                "from": "claude", "to": "codex", "fromAccount": "travail-1", "toAccount": "default",
                "fromInstance": "claude-travail-1", "toInstance": "codex",
            })]
        );
        assert_eq!(
            harness.task_instance(task).unwrap().as_deref(),
            Some("codex")
        );
        // What an older app reads of that change: the fields it knows, the rest ignored.
        #[derive(serde::Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "camelCase")]
        struct OlderChange {
            from: String,
            to: String,
            from_account: Option<String>,
            to_account: Option<String>,
        }
        let older: OlderChange = serde_json::from_value(changes()[0].clone()).unwrap();
        assert_eq!(older.to_account.as_deref(), Some("default"));
        assert_eq!(older.from_account.as_deref(), Some("travail-1"));
        assert_eq!(
            (older.from.as_str(), older.to.as_str()),
            ("claude", "codex")
        );
        // An engine or account this build does not know has no alias.
        assert_eq!(journaled_alias("absent", "default"), None);
        assert_eq!(journaled_alias("claude", "../x"), None);
    }
}
