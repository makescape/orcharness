//! A start admitted once under a key of the client's choice (`harness_start` with
//! `idempotencyKey`), for a client that must never start the same thing twice: a
//! scheduled run whose answer was lost, or whose machine stopped meanwhile.
//!
//! One key covers the session and its first message, which `harness_start` brings
//! together. The admission is committed before anything of the session exists
//! ([`Journal::admit_start`]), under the lock of the sessions, so that:
//!
//! - a repeat gets the first answer, whatever became of the project or the engine since;
//! - a host stopped between the admission and the first turn leaves a key that says so
//!   ([`StartState::Interrupted`]): the message never reached the engine, and repeating
//!   the key is refused rather than started late, when nobody may expect it any more;
//! - the turn itself is never replayed: once `turn.started` is journaled, the message may
//!   have left.
//!
//! See `docs/agents/start-admissions.md`.
//!
//! [`Journal::admit_start`]: orcharness_kernel_store::journal::Journal::admit_start
use crate::attachments::RequestIdentity;
use crate::hub::TaskState;
use crate::session::{Session, TaskView};
use crate::HarnessHost;
use orcharness_kernel_store::journal::StartAdmission;
use orcharness_rpc::admission::{StartAdmissionView, StartState};
use serde_json::Value;
use std::collections::HashMap;

/// What a start answers.
pub(crate) enum Started {
    /// Without a key: the session just started.
    Fresh(TaskView),
    /// Under a key, by this request or an earlier one: the answer kept with it.
    Admitted(Value),
    /// The conversation to go on in was refused (`native_import`): nothing started, and the
    /// key is free.
    Refused(orcharness_rpc::native_import::NativeImportRefused),
}

impl HarnessHost {
    /// The answer an earlier start got under this key, `None` for a new key. Refused when
    /// the key came with another request, and when it can no longer lead to a turn.
    pub(crate) fn admitted_start(
        &self,
        identity: &RequestIdentity,
    ) -> Result<Option<Value>, String> {
        self.admitted_start_among(&*self.sessions()?, identity)
    }

    /// [`Self::admitted_start`], the sessions already locked.
    pub(crate) fn admitted_start_among(
        &self,
        sessions: &HashMap<String, Session>,
        identity: &RequestIdentity,
    ) -> Result<Option<Value>, String> {
        let journal = self.ready_ref()?.harness.journal();
        let (row, _) = journal
            .start_admission(&identity.key_digest)
            .map_err(|e| e.to_string())?;
        row.map(|row| self.answer_again(sessions, identity, row))
            .transpose()
    }

    fn answer_again(
        &self,
        sessions: &HashMap<String, Session>,
        identity: &RequestIdentity,
        row: StartAdmission,
    ) -> Result<Value, String> {
        // No refusal names the task: one that repeats what the client sent is hidden from it
        // (`public_error`). `harness_start_admission` says it.
        if row.request_digest != identity.request_digest {
            return Err("the idempotency key was already used for another request".into());
        }
        match self.start_state(sessions, &row)?.0 {
            StartState::Interrupted => Err(
                "this start was admitted, then stopped before its first turn: nothing was sent \
                 to the engine, and this idempotency key starts nothing more. Start again with \
                 a new key and a new task"
                    .into(),
            ),
            StartState::Deleted => Err(
                "the session started under this idempotency key was deleted since: start again \
                 with a new key and a new task"
                    .into(),
            ),
            StartState::Starting | StartState::Started | StartState::Failed => Ok(row.response),
        }
    }

    /// Admits the start of `view`'s task, durably, before any effect. Called with the
    /// sessions locked, once every check passed. `new_task`: nothing of the task may exist
    /// yet, so that what its journal says later is this start's. `offline`: the session is, and
    /// each answer under the key says so.
    pub(crate) fn admit_start(
        &self,
        sessions: &HashMap<String, Session>,
        identity: &RequestIdentity,
        view: &TaskView,
        new_task: bool,
        offline: bool,
    ) -> Result<Admission, String> {
        let journal = self.ready_ref()?.harness.journal();
        let task = &view.task_id;
        if new_task
            && journal
                .last_task_seq(task)
                .map_err(|e| e.to_string())?
                .is_some()
        {
            return Err("this task already exists: a keyed start needs a new one".into());
        }
        let mut response = serde_json::to_value(view).map_err(|e| e.to_string())?;
        if offline {
            response["offline"] = Value::Bool(true);
        }
        let (row, new) = journal
            .admit_start(
                &identity.key_digest,
                &identity.request_digest,
                task,
                response,
            )
            .map_err(|e| format!("start not admitted, nothing started: {e}"))?;
        Ok(match new {
            true => Admission::New(row.response),
            // Another host on the same journal, between the caller's look and here.
            false => Admission::Repeated(self.answer_again(sessions, identity, row)?),
        })
    }

    /// Frees the key of a start refused before anything of its session existed.
    pub(crate) fn withdraw_start(
        &self,
        identity: &RequestIdentity,
        task_id: &str,
    ) -> Result<(), String> {
        self.ready_ref()?
            .harness
            .journal()
            .withdraw_start(&identity.key_digest, task_id)
            .map_err(|e| e.to_string())
    }

    /// `harness_start_admission`: what became of a key, by its digest.
    pub(crate) fn start_admission(&self, key_digest: &str) -> Result<StartAdmissionView, String> {
        let sessions = self.sessions()?;
        let journal = self.ready_ref()?.harness.journal();
        let (row, known_since_ms) = journal
            .start_admission(key_digest)
            .map_err(|e| e.to_string())?;
        let Some(row) = row else {
            return Ok(StartAdmissionView {
                admitted: false,
                task_id: None,
                admitted_at_ms: None,
                state: None,
                turn_started: None,
                known_since_ms,
            });
        };
        let (state, turn_started) = self.start_state(&sessions, &row)?;
        Ok(StartAdmissionView {
            admitted: true,
            task_id: Some(row.task_id),
            admitted_at_ms: Some(row.admitted_ms),
            state: Some(state),
            turn_started: Some(turn_started),
            known_since_ms,
        })
    }

