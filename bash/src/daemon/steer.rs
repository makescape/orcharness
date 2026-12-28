//! What a client asks of the turn that runs: a message for its engine (`harness_steer`), or the end
//! of one of its sub-agents (`harness_interrupt_agent`). Asked of the turn's process on a socket of
//! its own (`agent::control`), whose rows then tell the thread and the journal what became of it.
//! Neither touches the turn's place: no other turn starts, and nothing waits after it.

use super::*;
use crate::agent::control;
use orcharness_rpc::session::{
    InterruptAgent, InterruptAgentResult, InterruptAgentStatus, SteerResult, SteerStatus,
    SteerTurn, SteeringCapabilities,
};

/// The engines that read a message while they work. Grok answers one request a process, OpenCode
/// one message a run, and the Agent Client Protocol has no such message.
const STEERING: [&str; 2] = [ENGINE, "codex"];

pub(super) fn capabilities() -> SteeringCapabilities {
    SteeringCapabilities {
        steer_protocol: 1,
        steering_engines: STEERING.to_vec(),
    }
}

/// Where the turn's process listens (as `approval_socket`).
pub(super) fn socket(runs: &Path, turn: usize) -> PathBuf {
    approval_socket(runs, turn).with_extension("ctl")
}

/// `agents-3-1-2`, as `agent_entries` names a sub-agent: its place in turn 3.
fn stamp(id: &str, turn: usize) -> Option<Value> {
    let (batch, n) = id
        .strip_prefix(&format!("agents-{turn}-"))?
        .split_once('-')?;
    let number = |text: &str| text.parse::<u32>().ok().filter(|n| *n > 0);
    Some(json!({"batch": number(batch)?, "n": number(n)?}))
}

impl Daemon {
    /// Whether the turn `expected` of `task` works, not asked to stop.
    fn works(&self, task: &str, expected: u32) -> bool {
        let state = self.state.lock().unwrap();
        state.sessions.get(task).is_some_and(|session| {
            session.state == "running"
                && session.turns == expected as usize
                && !session.stopping.load(Ordering::Acquire)
        })
    }

    /// The engine of `task`, and the socket of its turn `expected`.
    fn turn_of(&self, task: &str, expected: u32) -> Result<(String, PathBuf), String> {
        let state = self.state.lock().unwrap();
        let session = state.sessions.get(task).ok_or("Unknown Bash session")?;
        let socket = socket(&session.runs, expected as usize);
        Ok((session.engine.clone(), socket))
    }

    pub(super) fn steer(&self, params: &Value) -> Answer {
        let call: SteerTurn =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        let text = &call.text;
        if text.trim().is_empty() || text.len() > 16 * 1024 || text.contains('\0') {
            return Err("steering message empty or over 16 KiB, or a null character".into());
        }
        let (engine, socket) = self.turn_of(task_id(params)?, call.expected_turn)?;
        let refused = |status| Ok(json!(SteerResult { status }));
        if !STEERING.contains(&engine.as_str()) {
            return refused(SteerStatus::Unsupported);
        }
        let works = || self.works(&call.task_id, call.expected_turn);
        if !works() {
            return refused(SteerStatus::Unavailable);
        }
        match control::ask(&socket, &json!({"op": "steer", "text": text}), works) {
            Some(Ok(answer)) => Ok(answer),
            // It left, and nobody said what became of it.
            Some(Err(_)) => refused(SteerStatus::Uncertain),
            None if works() => refused(SteerStatus::Busy),
            None => refused(SteerStatus::Unavailable),
        }
    }

    pub(super) fn interrupt_agent(&self, params: &Value) -> Answer {
        let call: InterruptAgent =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        let id = &call.agent_id;
        if id.is_empty() || id.len() > 1024 || id.contains('\0') || call.expected_turn == 0 {
            return Err("invalid subagent identifier or turn number".into());
        }
        let (_, socket) = self.turn_of(task_id(params)?, call.expected_turn)?;
        let refused = |reason: &str| {
            Ok(json!(InterruptAgentResult {
                status: InterruptAgentStatus::NotRunning,
                reason: Some(reason.into()),
            }))
        };
        let works = || self.works(&call.task_id, call.expected_turn);
        if !works() {
            return refused("no active subagent in this turn");
        }
        let Some(stamp) = stamp(id, call.expected_turn as usize) else {
            return refused(control::NOT_RUNNING);
        };
        match control::ask(&socket, &json!({"op": "stop_agent", "agent": stamp}), works) {
            Some(Ok(answer)) => match answer["error"].as_str() {
                Some(error) => Err(format!("Bash could not stop this subagent: {error}")),
                None => Ok(answer),
            },
            Some(Err(error)) => Err(format!(
                "Bash cannot tell whether this subagent was stopped: {error}"
            )),
            None => refused(control::NOT_RUNNING),
        }
    }
}

