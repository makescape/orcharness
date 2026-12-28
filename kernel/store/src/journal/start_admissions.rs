//! The starts a client asked for under a key of its own (`harness_start` with
//! `idempotencyKey`): which keys were admitted, by which task and with which answer.
//!
//! Beside the events rather than among them: a start is admitted before its task exists,
//! so no event of the task can say it, and a key outlives the deletion of its task. The
//! row is committed before anything of the session is made. A key is kept at most
//! [`START_KEYS_KEPT_MS`], and at most [`START_KEYS_MAX`] of them; the horizon says since
//! when none was forgotten, so that a missing key is told from a forgotten one.
use super::{now_ms, redact, Journal, JournalError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::time::Duration;

/// How long an admitted key is kept: 30 days.
pub const START_KEYS_KEPT_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Keys kept at most, the newest ones.
pub const START_KEYS_MAX: u32 = 10_000;

/// Made without raising the schema's version, as the index by kind: an older orcharness
/// still opens the journal, and never reads these tables. The horizon starts when they are
/// made: no key admitted before could be here.
const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS start_admissions (
        key_digest TEXT PRIMARY KEY,
        request_digest TEXT NOT NULL,
        task_id TEXT NOT NULL,
        admitted_ms INTEGER NOT NULL,
        response TEXT NOT NULL,
        deleted INTEGER NOT NULL DEFAULT 0,
        turn_started INTEGER NOT NULL DEFAULT 0);
    CREATE INDEX IF NOT EXISTS start_admissions_by_task ON start_admissions(task_id);
    CREATE TABLE IF NOT EXISTS start_admissions_horizon (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        since_ms INTEGER NOT NULL);";

/// One admitted start.
#[derive(Debug, Clone, PartialEq)]
pub struct StartAdmission {
    /// Digest of the whole request, but its key.
    pub request_digest: String,
    /// The task the start was admitted for.
    pub task_id: String,
    /// When it was admitted, in Unix milliseconds.
    pub admitted_ms: i64,
    /// What the start answered; `Null` once its task is deleted.
    pub response: Value,
    /// The task was deleted since: its events are gone.
    pub deleted: bool,
    /// Only once [`Self::deleted`]: whether its first turn had started. Until then the
    /// events of the task say it.
    pub turn_started: bool,
}

fn exist(connection: &Connection) -> Result<bool, JournalError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
         WHERE type = 'table' AND name = 'start_admissions_horizon')",
        [],
        |row| row.get(0),
    )?)
}

fn make(connection: &mut Connection) -> Result<(), JournalError> {
    if exist(connection)? {
        return Ok(());
    }
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(TABLES)?;
    tx.execute(
        "INSERT OR IGNORE INTO start_admissions_horizon (id, since_ms) VALUES (1, ?1)",
        params![now_ms()],
    )?;
    tx.commit()?;
    Ok(())
}

/// When a journal opens. Never fatal: another connection writing leaves it for the first
/// call that needs the tables, whose horizon is then later, never wrong.
pub(super) fn prepare(connection: &mut Connection) {
    // Briefly, as the index by kind: a long write elsewhere must not hold the opening.
    let made = connection
        .busy_timeout(Duration::from_millis(250))
        .map_err(JournalError::from)
        .and_then(|()| make(connection));
    let restored = connection.busy_timeout(Duration::from_secs(5));
    if let Err(error) = made.and(restored.map_err(JournalError::from)) {
        eprintln!("journal: admitted starts not kept yet ({error})");
    }
}

/// In the transaction that deletes the events of `task`: its keys stay known, with whether
/// its first turn had started, and nothing else of it.
pub(super) fn retire(connection: &Connection, task: &str) -> Result<(), JournalError> {
    if exist(connection)? {
        connection.execute(
            "UPDATE start_admissions SET deleted = 1, response = 'null', turn_started = ?2
             WHERE task_id = ?1 AND deleted = 0",
            params![task, first_run(connection, task)?.turn_started],
        )?;
    }
    Ok(())
}

/// What the journal says of the first command: a later turn, even in the same
/// session, does not belong to an admitted start that ended without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirstRun {
    /// Its first turn started: the message may have reached the engine.
    pub turn_started: bool,
    /// Its session, or its first turn, failed to start.
    pub failed: bool,
    /// It was reopened since.
    pub reopened: bool,
}