    /// Where an admitted start stands, and whether its first turn started. The session is
    /// read before the journal: a turn that starts and ends between the two reads is seen.
    fn start_state(
        &self,
        sessions: &HashMap<String, Session>,
        row: &StartAdmission,
    ) -> Result<(StartState, bool), String> {
        if row.deleted {
            return Ok((StartState::Deleted, row.turn_started));
        }
        let session = sessions.get(&row.task_id).map(|s| s.view().state);
        let first = self
            .ready_ref()?
            .harness
            .journal()
            .first_run(&row.task_id)
            .map_err(|e| e.to_string())?;
        if first.turn_started {
            return Ok((StartState::Started, true));
        }
        let state = match session.filter(|_| !first.reopened) {
            _ if first.failed => StartState::Failed,
            Some(TaskState::Starting | TaskState::Running) => StartState::Starting,
            // Idle: its first turn ended without starting.
            Some(TaskState::Failed | TaskState::Idle) => StartState::Failed,
            _ => StartState::Interrupted,
        };
        Ok((state, false))
    }
}

/// What [`HarnessHost::admit_start`] answers.
pub(crate) enum Admission {
    /// Admitted now: the caller starts the session, and answers this.
    New(Value),
    /// Admitted before: nothing to start.
    Repeated(Value),
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::attachments::Turn;
    use crate::engines::{self, AccountId, EngineChoice};
    use crate::workspace::Placement;
    use orcharness_kernel_core::permissions::PermissionMode;
    use orcharness_kernel_store::journal::Event;
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// A folder, a data directory, and the log of the scripted agent: no model runs.
    struct Setup {
        dir: tempfile::TempDir,
        data: PathBuf,
        folder: PathBuf,
    }

    impl Setup {
        fn new() -> Option<Self> {
            orcharness_kernel_sandbox::testing::backend_or_skip()?;
            if orcharness_kernel_python::find_python().is_none() {
                orcharness_kernel_sandbox::testing::skip("the scripted engine needs Python 3");
                return None;
            }
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            let folder = dir.path().join("folder");
            std::fs::create_dir(&folder).unwrap();
            engines::unsandboxed(&data);
            Some(Self { data, folder, dir })
        }

        fn log(&self) -> PathBuf {
            self.dir.path().join("agent.log")
        }

        /// The messages the scripted agent received.
        fn prompts(&self) -> usize {
            std::fs::read_to_string(self.log())
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|entry| entry["received"] == "session/prompt")
                .count()
        }

        fn start(
            &self,
            host: &HarnessHost,
            task: &str,
            engine: EngineChoice,
            identity: &RequestIdentity,
        ) -> Result<Value, String> {
            let here = Placement::Folder;
            start_in(&self.folder, host, task, engine, here, false, identity)
        }

        /// The same, asked to work apart from the folder.
        fn start_apart(
            &self,
            host: &HarnessHost,
            task: &str,
            identity: &RequestIdentity,
        ) -> Result<Value, String> {
            let apart = Placement::Worktree;
            start_in(
                &self.folder,
                host,
                task,
                self.text(),
                apart,
                false,
                identity,
            )
        }

