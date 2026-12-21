//! Sessions set up before their first message (`harness_prepare`).
//!
//! A client that knows a session is about to start (its window is open on a folder, an
//! engine is chosen) says so, and the harness does then what the first turn would wait
//! for: the task and its worktree, the engine's process. `harness_start` on the same task
//! id finds it ready and only runs the turn. Nothing is asked of a model before that
//! message: no turn exists, no account is charged, and the permission mode, the sandbox
//! and the journal are those of a task started cold (`docs/agents/prepared-sessions.md`).
//!
//! A prepared task is a real task (its `task.created` is in the journal, it has a
//! worktree), so this module also makes sure one that is never used leaves nothing:
//!
//! - it is hidden from the journal read without a task id, which is how a client lists
//!   the sessions to resume, and from a window's snapshot, until its first message;
//! - `harness_delete` removes it like any task; one left alone closes by itself after
//!   [`UNUSED_AFTER`] and is removed, as is one whose set-up failed, and the oldest ones
//!   beyond [`MAX_PREPARED`];
//! - a marker file per prepared task (`prepared/<task id>` in the data directory) outlives
//!   the process: a harness that opens removes the tasks a killed one left prepared
//!   ([`sweep`]), and only those that never had a turn.
use crate::approver::UiApprover;
use crate::sessions::Hold;
use crate::workers::Sessions;
use orcharness_kernel_core::engine::ModelChoice;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::Harness;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Prepared tasks kept at once: beyond it the oldest is released. A client prepares one
/// per window; this only bounds what a client that never releases can leave running.
pub(crate) const MAX_PREPARED: usize = 3;

/// A prepared session nobody used for this long closes: its engine's process and its
/// worktree are not kept for a window left open overnight.
pub(crate) const UNUSED_AFTER: Duration = Duration::from_secs(15 * 60);

/// Longest wait for a prepared session to stop before it is removed: it cannot be cut
/// while its engine starts (an `initialize` of up to 30 s for Claude Code).
const RELEASE_TIMEOUT: Duration = Duration::from_secs(60);

const DIR: &str = "prepared";

/// What a prepared session was set up for. `harness_start` reuses it only when it asks
/// for exactly this; anything else starts cold, on a task made again.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Print(serde_json::Value);

impl Print {
    pub(crate) fn with_code_mode(mut self, enabled: bool) -> Self {
        if enabled {
            self.0["codeMode"] = serde_json::json!(true);
        }
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        repo: &Path,
        engine: &str,
        instance: &str,
        placement: crate::workspace::Placement,
        workers: bool,
        system: Option<&str>,
        system_digest: Option<&str>,
        runtime: Option<&orcharness_kernel_core::harness::RuntimeOptions>,
    ) -> Self {
        Self(serde_json::json!({
            "repo": repo.to_string_lossy(),
            "engine": engine,
            "instance": instance,
            "placement": placement,
            "workers": workers,
            "system": system,
            "systemDigest": system_digest,
            // Absent and all-default options make the same task.
            "runtime": runtime.cloned().unwrap_or_default(),
        }))
    }
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub print: Print,
    /// The mode the task was created in: another one comes with the first message, as a
    /// change of mode comes with any later message.
    pub mode: PermissionMode,
    /// The model the engine was started on, when the client named one.
    pub model: Option<ModelChoice>,
    at: Instant,
}

impl Entry {
    /// Whether a first message asking for `print` and `model` runs on this session as it
    /// would on a task started cold. A message that names a model sets it for its turn
    /// whatever the engine started on; one that names none must find the engine's own
    /// choice, which a prepared model replaced.
    pub fn serves(&self, print: &Print, model: Option<&ModelChoice>) -> bool {
        self.print == *print && (self.model.is_none() || model.is_some())
    }
}

