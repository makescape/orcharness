//! Durable turn outcomes for the daemon's session journal.

use super::*;

enum Outcome {
    Complete,
    Interrupted,
    Failed,
}

/// A successful exit code also covers Stop, and a result can precede
/// more tool calls. Require the runner's final, top-level summary.
#[derive(Default)]
pub(super) struct Evidence {
    result: bool,
    terminal: Option<Outcome>,
    pub(super) last_ms: Option<u64>,
}

impl Evidence {
    pub(super) fn observe(&mut self, entry: &Value, started: bool) {
        if let Some(at) = entry["ts_ms"].as_u64().filter(|at| *at > 0) {
            self.last_ms = Some(at);
        }
        if self.terminal.is_some() {
            self.incomplete();
            return;
        }
        if entry["agent"].is_object() {
            return;
        }
        match entry["role"].as_str() {
            Some(
                "start" | "restart" | "said" | "tool_start" | "tool" | "error" | "stop" | "refusal",
            ) => self.result = false,
            Some("result") => {
                self.result =
                    started && matches!(entry["is_error"], Value::Null | Value::Bool(false));
            }
            Some("summary") => {
                self.terminal = Some(match entry["stop"].as_str() {
                    Some("end_turn" | "stop_sequence") if self.result => Outcome::Complete,
                    Some("end_turn" | "stop_sequence" | "stopped" | "") | None => {
                        Outcome::Interrupted
                    }
                    Some(_) => Outcome::Failed,
                });
            }
            _ => {}
        }
    }

    pub(super) fn incomplete(&mut self) {
        self.terminal = Some(Outcome::Interrupted);
    }
}

impl Finished {
    pub(super) fn recover_failure(&mut self, journal: &Path) {
        if matches!(self.evidence.terminal, Some(Outcome::Failed)) {
            // Neither the stop value nor the path is suitable for a new diagnostic.
            self.error = Some(if self.summary["stop"] == "claude_error" {
                failure::from_stop("claude_error", journal)
            } else {
                "The Bash runner reported an unsuccessful end of turn.".into()
            });
        }
    }
}

