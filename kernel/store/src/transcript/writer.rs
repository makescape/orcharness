//! Follows the journal as it is written: one append per committed event.
use super::projection::Projector;
use super::store::{line, path, write};
use super::TranscriptError;
use crate::journal::{Event, Journal};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Appends entries as events are committed. A task seen for the first time is
/// reprojected from the journal, so a restart or a failed write heals at the
/// next event instead of leaving a hole.
pub struct Transcripts {
    dir: PathBuf,
    open: Mutex<HashMap<String, (Projector, File)>>,
    last_error: Mutex<Option<String>>,
}

impl Transcripts {
    /// Creates a transcript writer, opening task files as their events arrive.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            open: Mutex::new(HashMap::new()),
            last_error: Mutex::new(None),
        }
    }

    /// Forgets a deleted task: its open file, then the file itself.
    pub fn remove(&self, task_id: &str) -> Result<(), TranscriptError> {
        self.open
            .lock()
            .map_err(|_| TranscriptError::Lock)?
            .remove(task_id);
        match std::fs::remove_file(path(&self.dir, task_id)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Directory containing this writer's task transcript files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Last write failure, kept for the caller to report. The journal is
    /// unaffected and the next event of the task rewrites its file.
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|e| e.clone())
    }

    /// Never fails the caller: the journal is already committed. A failure is
    /// kept in [`Self::last_error`] and `journal check` reports the gap.
    pub fn append(&self, journal: &Journal, event: &Event) {
        if journal.is_ephemeral(&event.task_id) {
            return;
        }
        if let Err(error) = self.try_append(journal, event) {
            if let Ok(mut open) = self.open.lock() {
                open.remove(&event.task_id);
            }
            if let Ok(mut last) = self.last_error.lock() {
                *last = Some(format!("{}: {error}", event.task_id));
            }
        }
    }

    fn try_append(&self, journal: &Journal, event: &Event) -> Result<(), TranscriptError> {
        let mut open = self.open.lock().map_err(|_| TranscriptError::Lock)?;
        if crate::turn_edits::change(event).is_some() {
            open.remove(&event.task_id);
        }
        if let Some((projector, file)) = open.get_mut(&event.task_id) {
            let mut bytes = Vec::new();
            for entry in projector.project(event) {
                bytes.extend(line(&entry)?);
            }
            // One write per event, on an O_APPEND file: no interleaving.
            if !bytes.is_empty() {
                file.write_all(&bytes)?;
            }
        } else {
            let mut projector = Projector::new();
            let mut events = journal.task_events(&event.task_id)?;
            events.retain(|e| e.seq <= event.seq);
            let edits = crate::turn_edits::TurnEdits::read(&events);
            let entries: Vec<_> = events
                .iter()
                .filter(|e| edits.keeps(e))
                .flat_map(|e| projector.project(e))
                .collect();
            let target = write(&self.dir, &event.task_id, &entries)?;
            let file = std::fs::OpenOptions::new().append(true).open(target)?;
            open.insert(event.task_id.clone(), (projector, file));
        }
        if event.kind == "task.closed" {
            open.remove(&event.task_id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{path, verify, Sync, DIR};
    use super::*;
    use serde_json::json;

    fn journal(dir: &Path) -> Journal {
        Journal::open(dir.join("journal.sqlite3")).unwrap()
    }

    #[test]
    fn the_writer_follows_the_journal_and_verify_agrees() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let transcripts = Transcripts::new(dir.path().join(DIR));
        let task = "t1";
        let add = |turn, kind: &str, payload| {
            let event = journal.append(task, turn, kind, payload).unwrap();
            transcripts.append(&journal, &event);
        };
        add(None, "task.created", json!({}));
        add(Some(1), "turn.started", json!({ "consigne": "a" }));
        add(Some(1), "engine.message", json!({ "text": "b" }));
        assert_eq!(transcripts.last_error(), None);
        let events = journal.task_events(task).unwrap();
        assert_eq!(
            verify(transcripts.dir(), task, &events).unwrap(),
            Sync::InSync
        );
        let file = path(transcripts.dir(), task).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(transcripts.dir()), 0o700);
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2);
    }

    #[test]
    fn a_reopened_task_goes_on_in_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let task = "t1";
        let add = |transcripts: &Transcripts, turn, kind: &str, payload| {
            let event = journal.append(task, turn, kind, payload).unwrap();
            transcripts.append(&journal, &event);
        };
        let first = Transcripts::new(dir.path().join(DIR));
        add(&first, Some(1), "turn.started", json!({ "consigne": "a" }));
        add(&first, None, "task.closed", json!({}));
        // Another launch of the app: a new writer, then the task reopens.
        let second = Transcripts::new(dir.path().join(DIR));
        add(&second, None, "task.reopened", json!({ "turns": 1 }));
        add(&second, Some(2), "turn.started", json!({ "consigne": "b" }));
        assert_eq!(second.last_error(), None);
        let events = journal.task_events(task).unwrap();
        assert_eq!(verify(second.dir(), task, &events).unwrap(), Sync::InSync);
        let file = path(second.dir(), task).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(text.contains("task.reopened"));
    }

    #[test]
    fn a_lost_or_torn_file_is_detected_then_healed_by_the_next_event() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let transcripts = Transcripts::new(dir.path().join(DIR));
        let task = "t1";
        let add = |transcripts: &Transcripts, kind: &str, payload| {
            let event = journal.append(task, Some(1), kind, payload).unwrap();
            transcripts.append(&journal, &event);
        };
        add(&transcripts, "turn.started", json!({ "consigne": "a" }));
        add(&transcripts, "engine.message", json!({ "text": "b" }));
        let file = path(transcripts.dir(), task).unwrap();

        // Torn last line (crash in the middle of a write).
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, &text[..text.len() - 5]).unwrap();
        let events = journal.task_events(task).unwrap();
        assert_eq!(
            verify(transcripts.dir(), task, &events).unwrap(),
            Sync::Diverged {
                line: 2,
                expected: 2,
                found: 2
            }
        );
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            verify(transcripts.dir(), task, &events).unwrap(),
            Sync::Missing
        );

        // A new process (or a failed write) starts from the journal again.
        let restarted = Transcripts::new(dir.path().join(DIR));
        add(&restarted, "engine.message", json!({ "text": "c" }));
        let events = journal.task_events(task).unwrap();
        assert_eq!(
            verify(restarted.dir(), task, &events).unwrap(),
            Sync::InSync
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 3);
    }

    #[test]
    fn a_write_failure_is_kept_and_does_not_reach_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        // A file where the directory should be: every write fails.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let transcripts = Transcripts::new(&blocked);
        let event = journal
            .append("t1", None, "turn.started", json!({ "consigne": "a" }))
            .unwrap();
        transcripts.append(&journal, &event);
        assert!(transcripts
            .last_error()
            .is_some_and(|e| e.starts_with("t1: ")));
    }
}
