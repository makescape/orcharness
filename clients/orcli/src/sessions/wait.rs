//! Observe an existing task on a separate connection to its shared daemon.
use crate::client::CALL_LIMIT;
use crate::daemon::{Daemon, Incoming};
use crate::install::HarnessKind;
use crate::{harness, say, Options};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT: u32 = 120;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Idle,
    Closed,
    Failed,
    ActionNeeded,
    Unknown,
    Timeout,
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    status: Status,
    error: Option<String>,
}

impl Outcome {
    fn new(status: Status) -> Self {
        Self {
            status,
            error: None,
        }
    }

    fn exit_code(&self) -> u8 {
        match self.status {
            Status::Idle => 0,
            Status::Closed if self.error.is_none() => 0,
            Status::Closed | Status::Failed => 1,
            Status::ActionNeeded => 3,
            Status::Unknown => 4,
            Status::Timeout => 124,
        }
    }

    fn label(&self) -> &str {
        match self.status {
            Status::Idle => tr!("idle", "au repos"),
            Status::Closed => tr!("closed", "fermée"),
            Status::Failed => tr!("failed", "en échec"),
            Status::ActionNeeded => tr!("action needed", "action requise"),
            Status::Unknown => tr!("unknown session", "session inconnue"),
            Status::Timeout => tr!("timed out", "délai dépassé"),
        }
    }
}

pub fn run(options: &Options, id: &str) -> Result<u8, String> {
    let (harness, data) = harness(options)?;
    let (send, events) = channel();
    let selected = id.to_owned();
    let daemon = Daemon::attach(&harness, &data, move |incoming| {
        if let Incoming::Event(event) = incoming {
            if let Some(outcome) = event_outcome(&event, &selected) {
                let _ = send.send(outcome);
            }
        }
    })?;
    let timeout = Duration::from_secs(u64::from(options.timeout.unwrap_or(DEFAULT_TIMEOUT)));
    let outcome = observe(&daemon, &events, harness.kind, id, timeout)?;
    if options.json {
        say(json!({ "id": id, "status": outcome.status, "error": outcome.error }));
    } else {
        let label = outcome.label();
        match &outcome.error {
            Some(error) => say(format_args!("{id}\t{label}\t{error}")),
            None => say(format_args!("{id}\t{label}")),
        }
    }
    Ok(outcome.exit_code())
}

fn task_outcome(task: &Value) -> Option<Outcome> {
    let error = task["error"].as_str().map(str::to_owned);
    let status = match task["state"].as_str()? {
        "idle" if error.is_none() => Status::Idle,
        "idle" | "failed" => Status::Failed,
        "closed" => Status::Closed,
        _ => return None,
    };
    Some(Outcome { status, error })
}

fn event_outcome(event: &Value, id: &str) -> Option<Outcome> {
    match event["type"].as_str()? {
        "status" if event["taskId"] == id => task_outcome(event),
        "card" if event["card"]["taskId"] == id => Some(Outcome::new(Status::ActionNeeded)),
        "question" if event["question"]["taskId"] == id => Some(Outcome::new(Status::ActionNeeded)),
        _ => None,
    }
}

enum Read {
    Reply(Value),
    Finished(Outcome),
}