fn first_run(connection: &Connection, task: &str) -> Result<FirstRun, JournalError> {
    Ok(connection.query_row(
        "WITH boundary(seq) AS (
             SELECT MIN(seq) FROM events WHERE task_id = ?1
             AND kind IN ('task.reopened', 'session.start_no_turn')),
         first(kind) AS (
             SELECT kind FROM events, boundary WHERE task_id = ?1
             AND (boundary.seq IS NULL OR events.seq <= boundary.seq))
         SELECT EXISTS(SELECT 1 FROM first WHERE kind = 'turn.started'),
                EXISTS(SELECT 1 FROM first WHERE kind IN
                    ('turn.failed', 'session.start_failed', 'session.start_no_turn')),
                EXISTS(SELECT 1 FROM events WHERE task_id = ?1 AND kind = 'task.reopened')",
        params![task],
        |row| {
            Ok(FirstRun {
                turn_started: row.get(0)?,
                failed: row.get(1)?,
                reopened: row.get(2)?,
            })
        },
    )?)
}

fn reserved(connection: &Connection, task: &str) -> Result<bool, JournalError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM start_admissions WHERE task_id = ?1 AND deleted = 0)",
        [task],
        |row| row.get(0),
    )?)
}

fn read(connection: &Connection, key: &str) -> Result<Option<StartAdmission>, JournalError> {
    let row = connection
        .query_row(
            "SELECT request_digest, task_id, admitted_ms, response, deleted, turn_started
             FROM start_admissions WHERE key_digest = ?1",
            params![key],
            |row| {
                Ok((
                    row.get::<_, String>(3)?,
                    StartAdmission {
                        request_digest: row.get(0)?,
                        task_id: row.get(1)?,
                        admitted_ms: row.get(2)?,
                        response: Value::Null,
                        deleted: row.get(4)?,
                        turn_started: row.get(5)?,
                    },
                ))
            },
        )
        .optional()?;
    row.map(|(response, mut admission)| {
        admission.response = serde_json::from_str(&response)?;
        Ok(admission)
    })
    .transpose()
}

/// Forgets the keys past their time or beyond the count, and moves the horizon after the
/// last one forgotten.
fn prune(connection: &Connection, now: i64, kept: u32) -> Result<(), JournalError> {
    let forgotten: Option<i64> = connection.query_row(
        "SELECT MAX(admitted_ms) FROM (
             SELECT admitted_ms FROM start_admissions WHERE admitted_ms < ?1
             UNION ALL
             SELECT admitted_ms FROM (SELECT admitted_ms FROM start_admissions
                 ORDER BY admitted_ms DESC LIMIT -1 OFFSET ?2))",
        params![now - START_KEYS_KEPT_MS, kept],
        |row| row.get(0),
    )?;
    // Every key as old as the last one forgotten goes with it: the horizon stays exact.
    if let Some(last) = forgotten {
        connection.execute(
            "DELETE FROM start_admissions WHERE admitted_ms <= ?1",
            params![last],
        )?;
        connection.execute(
            "UPDATE start_admissions_horizon SET since_ms = MAX(since_ms, ?1)",
            params![last + 1],
        )?;
    }
    Ok(())
}