/// The prepared tasks of this host that no message claimed yet.
pub(crate) struct Book {
    dir: PathBuf,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Book {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join(DIR),
            entries: Mutex::default(),
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Not a session a client lists yet: prepared, and never given a message.
    pub fn hides(&self, task_id: &str) -> bool {
        self.entries().contains_key(task_id)
    }

    pub fn any(&self) -> bool {
        !self.entries().is_empty()
    }

    pub fn get(&self, task_id: &str) -> Option<Entry> {
        self.entries().get(task_id).cloned()
    }

    /// The marker first: a process killed from here on leaves a task the next one removes.
    pub fn add(
        &self,
        task_id: &str,
        print: Print,
        mode: PermissionMode,
        model: Option<ModelChoice>,
    ) -> Result<(), String> {
        let said = |e: std::io::Error| format!("session not prepared: {e}");
        std::fs::create_dir_all(&self.dir).map_err(said)?;
        std::fs::write(self.dir.join(task_id), b"").map_err(said)?;
        self.entries().insert(
            task_id.to_owned(),
            Entry {
                print,
                mode,
                model,
                at: Instant::now(),
            },
        );
        Ok(())
    }

    /// Claimed by its first message, or removed: an ordinary task, or none, from here.
    pub fn forget(&self, task_id: &str) {
        self.entries().remove(task_id);
        match std::fs::remove_file(self.dir.join(task_id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                // `sweep` never removes a task that had a turn, whatever its marker says.
                eprintln!("[orcharness] preparation marker of {task_id} not removed: {e}");
            }
            _ => {}
        }
    }

    /// The oldest prepared tasks beyond [`MAX_PREPARED`], `keep` aside.
    pub fn surplus(&self, keep: &str) -> Vec<String> {
        let entries = self.entries();
        let mut others: Vec<_> = entries
            .iter()
            .filter(|(id, _)| id.as_str() != keep)
            .map(|(id, entry)| (entry.at, id.clone()))
            .collect();
        others.sort();
        let extra = (others.len() + 1).saturating_sub(MAX_PREPARED);
        others.into_iter().take(extra).map(|(_, id)| id).collect()
    }

    /// The tasks an earlier process left prepared, by their markers.
    fn left(&self) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    }
}

/// Whether a task ever had a turn, or a message waiting for one: then it is the user's,
/// never removed for having been prepared.
fn used(harness: &Harness, task_id: &str) -> Result<bool, String> {
    Ok(harness
        .journal()
        .task_events(task_id)
        .map_err(|e| e.to_string())?
        .iter()
        .any(|event| event.turn.is_some() || event.kind.starts_with("turn.")))
}

/// Removes what a killed process left prepared and unused, when a harness opens: no
/// session runs yet, so nothing holds these tasks.
pub(crate) fn sweep(harness: &Harness, data_dir: &Path, book: &Book) {
    for task_id in book.left() {
        let removed = crate::api::task_id(&task_id).and_then(|task_id| {
            if used(harness, &task_id)? {
                return Ok(());
            }
            crate::workspace::remove_session_folder(data_dir, &task_id)?;
            harness.delete_task(&task_id).map_err(|e| e.to_string())
        });
        match removed {
            Ok(()) => book.forget(&task_id),
            // Kept marked, and so tried again at the next opening.
            Err(error) => {
                eprintln!("[orcharness] prepared task {task_id} not removed: {error}")
            }
        }
    }
    sweep_orphan_session_folders(harness, data_dir, ORPHAN_SESSION_FOLDER_AGE);
}

/// How long a folder of `sessions/` that no task owns is left alone: `harness_session_folder`
/// makes it before the task that will own it, which a client may still start.
const ORPHAN_SESSION_FOLDER_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes the folders of `sessions/` that no journaled task owns, that are empty and that
/// have not changed for `older_than`: `harness_session_folder` made them for a session that
/// never started (no marker of a prepared task names them). Empty only: a folder's own time
/// does not change when a file deep in it does, so one with anything in it is the user's
/// draft, kept. When a harness opens, no session runs yet.
fn sweep_orphan_session_folders(harness: &Harness, data_dir: &Path, older_than: Duration) {
    let Ok(entries) = std::fs::read_dir(data_dir.join("sessions")) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(task_id) = entry.file_name().into_string().ok() else {
            continue;
        };
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= older_than);
        let owned = harness
            .journal()
            .task_events(&task_id)
            .map_or(true, |events| !events.is_empty());
        if !old || owned || crate::api::task_id(&task_id).is_err() {
            continue;
        }
        // Empty only, in one step: a folder that is not (a client wrote its first file,
        // even just now) is refused by the system and kept.
        let _ = std::fs::remove_dir(entry.path());
    }
}

/// What removing an unused prepared task takes, shared with the threads that do it
/// without a call of a client: the end of an unused session, the surplus.
#[derive(Clone)]
pub(crate) struct Reaper {
    pub harness: Arc<Harness>,
    pub sessions: Sessions,
    pub held: Arc<Mutex<HashMap<String, Hold>>>,
    pub approver: Arc<UiApprover>,
    pub postman: Arc<crate::mail::Postman>,
    pub data_dir: PathBuf,
    pub book: Arc<Book>,
}

/// Frees the task however the removal ends, as `sessions::Held` does.
struct Holding<'a>(&'a Reaper, &'a str);

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        let mut held = self.0.held.lock().unwrap_or_else(|p| p.into_inner());
        held.remove(self.1);
        drop(held);
        self.0.postman.notify(self.1);
    }
}