fn observe(
    daemon: &Daemon,
    events: &Receiver<Outcome>,
    kind: HarnessKind,
    id: &str,
    timeout: Duration,
) -> Result<Outcome, String> {
    let start = Instant::now();
    let remaining = || timeout.saturating_sub(start.elapsed());
    let lost = || tr!("connection lost", "connexion perdue").to_owned();
    let read = |method, params| {
        let reply = daemon.call_detached(method, params, CALL_LIMIT);
        let reply = reply.recv_timeout(remaining());
        // The daemon registers the subscription before taking the snapshot. Its reader
        // delivers earlier updates before releasing the reply to this caller.
        if let Ok(outcome) = events.try_recv() {
            return Ok(Read::Finished(outcome));
        }
        match reply {
            Ok(reply) => reply.map(Read::Reply),
            Err(RecvTimeoutError::Timeout) => Ok(Read::Finished(Outcome::new(Status::Timeout))),
            Err(RecvTimeoutError::Disconnected) => Err(lost()),
        }
    };
    let snapshot = match read("subscribe", json!({ "includeArchived": true }))? {
        Read::Reply(snapshot) => snapshot,
        Read::Finished(outcome) => return Ok(outcome),
    };
    let tasks = snapshot["tasks"].as_array().ok_or_else(|| {
        tr!(
            "invalid session snapshot",
            "instantané de sessions invalide"
        )
        .to_owned()
    })?;
    let task = tasks.iter().find(|task| task["taskId"] == id);
    if let Some(task) = task {
        if let Some(outcome) = task_outcome(task) {
            return Ok(outcome);
        }
        if !matches!(task["state"].as_str(), Some("starting" | "running")) {
            return Err(trf!(
                "invalid state for session {id}",
                "état invalide pour la session {id}"
            ));
        }
    }
    for field in ["cards", "questions"] {
        if snapshot[field]
            .as_array()
            .is_some_and(|pending| pending.iter().any(|entry| entry["taskId"] == id))
        {
            return Ok(Outcome::new(Status::ActionNeeded));
        }
    }
    if task.is_none() {
        // Kernel's snapshot omits sessions with no live runtime, including saved workers.
        if kind == HarnessKind::Kernel {
            let listing = match read("harness_sessions", json!({ "includeArchived": true }))? {
                Read::Reply(listing) => listing,
                Read::Finished(outcome) => return Ok(outcome),
            };
            let rows = listing.as_array().ok_or_else(|| {
                tr!("invalid session list", "liste de sessions invalide").to_owned()
            })?;
            if rows.iter().any(|row| row["taskId"] == id) {
                return Ok(Outcome::new(Status::Closed));
            }
        }
        // Bash restores its saved sessions into the snapshot.
        return Ok(Outcome::new(Status::Unknown));
    }
    match events.recv_timeout(remaining()) {
        Ok(outcome) => Ok(outcome),
        Err(RecvTimeoutError::Timeout) => Ok(Outcome::new(Status::Timeout)),
        Err(RecvTimeoutError::Disconnected) => Err(lost()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::daemon::tests::stdio_daemon;
    use std::fs;

    fn wait_on_fixture(
        kind: HarnessKind,
        before_snapshot: &[Value],
        snapshot: Value,
        listing: Value,
        timeout: Duration,
    ) -> Outcome {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let frames: String = before_snapshot
            .iter()
            .map(|event| format!("{}\n", json!({ "event": event })))
            .collect();
        fs::write(folder.join("frames.jsonl"), frames).unwrap();
        fs::write(folder.join("snapshot.json"), snapshot.to_string()).unwrap();
        fs::write(folder.join("listing.json"), listing.to_string()).unwrap();
        let (send, events) = channel();
        let daemon = stdio_daemon(
            folder,
            r#"
cd "$1" || exit 1
while IFS= read -r line; do
    id=${line#*'"id":'}
    id=${id%%,*}
    case "$line" in
        *'"method":"subscribe"'*'"includeArchived":true'*)
            cat frames.jsonl || exit 1
            result=$(cat snapshot.json) || exit 1 ;;
        *'"method":"harness_sessions"'*'"includeArchived":true'*)
            result=$(cat listing.json) || exit 1 ;;
        *) exit 1 ;;
    esac
    printf '{"id":%s,"result":%s}\n' "$id" "$result"
done
"#,
            move |event| {
                if let Some(outcome) = event_outcome(&event, "desk-target") {
                    send.send(outcome).unwrap();
                }
            },
        );
        observe(&daemon, &events, kind, "desk-target", timeout).unwrap()
    }

    #[test]
    fn consumes_the_selected_status_before_the_stale_subscribe_reply() {
        let snapshot = json!({ "tasks": [{ "taskId": "desk-target", "state": "idle" }] });
        let unrelated = json!({ "type": "status", "taskId": "desk-other", "state": "closed" });
        let running = json!({ "type": "status", "taskId": "desk-target", "state": "running" });
        for (state, error, expected, code) in [
            ("idle", None, Status::Idle, 0),
            ("idle", Some("turn failed"), Status::Failed, 1),
            ("closed", None, Status::Closed, 0),
            ("closed", Some("close failed"), Status::Closed, 1),
            ("failed", Some("engine failed"), Status::Failed, 1),
        ] {
            let outcome = wait_on_fixture(
                HarnessKind::Kernel,
                &[
                    unrelated.clone(),
                    running.clone(),
                    json!({ "type": "status", "taskId": "desk-target", "state": state, "error": error }),
                ],
                snapshot.clone(),
                Value::Null,
                Duration::from_secs(2),
            );
            assert_eq!(outcome.status, expected);
            assert_eq!(outcome.error.as_deref(), error);
            assert_eq!(outcome.exit_code(), code);
        }
    }

    #[test]
    fn returns_snapshot_states_for_existing_sessions_and_unknown_for_absent_ids() {
        let timeout = Duration::from_secs(2);
        for (tasks, listing, expected, code) in [
            (
                json!([{ "taskId": "desk-target", "state": "idle" }]),
                Value::Null,
                Status::Idle,
                0,
            ),
            (
                json!([]),
                json!([{ "taskId": "desk-target", "archived": true }]),
                Status::Closed,
                0,
            ),
            (json!([]), json!([]), Status::Unknown, 4),
        ] {
            let outcome = wait_on_fixture(
                HarnessKind::Kernel,
                &[],
                json!({ "tasks": tasks }),
                listing,
                timeout,
            );
            assert_eq!(outcome.status, expected);
            assert_eq!(outcome.exit_code(), code);
        }
    }

    #[test]
    fn action_needed_covers_pending_permissions_and_questions_from_the_selected_task() {
        let tasks = json!([{ "taskId": "desk-target", "state": "running" }]);
        let card = json!({ "taskId": "desk-target", "id": "p1" });
        let question = json!({ "taskId": "desk-target", "id": "q1" });
        for (events, snapshot) in [
            (vec![], json!({ "tasks": tasks, "cards": [card] })),
            (vec![], json!({ "tasks": tasks, "questions": [question] })),
            (
                vec![json!({ "type": "card", "card": card })],
                json!({ "tasks": tasks }),
            ),
            (
                vec![json!({ "type": "question", "question": question })],
                json!({ "tasks": tasks }),
            ),
        ] {
            let outcome = wait_on_fixture(
                HarnessKind::Kernel,
                &events,
                snapshot,
                Value::Null,
                Duration::from_secs(2),
            );
            assert_eq!(outcome.status, Status::ActionNeeded);
            assert_eq!(outcome.exit_code(), 3);
        }
    }

    #[test]
    fn unrelated_activity_cannot_satisfy_the_wait() {
        let outcome = wait_on_fixture(
            HarnessKind::Bash,
            &[json!({ "type": "card", "card": { "taskId": "desk-other" } })],
            json!({ "tasks": [{ "taskId": "desk-target", "state": "running" }] }),
            Value::Null,
            Duration::from_millis(150),
        );
        assert_eq!(outcome.status, Status::Timeout);
        assert_eq!(outcome.exit_code(), 124);
    }
}