impl Journal {
    /// Admits a start once, across every connection to this journal: the first request under
    /// `key_digest` is committed (`true`), a repeat gets that row back (`false`), whatever
    /// its digest: the caller compares them. Durable when it returns, before any effect.
    pub fn admit_start(
        &self,
        key_digest: &str,
        request_digest: &str,
        task_id: &str,
        mut response: Value,
    ) -> Result<(StartAdmission, bool), JournalError> {
        redact::strip_images(&mut response);
        redact::redact_value(&mut response);
        let mut connection = self.connection()?;
        make(&mut connection)?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(admitted) = read(&tx, key_digest)? {
            tx.commit()?;
            return Ok((admitted, false));
        }
        let now = now_ms();
        // Room for the new key.
        prune(&tx, now, START_KEYS_MAX - 1)?;
        // A crash between admission and task.created leaves no events, but a
        // second live key must not inherit (or lend) a turn for that task id.
        if reserved(&tx, task_id)? {
            return Err(JournalError::TaskExists);
        }
        tx.execute(
            "INSERT INTO start_admissions
                (key_digest, request_digest, task_id, admitted_ms, response)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                key_digest,
                request_digest,
                task_id,
                now,
                serde_json::to_string(&response)?
            ],
        )?;
        tx.commit()?;
        Ok((
            StartAdmission {
                request_digest: request_digest.to_owned(),
                task_id: task_id.to_owned(),
                admitted_ms: now,
                response,
                deleted: false,
                turn_started: false,
            },
            true,
        ))
    }

    /// The start admitted under this key, and since when every admitted key is still known:
    /// a key first sent before that proves nothing by its absence.
    pub fn start_admission(
        &self,
        key_digest: &str,
    ) -> Result<(Option<StartAdmission>, i64), JournalError> {
        let mut connection = self.connection()?;
        make(&mut connection)?;
        // One snapshot: a key forgotten between the two reads would pass for never admitted.
        let tx = connection.transaction()?;
        let admission = read(&tx, key_digest)?;
        let since = tx.query_row(
            "SELECT since_ms FROM start_admissions_horizon WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok((admission, since))
    }

    /// How far the start of a task went, whatever happened to it since.
    pub fn first_run(&self, task_id: &str) -> Result<FirstRun, JournalError> {
        first_run(&*self.task_connection(Some(task_id))?, task_id)
    }

    /// A keyed start reserves its task id even before there are task events.
    pub fn has_start_admission(&self, task_id: &str) -> Result<bool, JournalError> {
        let connection = self.connection()?;
        if !exist(&connection)? {
            return Ok(false);
        }
        reserved(&connection, task_id)
    }

    /// Takes back an admission whose start was refused before anything of it existed: the
    /// key may be used again.
    pub fn withdraw_start(&self, key_digest: &str, task_id: &str) -> Result<(), JournalError> {
        self.connection()?.execute(
            "DELETE FROM start_admissions WHERE key_digest = ?1 AND task_id = ?2 AND deleted = 0",
            params![key_digest, task_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn journal(dir: &tempfile::TempDir) -> Journal {
        Journal::open(dir.path().join("j.sqlite")).unwrap()
    }

    fn age(journal: &Journal, key: &str, admitted_ms: i64) {
        journal
            .connection()
            .unwrap()
            .execute(
                "UPDATE start_admissions SET admitted_ms = ?2 WHERE key_digest = ?1",
                params![key, admitted_ms],
            )
            .unwrap();
    }

    #[test]
    fn a_start_is_admitted_once_across_journal_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite");
        Journal::open(&path).unwrap();
        let gate = std::sync::Barrier::new(8);
        let admitted: Vec<_> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..8)
                .map(|n| {
                    let (path, gate) = (&path, &gate);
                    scope.spawn(move || {
                        let journal = Journal::open(path).unwrap();
                        gate.wait();
                        journal
                            .admit_start("key", "request", &format!("desk-{n}"), json!({"n": n}))
                            .unwrap()
                    })
                })
                .collect();
            calls.into_iter().map(|c| c.join().unwrap()).collect()
        });
        assert_eq!(admitted.iter().filter(|(_, new)| *new).count(), 1);
        assert!(admitted.iter().all(|(row, _)| *row == admitted[0].0));
        // Opened again, as by the next host.
        let (read, _) = Journal::open(&path)
            .unwrap()
            .start_admission("key")
            .unwrap();
        assert_eq!(read.as_ref(), Some(&admitted[0].0));
    }

    #[test]
    fn a_deleted_task_keeps_its_key_and_whether_its_turn_started_only() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        for (task, turn) in [("ran", true), ("never", false)] {
            journal
                .admit_start(task, "r", task, json!({"repo": "/a/private/folder"}))
                .unwrap();
            journal
                .append(task, None, "task.created", json!({}))
                .unwrap();
            if turn {
                journal
                    .append(task, Some(1), "turn.started", json!({}))
                    .unwrap();
            }
        }
        journal.delete_task("ran").unwrap();
        journal.delete_task_retaining("never", |_| None).unwrap();
        for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let bytes = std::fs::read(file.path()).unwrap();
            assert!(
                !bytes.windows(8).any(|w| w == b"/private"),
                "{:?} still names the folder of a deleted task",
                file.file_name()
            );
        }
        for (task, turn) in [("ran", true), ("never", false)] {
            let (row, _) = journal.start_admission(task).unwrap();
            let row = row.unwrap();
            assert_eq!((row.deleted, row.turn_started), (true, turn), "{task}");
            assert_eq!(row.response, Value::Null);
        }
        // Deleted again, with its events gone: what was known of it stays.
        journal.delete_task("ran").unwrap();
        assert!(
            journal
                .start_admission("ran")
                .unwrap()
                .0
                .unwrap()
                .turn_started
        );
    }

    #[test]
    fn a_key_is_forgotten_after_its_time_and_the_horizon_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        let (_, made) = journal.start_admission("none").unwrap();
        assert!(made > 0 && made <= now_ms());
        journal.admit_start("old", "r", "a", json!({})).unwrap();
        journal.admit_start("recent", "r", "b", json!({})).unwrap();
        let past = now_ms() - START_KEYS_KEPT_MS - 1;
        age(&journal, "old", past);
        // Nothing is forgotten by a read, nor by the repeat of a key.
        assert!(journal.start_admission("old").unwrap().0.is_some());
        assert!(!journal.admit_start("old", "r", "a", json!({})).unwrap().1);
        journal.admit_start("new", "r", "c", json!({})).unwrap();
        let (old, since) = journal.start_admission("old").unwrap();
        assert_eq!(old, None);
        // Older than the tables themselves: what was already unknown stays so.
        assert_eq!(since, made.max(past + 1));
        assert!(journal.start_admission("recent").unwrap().0.is_some());
    }

    #[test]
    fn the_count_of_keys_is_bounded_and_the_oldest_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        let base = now_ms() + 1_000;
        for n in 0..4 {
            let key = format!("k{n}");
            journal.admit_start(&key, "r", &key, json!({})).unwrap();
            age(&journal, &key, base + n);
        }
        prune(&journal.connection().unwrap(), now_ms(), 2).unwrap();
        let known = |key: &str| journal.start_admission(key).unwrap().0.is_some();
        assert_eq!(
            [known("k0"), known("k1"), known("k2"), known("k3")],
            [false, false, true, true]
        );
        assert_eq!(journal.start_admission("k0").unwrap().1, base + 2);
    }

    #[test]
    fn a_turn_run_once_reopened_is_not_the_one_the_task_was_started_with() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        let run = |task: &str, kinds: &[&str]| {
            for kind in kinds {
                journal.append(task, None, kind, json!({})).unwrap();
            }
            let run = journal.first_run(task).unwrap();
            (run.turn_started, run.failed, run.reopened)
        };
        assert_eq!(run("none", &[]), (false, false, false));
        assert_eq!(run("cut", &["task.created"]), (false, false, false));
        assert_eq!(
            run("cut", &["task.reopened", "turn.started", "turn.failed"]),
            (false, false, true)
        );
        assert_eq!(
            run("ran", &["task.created", "turn.started", "task.reopened"]),
            (true, false, true)
        );
        assert_eq!(
            run("failed", &["session.start_failed"]),
            (false, true, false)
        );
        assert_eq!(
            run(
                "ran-then-failed",
                &[
                    "task.created",
                    "session.start_admitted",
                    "turn.started",
                    "turn.failed",
                ],
            ),
            (true, true, false)
        );
    }

    #[test]
    fn no_turn_admission_reserves_its_task_id_before_creation() {
        let dir = tempfile::tempdir().unwrap();
        let j = journal(&dir);
        let other = journal(&dir);
        j.admit_start("slot", "request", "a", json!({})).unwrap();
        assert!(other.has_start_admission("a").unwrap());
        assert!(matches!(
            other.admit_start("second", "request", "a", json!({})),
            Err(JournalError::TaskExists)
        ));
        assert!(other.start_admission("second").unwrap().0.is_none());
        j.withdraw_start("slot", "a").unwrap();
        assert!(!other.has_start_admission("a").unwrap());
        other
            .admit_start("second", "request", "a", json!({}))
            .unwrap();
        other.delete_task("a").unwrap();
        assert!(!j.has_start_admission("a").unwrap());
    }

    #[test]
    fn no_turn_start_survives_later_turns_reopen_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let j = journal(&dir);
        j.admit_start("slot", "request", "a", json!({})).unwrap();
        j.append("a", None, "task.created", json!({})).unwrap();
        j.append("a", None, "session.start_no_turn", json!({}))
            .unwrap();
        j.append("a", Some(1), "turn.started", json!({})).unwrap();
        assert_eq!(
            j.first_run("a").unwrap(),
            FirstRun {
                turn_started: false,
                failed: true,
                reopened: false,
            }
        );
        j.append("a", None, "task.reopened", json!({})).unwrap();
        drop(j);
        let j = journal(&dir);
        let first = j.first_run("a").unwrap();
        assert!(first.failed && first.reopened && !first.turn_started);
        j.delete_task("a").unwrap();
        let (receipt, _) = j.start_admission("slot").unwrap();
        let receipt = receipt.unwrap();
        assert!(receipt.deleted && !receipt.turn_started);

        // A fresh start under the same task id cannot rewrite the first receipt.
        j.admit_start("next", "other", "a", json!({})).unwrap();
        j.append("a", None, "task.created", json!({})).unwrap();
        j.append("a", None, "session.start_admitted", json!({}))
            .unwrap();
        j.append("a", Some(1), "turn.started", json!({})).unwrap();
        j.delete_task("a").unwrap();
        assert_eq!(j.start_admission("slot").unwrap().0.unwrap(), receipt);
        let next = j.start_admission("next").unwrap().0.unwrap();
        assert!(next.deleted && next.turn_started);
    }

    #[test]
    fn a_withdrawn_start_frees_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        journal.admit_start("k", "r", "a", json!({})).unwrap();
        journal.withdraw_start("k", "another-task").unwrap();
        assert!(journal.start_admission("k").unwrap().0.is_some());
        journal.withdraw_start("k", "a").unwrap();
        assert!(journal.start_admission("k").unwrap().0.is_none());
        assert!(journal.admit_start("k", "other", "b", json!({})).unwrap().1);
    }
}