/// What the journal of the session says of a row of the turn's process, as the Kernel's does:
/// the event and its payload. `steered`: the sequence of the turn's message of that rank.
pub(super) fn event(
    turn: usize,
    row: &Value,
    steered: impl Fn(usize) -> Option<Value>,
) -> Option<(&'static str, Value)> {
    if row["role"] == "agent_stop" {
        let call = format!("agents-{turn}-{}", row["agent"]["batch"]);
        let id = format!("{call}-{}", row["agent"]["n"]);
        let payload = json!({"agentId": id, "toolId": call, "by": "user"});
        return Some(("agent.interrupt_requested", payload));
    }
    if row["role"] != "steer" {
        return None;
    }
    // Which message, among those the engine took.
    let message = || steered(row["n"].as_u64()? as usize);
    Some(match row["step"].as_str()? {
        "requested" => ("turn.steer_requested", json!({"text": row["text"]})),
        "steered" => (
            "turn.steered",
            json!({"text": row["text"], "pendingConfirmation": true}),
        ),
        "confirmed" => ("turn.steer_confirmed", json!({"messageSeq": message()?})),
        "unconfirmed" => (
            "turn.steer_unconfirmed",
            json!({"messageSeq": message()?, "preview": row["preview"]}),
        ),
        "refused" => {
            let mut payload = json!({"status": row["status"]});
            if row["preview"].is_string() {
                payload["preview"] = row["preview"].clone();
            }
            ("turn.steer_refused", payload)
        }
        _ => return None,
    })
}

/// What the thread shows of it: the user's message once the engine took it, and one whose
/// delivery nothing confirms.
pub(super) fn entries(turn: usize, row: &Value) -> Vec<Value> {
    let kind = match row["step"].as_str() {
        Some("steered") => {
            let text = row["text"].as_str().unwrap_or_default();
            return vec![message("user", turn, text)];
        }
        Some("unconfirmed") => "turn.steer_unconfirmed",
        Some("refused") if row["preview"].is_string() => "turn.steer_refused",
        _ => return Vec::new(),
    };
    let preview = row["preview"].as_str().unwrap_or_default();
    let text = format!("Delivery unconfirmed for follow-up “{preview}”. It will not be resent.");
    vec![
        json!({"role": "system", "turn": turn, "content": [{"type": "notice", "kind": kind, "text": text}]}),
    ]
}

impl Session {
    /// Keeps what `row` tells the journal of the session.
    pub(super) fn record(&mut self, id: &str, turn: usize, row: &Value, seq: &mut u64) {
        let steered = |n: usize| {
            let taken = self.turn_events.iter();
            let mut taken =
                taken.filter(|event| event["kind"] == "turn.steered" && event["turn"] == turn);
            taken
                .nth(n.checked_sub(1)?)
                .map(|event| event["seq"].clone())
        };
        let Some((kind, payload)) = event(turn, row, steered) else {
            return;
        };
        *seq += 1;
        let at = row["ts_ms"].as_u64().unwrap_or_else(now_millis);
        self.turn_events.push(json!({
            "taskId": id, "kind": kind, "seq": *seq, "turn": turn, "tsMs": at, "payload": payload,
        }));
    }