impl Session {
    /// Save the receipt, usage, transcript and running=false in the same rename.
    /// An older record without one unambiguous start cannot prove a turn's end.
    pub(super) fn save_end(
        &mut self,
        id: &str,
        seq: &mut u64,
        at: u64,
        finished: &Finished,
    ) -> std::io::Result<()> {
        let turn = self.turns;
        let start = u32::try_from(turn)
            .ok()
            .filter(|n| *n > 0)
            .and_then(|n| self.original_start(n))
            .filter(|event| event["taskId"] == id)
            .and_then(|event| event["seq"].as_u64())
            .filter(|n| self.created < *n && *n <= *seq);
        let before = self.turn_events.len();
        if let Some(started) = start {
            let mut payload = json!({"startedSeq": started});
            let kind = if let Some(error) = &finished.error {
                payload["error"] = json!(error);
                if let Some(refusal) = &finished.refusal {
                    payload["refusal"] = refusal["refusal"].clone();
                }
                "turn.failed"
            } else if matches!(finished.evidence.terminal, Some(Outcome::Complete)) {
                "turn.finished"
            } else {
                "turn.interrupted"
            };
            *seq += 1;
            self.turn_events.push(json!({
                "taskId": id, "kind": kind, "turn": turn, "seq": *seq,
                "tsMs": at, "payload": payload,
            }));
        }
        if let Err(error) = self.save(id) {
            self.turn_events.truncate(before);
            return Err(error);
        }
        os::sync_dir(&self.runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "desk-terminal";

    fn open(data: &Path) -> Daemon {
        let runs = data.join(ID);
        if !runs.exists() {
            fs::create_dir(&runs).unwrap();
            fs::write(
                runs.join("session.json"),
                json!({
                    "taskId": ID, "created": 7, "createdMs": 1, "folder": runs,
                    "engine": "opencode", "turns": 0, "entries": [],
                })
                .to_string(),
            )
            .unwrap();
        }
        Daemon {
            org: Default::default(),
            data: data.to_owned(),
            state: Mutex::new(read_sessions(data).unwrap()),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        }
    }

    fn started(daemon: &Daemon, rows: &[Value]) -> u64 {
        let mut state = daemon.state.lock().unwrap();
        state.sequence += 1;
        let seq = state.sequence;
        let session = state.sessions.get_mut(ID).unwrap();
        session.turns += 1;
        let turn = session.turns;
        session.state = "running";
        session.turn_events.push(json!({
            "taskId": ID, "seq": seq, "turn": turn, "kind": "turn.started",
            "tsMs": 2, "payload": {"consigne":"A message"},
        }));
        session.entries.push(message("user", turn, "A message"));
        session.save(ID).unwrap();
        if !rows.is_empty() {
            write_test_journal(&session.runs.join(format!("{turn}.jsonl")), rows);
        }
        seq
    }

    fn receipts(daemon: &Daemon) -> Vec<Value> {
        journal(
            &daemon.state.lock().unwrap(),
            &json!({"taskId": ID, "kinds":["turn.finished", "turn.failed", "turn.interrupted"]}),
        )
        .unwrap()
    }

    fn rows(stop: &str) -> Vec<Value> {
        vec![
            json!({"role":"start", "backend":"opencode", "ts_ms":3}),
            json!({"role":"result", "text":"A reply", "total_cost_usd":0.04, "ts_ms":5}),
            json!({"role":"summary", "stop":stop, "ts_ms":6, "turns":1}),
        ]
    }

    #[test]
    fn two_finished_turns_keep_distinct_receipts_after_reopening() {
        let data = tempfile::tempdir().unwrap();
        let daemon = open(data.path());
        let mut starts = Vec::new();
        for turn in 1..=2 {
            starts.push(started(&daemon, &rows("end_turn")));
            let mut run = Finished::default();
            run.read_journal(&data.path().join(ID).join(format!("{turn}.jsonl")))
                .unwrap();
            daemon.finished(ID, turn, Ok(run));
        }
        let ends = receipts(&daemon);
        assert_eq!(ends.len(), 2);
        for (index, end) in ends.iter().rev().enumerate() {
            assert_eq!(end["kind"], "turn.finished");
            assert_eq!(end["turn"], index + 1);
            assert_eq!(end["payload"], json!({"startedSeq":starts[index]}));
            let seq = end["seq"].as_u64().unwrap();
            assert!(seq > starts[index]);
            assert!(starts.get(index + 1).is_none_or(|next| seq < *next));
        }
        drop(daemon);
        let reopened = open(data.path());
        assert_eq!(receipts(&reopened), ends);
        let costs = journal(
            &reopened.state.lock().unwrap(),
            &json!({"taskId": ID, "kind":"budget.usage"}),
        )
        .unwrap();
        assert_eq!(costs.len(), 2);
        for (cost, end) in costs.iter().zip(&ends) {
            assert_eq!(cost["turn"], end["turn"]);
            assert_eq!(cost["payload"]["added"]["usd"], 0.04);
            assert!(cost["seq"].as_u64() < end["seq"].as_u64());
        }
    }

    #[test]
    fn a_stop_before_the_runner_started_is_an_interruption() {
        let data = tempfile::tempdir().unwrap();
        let daemon = open(data.path());
        let seq = started(&daemon, &[]);
        daemon.finished(ID, 1, Ok(Finished::cut()));
        let ends = receipts(&daemon);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0]["kind"], "turn.interrupted");
        assert_eq!(ends[0]["payload"]["startedSeq"], seq);
        assert_eq!(receipts(&open(data.path())), ends);
    }

