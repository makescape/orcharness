//! Append-only SQLite journal. Every event is redacted and committed before
//! publication. Durable sessions use WAL on disk. An ephemeral task has its
//! own in-memory connection and does not participate in machine-wide reads.
use crate::redact;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod native_imports;
mod start_admissions;
pub use native_imports::{AdoptedImport, Adoption};
pub use start_admissions::{FirstRun, StartAdmission, START_KEYS_KEPT_MS, START_KEYS_MAX};

const SCHEMA_VERSION: i64 = 1;
/// After a deletion, in its transaction: the search index is rewritten without the deleted
/// rows, whose old segments `secure_delete` then zeroes (a plain delete only marks them).
const ERASE_INDEX: &str = "INSERT INTO events_fts(events_fts) VALUES('optimize');";
/// After its commit: the write-ahead log, which still holds the pages as they were, is
/// copied back and emptied. A reader of another connection can hold it back until the next
/// deletion or checkpoint.
const ERASE_LOG: &str = "PRAGMA wal_checkpoint(TRUNCATE);";

/// Failure to open, query or update a task's journal.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The SQLite operation failed.
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    /// A journal payload could not be decoded or encoded as JSON.
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The journal file or one of its sidecars could not be opened or secured.
    #[error("journal file: {0}")]
    Io(#[from] std::io::Error),
    /// The stored schema version is newer than this reader supports.
    #[error("journal schema {0} is newer than this version")]
    FutureSchema(i64),
    /// The connection mutex was poisoned by a prior failure.
    #[error("journal lock poisoned")]
    Lock,
    /// The connection has been shut down and must be opened again by the host.
    #[error("the journal is closed: restart orcharness")]
    Closed,
    /// An idempotency key matched a different request.
    #[error("the idempotency key was already used for another request")]
    IdempotencyConflict,
    /// A guarded admission lost a race with another journal writer.
    #[error("the session changed before fresh context was admitted: reload the session")]
    AdmissionChanged,
    /// The target task has no active journal stream.
    #[error("the task is still starting or was deleted")]
    TaskMissing,
    /// The supplied plan intent failed validation.
    #[error("invalid plan intent")]
    InvalidPlanIntent,
    /// One transaction attempted to combine memory-only and durable event streams.
    #[error("a journal batch cannot mix ephemeral and other streams")]
    MixedRetention,
    /// A journal stream already exists for the task.
    #[error("the task already has a journal")]
    TaskExists,
}

/// One ordered record received by the task journal.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    /// Sequence number within the backing journal stream.
    pub seq: i64,
    /// Timestamp in Unix milliseconds.
    pub ts_ms: i64,
    /// Task that owns the event.
    pub task_id: String,
    /// Turn that produced the event, if it belongs to a turn.
    pub turn: Option<u32>,
    /// Event name identifying the payload contract.
    pub kind: String,
    /// Event-specific data represented as JSON.
    pub payload: Value,
}

/// The connection, and whether `events_by_kind_ts` is known to exist: an index made
/// after version 1, which a busy or long journal may not have yet ([`create_kind_index`]).
pub struct Journal(Mutex<Connections>, AtomicBool);

#[cfg(feature = "journal-read-counter")]
thread_local! {
    static FULL_TASK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Default)]
struct Connections {
    durable: Option<Connection>,
    ephemeral: HashMap<String, Connection>,
}

struct OpenConnection<'a> {
    connections: std::sync::MutexGuard<'a, Connections>,
    ephemeral: Option<&'a str>,
}

impl std::ops::Deref for OpenConnection<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self.ephemeral {
            Some(task) => &self.connections.ephemeral[task],
            None => self
                .connections
                .durable
                .as_ref()
                .expect("checked under lock"),
        }
    }
}

impl std::ops::DerefMut for OpenConnection<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        match self.ephemeral {
            Some(task) => self
                .connections
                .ephemeral
                .get_mut(task)
                .expect("checked under lock"),
            None => self
                .connections
                .durable
                .as_mut()
                .expect("checked under lock"),
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn restrict(path: &Path) -> std::io::Result<()> {
    match orcharness_kernel_platform::restrict_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Makes `events_by_kind_ts` if it is missing. Added after version 1 without raising it:
/// an older orcharness still opens the journal, and keeps the index up to date as it
/// writes. Never fatal: another connection writing, or any other failure, leaves it for
/// a later open or the next usage read, and every query works without it, only slower.
fn create_kind_index(connection: &Connection) -> bool {
    // Briefly: the journal opens even while another connection writes a long transaction.
    let waited = connection.busy_timeout(Duration::from_millis(250));
    let made = waited.and_then(|()| {
        connection
            .execute_batch("CREATE INDEX IF NOT EXISTS events_by_kind_ts ON events(kind, ts_ms);")
    });
    let restored = connection.busy_timeout(Duration::from_secs(5));
    match made.and(restored) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("journal: index by kind not created yet ({error})");
            false
        }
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
    fn connection(&self) -> Result<OpenConnection<'_>, JournalError> {
        self.task_connection(None)
    }

