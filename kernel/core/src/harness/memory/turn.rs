//! The notes of a session's next message, for a session of the Kernel and for one another
//! harness runs here (orcharness-bash asks through `harness_mcp_gateway`).
use super::block::{self, Block, Given, Held, Received};
use super::store;
use super::{MemoryError, GIVEN, SERVED};
use crate::engine::Engine;
use crate::harness::{Harness, HarnessError, Task};
use serde_json::json;
use std::path::Path;
use std::time::Duration;

/// The memory was not read again for a message: the notes given before may be out of date.
const UNREAD: &str = "memory.unread";
/// How long a message waits for the memory before it leaves without it.
const WAIT: Duration = Duration::from_millis(1500);

/// The notes of a session, read again before each message.
#[derive(Default)]
pub(in crate::harness) struct TaskMemory {
    /// What may be given now; `None`: nothing is, and nothing is taken back.
    current: Option<Vec<Given>>,
    /// Sent with a message the engine has not taken yet: replaced by the next one.
    leaving: Option<Block>,
}

/// A session of another harness that asks for its notes.
pub struct SessionNotes<'a> {
    /// Its harness.
    pub harness: &'a str,
    /// Its identifier there.
    pub session: &'a str,
    /// The engine about to read them.
    pub engine: &'a str,
    /// Where it works; none for a session without a project.
    pub folder: Option<&'a Path>,
    /// What its conversation holds.
    pub held: Vec<Received>,
    /// Its conversation is new or was reduced: everything is given again.
    pub whole: bool,
}

/// What goes with its next message.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Served {
    /// The text to put before the message; none when nothing changed.
    pub block: Option<String>,
    /// What the conversation holds once the message left.
    pub notes: Vec<Received>,
    /// Those the block says.
    pub added: Vec<String>,
    /// Those the block takes back.
    pub withdrawn: Vec<String>,
}

impl Harness {
    /// The notes given to a session of `project`: the project's, then the user's.
    pub(super) fn memory_current(&self, project: Option<&Path>) -> Result<Vec<Given>, MemoryError> {
        let Some(open) = self.memory_open(WAIT, false)? else {
            return Ok(Vec::new());
        };
        let mut given = Vec::new();
        let scopes = project.map(|project| store::Scope::Project(project.to_path_buf()));
        for scope in scopes.into_iter().chain([store::Scope::User]) {
            let book = open.read(&scope)?;
            let notes = book.notes.into_iter().filter(|note| note.given(open.now));
            given.extend(notes.map(|note| Given {
                id: note.id,
                version: note.version,
                scope: scope.clone(),
                date: block::day(note.confirmed.unwrap_or(note.updated)),
                text: note.text,
            }));
        }
        Ok(given)
    }

    /// Before each message: an approval, a correction and an oversight reach an open session
    /// here. A memory that cannot be read never stops a turn, and the thread says so.
    pub(in crate::harness) fn refresh_memory(
        &self,
        task: &mut Task,
        engine: &dyn Engine,
    ) -> Result<(), HarnessError> {
        task.memory = TaskMemory::default();
        // An engine that keeps its own tools gets nothing of the harness with its messages.
        if !self.memory_enabled() || engine.uses_native_tools() {
            return Ok(());
        }
        let project = self.memory_project_of_task(task);
        match self.memory_current(project.as_deref()) {
            Ok(current) => task.memory.current = Some(current),
            Err(error) => {
                let events = self.journal.task_kinds(&[&task.id], &[GIVEN, UNREAD])?;
                let holds = events
                    .iter()
                    .rfind(|event| event.kind == GIVEN)
                    .is_some_and(|given| {
                        given.payload["notes"]
                            .as_array()
                            .is_some_and(|n| !n.is_empty())
                    });
                // Said at each message that may rest on an outdated note, else once.
                if holds || !events.iter().any(|event| event.kind == UNREAD) {
                    let said = json!({ "reason": error.code(), "holds": holds });
                    self.record(&task.id, Some(task.turn + 1), UNREAD, said)?;
                }
            }
        }
        Ok(())
    }

    /// The block to put before the message about to leave for `engine`, whose conversation is
    /// open or known to be new. `again`: that conversation starts over within the turn.
    pub(in crate::harness) fn memory_block(
        &self,
        task: &mut Task,
        engine: &dyn Engine,
        again: bool,
    ) -> Result<Option<String>, HarnessError> {
        task.memory.leaving = None;
        let Some(current) = &task.memory.current else {
            return Ok(None);
        };
        let held = match again {
            true => Held {
                notes: Vec::new(),
                whole: true,
            },
            false => {
                let kinds = block::kinds(engine.id());
                let kinds: Vec<&str> = kinds.iter().map(String::as_str).collect();
                let events = self.journal.task_kinds(&[&task.id], &kinds)?;
                block::held(&events, engine.id(), engine.runtime_session().as_deref())
            }
        };
        task.memory.leaving = block::compose(current, &held);
        Ok(task.memory.leaving.as_ref().map(|block| block.text.clone()))
    }

    /// Once the engine took the message: what its conversation holds from now on.
    pub(in crate::harness) fn memory_left(
        &self,
        task: &mut Task,
        engine: &dyn Engine,
    ) -> Result<(), HarnessError> {
        let Some(block) = task.memory.leaving.take() else {
            return Ok(());
        };
        let said = block::journaled(&block, engine.id(), engine.runtime_session().as_deref());
        self.record(&task.id, Some(task.turn), GIVEN, said)
            .map(drop)
    }

    /// The notes of a session another harness runs here. That session is named from now on
    /// among those that may hold them: this harness does not see whether its message left.
    /// `None` with the flag off.
    pub fn memory_serve(&self, asked: SessionNotes<'_>) -> Result<Option<Served>, HarnessError> {
        if !self.memory_enabled() {
            return Ok(None);
        }
        let project = asked
            .folder
            .map(|folder| self.memory_project(folder))
            .transpose()?
            .flatten();
        let current = self.memory_current(project.as_deref())?;
        let held = Held {
            notes: asked.held,
            whole: asked.whole,
        };
        let Some(block) = block::compose(&current, &held) else {
            return Ok(Some(Served {
                notes: held.notes,
                ..Served::default()
            }));
        };
        if !block.added.is_empty() {
            let added = block.notes.iter().filter(|n| block.added.contains(&n.id));
            let said = json!({
                "harness": asked.harness, "session": asked.session, "engine": asked.engine,
                "notes": added.collect::<Vec<_>>(),
            });
            self.journal.append("", None, SERVED, said)?;
        }
        Ok(Some(Served {
            block: Some(block.text),
            notes: block.notes,
            added: block.added,
            withdrawn: block.withdrawn,
        }))
    }
}
