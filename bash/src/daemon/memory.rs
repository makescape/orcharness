//! The notes the user approved (`memoryProtocol`, `docs/agents/memory.md`): the Kernel beside this
//! harness keeps them. Before each turn this daemon asks it, through the client that holds the
//! MCP servers, for what the session's conversation lacks, and puts it before the message, never
//! in the system prompt. It keeps identifiers and versions, never a text.

use super::*;

/// The file of the block of a turn, for its runner: private, gone with the turn.
pub(crate) const MEMORY_FILE: &str = "ORCHARNESS_BASH_MEMORY_FILE";
/// How long a turn waits for its notes before it leaves without them.
const WAIT: Duration = Duration::from_secs(2);
/// What the conversation holds from a turn on, as the Kernel journals its own.
const GIVEN: &str = "memory.given";
/// It may have lost them since: the next turn gives everything again.
const RESET: &str = "memory.reset";
/// The memory was not read again for this message.
const UNREAD: &str = "memory.unread";
/// A note waits for the user, who reads its text in the Kernel's memory.
const PROPOSED: &str = "memory.proposed";
const NOT_REREAD: &str = "Memory not reread for this message.";

impl Daemon {
    /// Asks for the notes of the turn about to run, and says whether the Kernel keeps any for
    /// this session. A memory that does not answer never stops a turn. The thread says so at each
    /// message when the conversation holds notes that may be out of date, else once, when a Kernel
    /// that has a memory could not read it.
    pub(super) fn offer_memory(
        &self,
        id: &str,
        turn: usize,
        run: &mut super::Turn,
        stopping: &AtomicBool,
    ) -> bool {
        let (request, holds, whole, told) = {
            let state = self.state.lock().unwrap();
            let session = &state.sessions[id];
            let (held, whole) = session.held_notes();
            let holds = !held.is_empty();
            let mut events = session.turn_events.iter();
            let told = events.any(|event| event["kind"] == UNREAD);
            let mut request = json!({"op": "memory", "session": id, "engine": session.wire_engine(),
                "held": held, "whole": whole});
            // A session without a project has the user's notes only.
            if !session.origin.as_os_str().is_empty() {
                request["folder"] = json!(session.origin);
            }
            (request, holds, whole, told)
        };
        let deadline = Instant::now() + WAIT;
        let late = || Instant::now() > deadline;
        let answered = self.ask_mcp(request, &mut || stopping.load(Ordering::Acquire) || late());
        let why = match &answered {
            Ok(served) => match self.keep_notes(id, turn, run, served, whole) {
                Ok(()) => return served["enabled"] == true,
                Err(_) => "memory_failed",
            },
            // A Kernel that has no memory. A conversation that got notes from another one still
            // holds them.
            Err(error) if error.contains("unknown variant") && !holds => return false,
            Err(_) if stopping.load(Ordering::Acquire) => return false,
            Err(error) => match error.split_once(':') {
                Some((code, _)) if code.starts_with("memory_") => code,
                _ => "no_answer",
            },
        };
        if holds || (why.starts_with("memory_") && !told) {
            self.say_unread(id, turn, why, holds);
        }
        false
    }

    /// What `remember` asks: the Kernel checks the note and keeps it apart, and the thread names
    /// it. No card, and nobody to wait for.
    pub(super) fn propose_note(
        &self,
        id: &str,
        turn: usize,
        asked: &Value,
        gone: &mut dyn FnMut() -> bool,
    ) -> Answer {
        let mut request = {
            let state = self.state.lock().unwrap();
            let session = &state.sessions[id];
            let mut request = json!({"op": "memoryPropose", "session": id, "turn": turn,
                "engine": session.wire_engine(), "text": asked["text"],
                "user": asked["user"] == true});
            if !session.origin.as_os_str().is_empty() {
                request["folder"] = json!(session.origin);
            }
            request
        };
        if asked["replaces"].is_string() {
            request["replaces"] = asked["replaces"].clone();
        }
        let done = self.ask_mcp(request, gone)?;
        if done["new"] == true {
            let said = json!({"id": done["id"], "version": done["version"],
                "scope": if asked["user"] == true { "user" } else { "project" },
                "replaces": asked["replaces"], "sources": [], "sourcesKnown": false});
            let text = format!(
                "Note suggested: {} v{}",
                done["id"].as_str().unwrap_or_default(),
                done["version"]
            );
            self.tell(id, turn, PROPOSED, said, &text);
        }
        Ok(json!({"id": done["id"], "state": done["state"]}))
    }