    fn task_connection<'a>(
        &'a self,
        task: Option<&'a str>,
    ) -> Result<OpenConnection<'a>, JournalError> {
        let connections = self.0.lock().map_err(|_| JournalError::Lock)?;
        if connections.durable.is_none() {
            return Err(JournalError::Closed);
        }
        let ephemeral = task.filter(|task| connections.ephemeral.contains_key(*task));
        Ok(OpenConnection {
            connections,
            ephemeral,
        })
    }

    /// Reserve a fresh task before its first write. Even its search index is in memory.
    pub fn begin_ephemeral(&self, task: &str) -> Result<(), JournalError> {
        let mut connection = self.connection()?;
        if connection.connections.ephemeral.contains_key(task)
            || connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE task_id = ?1)",
                [task],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(JournalError::TaskExists);
        }
        let mut memory = Connection::open_in_memory()?;
        memory.pragma_update(None, "temp_store", "MEMORY")?;
        Self::initialize(&mut memory)?;
        connection
            .connections
            .ephemeral
            .insert(task.to_owned(), memory);
        Ok(())
    }

    /// Whether the task's journal stream is currently held in memory.
    pub fn is_ephemeral(&self, task: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .ephemeral
            .contains_key(task)
    }

    /// Drop the memory journal once all writers for this task have stopped.
    pub fn end_ephemeral(&self, task: &str) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .ephemeral
            .remove(task);
    }

    /// Releases SQLite and its WAL before a factory reset moves the data directory.
    /// All future access fails explicitly. A failed close keeps the connection usable.
    pub fn close(&self) -> Result<(), JournalError> {
        let mut guard = self.0.lock().map_err(|_| JournalError::Lock)?;
        if let Some(connection) = guard.durable.take() {
            if let Err((connection, error)) = connection.close() {
                guard.durable = Some(connection);
                return Err(error.into());
            }
        }
        guard.ephemeral.clear();
        Ok(())
    }
    /// Opens or creates the private durable SQLite journal and initializes a new schema.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, JournalError> {
        let path = path.as_ref();
        // Create the file 0600 before SQLite does, so it is never world-readable.
        orcharness_kernel_platform::private_file(
            std::fs::OpenOptions::new().create(true).append(true),
        )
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
        // A deleted task's text is zeroed in the pages it leaves, not just unlinked.
        connection.pragma_update(None, "secure_delete", true)?;
        if version == 0 {
            Self::initialize(&mut connection)?;
        }
        let kind_index = create_kind_index(&connection);
        start_admissions::prepare(&mut connection);
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            restrict(Path::new(&sidecar))?;
        }
        Ok(Self(
            Mutex::new(Connections {
                durable: Some(connection),
                ..Connections::default()
            }),
            AtomicBool::new(kind_index),
        ))
    }

    fn initialize(connection: &mut Connection) -> Result<(), JournalError> {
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
        Ok(())
    }

    /// Opens an existing journal for reading only: `query_only` makes SQLite
    /// refuse every write on this connection, whatever the caller does.
    pub fn open_query_only(path: impl AsRef<Path>) -> Result<Self, JournalError> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(JournalError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no journal: {}", path.display()),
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
        // Never written here: its readers do without the index if it is missing.
        Ok(Self(
            Mutex::new(Connections {
                durable: Some(connection),
                ..Connections::default()
            }),
            AtomicBool::new(true),
        ))
    }

    /// Redacts then commits. The returned event is what may be published.
    pub fn append(
        &self,
        task_id: &str,
        turn: Option<u32>,
        kind: &str,
        payload: Value,
    ) -> Result<Event, JournalError> {
        let mut events = self.append_batch([(task_id, turn, kind, payload)])?;
        Ok(events.remove(0))
    }

    /// Atomically admit a keyed user turn once, even across journal connections.
    /// The caller passes digests so the key and original request are not stored.
    pub fn append_idempotent_turn(
        &self,
        task_id: &str,
        key_digest: &str,
        request_digest: &str,
        payload: Value,
    ) -> Result<(Event, bool), JournalError> {
        self.append_idempotent_turn_at(task_id, key_digest, request_digest, payload, None)
    }

    /// Check the validated task snapshot in the admission transaction. A
    /// replay of the same request remains valid after the journal advances.
    pub fn append_idempotent_turn_at(
        &self,
        task_id: &str,
        key_digest: &str,
        request_digest: &str,
        mut payload: Value,
        expected_seq: Option<i64>,
    ) -> Result<(Event, bool), JournalError> {
        let mut connection = self.task_connection(Some(task_id))?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE task_id = ?1 AND kind = 'task.created')",
            params![task_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(JournalError::TaskMissing);
        }
        let existing = tx
            .query_row(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE task_id = ?1 AND kind = 'turn.queued_by_user'
             AND json_extract(payload, '$.idempotencyKeyDigest') = ?2 ORDER BY seq LIMIT 1",
                params![task_id, key_digest],
                Self::row,
            )
            .optional()?;
        if let Some(existing) = existing {
            let event = Self::decode(existing)?;
            if event.payload["requestDigest"].as_str() != Some(request_digest) {
                return Err(JournalError::IdempotencyConflict);
            }
            tx.commit()?;
            return Ok((event, false));
        }
        if let Some(expected) = expected_seq {
            let latest: i64 = tx.query_row(
                "SELECT MAX(seq) FROM events WHERE task_id = ?1",
                params![task_id],
                |row| row.get(0),
            )?;
            if latest != expected {
                return Err(JournalError::AdmissionChanged);
            }
        }
        redact::strip_images(&mut payload);
        redact::redact_value(&mut payload);
        payload["idempotencyKeyDigest"] = key_digest.into();
        payload["requestDigest"] = request_digest.into();
        let kind = "turn.queued_by_user";
        let ts_ms = now_ms();
        tx.execute(
            "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, ?2, NULL, ?3, ?4)",
            params![ts_ms, task_id, kind, serde_json::to_string(&payload)?],
        )?;
        let seq = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO events_fts (rowid, body) VALUES (?1, ?2)",
            params![seq, searchable(kind, &payload)],
        )?;
        tx.commit()?;
        Ok((
            Event {
                seq,
                ts_ms,
                task_id: task_id.into(),
                turn: None,
                kind: kind.into(),
                payload,
            },
            true,
        ))
    }

    /// Atomically reserve the first attempt of a plan node across journal connections.
    /// A pre-existing reservation must be reconciled before any replacement starts.
    pub fn claim_plan_node(
        &self,
        task_id: &str,
        turn: u32,
        claim_digest: &str,
        mut payload: Value,
    ) -> Result<(Event, bool), JournalError> {
        if !payload.is_object()
            || claim_digest.len() != 64
            || !claim_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(JournalError::InvalidPlanIntent);
        }
        let mut connection = self.task_connection(Some(task_id))?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE task_id = ?1 AND kind = 'task.created')",
            params![task_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(JournalError::TaskMissing);
        }
        let existing = tx
            .query_row(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE task_id = ?1 AND kind = 'plan.attempt_intent'
             AND json_extract(payload, '$.claimDigest') = ?2
             ORDER BY seq LIMIT 1",
                params![task_id, claim_digest],
                Self::row,
            )
            .optional()?;
        if let Some(existing) = existing {
            let event = Self::decode(existing)?;
            tx.commit()?;
            return Ok((event, false));
        }
        let kind = "plan.attempt_intent";
        redact::strip_images(&mut payload);
        redact::redact_value(&mut payload);
        payload["claimDigest"] = claim_digest.into();
        let ts_ms = now_ms();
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
        Ok((
            Event {
                seq,
                ts_ms,
                task_id: task_id.into(),
                turn: Some(turn),
                kind: kind.into(),
                payload,
            },
            true,
        ))
    }

    /// Commits related events together, including their search index entries.
    pub fn append_batch<'a>(
        &self,
        records: impl IntoIterator<Item = (&'a str, Option<u32>, &'a str, Value)>,
    ) -> Result<Vec<Event>, JournalError> {
        let mut records = records.into_iter();
        let first = records.next();
        let mut connection = self.task_connection(first.as_ref().map(|record| record.0))?;
        // Most writes have one event. Check batch routing before borrowing the connection
        // for its transaction, so no event can fall back to another store.
        let rest = records
            .map(|record| {
                let stream = connection
                    .connections
                    .ephemeral
                    .contains_key(record.0)
                    .then_some(record.0);
                if stream != connection.ephemeral {
                    return Err(JournalError::MixedRetention);
                }
                Ok(record)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let tx = connection.transaction()?;
        let ts_ms = now_ms();
        let mut events = Vec::new();
        for (task_id, turn, kind, mut payload) in first.into_iter().chain(rest) {
            redact::strip_images(&mut payload);
            redact::redact_value(&mut payload);
            tx.execute(
                "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![ts_ms, task_id, turn, kind, serde_json::to_string(&payload)?],
            )?;
            let seq = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events_fts (rowid, body) VALUES (?1, ?2)",
                params![seq, searchable(kind, &payload)],
            )?;
            events.push(Event {
                seq,
                ts_ms,
                task_id: task_id.into(),
                turn,
                kind: kind.into(),
                payload,
            });
        }
        tx.commit()?;
        Ok(events)
    }

    /// Removes every event of a task, on the user's request. `seq` keeps growing.
    pub fn delete_task(&self, task_id: &str) -> Result<(), JournalError> {
        let mut connection = self.task_connection(Some(task_id))?;
        let tx = connection.transaction()?;
        start_admissions::retire(&tx, task_id)?;
        native_imports::retire(&tx, task_id)?;
        tx.execute(
            "DELETE FROM events_fts WHERE rowid IN (SELECT seq FROM events WHERE task_id = ?1)",
            params![task_id],
        )?;
        tx.execute("DELETE FROM events WHERE task_id = ?1", params![task_id])?;
        tx.execute_batch(ERASE_INDEX)?;
        tx.commit()?;
        connection.execute_batch(ERASE_LOG)?;
        Ok(())
    }

    /// Removes every event of a task as [`Self::delete_task`] does, and records in the
    /// same transaction `usage.retained` (task `""`, no turn) with what `rollup` makes of
    /// the task's events, read in that transaction: an event appended up to the deletion
    /// is in it, none after. `None` from `rollup`: nothing is kept. The usage of the task
    /// outlives it, never counted twice nor lost. `rollup` runs under the journal's lock:
    /// it must not use the journal.
    pub fn delete_task_retaining(
        &self,
        task_id: &str,
        rollup: impl FnOnce(&[Event]) -> Option<Value>,
    ) -> Result<Option<Event>, JournalError> {
        let kind = "usage.retained";
        let mut connection = self.task_connection(Some(task_id))?;
        let ephemeral = connection.ephemeral.is_some();
        // Written from the start: no other connection appends between the read and the delete.
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let events: Vec<Event> = {
            let mut query = tx.prepare(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
                 WHERE task_id = ?1 ORDER BY seq",
            )?;
            let rows = query.query_map(params![task_id], Self::row)?;
            rows.map(|row| Self::decode(row?))
                .collect::<Result<_, _>>()?
        };
        let retained = match (!ephemeral).then(|| rollup(&events)).flatten() {
            Some(mut retained) => {
                redact::strip_images(&mut retained);
                redact::redact_value(&mut retained);
                let ts_ms = now_ms();
                tx.execute(
                    "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, '', NULL, ?2, ?3)",
                    params![ts_ms, kind, serde_json::to_string(&retained)?],
                )?;
                let seq = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO events_fts (rowid, body) VALUES (?1, ?2)",
                    params![seq, searchable(kind, &retained)],
                )?;
                Some(Event {
                    seq,
                    ts_ms,
                    task_id: String::new(),
                    turn: None,
                    kind: kind.into(),
                    payload: retained,
                })
            }
            None => None,
        };
        start_admissions::retire(&tx, task_id)?;
        native_imports::retire(&tx, task_id)?;
        tx.execute(
            "DELETE FROM events_fts WHERE rowid IN (SELECT seq FROM events WHERE task_id = ?1)",
            params![task_id],
        )?;
        tx.execute("DELETE FROM events WHERE task_id = ?1", params![task_id])?;
        tx.execute_batch(ERASE_INDEX)?;
        tx.commit()?;
        connection.execute_batch(ERASE_LOG)?;
        Ok(retained)
    }

    /// Returns up to `limit` events for the task after the exclusive sequence cursor, in journal order.
    pub fn events(
        &self,
        task_id: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<Event>, JournalError> {
        #[cfg(feature = "journal-read-counter")]
        if after_seq == 0 && limit == u32::MAX {
            FULL_TASK_READS.with(|count| count.set(count.get() + 1));
        }
        let connection = self.task_connection(Some(task_id))?;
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

    #[cfg(feature = "journal-read-counter")]
    #[doc(hidden)]
    pub fn full_task_reads_on_thread() -> usize {
        FULL_TASK_READS.with(std::cell::Cell::get)
    }

    /// The active provider conversation, without loading message or tool
    /// bodies. A live engine from a different conversation must stop.
    pub fn fresh_admission(&self, task_id: &str) -> Result<Option<String>, JournalError> {
        let connection = self.task_connection(Some(task_id))?;
        Ok(connection
            .query_row(
                "SELECT json_extract(payload, '$.admissionId') FROM events
                 WHERE task_id = ?1 AND kind = 'turn.queued_by_user'
                 AND json_type(payload, '$.freshContext') = 'true' ORDER BY seq DESC LIMIT 1",
                params![task_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The latest event of one exact kind for a task.
    pub fn latest_task_kind(
        &self,
        task_id: &str,
        kind: &str,
    ) -> Result<Option<Event>, JournalError> {
        let connection = self.task_connection(Some(task_id))?;
        let row = connection
            .query_row(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE task_id = ?1 AND kind = ?2 ORDER BY seq DESC LIMIT 1",
                params![task_id, kind],
                Self::row,
            )
            .optional()?;
        row.map(Self::decode).transpose()
    }

    /// A task's events whose kind matches a SQLite glob, in journal order.
    pub fn task_events_matching(
        &self,
        task_id: &str,
        kind: &str,
    ) -> Result<Vec<Event>, JournalError> {
        let connection = self.task_connection(Some(task_id))?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE task_id = ?1 AND kind GLOB ?2 ORDER BY seq",
        )?;
        let rows = query.query_map(params![task_id, kind], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// Events of every task after `after_seq`, by `seq`: what to follow live.
    pub fn events_after(&self, after_seq: i64, limit: u32) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE seq > ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = query.query_map(params![after_seq, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// Every event of every task recorded at or after `since_ms`, by `seq`.
    pub fn events_since(&self, since_ms: i64) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE ts_ms >= ?1 ORDER BY seq",
        )?;
        let rows = query.query_map(params![since_ms], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// Events of these kinds recorded at or after `since_ms`, by `seq`.
    pub fn kinds_since(&self, since_ms: i64, kinds: &[&str]) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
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

    /// Placement and cleanup must account for running ephemeral tasks too.
    /// Only creation records are needed, never any conversation events.
    pub fn task_creations(&self) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let mut events = Vec::new();
        for db in std::iter::once(&*connection).chain(connection.connections.ephemeral.values()) {
            let mut query = db.prepare(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
                 WHERE kind = 'task.created' ORDER BY seq",
            )?;
            for row in query.query_map([], Self::row)? {
                events.push(Self::decode(row?)?);
            }
        }
        Ok(events)
    }

    /// Events of these kinds recorded in `[since_ms, until_ms)`, by `seq`. One indexed
    /// range per kind (`events_by_kind_ts`): a long journal is not read whole.
    pub fn kinds_between(
        &self,
        since_ms: i64,
        until_ms: i64,
        kinds: &[&str],
    ) -> Result<Vec<Event>, JournalError> {
        // The lock released before decoding.
        let raw = Self::raw_kinds_between(&*self.connection()?, since_ms, until_ms, kinds)?;
        Self::decode_all(raw)
    }

    fn raw_kinds_between(
        connection: &Connection,
        since_ms: i64,
        until_ms: i64,
        kinds: &[&str],
    ) -> Result<Vec<RawEvent>, JournalError> {
        let mut raw = Vec::new();
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE kind = ?1 AND ts_ms >= ?2 AND ts_ms < ?3",
        )?;
        for kind in kinds {
            let rows = query.query_map(params![kind, since_ms, until_ms], Self::row)?;
            for row in rows {
                raw.push(row?);
            }
        }
        raw.sort_by_key(|row| row.0);
        Ok(raw)
    }

    fn usage_connection(&self) -> Result<Connection, JournalError> {
        let path = {
            let connection = self.connection()?;
            if !self.1.load(Ordering::Relaxed) && create_kind_index(&connection) {
                self.1.store(true, Ordering::Relaxed);
            }
            connection
                .path()
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
        };
        let path = path.ok_or_else(|| {
            JournalError::Io(std::io::Error::other(
                "journal without a file: cannot read usage",
            ))
        })?;
        let reader = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        reader.busy_timeout(Duration::from_secs(5))?;
        Ok(reader)
    }

    /// Reads activity since the boundary and streams earlier cumulative reports
    /// for tasks reporting that kind in the period. Both come from one snapshot.
    /// No earlier turn contents or unrelated tasks enter the caller's baseline.
    pub fn activity_read(
        &self,
        since_ms: i64,
        kinds: &[&str],
        cumulative: &[&str],
        mut baseline: impl FnMut(Event),
    ) -> Result<Vec<Event>, JournalError> {
        let mut reader = self.usage_connection()?;
        let tx = reader.transaction()?;
        let period = Self::raw_kinds_between(&tx, since_ms, i64::MAX, kinds)?;
        {
            let mut query = tx.prepare(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
                 WHERE kind = ?1 AND ts_ms < ?2 AND task_id IN (
                     SELECT task_id FROM events WHERE kind = ?1 AND ts_ms >= ?2
                 ) ORDER BY seq",
            )?;
            for kind in cumulative {
                if period.iter().any(|row| row.4 == *kind) {
                    for row in query.query_map(params![kind, since_ms], Self::row)? {
                        baseline(Self::decode(row?)?);
                    }
                }
            }
        }
        tx.commit()?;
        Self::decode_all(period)
    }

    /// What the usage page reads, in one read transaction of its own connection: one
    /// snapshot of the journal, whatever is appended or deleted meanwhile (a task
    /// deleted then is counted either live or retained, never both nor lost). Decoding
    /// happens without the journal's lock, on several threads. `missing` names, from the
    /// events of the period, the tasks whose [`UsageQuery::starts`] outside the period
    /// are read too.
    pub fn usage_read(
        &self,
        query: &UsageQuery<'_>,
        missing: impl FnOnce(&[Event]) -> Vec<String>,
    ) -> Result<UsageRead, JournalError> {
        let mut reader = self.usage_connection()?;
        let tx = reader.transaction()?;
        let (since, until) = (query.since_ms, query.until_ms);
        let period = Self::decode_all(Self::raw_kinds_between(&tx, since, until, query.kinds)?)?;
        let tasks = missing(&period);
        let tasks: Vec<&str> = tasks.iter().map(String::as_str).collect();
        let earlier = Self::raw_task_kinds(&tx, &tasks, query.starts, Some((since, until)))?;
        let earlier = Self::decode_all(earlier)?;
        let retained = Self::raw_kinds_between(&tx, i64::MIN, i64::MAX, &[query.retained])?;
        let retained = Self::decode_all(retained)?;
        tx.commit()?;
        Ok(UsageRead {
            period,
            earlier,
            retained,
        })
    }

    /// Decodes rows read without the lock held; a long read (months of usage, tens of
    /// thousands of payloads) on several threads, in the same order.
    fn decode_all(raw: Vec<RawEvent>) -> Result<Vec<Event>, JournalError> {
        const CHUNK: usize = 4_096;
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        if raw.len() <= CHUNK || threads == 1 {
            return raw.into_iter().map(Self::decode).collect();
        }
        let size = raw.len().div_ceil(threads).max(CHUNK);
        let mut chunks = Vec::new();
        let mut raw = raw.into_iter();
        loop {
            let chunk: Vec<RawEvent> = raw.by_ref().take(size).collect();
            if chunk.is_empty() {
                break;
            }
            chunks.push(chunk);
        }
        let decoded: Vec<Result<Vec<Event>, JournalError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|chunk| scope.spawn(move || chunk.into_iter().map(Self::decode).collect()))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|p| std::panic::resume_unwind(p))
                })
                .collect()
        });
        let mut events = Vec::new();
        for chunk in decoded {
            events.extend(chunk?);
        }
        Ok(events)
    }

    /// Events of these kinds of these tasks, however old, by `seq`: what started the
    /// turns and sub-agents of a few tasks before a period read by [`Self::kinds_between`].
    pub fn task_kinds(
        &self,
        task_ids: &[&str],
        kinds: &[&str],
    ) -> Result<Vec<Event>, JournalError> {
        let task = match task_ids {
            [task] => Some(*task),
            _ => None,
        };
        let raw = Self::raw_task_kinds(&*self.task_connection(task)?, task_ids, kinds, None)?;
        raw.into_iter().map(Self::decode).collect()
    }

    /// With `outside`, only the events recorded out of `[since_ms, until_ms)`.
    fn raw_task_kinds(
        connection: &Connection,
        task_ids: &[&str],
        kinds: &[&str],
        outside: Option<(i64, i64)>,
    ) -> Result<Vec<RawEvent>, JournalError> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let (since_ms, until_ms) = outside.unwrap_or((i64::MAX, i64::MAX));
        let kind_marks = vec!["?"; kinds.len()].join(", ");
        let mut raw = Vec::new();
        // Well under SQLite's limit of bound parameters per statement.
        for tasks in task_ids.chunks(256) {
            let task_marks = vec!["?"; tasks.len()].join(", ");
            let mut query = connection.prepare(&format!(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
                 WHERE task_id IN ({task_marks}) AND kind IN ({kind_marks})
                 AND (ts_ms < ? OR ts_ms >= ?)"
            ))?;
            let mut values: Vec<&dyn rusqlite::ToSql> = tasks
                .iter()
                .chain(kinds)
                .map(|value| value as &dyn rusqlite::ToSql)
                .collect();
            values.push(&since_ms);
            values.push(&until_ms);
            let rows = query.query_map(values.as_slice(), Self::row)?;
            for row in rows {
                raw.push(row?);
            }
        }
        raw.sort_by_key(|row| row.0);
        Ok(raw)
    }

    /// The `limit` latest events of every task, newest first; with
    /// `before_seq`, only those older than it (paging back).
    pub fn recent(&self, limit: u32, before_seq: Option<i64>) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = query.query_map(params![before_seq.unwrap_or(i64::MAX), limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// The `limit` latest events of one kind, newest first.
    pub fn latest_of_kind(&self, kind: &str, limit: u32) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE kind = ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = query.query_map(params![kind, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// The latest event of these kinds, outside any task, whose payload has `value` as `field`.
    pub fn latest_about(
        &self,
        kinds: &[&str],
        field: &str,
        value: &str,
    ) -> Result<Option<Event>, JournalError> {
        let connection = self.connection()?;
        let marks = vec!["?"; kinds.len()].join(", ");
        let mut query = connection.prepare(&format!(
            "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
             WHERE task_id = '' AND kind IN ({marks}) AND json_extract(payload, ?) = ?
             ORDER BY seq DESC LIMIT 1"
        ))?;
        let path = format!("$.{field}");
        let mut values: Vec<&dyn rusqlite::ToSql> = Vec::new();
        values.extend(kinds.iter().map(|kind| kind as &dyn rusqlite::ToSql));
        values.push(&path);
        values.push(&value);
        let row = query.query_row(values.as_slice(), Self::row).optional()?;
        row.map(Self::decode).transpose()
    }

    /// Every event of these kinds, those of the ephemeral tasks running now included.
    pub fn every_of(&self, kinds: &[&str]) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let marks = vec!["?"; kinds.len()].join(", ");
        let mut events = Vec::new();
        for db in std::iter::once(&*connection).chain(connection.connections.ephemeral.values()) {
            let mut query = db.prepare(&format!(
                "SELECT seq, ts_ms, task_id, turn, kind, payload FROM events
                 WHERE kind IN ({marks}) ORDER BY seq"
            ))?;
            for row in query.query_map(rusqlite::params_from_iter(kinds), Self::row)? {
                events.push(Self::decode(row?)?);
            }
        }
        Ok(events)
    }

    /// FTS5 query syntax; the query is passed as a bound parameter.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Event>, JournalError> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT e.seq, e.ts_ms, e.task_id, e.turn, e.kind, e.payload
             FROM events_fts f JOIN events e ON e.seq = f.rowid
             WHERE events_fts MATCH ?1 ORDER BY e.seq LIMIT ?2",
        )?;
        let rows = statement.query_map(params![query, limit], Self::row)?;
        rows.map(|row| Self::decode(row?)).collect()
    }

    /// The tail of one task without decoding its payloads.
    pub fn last_task_seq(&self, task_id: &str) -> Result<Option<i64>, JournalError> {
        let connection = self.task_connection(Some(task_id))?;
        Ok(connection.query_row(
            "SELECT MAX(seq) FROM events WHERE task_id = ?1",
            [task_id],
            |row| row.get(0),
        )?)
    }

    /// Highest sequence in the durable journal, or `None` when it holds no events.
    pub fn last_seq(&self) -> Result<Option<i64>, JournalError> {
        let connection = self.connection()?;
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

/// What [`Journal::usage_read`] reads.
#[derive(Debug, Clone, Copy)]
pub struct UsageQuery<'a> {
    /// Inclusive start of the usage-query time window, in Unix milliseconds.
    pub since_ms: i64,
    /// Exclusive end of the usage-query time window, in Unix milliseconds.
    pub until_ms: i64,
    /// Read in `[since_ms, until_ms)`.
    pub kinds: &'a [&'a str],
    /// Read outside the period, for the tasks `missing` names.
    pub starts: &'a [&'a str],
    /// Read whenever it was recorded.
    pub retained: &'a str,
}