    #[test]
    fn recovery_needs_the_runners_terminal_summary_and_never_charges_twice() {
        for (journal, expected) in [
            (rows("end_turn"), "turn.finished"),
            (rows("stopped"), "turn.interrupted"),
            (rows("end_turn")[..2].to_vec(), "turn.interrupted"),
            (vec![], "turn.interrupted"),
        ] {
            let data = tempfile::tempdir().unwrap();
            let start = started(&open(data.path()), &journal);
            let recovered = open(data.path());
            let ends = receipts(&recovered);
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0]["kind"], expected);
            assert_eq!(ends[0]["payload"]["startedSeq"], start);
            let last = journal.last().map_or(json!(2), |e| e["ts_ms"].clone());
            assert_eq!(ends[0]["tsMs"], last);
            let usage = recovered.state.lock().unwrap().sessions[ID].usage.clone();
            assert_eq!(usage.len(), usize::from(!journal.is_empty()));
            let reopened = open(data.path());
            assert_eq!(receipts(&reopened), ends);
            assert_eq!(reopened.state.lock().unwrap().sessions[ID].usage, usage);
        }
    }

    #[test]
    fn neither_a_child_nor_a_partial_or_failed_result_proves_completion() {
        let mut child = rows("end_turn");
        child[1]["agent"] = json!({"batch":1, "n":1});
        let mut failed = rows("end_turn");
        failed[1]["is_error"] = json!(true);
        let mut no_summary = rows("end_turn");
        no_summary[2]["agent"] = json!({"batch":1, "n":1});
        let mut ongoing = rows("end_turn");
        ongoing.insert(2, json!({"role":"said", "text":"A reply"}));
        let mut extra = rows("end_turn");
        extra.push(json!({"role":"start"}));
        for journal in [child, failed, no_summary, ongoing, extra] {
            let data = tempfile::tempdir().unwrap();
            started(&open(data.path()), &journal);
            let recovered = open(data.path());
            assert_eq!(receipts(&recovered)[0]["kind"], "turn.interrupted");
        }
    }

    #[test]
    fn a_late_callback_cannot_reattribute_the_failure_or_end_the_next_turn() {
        let data = tempfile::tempdir().unwrap();
        let daemon = open(data.path());
        let start = started(&daemon, &[]);
        daemon.finished(ID, 1, Err("Engine unavailable".into()));
        daemon.finished(ID, 1, Ok(Finished::cut()));
        let next = started(&daemon, &[]);
        daemon.finished(ID, 1, Err("Late".into()));
        let ends = receipts(&daemon);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0]["kind"], "turn.failed");
        assert_eq!(
            ends[0]["payload"],
            json!({"startedSeq":start, "error":"Engine unavailable"})
        );
        assert_eq!(daemon.state.lock().unwrap().sessions[ID].state, "running");
        daemon.finished(ID, 2, Ok(Finished::cut()));
        let ends = receipts(&open(data.path()));
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0]["payload"]["startedSeq"], next);
        assert_eq!(ends[0]["kind"], "turn.interrupted");
    }

    #[test]
    fn recovery_preserves_the_structured_refusal_without_publishing_raw_errors() {
        for stop in ["claude_error", "model_error"] {
            let mut journal = rows(stop);
            journal.insert(
                1,
                json!({
                    "role":"refusal", "text":"Private message", "refusal":{"kind":"quota"}
                }),
            );
            journal[2]["is_error"] = json!(true);
            let data = tempfile::tempdir().unwrap();
            let start = started(&open(data.path()), &journal);
            let ends = receipts(&open(data.path()));
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0]["kind"], "turn.failed");
            let payload = &ends[0]["payload"];
            assert_eq!(payload["startedSeq"], start);
            assert_eq!(payload["refusal"], json!({"kind":"quota"}));
            let error = payload["error"].as_str().unwrap();
            assert_eq!(error.starts_with("Claude Code"), stop == "claude_error");
            assert!(!payload.to_string().contains("Private"));
            assert!(!error.contains('/'));
        }
    }

    #[test]
    fn saving_a_title_during_a_turn_does_not_change_its_start_or_duplicate_its_cost() {
        let data = tempfile::tempdir().unwrap();
        let daemon = open(data.path());
        let start = started(&daemon, &rows("stop_sequence"));
        {
            let mut state = daemon.state.lock().unwrap();
            let session = state.sessions.get_mut(ID).unwrap();
            session.title = Some("A title".into());
            session.add_usage(json!({
                "taskId":ID, "seq":start+1, "turn":1, "kind":"budget.usage",
                "payload":{"source":"session_title","usd":0.001},
            }));
            session.turn_events.push(json!({
                "taskId":ID, "seq":start+2, "turn":1, "kind":"task.title_set",
                "payload":{"title":"A title"},
            }));
            session.save(ID).unwrap();
        }
        for _ in 0..2 {
            let recovered = open(data.path());
            let ends = receipts(&recovered);
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0]["kind"], "turn.finished");
            assert_eq!(ends[0]["payload"]["startedSeq"], start);
            assert_eq!(ends[0]["seq"], start + 4);
            let state = recovered.state.lock().unwrap();
            let session = &state.sessions[ID];
            assert_eq!(session.title.as_deref(), Some("A title"));
            assert_eq!(session.usage.len(), 2);
            assert_eq!(session.usage[0]["payload"]["source"], "session_title");
            assert_eq!(session.usage[1]["payload"]["added"]["usd"], 0.04);
            assert_eq!(session.usage[1]["payload"]["usd"], 0.041);
        }
    }

    #[test]
    fn an_ambiguous_legacy_start_never_gets_a_new_success_receipt() {
        let data = tempfile::tempdir().unwrap();
        let daemon = open(data.path());
        started(&daemon, &rows("end_turn"));
        {
            let mut state = daemon.state.lock().unwrap();
            let session = state.sessions.get_mut(ID).unwrap();
            session.turn_events.push(session.turn_events[0].clone());
            session.save(ID).unwrap();
        }
        let recovered = open(data.path());
        assert!(receipts(&recovered).is_empty());
        assert_eq!(recovered.state.lock().unwrap().sessions[ID].turns, 1);
    }

    #[test]
    fn an_unwritten_receipt_is_not_visible_and_the_journal_recovers_it_once() {
        let data = tempfile::tempdir().unwrap();
        let daemon = open(data.path());
        let start = started(&daemon, &rows("end_turn"));
        let path = data.path().join(ID).join("1.jsonl");
        let mut finished = Finished::default();
        finished.read_journal(&path).unwrap();
        // The next rename cannot succeed. Leave the admitted record untouched.
        let mut state = daemon.state.lock().unwrap();
        state.sessions.get_mut(ID).unwrap().runs = path;
        drop(state);
        daemon.finished(ID, 1, Ok(finished));
        assert!(receipts(&daemon).is_empty());
        for _ in 0..2 {
            let recovered = open(data.path());
            let ends = receipts(&recovered);
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0]["payload"]["startedSeq"], start);
            assert_eq!(ends[0]["kind"], "turn.finished");
            assert_eq!(recovered.state.lock().unwrap().sessions[ID].usage.len(), 1);
        }
    }

    #[test]
    fn a_torn_summary_cannot_be_inferred_from_a_result() {
        let data = tempfile::tempdir().unwrap();
        started(&open(data.path()), &rows("end_turn")[..2]);
        let mut journal = OpenOptions::new()
            .append(true)
            .open(data.path().join(ID).join("1.jsonl"))
            .unwrap();
        journal
            .write_all(br#"{"role":"summary","stop":"end_turn""#)
            .unwrap();
        drop(journal);
        let recovered = open(data.path());
        let ends = receipts(&recovered);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0]["kind"], "turn.interrupted");
        assert_eq!(ends[0]["tsMs"], 5);
        assert_eq!(receipts(&open(data.path())), ends);
    }
}
