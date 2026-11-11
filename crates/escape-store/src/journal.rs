//! Append-only SQLite WAL journal. Every event is redacted and committed before
//! it is published to the UI: what the UI shows always exists on disk. No event
//! ever changes; only the user deleting a task removes its events.
use crate::redact;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("SQLite : {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("JSON : {0}")]
    Json(#[from] serde_json::Error),
    #[error("fichier du journal : {0}")]
    Io(#[from] std::io::Error),
    #[error("schéma du journal {0} plus récent que cette version")]
    FutureSchema(i64),
    #[error("verrou du journal empoisonné")]
    Lock,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub seq: i64,
    pub ts_ms: i64,
    pub task_id: String,
    pub turn: Option<u32>,
    pub kind: String,
    pub payload: Value,
}

pub struct Journal(Mutex<Connection>);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn restrict(path: &Path) -> std::io::Result<()> {
    match escape_platform::restrict_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Flattened text of a payload, for full-text search.
fn searchable(kind: &str, payload: &Value) -> String {
    fn walk(value: &Value, out: &mut String) {
        match value {
            Value::String(s) => {
                out.push_str(s);
                out.push(' ');
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
            Value::Object(map) => map.values().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = format!("{kind} ");
    walk(payload, &mut out);
    out
}

impl Journal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, JournalError> {
        let path = path.as_ref();
        // Create the file 0600 before SQLite does, so it is never world-readable.
        escape_platform::private_file(std::fs::OpenOptions::new().create(true).append(true))
            .open(path)?;
        restrict(path)?;
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(JournalError::FutureSchema(version));
        }
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        if version == 0 {
            let tx = connection.transaction()?;
            tx.execute_batch(
                "CREATE TABLE events (
                    seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    ts_ms INTEGER NOT NULL,
                    task_id TEXT NOT NULL,
                    turn INTEGER,
                    kind TEXT NOT NULL,
                    payload TEXT NOT NULL);
                 CREATE INDEX events_by_task ON events(task_id, seq);
                 CREATE VIRTUAL TABLE events_fts USING fts5(body);
                 PRAGMA user_version = 1;",
            )?;
            tx.commit()?;
        }
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            restrict(Path::new(&sidecar))?;
        }
        Ok(Self(Mutex::new(connection)))
    }

    /// Opens an existing journal for reading only: `query_only` makes SQLite
    /// refuse every write on this connection, whatever the caller does.
    pub fn open_query_only(path: impl AsRef<Path>) -> Result<Self, JournalError> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(JournalError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("aucun journal : {}", path.display()),
            )));
        }
        let connection = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(JournalError::FutureSchema(version));
        }
        connection.pragma_update(None, "query_only", true)?;
        Ok(Self(Mutex::new(connection)))
    }

    /// Redacts then commits. The returned event is what may be published.
    pub fn append(
        &self,
        task_id: &str,
        turn: Option<u32>,
        kind: &str,
        mut payload: Value,
    ) -> Result<Event, JournalError> {
        redact::strip_images(&mut payload);
        redact::redact_value(&mut payload);
        let ts_ms = now_ms();
        let mut connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let tx = connection.transaction()?;
        tx.execute(
            "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts_ms, task_id, turn, kind, serde_json::to_string(&payload)?],
        )?;
        let seq = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO events_fts (rowid, body) VALUES (?1, ?2)",
            params![seq, searchable(kind, &payload)],
        )?;
        tx.commit()?;
        Ok(Event {
            seq,
            ts_ms,
            task_id: task_id.into(),
            turn,
            kind: kind.into(),
            payload,
        })
    }

    /// Removes every event of a task, on the user's request. `seq` keeps growing.
    pub fn delete_task(&self, task_id: &str) -> Result<(), JournalError> {
        let mut connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let tx = connection.transaction()?;
        tx.execute(
            "DELETE FROM events_fts WHERE rowid IN (SELECT seq FROM events WHERE task_id = ?1)",
            params![task_id],
        )?;
        tx.execute("DELETE FROM events WHERE task_id = ?1", params![task_id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn events(
        &self,
        task_id: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE task_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = query.query_map(params![task_id, after_seq, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// Every event of one task, by `seq`.
    pub fn task_events(&self, task_id: &str) -> Result<Vec<Event>, JournalError> {
        self.events(task_id, 0, u32::MAX)
    }

    /// Events of every task after `after_seq`, by `seq`: what to follow live.
    pub fn events_after(&self, after_seq: i64, limit: u32) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE seq > ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = query.query_map(params![after_seq, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// Every event of every task recorded at or after `since_ms`, by `seq`.
    pub fn events_since(&self, since_ms: i64) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE ts_ms >= ?1 ORDER BY seq",
        )?;
        let rows = query.query_map(params![since_ms], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// Events of these kinds recorded at or after `since_ms`, by `seq`.
    pub fn kinds_since(&self, since_ms: i64, kinds: &[&str]) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let marks = vec!["?"; kinds.len()].join(", ");
        let mut query = connection.prepare(&format!(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE ts_ms >= ? AND kind IN ({marks}) ORDER BY seq"
        ))?;
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&since_ms];
        values.extend(kinds.iter().map(|kind| kind as &dyn rusqlite::ToSql));
        let rows = query.query_map(values.as_slice(), Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// The `limit` latest events of every task, newest first; with
    /// `before_seq`, only those older than it (paging back).
    pub fn recent(&self, limit: u32, before_seq: Option<i64>) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = query.query_map(params![before_seq.unwrap_or(i64::MAX), limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// The `limit` latest events of one kind, newest first.
    pub fn latest_of_kind(&self, kind: &str, limit: u32) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE kind = ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = query.query_map(params![kind, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// FTS5 query syntax; the query is passed as a bound parameter.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Event>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        let mut statement = connection.prepare(
            "SELECT e.seq, e.ts_ms, e.task_id, e.turn, e.kind, e.payload
             FROM events_fts f JOIN events e ON e.seq = f.rowid
             WHERE events_fts MATCH ?1 ORDER BY e.seq LIMIT ?2",
        )?;
        let rows = statement.query_map(params![query, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    pub fn last_seq(&self) -> Result<Option<i64>, JournalError> {
        let connection = self.0.lock().map_err(|_| JournalError::Lock)?;
        Ok(connection
            .query_row("SELECT MAX(seq) FROM events", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten())
    }

    fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawEvent> {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        ))
    }

    fn decode((seq, ts_ms, task_id, turn, kind, payload): RawEvent) -> Result<Event, JournalError> {
        Ok(Event {
            seq,
            ts_ms,
            task_id,
            turn,
            kind,
            payload: serde_json::from_str(&payload)?,
        })
    }
}

type RawEvent = (i64, i64, String, Option<u32>, String, String);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recent_and_latest_of_kind_read_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        for (task, kind) in [("t1", "a"), ("t2", "b"), ("t1", "a"), ("t3", "c")] {
            journal.append(task, None, kind, json!({})).unwrap();
        }
        let seqs = |events: Vec<Event>| events.iter().map(|e| e.seq).collect::<Vec<_>>();
        assert_eq!(seqs(journal.recent(2, None).unwrap()), vec![4, 3]);
        assert_eq!(seqs(journal.recent(10, Some(3)).unwrap()), vec![2, 1]);
        assert_eq!(seqs(journal.latest_of_kind("a", 5).unwrap()), vec![3, 1]);
        assert!(journal.latest_of_kind("z", 5).unwrap().is_empty());
    }

    #[test]
    fn events_survive_reopen_in_order_and_are_redacted_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        {
            let journal = Journal::open(&path).unwrap();
            journal
                .append(
                    "t1",
                    Some(1),
                    "turn.started",
                    json!({"consigne": "bonjour"}),
                )
                .unwrap();
            let event = journal
                .append(
                    "t1",
                    Some(1),
                    "kernel.output",
                    json!({"text": "token sk-ant-api03-ABCDEFGHIJKLMNOPQRST"}),
                )
                .unwrap();
            assert_eq!(event.payload["text"], format!("token {}", redact::REDACTED));
            journal
                .append("t2", None, "task.created", json!({}))
                .unwrap();
        }
        let journal = Journal::open(&path).unwrap();
        let events = journal.events("t1", 0, 100).unwrap();
        assert_eq!(
            events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["turn.started", "kernel.output"]
        );
        assert_eq!(journal.events("t1", events[0].seq, 100).unwrap().len(), 1);
        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("ABCDEFGHIJKLMNOP"));
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(&path).unwrap().permissions()
            ) & 0o777,
            0o600
        );
        assert_eq!(journal.last_seq().unwrap(), Some(3));
    }

    #[test]
    fn full_text_search_finds_payload_words() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        journal
            .append(
                "t",
                None,
                "kernel.output",
                json!({"text": "moyenne des ventes"}),
            )
            .unwrap();
        journal
            .append("t", None, "kernel.output", json!({"text": "autre chose"}))
            .unwrap();
        let found = journal.search("ventes", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].payload["text"], "moyenne des ventes");
    }

    #[test]
    fn a_query_only_journal_reads_and_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite3");
        assert!(Journal::open_query_only(&path).is_err());
        let writer = Journal::open(&path).unwrap();
        writer.append("t", None, "task.created", json!({})).unwrap();
        let reader = Journal::open_query_only(&path).unwrap();
        assert_eq!(reader.task_events("t").unwrap().len(), 1);
        assert!(matches!(
            reader.append("t", None, "x", json!({})),
            Err(JournalError::Sql(_))
        ));
        // Writes of the harness show up on the open reader.
        writer.append("t", None, "task.closed", json!({})).unwrap();
        assert_eq!(reader.last_seq().unwrap(), Some(2));
    }

    #[test]
    fn deleting_a_task_leaves_the_others_and_nothing_to_find() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        journal
            .append(
                "gone",
                None,
                "turn.started",
                json!({ "consigne": "secret" }),
            )
            .unwrap();
        journal
            .append(
                "kept",
                None,
                "turn.started",
                json!({ "consigne": "visible" }),
            )
            .unwrap();
        journal.delete_task("gone").unwrap();
        assert!(journal.task_events("gone").unwrap().is_empty());
        assert_eq!(journal.task_events("kept").unwrap().len(), 1);
        assert!(journal.search("secret", 10).unwrap().is_empty());
        assert_eq!(journal.search("visible", 10).unwrap().len(), 1);
        journal.delete_task("kept").unwrap();
        let next = journal.append("kept", None, "x", json!({})).unwrap();
        assert_eq!(next.seq, 3, "a deleted seq is never given again");
    }

    #[test]
    fn refuses_a_future_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite3");
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 9)
            .unwrap();
        assert!(matches!(
            Journal::open(&path),
            Err(JournalError::FutureSchema(9))
        ));
    }
}
