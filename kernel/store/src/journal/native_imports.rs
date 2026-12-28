//! The conversations of a provider's own CLI that sessions go on in (`nativeImport` of
//! `harness_start`): which task took which one, once each.
//!
//! Beside the events, as the admitted starts: the row is committed before anything of the
//! task exists, so that a task stopped before its first event is still known for what it
//! was to be, and never reopens as an empty conversation. It goes with its task.
use super::{now_ms, Journal, JournalError};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;

/// Made without raising the schema's version, as the admitted starts: an older orcharness
/// opens the journal and never reads this table. One task at most holds a conversation.
const TABLE: &str = "
    CREATE TABLE IF NOT EXISTS native_imports (
        task_id TEXT PRIMARY KEY,
        provider TEXT NOT NULL,
        external_id TEXT NOT NULL,
        adopted_ms INTEGER NOT NULL,
        detail TEXT NOT NULL,
        held INTEGER NOT NULL DEFAULT 1);
    CREATE UNIQUE INDEX IF NOT EXISTS native_imports_held
        ON native_imports(provider, external_id) WHERE held = 1;";
const COLUMNS: &str = "task_id, provider, external_id, adopted_ms, detail, held";

/// One conversation taken in by a task.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptedImport {
    /// The task that goes on in it.
    pub task_id: String,
    /// The CLI it was held in.
    pub provider: String,
    /// Its id there.
    pub external_id: String,
    /// When it was taken in, in Unix milliseconds.
    pub adopted_ms: i64,
    /// What the host verified of it; never its content nor an account's address.
    pub detail: Value,
    /// `false`: another task took it since, this one having never run.
    pub held: bool,
}

/// What [`Journal::adopt_import`] found.
#[derive(Debug, Clone, PartialEq)]
pub enum Adoption {
    /// The task holds the conversation, durably.
    Done,
    /// This other task holds it.
    Held(String),
}

fn exists(connection: &Connection) -> Result<bool, JournalError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
         WHERE type = 'table' AND name = 'native_imports')",
        [],
        |row| row.get(0),
    )?)
}

fn read(row: &Row<'_>) -> rusqlite::Result<(AdoptedImport, String)> {
    Ok((
        AdoptedImport {
            task_id: row.get(0)?,
            provider: row.get(1)?,
            external_id: row.get(2)?,
            adopted_ms: row.get(3)?,
            detail: Value::Null,
            held: row.get(5)?,
        },
        row.get(4)?,
    ))
}

fn one(
    connection: &Connection,
    filter: &str,
    keys: &[&str],
) -> Result<Option<AdoptedImport>, JournalError> {
    if !exists(connection)? {
        return Ok(None);
    }
    connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM native_imports WHERE {filter}"),
            rusqlite::params_from_iter(keys),
            read,
        )
        .optional()?
        .map(|(mut import, detail)| {
            import.detail = serde_json::from_str(&detail)?;
            Ok(import)
        })
        .transpose()
}

const HELD: &str = "provider = ?1 AND external_id = ?2 AND held = 1";

/// In the transaction that deletes the events of `task`: the conversation is free again.
pub(super) fn retire(connection: &Connection, task: &str) -> Result<(), JournalError> {
    if exists(connection)? {
        connection.execute("DELETE FROM native_imports WHERE task_id = ?1", [task])?;
    }
    Ok(())
}