    /// Writes the block where the runner reads it, and what the conversation holds once the
    /// message has left: on the disk first, for a daemon that dies meanwhile.
    fn keep_notes(
        &self,
        id: &str,
        turn: usize,
        run: &mut super::Turn,
        served: &Value,
        whole: bool,
    ) -> Result<(), String> {
        let Some(block) = served["block"].as_str() else {
            return Ok(());
        };
        let mut state = self.state.lock().unwrap();
        let session = state.sessions.get_mut(id).ok_or("Unknown Bash session")?;
        let path = session.runs.join(format!("{turn}.memory"));
        run.memory_file = Some(path.clone());
        os::private(OpenOptions::new().write(true).create_new(true))
            .open(&path)
            .and_then(|mut file| file.write_all(block.as_bytes()))
            .map_err(|error| error.to_string())?;
        session.leaving = Some(json!({
            "conversation": session.native_id, "engine": session.engine,
            "whole": whole, "notes": served["notes"],
            "added": served["added"], "withdrawn": served["withdrawn"],
        }));
        if let Err(error) = session.save(id) {
            session.leaving = None;
            return Err(error.to_string());
        }
        run.command.env(MEMORY_FILE, path);
        Ok(())
    }

    fn say_unread(&self, id: &str, turn: usize, why: &str, holds: bool) {
        let said = json!({"reason": why, "holds": holds});
        self.tell(id, turn, UNREAD, said, NOT_REREAD);
    }

    /// An event of the journal, and its line in the thread.
    pub(super) fn tell(&self, id: &str, turn: usize, kind: &str, said: Value, text: &str) {
        self.keep(id, turn, kind, said, Some(text));
    }

    /// An event of the journal, with its line in the thread when it has one.
    pub(super) fn keep(&self, id: &str, turn: usize, kind: &str, said: Value, text: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        state.sequence += 1;
        let (seq, at) = (state.sequence, now_millis());
        let Some(session) = state.sessions.get_mut(id) else {
            return;
        };
        session
            .turn_events
            .push(json!({"taskId": id, "kind": kind, "turn": turn, "seq": seq,
            "tsMs": at, "payload": said}));
        let Some(text) = text else {
            return;
        };
        let mut entry = notice(kind, turn, &json!(text));
        entry["tsMs"] = json!(at);
        session.entries.push(entry.clone());
        emit(
            &state,
            json!({"type": "entries", "taskId": id, "entries": [entry]}),
        );
    }
}

impl Session {
    /// Its engine as the Kernel names it.
    fn wire_engine(&self) -> &str {
        match self.engine.as_str() {
            ENGINE => "claude",
            engine => engine,
        }
    }

    /// The notes its conversation holds, and whether everything goes again: it is a new one, or
    /// it may have lost them.
    fn held_notes(&self) -> (Vec<Value>, bool) {
        let events = &self.turn_events;
        let Some(at) = events.iter().rposition(|event| event["kind"] == GIVEN) else {
            return (Vec::new(), true);
        };
        let given = &events[at]["payload"];
        if !self.resumable || given["conversation"] != self.native_id.as_str() {
            return (Vec::new(), true);
        }
        let lost = |event: &Value| {
            let kind = event["kind"].as_str();
            matches!(
                kind,
                Some(RESET | "conversation.edited" | "task.engine_changed")
            )
        };
        let notes = given["notes"].as_array().cloned().unwrap_or_default();
        (notes, events[at + 1..].iter().any(lost))
    }