/// One snapshot of the journal, as [`Journal::usage_read`] read it; each part by `seq`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageRead {
    /// [`UsageQuery::kinds`] in the period.
    pub period: Vec<Event>,
    /// [`UsageQuery::starts`] of the tasks `missing` named, outside the period.
    pub earlier: Vec<Event>,
    /// [`UsageQuery::retained`], all time.
    pub retained: Vec<Event>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keyed_turn_admission_is_atomic_across_journal_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let first = std::sync::Arc::new(Journal::open(&path).unwrap());
        let second = std::sync::Arc::new(Journal::open(&path).unwrap());
        first
            .append("task", None, "task.created", json!({}))
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [first.clone(), second.clone()]
            .into_iter()
            .enumerate()
            .map(|(index, journal)| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    journal
                        .append_idempotent_turn(
                            "task",
                            "keyhash",
                            "requesthash",
                            json!({"admissionId": format!("candidate-{index}")}),
                        )
                        .unwrap()
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|(_, created)| *created).count(), 1);
        assert_eq!(results[0].0.seq, results[1].0.seq);
        assert!(matches!(
            first.append_idempotent_turn("task", "keyhash", "different", json!({})),
            Err(JournalError::IdempotencyConflict)
        ));
        assert_eq!(first.task_events("task").unwrap().len(), 2);
    }

    #[test]
    fn fresh_context_admission_checks_the_same_snapshot_but_replays_after_progress() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let first = Journal::open(&path).unwrap();
        let second = Journal::open(&path).unwrap();
        let start = first.append("t", None, "task.created", json!({})).unwrap();
        let ask = |seq| {
            first.append_idempotent_turn_at(
                "t",
                "one",
                "fresh",
                json!({"freshContext":true, "admissionId":"a"}),
                Some(seq),
            )
        };
        let changed = second.append("t", None, "goal.set", json!({})).unwrap();
        assert!(matches!(
            ask(start.seq),
            Err(JournalError::AdmissionChanged)
        ));
        assert!(first.fresh_admission("t").unwrap().is_none());
        let (accepted, created) = ask(changed.seq).unwrap();
        assert!(created);
        second
            .append("t", Some(2), "turn.started", json!({}))
            .unwrap();
        assert_eq!(ask(start.seq).unwrap(), (accepted, false));
        assert_eq!(second.fresh_admission("t").unwrap().as_deref(), Some("a"));
        assert!(matches!(
            first.append_idempotent_turn("t", "one", "ordinary", json!({})),
            Err(JournalError::IdempotencyConflict)
        ));
    }

    #[test]
    fn plan_attempt_claim_is_atomic_across_journal_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let first = std::sync::Arc::new(Journal::open(&path).unwrap());
        let second = std::sync::Arc::new(Journal::open(&path).unwrap());
        assert!(matches!(
            first.claim_plan_node("missing", 1, &"a".repeat(64), json!({})),
            Err(JournalError::TaskMissing)
        ));
        assert!(matches!(
            first.claim_plan_node("task", 1, "bad", Value::Null),
            Err(JournalError::InvalidPlanIntent)
        ));
        first
            .append("task", None, "task.created", json!({}))
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [first.clone(), second]
            .into_iter()
            .map(|journal| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    journal
                        .claim_plan_node(
                            "task",
                            1,
                            &"a".repeat(64),
                            json!({"plan":"p1","node":"a","attempt":1}),
                        )
                        .unwrap()
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|(_, created)| *created).count(), 1);
        assert_eq!(results[0].0.seq, results[1].0.seq);
        assert!(
            first
                .claim_plan_node("task", 1, &"b".repeat(64), json!({}))
                .unwrap()
                .1
        );
        drop(first);
        let reopened = Journal::open(path).unwrap();
        let (original, created) = reopened
            .claim_plan_node("task", 2, &"a".repeat(64), json!({}))
            .unwrap();
        assert!(!created);
        assert_eq!(original.seq, results[0].0.seq);
    }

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
                json!({"text": "average of the sales"}),
            )
            .unwrap();
        journal
            .append(
                "t",
                None,
                "kernel.output",
                json!({"text": "something else"}),
            )
            .unwrap();
        let found = journal.search("sales", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].payload["text"], "average of the sales");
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

    /// Deleting a task leaves none of its text in the files: not in freed pages, not in the
    /// write-ahead log, not in the search index.
    #[test]
    fn a_deleted_task_leaves_no_text_in_the_journal_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let journal = Journal::open(&path).unwrap();
        let filler = "lorem ipsum ".repeat(400);
        for task in ["gone", "retained"] {
            for turn in 0..20 {
                journal
                    .append(
                        task,
                        Some(turn),
                        "turn.started",
                        json!({ "consigne": format!("quokka{task}marker {filler}") }),
                    )
                    .unwrap();
            }
        }
        journal
            .append(
                "kept",
                None,
                "turn.started",
                json!({ "consigne": "wombatkept" }),
            )
            .unwrap();
        // Part of it in the database file itself, the rest in the log.
        journal
            .connection()
            .unwrap()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        journal
            .append("gone", None, "x", json!({ "text": "quokkagonemarker" }))
            .unwrap();
        journal.delete_task("gone").unwrap();
        journal.delete_task_retaining("retained", |_| None).unwrap();
        let mut bytes = Vec::new();
        for suffix in ["", "-wal"] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            bytes.extend(std::fs::read(&file).unwrap_or_default());
        }
        let holds = |word: &str| bytes.windows(word.len()).any(|w| w == word.as_bytes());
        assert!(!holds("quokkagonemarker"), "deleted text left in the files");
        assert!(
            !holds("quokkaretainedmarker"),
            "deleted text left in the files"
        );
        assert!(holds("wombatkept"));
        assert_eq!(journal.search("wombatkept", 10).unwrap().len(), 1);
    }

    /// An event at `ts_ms`, as `append` writes it at another time.
    fn insert_at(journal: &Journal, ts_ms: i64, task: &str, turn: Option<u32>, kind: &str) {
        journal
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, ?2, ?3, ?4, '{}')",
                params![ts_ms, task, turn, kind],
            )
            .unwrap();
    }

    #[test]
    fn kinds_between_reads_from_since_up_to_until_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        for (ts, kind) in [
            (99, "budget.usage"),
            (100, "budget.usage"),
            (150, "turn.started"),
            (150, "kernel.output"),
            (199, "budget.usage"),
            (200, "budget.usage"),
        ] {
            insert_at(&journal, ts, "t", Some(1), kind);
        }
        let read = journal
            .kinds_between(100, 200, &["budget.usage", "turn.started"])
            .unwrap();
        let seen: Vec<_> = read.iter().map(|e| (e.ts_ms, e.kind.as_str())).collect();
        assert_eq!(
            seen,
            [
                (100, "budget.usage"),
                (150, "turn.started"),
                (199, "budget.usage")
            ]
        );
        assert!(read.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        assert!(journal.kinds_between(100, 200, &[]).unwrap().is_empty());
    }

    #[test]
    fn activity_only_streams_pre_period_counters_of_active_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        let cumulative = "engine.codex.usage";
        for (ts, task, kind) in [
            (1, "inactive", cumulative),
            (2, "active", "turn.started"),
            (3, "active", "kernel.output"),
            (4, "active", "budget.usage"),
            (5, "active", cumulative),
            (6, "active", cumulative),
            (10, "active", cumulative),
            (11, "other", "turn.started"),
        ] {
            insert_at(&journal, ts, task, Some(1), kind);
        }
        let mut earlier = Vec::new();
        let period = journal
            .activity_read(
                10,
                &[cumulative, "turn.started", "budget.usage"],
                &[cumulative],
                |event| {
                    earlier.push(event.ts_ms);
                    // A concurrent write cannot change either side of the snapshot.
                    if event.ts_ms == 5 {
                        insert_at(&journal, 7, "active", Some(1), cumulative);
                        insert_at(&journal, 12, "active", Some(1), cumulative);
                    }
                },
            )
            .unwrap();
        assert_eq!(earlier, [5, 6]);
        assert_eq!(period.iter().map(|e| e.ts_ms).collect::<Vec<_>>(), [10, 11]);
    }

    #[test]
    fn task_kinds_reads_these_tasks_however_old() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        insert_at(&journal, 1, "a", Some(1), "turn.started");
        insert_at(&journal, 2, "a", Some(1), "kernel.output");
        insert_at(&journal, 3, "b", Some(1), "agent.started");
        insert_at(&journal, 4, "c", Some(1), "turn.started");
        insert_at(&journal, 5, "a", Some(2), "turn.started");
        let read = journal
            .task_kinds(&["a", "b"], &["turn.started", "agent.started"])
            .unwrap();
        let seen: Vec<_> = read
            .iter()
            .map(|e| (e.task_id.as_str(), e.turn, e.kind.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("a", Some(1), "turn.started"),
                ("b", Some(1), "agent.started"),
                ("a", Some(2), "turn.started")
            ]
        );
        assert!(journal
            .task_kinds(&[], &["turn.started"])
            .unwrap()
            .is_empty());
        // More tasks than one statement takes.
        let many: Vec<String> = (0..600).map(|i| format!("x{i}")).collect();
        let mut ids: Vec<&str> = many.iter().map(String::as_str).collect();
        ids.push("c");
        assert_eq!(
            journal.task_kinds(&ids, &["turn.started"]).unwrap().len(),
            1
        );
    }

    #[test]
    fn the_kind_and_time_index_is_made_once_and_read_by_kinds_between() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite3");
        let indexes = |journal: &Journal| -> Vec<String> {
            let connection = journal.connection().unwrap();
            let mut query = connection
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type = 'index'
                     AND name LIKE 'events_by_%' ORDER BY name",
                )
                .unwrap();
            let rows = query.query_map([], |row| row.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        {
            let journal = Journal::open(&path).unwrap();
            assert_eq!(indexes(&journal), ["events_by_kind_ts", "events_by_task"]);
            journal
                .append("t", None, "task.created", json!({}))
                .unwrap();
        }
        // A journal of an older orcharness, without it: made on the next open, the
        // version unchanged so that this older orcharness still opens it.
        Connection::open(&path)
            .unwrap()
            .execute_batch("DROP INDEX events_by_kind_ts;")
            .unwrap();
        let journal = Journal::open(&path).unwrap();
        assert_eq!(indexes(&journal), ["events_by_kind_ts", "events_by_task"]);
        drop(journal);
        let journal = Journal::open(&path).unwrap();
        assert_eq!(indexes(&journal), ["events_by_kind_ts", "events_by_task"]);
        let version: i64 = journal
            .connection()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(journal.task_events("t").unwrap().len(), 1);
        let plan: Vec<String> = {
            let connection = journal.connection().unwrap();
            let mut query = connection
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT seq, ts_ms, task_id, turn, kind, payload
                     FROM events WHERE kind = ?1 AND ts_ms >= ?2 AND ts_ms < ?3",
                )
                .unwrap();
            let rows = query
                .query_map(params!["budget.usage", 0, 1], |row| row.get::<_, String>(3))
                .unwrap();
            rows.map(Result::unwrap).collect()
        };
        assert!(
            plan.iter()
                .any(|step| step.contains("USING INDEX events_by_kind_ts")),
            "{plan:?}"
        );
    }

    #[test]
    fn deleting_a_task_retaining_its_usage_is_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite3");
        let journal = Journal::open(&path).unwrap();
        let started = |task: &str, consigne: &str| {
            journal
                .append(
                    task,
                    Some(1),
                    "turn.started",
                    json!({ "consigne": consigne }),
                )
                .unwrap();
        };
        started("gone", "confidentiel");
        started("kept", "visible");
        let retained = journal
            .delete_task_retaining("gone", |events| {
                assert_eq!(events.len(), 1);
                let note = "sk-ant-api03-ABCDEFGHIJKLMNOPQRST";
                Some(json!({ "deletedTask": "gone", "note": note }))
            })
            .unwrap()
            .unwrap();
        assert!(journal.task_events("gone").unwrap().is_empty());
        assert!(journal.search("confidentiel", 10).unwrap().is_empty());
        assert_eq!(journal.task_events("kept").unwrap().len(), 1);
        assert_eq!(
            (
                retained.task_id.as_str(),
                retained.turn,
                retained.kind.as_str()
            ),
            ("", None, "usage.retained")
        );
        assert_eq!(retained.payload["note"], redact::REDACTED);
        let all = |journal: &Journal| {
            journal
                .kinds_between(i64::MIN, i64::MAX, &["usage.retained"])
                .unwrap()
        };
        assert_eq!(all(&journal), vec![retained]);

        // A deletion that fails leaves neither the rollup nor a deleted event.
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER keep BEFORE DELETE ON events WHEN old.task_id = 'kept'
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();
        assert!(journal
            .delete_task_retaining("kept", |_| Some(json!({ "deletedTask": "kept" })))
            .is_err());
        assert_eq!(journal.task_events("kept").unwrap().len(), 1);
        assert_eq!(journal.search("visible", 10).unwrap().len(), 1);
        assert_eq!(all(&journal).len(), 1);
        // Nothing to keep: the task goes all the same.
        started("idle", "rien");
        assert_eq!(
            journal.delete_task_retaining("idle", |_| None).unwrap(),
            None
        );
        assert!(journal.task_events("idle").unwrap().is_empty());
        assert_eq!(all(&journal).len(), 1);
    }

    #[test]
    fn the_rollup_of_a_deleted_task_reads_its_events_in_the_deleting_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        journal
            .append("gone", Some(1), "budget.usage", json!({ "usd": 1 }))
            .unwrap();
        // What the caller read before stopping the task and cleaning up its files...
        let first = journal.task_events("gone").unwrap();
        // ...then a last report, appended meanwhile.
        journal
            .append("gone", Some(1), "budget.usage", json!({ "usd": 2 }))
            .unwrap();
        let retained = journal
            .delete_task_retaining("gone", |events| {
                let usd: i64 = events
                    .iter()
                    .filter_map(|e| e.payload["usd"].as_i64())
                    .sum();
                Some(json!({ "deletedTask": "gone", "usd": usd, "seen": events.len() }))
            })
            .unwrap()
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(retained.payload["seen"], 2);
        assert_eq!(retained.payload["usd"], 3);
        assert!(journal.task_events("gone").unwrap().is_empty());
    }

    #[test]
    fn the_journal_opens_when_its_kind_index_cannot_be_made_and_makes_it_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite3");
        Journal::open(&path)
            .unwrap()
            .append("t", Some(1), "budget.usage", json!({}))
            .unwrap();
        let other = Connection::open(&path).unwrap();
        other
            .execute_batch("DROP INDEX events_by_kind_ts;")
            .unwrap();
        let has_index = |connection: &Connection| -> bool {
            connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'events_by_kind_ts'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
                == 1
        };
        // Another connection holds the write lock: the index cannot be made now.
        other.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let clock = std::time::Instant::now();
        let journal = Journal::open(&path).unwrap();
        assert!(
            clock.elapsed() < Duration::from_secs(3),
            "{:?}",
            clock.elapsed()
        );
        assert!(!has_index(&journal.connection().unwrap()));
        // Every read works without it.
        assert_eq!(
            journal
                .kinds_between(i64::MIN, i64::MAX, &["budget.usage"])
                .unwrap()
                .len(),
            1
        );
        let query = UsageQuery {
            since_ms: i64::MIN,
            until_ms: i64::MAX,
            kinds: &["budget.usage"],
            starts: &["turn.started"],
            retained: "usage.retained",
        };
        assert_eq!(
            journal
                .usage_read(&query, |_| Vec::new())
                .unwrap()
                .period
                .len(),
            1
        );
        assert!(!has_index(&journal.connection().unwrap()));
        // The lock released, the next usage read makes it, once.
        other.execute_batch("COMMIT;").unwrap();
        journal.usage_read(&query, |_| Vec::new()).unwrap();
        assert!(has_index(&journal.connection().unwrap()));
        assert!(journal.1.load(Ordering::Relaxed));
    }

    #[test]
    fn a_usage_read_is_one_snapshot_whatever_is_deleted_between_its_reads() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        insert_at(&journal, 10, "gone", Some(1), "turn.started");
        insert_at(&journal, 10, "kept", Some(1), "turn.started");
        insert_at(&journal, 150, "gone", Some(1), "budget.usage");
        insert_at(&journal, 160, "kept", Some(1), "budget.usage");
        insert_at(&journal, 170, "kept", Some(1), "turn.started");
        let query = UsageQuery {
            since_ms: 100,
            until_ms: 200,
            kinds: &["budget.usage", "turn.started"],
            starts: &["turn.started", "agent.started"],
            retained: "usage.retained",
        };
        let read = journal
            .usage_read(&query, |period| {
                // Deletions committed between the reads, by the journal's own connection
                // and by another one: not seen by the rest of this read.
                journal
                    .delete_task_retaining("gone", |_| Some(json!({ "deletedTask": "gone" })))
                    .unwrap();
                Connection::open(dir.path().join("j.sqlite3"))
                    .unwrap()
                    .execute(
                        "DELETE FROM events WHERE task_id = 'kept' AND ts_ms = 10",
                        [],
                    )
                    .unwrap();
                let mut tasks: Vec<String> = period.iter().map(|e| e.task_id.clone()).collect();
                tasks.dedup();
                tasks
            })
            .unwrap();
        let seen = |events: &[Event]| -> Vec<(String, i64, String)> {
            events
                .iter()
                .map(|e| (e.task_id.clone(), e.ts_ms, e.kind.clone()))
                .collect()
        };
        assert_eq!(
            seen(&read.period),
            [
                ("gone".into(), 150, "budget.usage".into()),
                ("kept".into(), 160, "budget.usage".into()),
                ("kept".into(), 170, "turn.started".into()),
            ]
        );
        // The deleted task's turn, started before the period, is still read: never
        // counted live without its engine, nor retained as well.
        assert_eq!(
            seen(&read.earlier),
            [
                ("gone".into(), 10, "turn.started".into()),
                ("kept".into(), 10, "turn.started".into()),
            ]
        );
        assert!(read.retained.is_empty());
        // The next read sees the deletion: retained, not live.
        let next = journal.usage_read(&query, |_| Vec::new()).unwrap();
        assert_eq!(
            seen(&next.period),
            [
                ("kept".into(), 160, "budget.usage".into()),
                ("kept".into(), 170, "turn.started".into()),
            ]
        );
        assert_eq!(next.retained.len(), 1);
    }

    /// 1 000 000 events over 120 days, 50 000 of them `budget.usage`: 90 days of the
    /// kinds the usage page reads come back in under 200 ms, in a release build:
    /// `cargo test --release -p orcharness-kernel-store -- --ignored usage_read`.
    #[test]
    #[ignore]
    fn usage_read_of_90_days_in_a_million_events_is_fast() {
        const DAY: i64 = 86_400_000;
        const START: i64 = 1_800_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        let usage = json!({
            "source": "engine", "engine": "orcharness-claude", "tokens": 1000, "usd": 1.5,
            "added": { "tokens": 120, "usd": 0.01, "estimated": false },
            "models": [{
                "model": "claude-opus-5-5", "input": 100, "cacheRead": 0, "cacheWrite": 0,
                "cacheWriteLong": 0, "output": 20, "usd": 0.01, "estimated": false,
            }],
        })
        .to_string();
        let started = json!({ "engine": "orcharness-claude", "consigne": "an instruction" });
        let started = started.to_string();
        let output = json!({ "text": "a line of kernel output, of average length" });
        let output = output.to_string();
        {
            let mut connection = journal.connection().unwrap();
            let tx = connection.transaction().unwrap();
            {
                let mut insert = tx
                    .prepare(
                        "INSERT INTO events (ts_ms, task_id, turn, kind, payload)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )
                    .unwrap();
                for i in 0..1_000_000_i64 {
                    let ts = START + 120 * DAY * i / 1_000_000;
                    let task = format!("task-{}", i / 2_000);
                    let turn = (i / 100) % 20;
                    let (kind, payload) = match i % 100 {
                        1 => ("turn.started", &started),
                        n if n % 20 == 0 => ("budget.usage", &usage),
                        _ => ("kernel.output", &output),
                    };
                    insert
                        .execute(params![ts, task, turn, kind, payload])
                        .unwrap();
                }
            }
            tx.commit().unwrap();
        }
        let until = START + 120 * DAY;
        let since = until - 90 * DAY;
        let kinds = [
            "budget.usage",
            "turn.started",
            "agent.started",
            "engine.claude.usage",
            "engine.codex.usage",
        ];
        let clock = std::time::Instant::now();
        let events = journal.kinds_between(since, until, &kinds).unwrap();
        let retained = journal
            .kinds_between(i64::MIN, i64::MAX, &["usage.retained"])
            .unwrap();
        let elapsed = clock.elapsed();
        let usages = events.iter().filter(|e| e.kind == "budget.usage").count();
        eprintln!(
            "90 days: {} events ({usages} budget.usage) in {elapsed:?}",
            events.len()
        );
        assert!((37_000..=38_000).contains(&usages), "{usages}");
        assert!(retained.is_empty());
        assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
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

    #[test]
    fn close_releases_sqlite_and_refuses_all_further_access() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let journal = Journal::open(&path).unwrap();
        journal.append("task", None, "test", json!({})).unwrap();
        journal.close().unwrap();
        journal.close().unwrap();
        assert!(matches!(journal.last_seq(), Err(JournalError::Closed)));
        assert!(matches!(
            journal.append("task", None, "late", json!({})),
            Err(JournalError::Closed)
        ));
        let renamed = dir.path().join("quarantine.sqlite3");
        std::fs::rename(&path, &renamed).unwrap();
        let reopened = Journal::open_query_only(renamed).unwrap();
        assert_eq!(reopened.task_events("task").unwrap().len(), 1);
    }
    #[test]
    fn ephemeral_batch_writes_cannot_cross_the_durable_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        let durable = journal
            .append("durable", None, "task.created", serde_json::json!({}))
            .unwrap();
        assert!(matches!(
            journal.begin_ephemeral("durable"),
            Err(JournalError::TaskExists)
        ));
        journal.begin_ephemeral("one-shot").unwrap();
        journal.begin_ephemeral("other-one-shot").unwrap();
        let record = |id| {
            (
                id,
                Some(1),
                "turn.started",
                serde_json::json!({"consigne":"marker"}),
            )
        };
        for (first, second) in [
            ("one-shot", "durable"),
            ("durable", "one-shot"),
            ("one-shot", "other-one-shot"),
        ] {
            assert!(matches!(
                journal.append_batch([record(first), record(second)]),
                Err(JournalError::MixedRetention)
            ));
        }
        let events = journal
            .append_batch([record("one-shot"), record("one-shot")])
            .unwrap();
        assert_eq!(journal.task_events("one-shot").unwrap(), events);
        assert_eq!(
            journal.task_events("durable").unwrap(),
            vec![durable.clone()]
        );
        assert_eq!(journal.events_after(0, 100).unwrap(), vec![durable]);
        assert!(journal.search("marker", 100).unwrap().is_empty());
        journal.end_ephemeral("one-shot");
        assert!(journal.task_events("one-shot").unwrap().is_empty());
    }
}