    /// Takes away what the rows of `turn` tell again, for a daemon that reads them after a crash:
    /// the turn keeps its message, and the change of engine before it.
    pub(super) fn before_rows(&mut self, turn: usize) {
        let of_rows = |kind: &Value| {
            let kind = kind.as_str().unwrap_or_default();
            kind.starts_with("turn.steer") || kind == "agent.interrupt_requested"
        };
        self.turn_events
            .retain(|event| event["turn"] != turn || !of_rows(&event["kind"]));
        let mut asked = false;
        self.entries.retain(|entry| {
            let block = &entry["content"][0];
            entry["turn"] != turn
                || match entry["role"].as_str() {
                    Some("system") => block["type"] != "agent" && !of_rows(&block["kind"]),
                    // The first is the turn's own, the others came while it worked.
                    Some("user") => block["type"] == "text" && !std::mem::replace(&mut asked, true),
                    _ => false,
                }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sub_agent_is_named_by_its_turn() {
        assert_eq!(stamp("agents-3-1-2", 3), Some(json!({"batch": 1, "n": 2})));
        for other in [
            "agents-2-1-2",
            "agents-3-1",
            "agents-3-1-2-4",
            "agents-3-0-1",
            "agents-3-+-1",
            "x",
        ] {
            assert_eq!(stamp(other, 3), None, "{other}");
        }
    }

    /// The Kernel's events and entries, so that a client reads both harnesses alike, live and
    /// from a daemon that starts again after a crash.
    #[test]
    fn a_message_during_a_turn_is_told_as_the_kernel_tells_it() {
        let (mut session, _guard) = fixture_session("steer-rows");
        let data = tempfile::tempdir().unwrap();
        session.runs = data.path().join("steered");
        fs::create_dir(&session.runs).unwrap();
        (session.turns, session.state) = (2, "running");
        session.entries = vec![message("user", 2, "Go")];
        let rows = [
            json!({"role": "start"}),
            json!({"role": "tool_start", "call": 1, "command": "bun test"}),
            json!({"role": "steer", "step": "requested", "text": "Focus"}),
            json!({"role": "steer", "step": "steered", "n": 1, "text": "Focus"}),
            json!({"role": "steer", "step": "requested", "text": "Late"}),
            json!({"role": "steer", "step": "refused", "status": "rejected"}),
            json!({"role": "steer", "step": "requested", "text": "And this"}),
            json!({"role": "steer", "step": "steered", "n": 2, "text": "And this"}),
            json!({"role": "agent_stop", "agent": {"batch": 1, "n": 2}}),
            json!({"role": "steer", "step": "confirmed", "n": 1}),
            json!({"role": "steer", "step": "unconfirmed", "n": 2, "preview": "And this"}),
        ];
        let mut seq = 10;
        for row in &rows {
            session.record("steered", 2, row, &mut seq);
            session.entries.extend(progress_entries(2, row));
        }
        let kinds = |session: &Session| {
            let events = session.turn_events.iter();
            let brief = events.map(|event| {
                format!(
                    "{} {}",
                    event["kind"].as_str().unwrap(),
                    event["payload"]["messageSeq"]
                )
            });
            brief
                .map(|text| text.replace(" null", ""))
                .collect::<Vec<_>>()
        };
        let first = session.turn_events[1]["seq"].clone();
        let expected = [
            "turn.steer_requested".to_owned(),
            "turn.steered".into(),
            "turn.steer_requested".into(),
            "turn.steer_refused".into(),
            "turn.steer_requested".into(),
            "turn.steered".into(),
            "agent.interrupt_requested".into(),
            format!("turn.steer_confirmed {first}"),
        ];
        assert_eq!(kinds(&session)[..8], expected);
        assert_eq!(
            session.turn_events[6]["payload"],
            json!({"agentId": "agents-2-1-2", "toolId": "agents-2-1", "by": "user"})
        );
        assert_eq!(session.turn_events[8]["payload"]["preview"], "And this");
        let texts: Vec<_> = session
            .entries
            .iter()
            .map(|entry| entry["content"][0]["text"].clone())
            .collect();
        assert_eq!(texts[0], "Go");
        assert_eq!(
            (&texts[2], &texts[3]),
            (&json!("Focus"), &json!("And this"))
        );
        assert!(
            texts[4]
                .as_str()
                .unwrap()
                .contains("“And this”. It will not be resent")
        );

        // A daemon that starts again after a crash tells the same, once.
        let (entries, events) = (session.entries.clone(), session.turn_events.len());
        session.save("steered").unwrap();
        write_test_journal(&session.runs.join("2.jsonl"), &rows);
        let again = read_sessions(data.path()).unwrap();
        let again = &again.sessions["steered"];
        let untimed = |entry: &Value| entry["content"].clone();
        assert_eq!(
            again.entries[..entries.len()]
                .iter()
                .map(untimed)
                .collect::<Vec<_>>(),
            entries.iter().map(untimed).collect::<Vec<_>>()
        );
        assert_eq!(again.turn_events.len(), events);

        // Another engine takes the conversation over: each message stays the user's own words.
        write_test_journal(
            &session.runs.join("2.jsonl"),
            &[json!({"role": "input", "text": "Go, whole"})],
        );
        let handed = session.handoff("codex", 10).unwrap();
        assert!(
            handed.contains("Go, whole") && handed.contains("Focus") && handed.contains("And this")
        );
        assert_eq!(handed.matches("Go, whole").count(), 1);
    }
}