    /// At the end of the running turn, before it is saved: the notes of a message that left are
    /// given, and a conversation cut or reduced may no longer hold any.
    pub(super) fn settle_notes(&mut self, id: &str, finished: &Finished, seq: &mut u64, at: u64) {
        let turn = self.turns;
        let mut tell = |events: &mut Vec<Value>, kind: &str, payload: Value| {
            *seq += 1;
            events.push(
                json!({"taskId": id, "kind": kind, "turn": turn, "seq": *seq,
                "tsMs": at, "payload": payload}),
            );
        };
        let leaving = self.leaving.take();
        if let Some(given) = leaving.filter(|_| sent(&self.runs.join(format!("{turn}.jsonl")))) {
            tell(&mut self.turn_events, GIVEN, given);
        }
        let why = match finished {
            _ if finished.compacted => "compacted",
            _ if finished.restarted => "restarted",
            _ if finished.error.is_some() || finished.refusal.is_some() => "failed",
            // Without a stop of its own, its runner or this daemon was killed.
            _ if matches!(finished.summary["stop"].as_str(), None | Some("stopped")) => "stopped",
            _ => return,
        };
        let last = self
            .turn_events
            .iter()
            .rfind(|event| [GIVEN, RESET].map(Value::from).contains(&event["kind"]));
        if last.is_some_and(|event| event["kind"] == GIVEN) {
            tell(&mut self.turn_events, RESET, json!({"reason": why}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "desk-notes";

    /// Plays a turn whose message left with the notes `held`.
    fn play(session: &mut Session, held: Value, finished: &Finished) {
        let mut seq = session.turns as u64 * 10;
        session.turns += 1;
        let journal = session.runs.join(format!("{}.jsonl", session.turns));
        fs::write(journal, "{\"role\": \"sent\"}\n").unwrap();
        session.leaving = Some(json!({"conversation": session.native_id, "notes": held}));
        session.settle_notes(ID, finished, &mut seq, 1);
        session.resumable = true;
    }

    fn ended(compacted: bool) -> Finished {
        Finished {
            summary: json!({"stop": "end_turn"}),
            compacted,
            ..Finished::default()
        }
    }

    #[test]
    fn a_reduced_conversation_gets_its_notes_again() {
        let (mut session, _cleanup) = fixture_session("notes-reduced");
        assert_eq!(session.held_notes(), (Vec::new(), true));
        let note = json!({"id": "m0000000a", "version": 1});
        play(&mut session, json!([note]), &ended(false));
        assert_eq!(session.held_notes(), (vec![note.clone()], false));
        play(&mut session, json!([note]), &ended(true));
        assert_eq!(session.held_notes(), (vec![note.clone()], true));
        play(&mut session, json!([note]), &ended(false));
        assert_eq!(session.held_notes(), (vec![note.clone()], false));
        // The row of the engine's own compaction, as the runner writes it.
        let journal = session.runs.join("row.jsonl");
        fs::write(&journal, "{\"role\": \"engine_compaction\", \"turn\": 1}\n").unwrap();
        let mut read = Finished::default();
        read.read_journal(&journal).unwrap();
        assert!(read.compacted);
        // Another conversation of the same session holds nothing.
        session.native_id = "another".into();
        assert_eq!(session.held_notes(), (Vec::new(), true));
    }

    #[test]
    fn a_message_that_did_not_leave_gives_nothing() {
        let (mut session, _cleanup) = fixture_session("notes-unsent");
        session.turns = 1;
        fs::write(session.runs.join("1.jsonl"), "{\"role\": \"input\"}\n").unwrap();
        session.leaving = Some(json!({"conversation": session.native_id, "notes": []}));
        session.settle_notes(ID, &Finished::cut(), &mut 1, 1);
        assert!(session.turn_events.is_empty() && session.leaving.is_none());
    }
}