        fn git(&self, args: &[&str]) {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.folder)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
        }

        fn commit(&self) {
            std::fs::write(self.folder.join("a.txt"), "committed").unwrap();
            self.git(&["init", "-q", "-b", "main"]);
            self.git(&["add", "."]);
            self.git(&["commit", "-q", "-m", "init"]);
        }

        fn text(&self) -> EngineChoice {
            engines::scripted("text", &self.log())
        }
    }

    fn start_in(
        folder: &Path,
        host: &HarnessHost,
        task: &str,
        engine: EngineChoice,
        placement: Placement,
        ephemeral: bool,
        identity: &RequestIdentity,
    ) -> Result<Value, String> {
        let turn = Turn {
            consigne: "Hello".into(),
            ..Turn::mail()
        };
        let started = host.start_keyed(
            task.into(),
            folder,
            engine,
            AccountId::default(),
            None,
            placement,
            PermissionMode::Auto,
            turn,
            None,
            false,
            None,
            None,
            &[],
            ephemeral,
            (&[], false),
            None,
            false,
            false,
            Some(identity),
        )?;
        match started {
            Started::Admitted(answer) => Ok(answer),
            _ => panic!("a keyed start answers what it admitted"),
        }
    }

    fn identity(key: &str, request: &str) -> RequestIdentity {
        RequestIdentity {
            key_digest: key.into(),
            request_digest: request.into(),
            expected_turn: None,
            decision: None,
        }
    }

    fn state(host: &HarnessHost, key: &str) -> (StartState, bool) {
        let view = host.start_admission(key).unwrap();
        assert!(view.admitted, "{key} is not admitted");
        (view.state.unwrap(), view.turn_started.unwrap())
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "waited in vain: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn idle(host: &HarnessHost, task: &str) {
        wait("the end of the turn", || {
            host.sessions().unwrap()[task].view().state == TaskState::Idle
        });
    }

    /// Ends the sessions and the host, as a client that quits. The hosts of one process
    /// share the sessions of a data folder: the next one starts with none, as a new process
    /// does (`tests/start_admission.rs` kills a real one).
    fn stop(host: HarnessHost, tasks: &[&str]) {
        for task in tasks {
            host.close(task).unwrap();
            wait("the end of the session", || {
                let mut sessions = host.sessions().unwrap();
                sessions.get_mut(*task).unwrap().join_if_finished().unwrap()
            });
            host.sessions().unwrap().remove(*task);
        }
    }

    fn events(host: &HarnessHost, task: &str) -> Vec<Event> {
        let journal = host.ready_ref().unwrap().harness.journal();
        journal.task_events(task).unwrap()
    }

    fn count(host: &HarnessHost, task: &str, kind: &str) -> usize {
        let events = events(host, task);
        events.iter().filter(|event| event.kind == kind).count()
    }

    fn check_start_marks(host: &HarnessHost, task: &str, ran: bool) {
        let events = events(host, task);
        let seq = |kind: &str| events.iter().find(|e| e.kind == kind).unwrap().seq;
        let marks: Vec<_> = events
            .iter()
            .filter(|e| {
                matches!(
                    e.kind.as_str(),
                    "session.start_admitted" | "session.start_no_turn"
                )
            })
            .collect();
        assert_eq!(marks.len(), if ran { 1 } else { 2 });
        assert!(marks
            .iter()
            .all(|e| e.turn.is_none() && e.payload == json!({})));
        assert_eq!(marks[0].kind, "session.start_admitted");
        assert!(marks[0].seq > seq("task.created"));
        assert!(marks[0].seq > seq("session.engine_ready"));
        if !ran {
            assert_eq!(marks[1].kind, "session.start_no_turn");
        }
        assert!(marks.last().unwrap().seq < seq("turn.started"));
    }

    #[test]
    fn a_repeated_key_gets_the_first_answer_and_no_second_turn_even_after_a_restart() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-keyed-1";
        let once = identity("slot", "request");
        let absent = host.start_admission("slot").unwrap();
        assert!(!absent.admitted && absent.task_id.is_none() && absent.state.is_none());
        assert!(absent.known_since_ms > 0);

        let first = setup.start(&host, task, setup.text(), &once).unwrap();
        assert_eq!(
            (&first["taskId"], &first["state"]),
            (&json!(task), &json!("starting"))
        );
        // While it starts or runs, then once its turn is over.
        assert_eq!(
            setup.start(&host, task, setup.text(), &once).unwrap(),
            first
        );
        idle(&host, task);
        assert_eq!(
            setup.start(&host, task, setup.text(), &once).unwrap(),
            first
        );
        assert_eq!(state(&host, "slot"), (StartState::Started, true));
        check_start_marks(&host, task, true);
        let other = setup
            .start(&host, task, setup.text(), &identity("slot", "another"))
            .unwrap_err();
        assert!(
            other.contains("already used for another request"),
            "{other}"
        );

        stop(host, &[task]);
        // The project gone since changes nothing to what was admitted.
        std::fs::remove_dir_all(&setup.folder).unwrap();
        let host = HarnessHost::open(setup.data.clone());
        assert_eq!(host.admitted_start(&once).unwrap(), Some(first));
        assert_eq!(state(&host, "slot"), (StartState::Started, true));
        assert!(host.sessions().unwrap().is_empty(), "nothing started again");
        assert_eq!(count(&host, task, "task.created"), 1);
        assert_eq!(count(&host, task, "turn.started"), 1);
        assert_eq!(setup.prompts(), 1);
    }

    /// A scheduled task asks for a place of its own in a project where the user works: every
    /// session of the app works in place there. It used to be refused for good.
    #[test]
    fn a_keyed_start_gets_a_copy_of_a_folder_already_worked_in_place() {
        let Some(setup) = Setup::new() else { return };
        setup.commit();
        let host = HarnessHost::open(setup.data.clone());
        let call = |method: &str, params: Value| crate::rpc::dispatch(&host, method, params);
        let kind = || call("harness_folder_kind", json!({ "folder": setup.folder })).unwrap();
        assert_eq!(
            kind(),
            json!({ "kind": "worktree", "branch": "main", "workerWorktree": true })
        );
        let here = "desk-here";
        setup
            .start(&host, here, setup.text(), &identity("here", "request"))
            .unwrap();
        idle(&host, here);
        let in_place = json!({
            "kind": "folder", "branch": null, "reason": "in-place", "worktreeOnRequest": true,
        });
        assert_eq!(kind(), in_place);
        // A linked checkout still shares the repository that a session could write in.
        // It is a worktree, but the coordinator would only get a protected copy.
        let linked = setup.dir.path().join("linked");
        setup.git(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ]);
        let linked_kind = call("harness_folder_kind", json!({ "folder": linked })).unwrap();
        assert_eq!(
            linked_kind,
            json!({ "kind": "worktree", "branch": null, "workerWorktree": false })
        );
        let (_, protected) = host
            .ready_ref()
            .unwrap()
            .harness
            .place_for(&linked, Placement::Worktree, "desk-linked")
            .unwrap();
        assert!(protected.is_some_and(|path| !path.exists()));
        std::fs::write(setup.folder.join("a.txt"), "not committed").unwrap();

        let task = "desk-apart";
        let once = identity("slot", "request");
        let root = orcharness_kernel_platform::canonicalize(setup.dir.path()).unwrap();
        let copy = root.join("folder.worktrees/kernel-desk-apart");
        let first = setup.start_apart(&host, task, &once).unwrap();
        assert_eq!(first["repo"], json!(copy));
        assert_eq!(setup.start_apart(&host, task, &once).unwrap(), first);
        idle(&host, task);
        assert_eq!(setup.start_apart(&host, task, &once).unwrap(), first);
        assert_eq!(state(&host, "slot"), (StartState::Started, true));
        assert_eq!(count(&host, task, "turn.started"), 1);
        let read = |folder: &Path| std::fs::read_to_string(folder.join("a.txt")).unwrap();
        assert_eq!(read(&copy), "committed");
        assert_eq!(read(&setup.folder), "not committed");
        assert_eq!(kind(), in_place, "the folder stays the default place");

        // Its room is given back as that of any worktree, against what the user saw.
        let preview = "harness_worktree_release_preview";
        let seen = call(preview, json!({ "taskId": task })).unwrap();
        assert_eq!(
            (&seen["managed"], &seen["taskClosed"], &seen["path"]),
            (&json!(true), &json!(false), &json!(copy))
        );
        assert_eq!(seen["status"], "retained", "still open: {seen}");
        host.close(task).unwrap();
        wait("the end of the session", || {
            let mut sessions = host.sessions().unwrap();
            sessions.get_mut(task).unwrap().join_if_finished().unwrap()
        });
        let seen = call(preview, json!({ "taskId": task })).unwrap();
        assert_eq!(seen["status"], "ready", "{seen}");
        let release = json!({ "taskId": task, "previewToken": seen["previewToken"] });
        let released = call("harness_worktree_release", release.clone()).unwrap();
        assert_eq!(released["outcome"], "released", "{released}");
        assert!(!root.join("folder.worktrees").exists());
        assert_eq!(call("harness_worktree_release", release).unwrap(), released);
        assert_eq!(
            call("harness_delete", json!({ "taskId": task })),
            Ok(json!(null))
        );
        assert_eq!(state(&host, "slot"), (StartState::Deleted, true));
        stop(host, &[here]);
    }

    /// Nothing is admitted of a start apart from a repository that a session may have made, or
    /// that has no commit: the key stays free, and the folder says why beforehand.
    #[test]
    fn a_start_apart_is_refused_before_its_admission_without_a_repository_of_the_users() {
        for (code, why) in [
            ("no-repository", "appeared once a session had worked there"),
            ("no-commit", "has no commit yet"),
        ] {
            let Some(setup) = Setup::new() else { return };
            if code == "no-commit" {
                setup.git(&["init", "-q"]);
            }
            let host = HarnessHost::open(setup.data.clone());
            let here = "desk-here";
            setup
                .start(&host, here, setup.text(), &identity("here", "request"))
                .unwrap();
            idle(&host, here);
            if code == "no-repository" {
                setup.commit();
            }
            let folder = json!({ "folder": setup.folder });
            let kind = crate::rpc::dispatch(&host, "harness_folder_kind", folder).unwrap();
            assert_eq!(kind["kind"], "folder");
            assert_eq!(kind["worktreeRefused"], code, "{kind}");
            assert_eq!(kind.get("worktreeOnRequest"), None);
            let refused = setup
                .start_apart(&host, "desk-apart", &identity("slot", "request"))
                .unwrap_err();
            assert!(refused.contains(why), "{refused}");
            assert!(!host.start_admission("slot").unwrap().admitted);
            assert!(!setup.dir.path().join("folder.worktrees").exists());
            stop(host, &[here]);
        }
    }

    #[test]
    fn simultaneous_requests_under_one_key_start_one_session() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-keyed-2";
        let gate = std::sync::Barrier::new(6);
        let answers: Vec<_> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..6)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        setup
                            .start(&host, task, setup.text(), &identity("slot", "request"))
                            .unwrap()
                    })
                })
                .collect();
            calls.into_iter().map(|c| c.join().unwrap()).collect()
        });
        assert!(answers.iter().all(|answer| *answer == answers[0]));
        idle(&host, task);
        assert_eq!(count(&host, task, "turn.started"), 1);
        assert_eq!(setup.prompts(), 1);
        stop(host, &[task]);
    }

    /// The machine stops between the admission and its effect, before the task exists or
    /// once it does: nothing was sent, the key says so, and starts nothing later.
    #[test]
    fn a_start_cut_after_its_admission_is_interrupted_and_never_starts_later() {
        let Some(setup) = Setup::new() else { return };
        {
            let host = HarnessHost::open(setup.data.clone());
            for task in ["desk-cut-bare", "desk-cut-made"] {
                let view = TaskView {
                    task_id: task.into(),
                    repo: setup.folder.display().to_string(),
                    engine: "codex",
                    account: None,
                    instance: "codex".into(),
                    isolation: engines::Isolation::Kernel,
                    state: TaskState::Starting,
                    error: None,
                };
                let sessions = host.sessions().unwrap();
                let once = identity(task, "request");
                let admitted = host.admit_start(&sessions, &once, &view, true, false);
                assert!(matches!(admitted, Ok(Admission::New(_))));
            }
            let harness = &host.ready_ref().unwrap().harness;
            let made = harness
                .create_task_in_folder(&setup.folder, "desk-cut-made")
                .unwrap();
            drop(made);
        }
        let host = HarnessHost::open(setup.data.clone());
        for task in ["desk-cut-bare", "desk-cut-made"] {
            assert_eq!(state(&host, task), (StartState::Interrupted, false));
            let refused = setup
                .start(&host, task, setup.text(), &identity(task, "request"))
                .unwrap_err();
            assert!(refused.contains("nothing was sent"), "{refused}");
        }
        // A crash before task.created leaves no event to identify the reservation.
        // Another key, an ordinary start or a preparation must not take its place.
        let task = "desk-cut-bare";
        assert!(setup
            .start(&host, task, setup.text(), &identity("other", "request"))
            .is_err());
        assert!(!host.start_admission("other").unwrap().admitted);
        assert!(host
            .start(
                task.into(),
                &setup.folder,
                setup.text(),
                AccountId::default(),
                None,
                Placement::Folder,
                PermissionMode::Plan,
                Turn {
                    consigne: "Hello".into(),
                    ..Turn::mail()
                },
                false,
            )
            .is_err());
        assert!(prepare_plan(&setup, &host, task).is_err());
        assert_eq!(state(&host, task), (StartState::Interrupted, false));
        assert!(host.sessions().unwrap().is_empty());
        assert_eq!(setup.prompts(), 0);

        // Reopened by the user with another message: that turn is not the start's.
        let turn = Turn {
            consigne: "Go on".into(),
            ..Turn::mail()
        };
        host.resume(
            "desk-cut-made".into(),
            setup.text(),
            None,
            None,
            turn,
            false,
        )
        .unwrap();
        idle(&host, "desk-cut-made");
        assert_eq!(count(&host, "desk-cut-made", "turn.started"), 1);
        assert_eq!(count(&host, "desk-cut-made", "session.start_admitted"), 0);
        assert_eq!(count(&host, "desk-cut-made", "session.start_no_turn"), 0);
        assert_eq!(
            state(&host, "desk-cut-made"),
            (StartState::Interrupted, false)
        );
        stop(host, &["desk-cut-made"]);
    }

    #[test]
    fn a_session_that_cannot_start_says_failed_and_its_key_starts_no_other() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-keyed-3";
        let once = identity("slot", "request");
        // A folder over the limit fails once the session is accepted.
        for n in 0..20_001 {
            std::fs::write(setup.folder.join(format!("{n}")), "").unwrap();
        }
        let first = setup.start(&host, task, setup.text(), &once).unwrap();
        wait("the failure", || {
            state(&host, "slot") == (StartState::Failed, false)
        });
        assert_eq!(
            setup.start(&host, task, setup.text(), &once).unwrap(),
            first
        );
        wait("the journal of the failure", || {
            count(&host, task, "session.start_failed") == 1
        });
        // Why is kept with it, as the window was told.
        let journal = host.ready_ref().unwrap().harness.journal();
        let failed = journal.latest_task_kind(task, "session.start_failed");
        let why = failed.unwrap().unwrap().payload["error"].clone();
        assert!(why.as_str().is_some_and(|why| why.contains("20")), "{why}");
        drop(host);
        let host = HarnessHost::open(setup.data.clone());
        assert_eq!(state(&host, "slot"), (StartState::Failed, false));
        assert_eq!(setup.prompts(), 0);
    }

    #[test]
    fn a_start_refused_before_its_admission_leaves_the_key_free() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let once = identity("slot", "request");
        let gone = setup.dir.path().join("gone");
        let start = |folder: &Path, ephemeral| {
            start_in(
                folder,
                &host,
                "desk-keyed-4",
                setup.text(),
                Placement::Folder,
                ephemeral,
                &once,
            )
        };
        assert!(start(&gone, false).is_err());
        assert!(start(&setup.folder, true)
            .unwrap_err()
            .contains("no idempotency key"));
        // A task the journal knows is no new one: what it did would pass for this start's.
        let journal = host.ready_ref().unwrap().harness.journal();
        journal
            .append("desk-known", None, "task.created", json!({}))
            .unwrap();
        assert!(setup
            .start(&host, "desk-known", setup.text(), &once)
            .unwrap_err()
            .contains("already exists"));
        assert!(!host.start_admission("slot").unwrap().admitted);
        start(&setup.folder, false).unwrap();
        idle(&host, "desk-keyed-4");
        stop(host, &["desk-keyed-4"]);
    }

    #[test]
    fn a_deleted_session_keeps_its_key_used() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-keyed-5";
        let once = identity("slot", "request");
        setup.start(&host, task, setup.text(), &once).unwrap();
        idle(&host, task);
        host.delete(task).unwrap();
        assert_eq!(state(&host, "slot"), (StartState::Deleted, true));
        let refused = setup.start(&host, task, setup.text(), &once).unwrap_err();
        assert!(refused.contains("was deleted since"), "{refused}");
        assert!(events(&host, task).is_empty());
        assert_eq!(setup.prompts(), 1);
    }

    /// A session prepared ahead is claimed by a keyed start as by any other, once.
    #[test]
    fn a_keyed_start_claims_the_session_prepared_for_it() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-keyed-6";
        let once = identity("slot", "request");
        let prepare = |mode| {
            host.prepare(
                task.into(),
                &setup.folder,
                setup.text(),
                AccountId::default(),
                None,
                Placement::Folder,
                mode,
                false,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        prepare(PermissionMode::Auto);
        idle(&host, task);
        assert!(!host.start_admission("slot").unwrap().admitted);
        let first = setup.start(&host, task, setup.text(), &once).unwrap();
        assert_eq!(first["state"], "running");
        assert_eq!(
            setup.start(&host, task, setup.text(), &once).unwrap(),
            first
        );
        wait("the turn", || {
            state(&host, "slot") == (StartState::Started, true)
        });
        idle(&host, task);
        assert_eq!(count(&host, task, "task.created"), 1);
        assert_eq!(setup.prompts(), 1);
        stop(host, &[task]);
    }

    /// One prepared for something else is replaced: the key is admitted for the session
    /// that runs, not lost with the prepared one.
    #[test]
    fn a_keyed_start_replaces_a_session_prepared_differently() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-keyed-7";
        let once = identity("slot", "request");
        let other = setup.dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        host.prepare(
            task.into(),
            &other,
            setup.text(),
            AccountId::default(),
            None,
            Placement::Folder,
            PermissionMode::Auto,
            false,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        idle(&host, task);
        let first = setup.start(&host, task, setup.text(), &once).unwrap();
        idle(&host, task);
        assert_eq!(state(&host, "slot"), (StartState::Started, true));
        assert_eq!(
            setup.start(&host, task, setup.text(), &once).unwrap(),
            first
        );
        assert_eq!(setup.prompts(), 1);
        stop(host, &[task]);
    }

    fn prepare_plan(setup: &Setup, host: &HarnessHost, task: &str) -> Result<TaskView, String> {
        host.prepare(
            task.into(),
            &setup.folder,
            setup.text(),
            AccountId::default(),
            None,
            Placement::Folder,
            PermissionMode::Plan,
            false,
            None,
            None,
            None,
            None,
        )
    }

    fn start_pause(setup: &Setup, host: &HarnessHost, task: &str, once: &RequestIdentity) -> Value {
        let started = host
            .start_keyed(
                task.into(),
                &setup.folder,
                setup.text(),
                AccountId::default(),
                None,
                Placement::Folder,
                PermissionMode::Plan,
                Turn {
                    consigne: "/goal pause".into(),
                    ..Turn::mail()
                },
                None,
                false,
                None,
                None,
                &[],
                false,
                (&[], false),
                None,
                false,
                false,
                Some(once),
            )
            .unwrap();
        let Started::Admitted(first) = started else {
            panic!("the start was not admitted");
        };
        first
    }

    fn no_turn_then_manual_message(prepared: bool) {
        use orcharness_kernel_core::flags::{write_file, Flag};

        let Some(setup) = Setup::new() else { return };
        write_file(&setup.data, Flag::RuntimeGoal, Some(true)).unwrap();
        let host = HarnessHost::open(setup.data.clone());
        let task = "desk-start-no-turn";
        let once = identity("slot", "pause");
        if prepared {
            prepare_plan(&setup, &host, task).unwrap();
            idle(&host, task);
        }
        let first = start_pause(&setup, &host, task, &once);
        assert_eq!(
            first["state"],
            if prepared { "running" } else { "starting" }
        );
        idle(&host, task);
        assert_eq!(state(&host, "slot"), (StartState::Failed, false));
        assert_eq!(setup.prompts(), 0);
        host.send(
            task,
            Turn {
                consigne: "Hello".into(),
                ..Turn::mail()
            },
        )
        .unwrap();
        idle(&host, task);
        assert_eq!(count(&host, task, "turn.started"), 1);
        assert_eq!(count(&host, task, "task.reopened"), 0);
        check_start_marks(&host, task, false);
        assert_eq!(setup.prompts(), 1);
        assert_eq!(state(&host, "slot"), (StartState::Failed, false));
        stop(host, &[task]);

        let host = HarnessHost::open(setup.data.clone());
        assert_eq!(state(&host, "slot"), (StartState::Failed, false));
        assert_eq!(host.admitted_start(&once).unwrap(), Some(first));
        host.delete(task).unwrap();
        assert_eq!(state(&host, "slot"), (StartState::Deleted, false));
        assert_eq!(setup.prompts(), 1);
    }

    #[test]
    fn no_turn_start_excludes_the_next_manual_message() {
        no_turn_then_manual_message(false);
    }

    #[test]
    fn no_turn_prepared_start_excludes_the_next_manual_message() {
        no_turn_then_manual_message(true);
    }

    #[test]
    fn no_turn_checkpoint_failure_excludes_the_next_physical_turn() {
        let Some(setup) = Setup::new() else { return };
        let host = HarnessHost::open(setup.data.clone());
        host.ready_ref().unwrap();
        let task = "desk-start-checkpoint";
        // The physical turn number is already one when its checkpoint is recorded.
        let sqlite = rusqlite::Connection::open(setup.data.join("journal.sqlite3")).unwrap();
        sqlite
            .execute_batch(
                "CREATE TRIGGER reject_checkpoint BEFORE INSERT ON events
                 WHEN NEW.kind = 'checkpoint.before_turn' AND NEW.turn = 1
                 BEGIN SELECT RAISE(FAIL, 'refused first checkpoint'); END",
            )
            .unwrap();
        setup
            .start(&host, task, setup.text(), &identity("slot", "request"))
            .unwrap();
        idle(&host, task);
        assert_eq!(setup.prompts(), 0);
        assert_eq!(state(&host, "slot"), (StartState::Failed, false));
        host.send(
            task,
            Turn {
                consigne: "Hello".into(),
                ..Turn::mail()
            },
        )
        .unwrap();
        idle(&host, task);
        let turns: Vec<_> = events(&host, task)
            .into_iter()
            .filter(|e| e.kind == "turn.started")
            .map(|e| e.turn)
            .collect();
        assert_eq!(turns, [Some(2)]);
        check_start_marks(&host, task, false);
        assert_eq!(state(&host, "slot"), (StartState::Failed, false));
        assert_eq!(setup.prompts(), 1);
        stop(host, &[task]);
    }

    #[test]
    fn no_turn_journal_failure_closes_the_session_before_any_message_can_run() {
        use orcharness_kernel_core::flags::{write_file, Flag};

        for marker in ["session.start_admitted", "session.start_no_turn"] {
            let Some(setup) = Setup::new() else { return };
            write_file(&setup.data, Flag::RuntimeGoal, Some(true)).unwrap();
            let host = HarnessHost::open(setup.data.clone());
            host.ready_ref().unwrap();
            let task = "desk-start-unsealed";
            let once = identity("slot", "request");
            let sqlite = rusqlite::Connection::open(setup.data.join("journal.sqlite3")).unwrap();
            sqlite
                .execute_batch(&format!(
                    "CREATE TRIGGER reject_marker BEFORE INSERT ON events
                     WHEN NEW.kind = '{marker}' BEGIN SELECT RAISE(FAIL, 'refused start marker'); END"
                ))
                .unwrap();
            if marker == "session.start_admitted" {
                setup.start(&host, task, setup.text(), &once).unwrap();
            } else {
                prepare_plan(&setup, &host, task).unwrap();
                idle(&host, task);
                start_pause(&setup, &host, task, &once);
            }
            wait("the failure to write the start marker", || {
                host.sessions().unwrap()[task].view().state == TaskState::Closed
            });
            let error = host.sessions().unwrap()[task].view().error.unwrap();
            assert!(error.contains("refused start marker"), "{error}");
            assert!(host
                .send(
                    task,
                    Turn {
                        consigne: "Hello".into(),
                        ..Turn::mail()
                    },
                )
                .is_err());
            assert_eq!(count(&host, task, marker), 0);
            assert_eq!(count(&host, task, "turn.started"), 0);
            assert_eq!(setup.prompts(), 0);
            assert_eq!(state(&host, "slot"), (StartState::Interrupted, false));
            stop(host, &[task]);
        }
    }

    /// The very first turn is a goal turn, on either a new or prepared session. A lost
    /// reply and a restart never submit the objective again.
    #[test]
    fn a_bounded_start_claims_its_first_turn_once() {
        use orcharness_kernel_core::flags::{write_file, Flag};
        use orcharness_kernel_core::harness::GoalStatus;
        for prepared in [false, true] {
            let Some(setup) = Setup::new() else { return };
            write_file(&setup.data, Flag::RuntimeGoal, Some(true)).unwrap();
            let host = HarnessHost::open(setup.data.clone());
            let task = "desk-start-goal";
            let request = json!({
                "taskId": task, "repo": setup.folder, "engine": "scripted", "placement": "folder",
                "permissionMode": "auto", "consigne": "", "attachments": [],
                "idempotencyKey": "one-goal",
                "goal": {"objective": "pause", "checks": ["true"],
                    "limits": {"continuations": 1, "seconds": 900, "tokens": 3000}}
            });
            let once = crate::rpc::request_identity("harness_start", &request)
                .unwrap()
                .unwrap();
            let goal = crate::sessions::goal_spec(
                serde_json::from_value(request["goal"].clone()).unwrap(),
            );
            if prepared {
                host.prepare(
                    task.into(),
                    &setup.folder,
                    setup.text(),
                    AccountId::default(),
                    None,
                    Placement::Folder,
                    PermissionMode::Auto,
                    false,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                idle(&host, task);
                assert_eq!(setup.prompts(), 0);
            }
            let started = host
                .start_keyed(
                    task.into(),
                    &setup.folder,
                    setup.text(),
                    AccountId::default(),
                    None,
                    Placement::Folder,
                    PermissionMode::Auto,
                    Turn {
                        consigne: format!("/goal {}", goal.objective),
                        ..Turn::mail()
                    },
                    Some(goal),
                    false,
                    None,
                    None,
                    &[],
                    false,
                    (&[], false),
                    None,
                    false,
                    false,
                    Some(&once),
                )
                .unwrap();
            let Started::Admitted(first) = started else {
                panic!("a goal start needs its admission");
            };
            let retry = |host: &HarnessHost| {
                crate::rpc::dispatch(host, "harness_start", request.clone()).unwrap()
            };
            assert_eq!(retry(&host), first);
            wait("the single work turn and its wrap-up", || {
                host.goal_get(task)
                    .unwrap()
                    .is_some_and(|goal| goal.status == GoalStatus::BudgetLimited)
            });
            idle(&host, task);
            let goal = host.goal_get(task).unwrap().unwrap();
            assert_eq!(goal.objective, "pause");
            assert_eq!(goal.checks, ["true"]);
            assert_eq!(goal.limits.seconds, 900);
            assert_eq!(goal.limits.tokens, Some(3000));
            assert_eq!(goal.continuations, 1);
            check_start_marks(&host, task, true);
            stop(host, &[task]);

            let host = HarnessHost::open(setup.data.clone());
            assert_eq!(retry(&host), first);
            let mut changed = request.clone();
            changed["goal"]["limits"]["continuations"] = json!(2);
            let error = crate::rpc::dispatch(&host, "harness_start", changed).unwrap_err();
            assert!(
                error.contains("already used for another request"),
                "{error}"
            );
            assert!(host.sessions().unwrap().is_empty());
            assert_eq!(count(&host, task, "goal.created"), 1);
            let journal = events(&host, task);
            let turns: Vec<_> = journal
                .iter()
                .filter(|e| e.kind == "turn.started")
                .collect();
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].payload["goal"]["id"], goal.id);
            assert_eq!(turns[1].payload["goal"]["reason"], "wrap_up");
            assert_eq!(setup.prompts(), 2);
        }
    }

    /// Stop exactly between the proposal and turn.started. The start key cannot
    /// spend anything later, but the operator can still resume the stored objective.
    #[test]
    fn a_bounded_start_cut_after_goal_creation_keeps_its_first_work_turn() {
        use orcharness_kernel_core::flags::{write_file, Flag};
        use orcharness_kernel_core::harness::{GoalStatus, GoalStep};
        let Some(setup) = Setup::new() else { return };
        write_file(&setup.data, Flag::RuntimeGoal, Some(true)).unwrap();
        let task = "desk-cut-goal";
        let start = json!({
            "taskId": task, "repo": setup.folder, "engine": "scripted", "placement": "folder",
            "permissionMode": "auto", "consigne": "", "attachments": [],
            "idempotencyKey": "cut-goal",
            "goal": {"objective": "Check the folder", "limits": {"continuations": 1}}
        });
        let once = crate::rpc::request_identity("harness_start", &start)
            .unwrap()
            .unwrap();
        {
            let host = HarnessHost::open(setup.data.clone());
            let view = TaskView {
                task_id: task.into(),
                repo: setup.folder.display().to_string(),
                engine: "scripted",
                account: None,
                instance: "scripted".into(),
                isolation: engines::Isolation::Kernel,
                state: TaskState::Starting,
                error: None,
            };
            let admitted = host.admit_start(&host.sessions().unwrap(), &once, &view, true, false);
            assert!(matches!(admitted, Ok(Admission::New(_))));
            let h = &host.ready_ref().unwrap().harness;
            let mut session = h.create_task_in_folder(&setup.folder, task).unwrap();
            let spec =
                crate::sessions::goal_spec(serde_json::from_value(start["goal"].clone()).unwrap());
            h.set_goal(task, spec).unwrap();
            assert!(matches!(
                h.goal_next(&mut session).unwrap(),
                GoalStep::Continue(_)
            ));
        }

        let host = HarnessHost::open(setup.data.clone());
        assert_eq!(
            state(&host, &once.key_digest),
            (StartState::Interrupted, false)
        );
        let refused = crate::rpc::dispatch(&host, "harness_start", start).unwrap_err();
        assert!(refused.contains("nothing was sent"), "{refused}");
        let goal = host.goal_get(task).unwrap().unwrap();
        assert_eq!((goal.status, goal.continuations), (GoalStatus::Paused, 0));
        assert_eq!(count(&host, task, "goal.continued"), 1);
        assert_eq!(count(&host, task, "turn.started"), 0);
        assert_eq!(setup.prompts(), 0);
        host.resume(
            task.into(),
            setup.text(),
            None,
            None,
            Turn {
                consigne: "/goal resume".into(),
                ..Turn::mail()
            },
            false,
        )
        .unwrap();
        wait("the resumed work turn and its wrap-up", || {
            host.goal_get(task)
                .unwrap()
                .is_some_and(|g| g.status == GoalStatus::BudgetLimited)
        });
        idle(&host, task);
        let resumed = host.goal_get(task).unwrap().unwrap();
        assert_eq!(resumed.id, goal.id);
        assert_eq!(resumed.continuations, 1);
        assert_eq!(count(&host, task, "goal.created"), 1);
        assert_eq!(count(&host, task, "turn.started"), 2);
        assert_eq!(setup.prompts(), 2);
        assert_eq!(
            state(&host, &once.key_digest),
            (StartState::Interrupted, false)
        );
        stop(host, &[task]);
    }

    #[test]
    fn a_bounded_start_refuses_an_ambiguous_prompt_before_admission() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        use orcharness_kernel_core::flags::{write_file, Flag};
        write_file(&data, Flag::RuntimeGoal, Some(true)).unwrap();
        let host = HarnessHost::open(data);
        let call = |method: &str, params: Value| crate::rpc::dispatch(&host, method, params);
        let mut start = json!({
            "taskId": "desk-bounded", "repo": dir.path(), "engine": "none", "placement": "folder",
            "permissionMode": "auto", "consigne": "Do something else", "attachments": [],
            "idempotencyKey": "one-goal",
            "goal": {"objective": "Check the output", "limits": {"continuations": 1}}
        });
        let error = call("harness_start", start.clone()).unwrap_err();
        assert!(error.contains("empty consigne"), "{error}");
        start["consigne"] = json!("");
        start["goal"]["limits"]["continuations"] = json!(0);
        let error = call("harness_start", start.clone()).unwrap_err();
        assert!(error.contains("positive values"), "{error}");
        start["goal"]["limits"]["continuations"] = json!(1);
        let mut unkeyed = start.clone();
        unkeyed.as_object_mut().unwrap().remove("idempotencyKey");
        let error = call("harness_start", unkeyed).unwrap_err();
        assert!(error.contains("idempotency key"), "{error}");
        start["permissionMode"] = json!("plan");
        let error = call("harness_start", start).unwrap_err();
        assert!(error.contains("Plan mode"), "{error}");
        let key = json!({"idempotencyKey": "one-goal"});
        assert_eq!(
            call("harness_start_admission", key).unwrap()["admitted"],
            false
        );
        assert!(events(&host, "desk-bounded").is_empty());
        assert_eq!(
            call("harness_status", Value::Null).unwrap()["startGoalProtocol"],
            1
        );
    }

    /// The wire: the key is checked, the reading takes nothing else, and the host announces
    /// the pair. A start without a key answers as it always did.
    #[test]
    fn the_calls_are_checked_and_announced() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let call = |method: &str, params: Value| crate::rpc::dispatch(&host, method, params);
        let read = |key: Value| call("harness_start_admission", json!({ "idempotencyKey": key }));
        let absent = read(json!("night/20261225T0230")).unwrap();
        assert_eq!(absent["admitted"], false);
        assert!(absent["knownSinceMs"].as_i64().unwrap() > 0);
        assert_eq!(absent.as_object().unwrap().len(), 2, "{absent}");
        for bad in [json!(""), json!("k".repeat(257)), json!(null), json!(7)] {
            assert!(read(bad).is_err());
        }
        assert!(call("harness_start_admission", json!({})).is_err());
        let start = json!({
            "taskId": "desk-wire-1", "repo": dir.path(), "engine": "none", "placement": "folder",
            "permissionMode": "auto", "consigne": "Hello", "attachments": [],
            "idempotencyKey": "k".repeat(257),
        });
        assert!(call("harness_start", start)
            .unwrap_err()
            .contains("invalid idempotency key"));
        let status = call("harness_status", json!(null)).unwrap();
        assert_eq!(status["startAdmissionProtocol"], 1);
        assert!(status["startGoalProtocol"].is_null());
        assert_eq!(status["idempotencyProtocol"], 1);
        assert_eq!(status["rpcProtocol"], orcharness_rpc::PROTOCOL_VERSION);
    }
}