impl Journal {
    /// `task_id` takes the conversation in, once across every connection to this journal.
    /// `replaces`: the task that held it and never ran, as the caller found it; it keeps its
    /// row, no longer holding. Any other holder refuses. Durable when it returns.
    pub fn adopt_import(
        &self,
        task_id: &str,
        provider: &str,
        external_id: &str,
        detail: &Value,
        replaces: Option<&str>,
    ) -> Result<Adoption, JournalError> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(TABLE)?;
        if let Some(holder) = one(&tx, HELD, &[provider, external_id])? {
            if Some(holder.task_id.as_str()) != replaces {
                tx.commit()?;
                return Ok(match holder.task_id == task_id {
                    true => Adoption::Done,
                    false => Adoption::Held(holder.task_id),
                });
            }
            tx.execute(
                "UPDATE native_imports SET held = 0 WHERE task_id = ?1",
                [&holder.task_id],
            )?;
        }
        tx.execute(
            "INSERT INTO native_imports (task_id, provider, external_id, adopted_ms, detail)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                task_id,
                provider,
                external_id,
                now_ms(),
                serde_json::to_string(detail)?
            ],
        )?;
        tx.commit()?;
        Ok(Adoption::Done)
    }

    /// The task that holds this conversation.
    pub fn import_holder(
        &self,
        provider: &str,
        external_id: &str,
    ) -> Result<Option<AdoptedImport>, JournalError> {
        one(&*self.connection()?, HELD, &[provider, external_id])
    }

    /// The conversation `task_id` was started to go on in, held or not any more.
    pub fn import_of(&self, task_id: &str) -> Result<Option<AdoptedImport>, JournalError> {
        one(&*self.connection()?, "task_id = ?1", &[task_id])
    }

    /// Gives back a conversation taken for a start refused before anything of it existed.
    pub fn withdraw_import(&self, task_id: &str) -> Result<(), JournalError> {
        retire(&*self.connection()?, task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn journal(dir: &tempfile::TempDir) -> Journal {
        Journal::open(dir.path().join("j.sqlite")).unwrap()
    }

    #[test]
    fn a_conversation_has_one_task_across_connections_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.sqlite");
        Journal::open(&path).unwrap();
        let gate = std::sync::Barrier::new(8);
        let done: Vec<_> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..8)
                .map(|n| {
                    let (path, gate) = (&path, &gate);
                    scope.spawn(move || {
                        let journal = Journal::open(path).unwrap();
                        gate.wait();
                        let task = format!("t{n}");
                        journal
                            .adopt_import(&task, "claude", "id", &json!({}), None)
                            .unwrap()
                    })
                })
                .collect();
            calls.into_iter().map(|call| call.join().unwrap()).collect()
        });
        let won = done
            .iter()
            .filter(|found| **found == Adoption::Done)
            .count();
        assert_eq!(won, 1, "{done:?}");
        let journal = journal(&dir);
        let holder = journal.import_holder("claude", "id").unwrap().unwrap();
        assert!(done.iter().all(|found| match found {
            Adoption::Done => true,
            Adoption::Held(task) => *task == holder.task_id,
        }));
        // The same id at another provider is another conversation.
        assert_eq!(journal.import_holder("codex", "id").unwrap(), None);
        let again = journal
            .adopt_import(&holder.task_id, "claude", "id", &json!({}), None)
            .unwrap();
        assert_eq!(again, Adoption::Done);
    }

    #[test]
    fn a_task_that_never_ran_gives_way_and_is_known_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        assert_eq!(journal.import_of("a").unwrap(), None);
        let adopt = |task: &str, replaces: Option<&str>| {
            journal
                .adopt_import(task, "claude", "id", &json!({ "origin": task }), replaces)
                .unwrap()
        };
        assert_eq!(adopt("a", None), Adoption::Done);
        assert_eq!(adopt("b", None), Adoption::Held("a".into()));
        // Named by a caller whose look is out of date.
        assert_eq!(adopt("b", Some("z")), Adoption::Held("a".into()));
        assert_eq!(adopt("b", Some("a")), Adoption::Done);
        let (a, b) = (journal.import_of("a"), journal.import_of("b"));
        let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());
        assert!(!a.held && b.held);
        assert_eq!(b.detail, json!({ "origin": "b" }));
        assert_eq!(adopt("c", Some("a")), Adoption::Held("b".into()));
    }

    #[test]
    fn a_deleted_task_frees_its_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(&dir);
        journal
            .append("a", None, "task.created", json!({}))
            .unwrap();
        journal
            .adopt_import("a", "claude", "id", &json!({}), None)
            .unwrap();
        journal.delete_task("a").unwrap();
        assert_eq!(journal.import_holder("claude", "id").unwrap(), None);
        journal
            .adopt_import("b", "claude", "id", &json!({}), None)
            .unwrap();
        journal.withdraw_import("b").unwrap();
        assert_eq!(journal.import_of("b").unwrap(), None);
    }
}