impl Reaper {
    /// Removes the prepared task `task_id` whole (session, worktree, journal) unless a
    /// message claimed it meanwhile, in which case it is left alone and `Ok`. Waits for
    /// its thread, which a starting engine may hold for a while.
    pub fn release(&self, task_id: &str) -> Result<(), String> {
        if !self.book.hides(task_id) {
            return Ok(());
        }
        let _holding = {
            let sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let mut held = self.held.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(other) = held.get(task_id) {
                return Err(other.refusal(task_id));
            }
            // Claimed under this same lock (`HarnessHost::start`): a session like any other.
            if sessions.get(task_id).is_some_and(|s| !s.unclaimed()) {
                drop(held);
                drop(sessions);
                self.book.forget(task_id);
                return Ok(());
            }
            if let Some(session) = sessions.get(task_id) {
                session.close();
            }
            held.insert(task_id.to_owned(), Hold::Deletion);
            Holding(self, task_id)
        };
        let deadline = Instant::now() + RELEASE_TIMEOUT;
        loop {
            // A trust card its set-up waits on would keep it from stopping.
            self.approver
                .deny_task(task_id, "the prepared session was released");
            let stopped = {
                let sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
                sessions.get(task_id).is_none_or(|s| s.stopped())
            };
            if stopped {
                break;
            }
            if Instant::now() >= deadline {
                return Err("the prepared session is still starting: try again in a moment".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if used(&self.harness, task_id)? {
            self.book.forget(task_id);
            return Ok(());
        }
        crate::workspace::remove_session_folder(&self.data_dir, task_id)?;
        self.harness
            .delete_task(task_id)
            .map_err(|e| e.to_string())?;
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(task_id);
        self.book.forget(task_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Placement;

    fn print(engine: &str) -> Print {
        Print::new(
            Path::new("/repo"),
            engine,
            engine,
            Placement::Worktree,
            false,
            None,
            None,
            None,
        )
    }

    fn model(name: &str) -> ModelChoice {
        ModelChoice {
            model: Some(name.into()),
            ..Default::default()
        }
    }

    #[test]
    fn code_mode_is_part_of_the_preparation_identity() {
        let normal = print("codex");
        let program = print("codex").with_code_mode(true);
        assert_ne!(normal, program);
        assert_eq!(normal, print("codex").with_code_mode(false));
        let dir = tempfile::tempdir().unwrap();
        let book = Book::open(dir.path());
        book.add(
            "desk-code-mode",
            program.clone(),
            PermissionMode::Plan,
            None,
        )
        .unwrap();
        let entry = book.get("desk-code-mode").unwrap();
        assert!(entry.serves(&program, None));
        assert!(!entry.serves(&normal, None));
    }

    #[test]
    fn a_first_message_is_served_only_by_the_session_it_would_have_made() {
        let book = Book::open(tempfile::tempdir().unwrap().path());
        book.add("desk-a", print("codex"), PermissionMode::Auto, None)
            .unwrap();
        let entry = book.get("desk-a").unwrap();
        assert!(entry.serves(&print("codex"), None));
        assert!(entry.serves(&print("codex"), Some(&model("gpt"))));
        assert!(!entry.serves(&print("claude"), None), "another engine");
        // Options left out and options all off make the same task.
        let explicit = Print::new(
            Path::new("/repo"),
            "codex",
            "codex",
            Placement::Worktree,
            false,
            None,
            None,
            Some(&Default::default()),
        );
        assert!(entry.serves(&explicit, None));

        book.add(
            "desk-b",
            print("codex"),
            PermissionMode::Auto,
            Some(model("a")),
        )
        .unwrap();
        let entry = book.get("desk-b").unwrap();
        assert!(
            entry.serves(&print("codex"), Some(&model("b"))),
            "the turn sets its own"
        );
        assert!(
            !entry.serves(&print("codex"), None),
            "a message without a model expects the engine's own choice"
        );
    }

    #[test]
    fn a_marker_outlives_the_book_and_goes_with_the_entry() {
        let dir = tempfile::tempdir().unwrap();
        let book = Book::open(dir.path());
        assert!(book.left().is_empty());
        book.add("desk-kept", print("codex"), PermissionMode::Auto, None)
            .unwrap();
        assert!(book.hides("desk-kept") && !book.hides("desk-other"));
        // What a process killed here leaves for the next one.
        assert_eq!(Book::open(dir.path()).left(), ["desk-kept"]);
        book.forget("desk-kept");
        assert!(!book.hides("desk-kept"));
        assert!(Book::open(dir.path()).left().is_empty());
        book.forget("desk-kept");
    }

    #[test]
    fn the_oldest_beyond_the_limit_are_the_surplus() {
        let book = Book::open(tempfile::tempdir().unwrap().path());
        for id in ["desk-1", "desk-2", "desk-3"] {
            book.add(id, print("codex"), PermissionMode::Auto, None)
                .unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(book.surplus("desk-3").is_empty());
        book.add("desk-4", print("codex"), PermissionMode::Auto, None)
            .unwrap();
        assert_eq!(book.surplus("desk-4"), ["desk-1"]);
    }

    use crate::HarnessHost;
    use serde_json::json;

    fn created(host: &HarnessHost, task: &str, folder: &Path) {
        let journal = host.ready_ref().unwrap().harness.journal();
        let payload = json!({ "repo": folder, "inPlace": true });
        journal.append(task, None, "task.created", payload).unwrap();
    }

    fn events(host: &HarnessHost, task: &str) -> usize {
        let journal = host.ready_ref().unwrap().harness.journal();
        journal.task_events(task).unwrap().len()
    }

    /// A client lists the sessions to resume by reading `task.created` without a task:
    /// a prepared one is not among them until its first message.
    #[test]
    fn a_prepared_task_is_listed_only_to_a_read_that_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        created(&host, "desk-real", dir.path());
        created(&host, "desk-warm", dir.path());
        let book = &host.ready_ref().unwrap().prepared;
        book.add("desk-warm", print("codex"), PermissionMode::Auto, None)
            .unwrap();
        let listed = |kind: Option<&str>| -> Vec<String> {
            let events = host.journal(50, None, None, kind).unwrap();
            events.into_iter().map(|e| e.task_id).collect()
        };
        assert_eq!(listed(Some("task.created")), ["desk-real"]);
        assert_eq!(listed(None), ["desk-real"]);
        // Its own client follows it by its id.
        let named = host.journal(50, None, Some("desk-warm"), None);
        assert_eq!(named.unwrap().len(), 1);
        let named = host.journal(50, None, Some("desk-warm"), Some("task.created"));
        assert_eq!(named.unwrap().len(), 1);
        // Claimed by its first message: a session like any other.
        book.forget("desk-warm");
        assert_eq!(listed(Some("task.created")), ["desk-warm", "desk-real"]);
    }

    /// A harness killed with a task prepared leaves its journal, its folder and its
    /// marker: the next one removes them, and never a task that had a turn.
    #[test]
    fn a_harness_that_opens_removes_what_was_left_prepared_and_never_used() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        {
            let host = HarnessHost::open(data.clone());
            let ready = host.ready_ref().unwrap();
            for task in ["desk-left", "desk-used"] {
                created(&host, task, dir.path());
                ready
                    .prepared
                    .add(task, print("codex"), PermissionMode::Auto, None)
                    .unwrap();
            }
            // A marker that failed to go when the first message came.
            let journal = ready.harness.journal();
            let said = json!({ "consigne": "hello" });
            journal
                .append("desk-used", Some(1), "turn.started", said)
                .unwrap();
            std::fs::create_dir_all(data.join("sessions/desk-left")).unwrap();
        }
        let host = HarnessHost::open(data.clone());
        host.ready_ref().unwrap();
        assert_eq!(events(&host, "desk-left"), 0);
        assert!(!data.join("sessions/desk-left").exists());
        assert_eq!(events(&host, "desk-used"), 2, "the user's session stays");
        let book = &host.ready_ref().unwrap().prepared;
        assert!(book.left().is_empty(), "{:?}", book.left());
        assert!(!book.hides("desk-used"));
        // A file that is not a task id in the folder is nothing to remove.
        std::fs::write(data.join(DIR).join("notes.txt"), "").unwrap();
        sweep(&host.ready_ref().unwrap().harness, &data, book);
        assert_eq!(book.left(), ["notes.txt"]);
    }

    /// `harness_session_folder` makes a folder before its task: one whose task never
    /// came is removed once old enough, never one a task owns nor a recent one.
    #[test]
    fn a_session_folder_no_task_owns_is_removed_once_old() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let host = HarnessHost::open(data.clone());
        let harness = &host.ready_ref().unwrap().harness;
        created(&host, "desk-owned", dir.path());
        for task in ["desk-orphan", "desk-owned"] {
            std::fs::create_dir_all(data.join("sessions").join(task)).unwrap();
        }
        sweep_orphan_session_folders(harness, &data, ORPHAN_SESSION_FOLDER_AGE);
        assert!(data.join("sessions/desk-orphan").exists(), "too recent");
        sweep_orphan_session_folders(harness, &data, Duration::ZERO);
        assert!(!data.join("sessions/desk-orphan").exists());
        assert!(data.join("sessions/desk-owned").exists());
    }

    /// A folder's own time stays old when a file deep in it changes: an orphan folder with
    /// anything in it is a draft in use, never removed, however old it looks.
    #[test]
    fn a_session_folder_with_anything_in_it_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let host = HarnessHost::open(data.clone());
        let harness = &host.ready_ref().unwrap().harness;
        let draft = data.join("sessions/desk-draft");
        std::fs::create_dir_all(draft.join("src")).unwrap();
        std::fs::write(draft.join("src/main.py"), "print(1)").unwrap();
        sweep_orphan_session_folders(harness, &data, Duration::ZERO);
        assert!(draft.join("src/main.py").exists());
    }

    #[test]
    fn releasing_removes_an_unused_prepared_task_and_never_a_used_one() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let ready = host.ready_ref().unwrap();
        let reaper = host.reaper().unwrap();
        for task in ["desk-unused", "desk-claimed"] {
            created(&host, task, dir.path());
            ready
                .prepared
                .add(task, print("codex"), PermissionMode::Auto, None)
                .unwrap();
        }
        let said = json!({ "consigne": "hello" });
        let journal = ready.harness.journal();
        journal
            .append("desk-claimed", Some(1), "turn.started", said)
            .unwrap();

        reaper.release("desk-unused").unwrap();
        assert_eq!(events(&host, "desk-unused"), 0);
        assert!(!ready.prepared.hides("desk-unused"));
        reaper.release("desk-claimed").unwrap();
        assert_eq!(events(&host, "desk-claimed"), 2);
        assert!(!ready.prepared.hides("desk-claimed"), "listed again");
        // Not prepared: never touched, whatever asks.
        created(&host, "desk-plain", dir.path());
        reaper.release("desk-plain").unwrap();
        assert_eq!(events(&host, "desk-plain"), 1);
        // Held by another operation: refused, and still prepared.
        ready
            .prepared
            .add("desk-held", print("codex"), PermissionMode::Auto, None)
            .unwrap();
        let held = host.hold("desk-held", Hold::Apply, |_| Ok(())).unwrap();
        assert_eq!(
            reaper.release("desk-held").unwrap_err(),
            Hold::Apply.refusal("desk-held")
        );
        drop(held);
        reaper.release("desk-held").unwrap();
        assert!(!ready.prepared.any());
    }

    /// The wire: `harness_prepare` checks what `harness_start` checks before anything
    /// exists, a prepared task takes no `harness_send`, and the host announces the method.
    #[test]
    fn the_call_is_checked_like_a_start_and_announced() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let call = |change: fn(&mut serde_json::Value)| {
            let mut params = json!({
                "taskId": "desk-prepare-1",
                "repo": dir.path(),
                "engine": "codex",
                "placement": "folder",
                "permissionMode": "auto",
            });
            change(&mut params);
            crate::rpc::dispatch(&host, "harness_prepare", params).unwrap_err()
        };
        assert!(call(|p| p["taskId"] = json!("x")).contains("invalid task id"));
        assert!(call(|p| p["permissionMode"] = json!("root")).contains("invalid parameters"));
        assert!(call(|p| p["placement"] = json!("elsewhere")).contains("invalid parameters"));
        assert!(call(|p| p["runtime"] = json!({ "nope": true })).contains("invalid parameters"));
        assert!(call(|p| p["model"] = json!("--flag")).contains("invalid"));
        let unknown = call(|p| p["engine"] = json!("none"));
        assert!(!unknown.contains("unknown method"), "{unknown}");
        assert_eq!(events(&host, "desk-prepare-1"), 0);
        assert!(!host.ready_ref().unwrap().prepared.any());

        host.ready_ref()
            .unwrap()
            .prepared
            .add("desk-prepare-2", print("codex"), PermissionMode::Auto, None)
            .unwrap();
        let sent = crate::rpc::dispatch(
            &host,
            "harness_send",
            json!({ "taskId": "desk-prepare-2", "consigne": "suite", "attachments": [] }),
        );
        assert!(sent.unwrap_err().contains("harness_start"));

        let status = crate::rpc::dispatch(&host, "harness_status", json!(null)).unwrap();
        assert_eq!(status["prepareProtocol"], 1);
        assert_eq!(status["rpcProtocol"], orcharness_rpc::PROTOCOL_VERSION);
    }
}
