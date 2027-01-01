//! What the window receives from the harness, over one `ipc::Channel`:
//! transcript entries projected from committed journal events, task states
//! and permission cards. Nothing reaches the window before the journal has it,
//! except `Delta`: text as the model writes it, which the committed entry replaces.
use orcharness_kernel_core::engine::DeltaKind;
use orcharness_kernel_core::permissions::Card;
use orcharness_kernel_core::questions::QuestionRequest;
use orcharness_kernel_core::EventSink;
use orcharness_kernel_store::journal::Event;
use orcharness_kernel_store::transcript::{Entry, Projector};
use serde::Serialize;
use std::collections::HashMap;
#[cfg(feature = "orchestration")]
use std::sync::{mpsc::SyncSender, Arc, OnceLock, Weak};
use std::sync::{Mutex, MutexGuard};

pub use orcharness_rpc::session::TaskState;

/// Versioned wire contract, mirrored by `src/platform/harness.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Update {
    /// Entries of one journal event; `seq` lets the window skip what a
    /// transcript it loaded already holds.
    Entries {
        /// Task receiving these entries.
        task_id: String,
        /// Journal sequence that produced the entries.
        seq: i64,
        /// Entries to append in transcript order.
        entries: Vec<Entry>,
    },
    /// Reload the transcript after a checkpoint changed which turns it contains.
    TranscriptChanged {
        /// Task whose transcript changed.
        task_id: String,
        /// Journal sequence of the checkpoint edit.
        seq: i64,
        /// Turn affected by the checkpoint edit.
        turn: u32,
        /// Whether the operation took the task back rather than replaying a turn.
        reverted: bool,
    },
    /// The title or archive state of a session changed.
    SessionMetadataChanged {
        /// Task whose metadata changed.
        task_id: String,
        /// Sequence of the metadata change in the journal.
        seq: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        /// New title when this update sets one.
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        /// New archive state when this update sets it.
        archived: Option<bool>,
    },
    /// A preview, not journaled: lost with the window, and the entry follows.
    Delta {
        /// Task this preview belongs to.
        task_id: String,
        /// Transcript channel the preview updates.
        kind: DeltaKind,
        /// Preview text appended to that channel.
        text: String,
    },
    /// An in-memory task state transition.
    Status {
        /// Task that changed state.
        task_id: String,
        /// State after the transition.
        state: TaskState,
        /// Failure detail, when the transition carries one.
        error: Option<String>,
    },
    /// A request for the user's permission is pending.
    Card {
        /// Approval card opened for the task.
        card: Card,
    },
    /// A pending approval card was resolved.
    CardClosed {
        /// Task that opened the approval card.
        task_id: String,
        /// Identifier of the card to dismiss.
        card_id: String,
    },
    /// A task is waiting for a user answer.
    Question {
        /// Question to display and answer.
        question: QuestionRequest,
    },
    /// A pending question was resolved or dismissed.
    QuestionClosed {
        /// Task that asked the question.
        task_id: String,
        /// Identifier of the question to dismiss.
        question_id: String,
    },
    /// A journal event a client counts as the task goes, as it was committed: what a model
    /// call used and cost (`budget.usage`, `engine.*.usage`), tools and nested calls. A
    /// client shows the task's context and tools live instead of reading the journal
    /// after each turn. One it does not know is ignored.
    Activity {
        /// Task that produced this activity.
        task_id: String,
        /// Sequence in the committed journal.
        seq: i64,
        /// Journal event kind.
        kind: String,
        /// Display fields from the event, with the event's own schema.
        payload: serde_json::Value,
    },
}

/// The journal events sent as [`Update::Activity`].
fn is_activity(kind: &str) -> bool {
    kind == "budget.usage"
        || matches!(
            kind,
            "tool.requested" | "kernel.exec" | "host.call" | "host.result"
        )
        || matches!(kind, "engine.claude.init" | "engine.claude.model_ran")
        || matches!(
            kind,
            "worker.spawned" | "plan.declared" | "plan.node" | "plan.held" | "plan.proposed"
        )
        || (kind.starts_with("engine.") && kind.ends_with(".usage"))
}

/// Activity is broadcast to other windows too. Never relay arbitrary call arguments,
/// page paths, command text, result bodies or errors as subtool metadata.
fn activity_payload(event: &Event) -> serde_json::Value {
    use serde_json::json;
    let p = &event.payload;
    match event.kind.as_str() {
        "engine.claude.init" => json!({"model":p["model"]}),
        "kernel.exec" => json!({"toolId":p["toolId"], "requestSeq":p["requestSeq"]}),
        "host.call" | "host.result" => {
            let method = p["method"]
                .as_str()
                .filter(|m| orcharness_kernel_core::permissions::HOST_METHODS.contains(m))
                .unwrap_or("unknown");
            let mut shown = json!({"method":method});
            if event.kind == "host.result" {
                shown["ok"] = json!(p["ok"].as_bool());
                let key = match method {
                    "web.search" => "count",
                    "web.fetch" => "status",
                    _ => return shown,
                };
                if let Some(value) = p["summary"][key].as_u64() {
                    shown["summary"][key] = json!(value);
                }
            } else if method == "web.fetch" {
                if let Some(url) = p["params"]["url"]
                    .as_str()
                    .and_then(|url| url::Url::parse(url).ok())
                    .filter(|url| matches!(url.scheme(), "http" | "https"))
                {
                    shown["params"]["url"] = json!(url.origin().ascii_serialization());
                }
            } else if method == "mcp.call" {
                // Which tool runs, never what it is given. The model writes both words: only
                // what looks like a name passes.
                let name = |key: &str| p["params"][key].as_str().filter(|name| is_name(name));
                if let (Some(server), Some(tool)) = (name("server"), name("tool")) {
                    shown["params"] = json!({"server":server, "tool":tool});
                }
            }
            shown
        }
        _ => p.clone(),
    }
}

/// What an MCP server or one of its tools is called.
fn is_name(text: &str) -> bool {
    // host.call precedes tool resolution. Apply the MCP redact::looks_secret
    // rules to both names, including prefixes the journal allows in free text.
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_",
        "rk_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "AKIA",
        "ASIA",
        "AIza",
        "ya29.",
        "eyJ",
        "npm_",
        "hf_",
    ];
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !(text.len() >= 12 && PREFIXES.iter().any(|prefix| text.starts_with(prefix)))
        && !(text.len() >= 32
            && !text.contains('.')
            && text.bytes().any(|b| b.is_ascii_digit())
            && text.bytes().any(|b| b.is_ascii_alphabetic()))
}

/// Where updates go: the window's channel, or the socket of `orcharness-kernel-server`. False once it is gone.
pub type Sink = Box<dyn Fn(Update) -> bool + Send>;

/// Holds the clients' channels and the per-task projection of the journal.
#[derive(Default)]
pub struct Hub {
    /// One channel per client, by its key: every client of a daemon's socket gets the
    /// updates (several orcli sessions on one data folder).
    channels: Mutex<Vec<(usize, Sink)>>,
    projectors: Mutex<HashMap<String, Projector>>,
    #[cfg(feature = "orchestration")]
    mission_wake: OnceLock<Weak<SyncSender<()>>>,
}

/// A panic elsewhere must not stop publication: the data under the lock stays usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Hub {
    #[cfg(feature = "orchestration")]
    pub(crate) fn set_mission_wake(&self, wake: &Arc<SyncSender<()>>) {
        assert!(self.mission_wake.set(Arc::downgrade(wake)).is_ok());
    }

    /// The window's channel (key 0): a reloaded window brings a new one, the old one is dropped.
    pub fn subscribe(&self, channel: impl Fn(Update) -> bool + Send + 'static) {
        self.subscribe_as(0, channel);
    }

    /// The channel of the client `key`, beside those of the other clients: a client that
    /// subscribes again replaces its own channel only.
    pub fn subscribe_as(&self, key: usize, channel: impl Fn(Update) -> bool + Send + 'static) {
        let mut channels = lock(&self.channels);
        channels.retain(|(held, _)| *held != key);
        channels.push((key, Box::new(channel)));
    }

    pub(crate) fn unsubscribe(&self, key: usize) {
        lock(&self.channels).retain(|(held, _)| *held != key);
    }

    pub(crate) fn has_subscribers(&self) -> bool {
        !lock(&self.channels).is_empty()
    }

    /// Best effort, to every client: one whose channel is gone is dropped. Without a
    /// client, the journal still holds everything and the next subscription reloads the
    /// transcript from it.
    pub fn send(&self, update: Update) {
        lock(&self.channels).retain(|(_, open)| open(update.clone()));
    }

    pub(crate) fn forget_task(&self, task_id: &str) {
        lock(&self.projectors).remove(task_id);
    }
}

impl EventSink for Hub {
    fn delta(&self, task_id: &str, kind: DeltaKind, text: &str) {
        self.send(Update::Delta {
            task_id: task_id.to_owned(),
            kind,
            text: text.to_owned(),
        });
    }

    fn publish(&self, event: &Event) {
        #[cfg(feature = "orchestration")]
        if let Some(wake) = self
            .mission_wake
            .get()
            .filter(|_| crate::mission_reconciliation::is_trigger(event))
            .and_then(Weak::upgrade)
        {
            let _ = wake.try_send(());
        }

        if let Some((turn, reverted)) = orcharness_kernel_store::turn_edits::change(event) {
            lock(&self.projectors).remove(&event.task_id);
            self.send(Update::TranscriptChanged {
                task_id: event.task_id.clone(),
                seq: event.seq,
                turn,
                reverted,
            });
            return;
        }
        let (title, archived) = match event.kind.as_str() {
            "task.title_set" => (event.payload["title"].as_str().map(str::to_owned), None),
            "task.archive_set" => (None, event.payload["archived"].as_bool()),
            _ => (None, None),
        };
        if title.is_some() || archived.is_some() {
            self.send(Update::SessionMetadataChanged {
                task_id: event.task_id.clone(),
                seq: event.seq,
                title,
                archived,
            });
        }
        if is_activity(&event.kind) {
            self.send(Update::Activity {
                task_id: event.task_id.clone(),
                seq: event.seq,
                kind: event.kind.clone(),
                payload: activity_payload(event),
            });
        }

        let entries = {
            let mut projectors = lock(&self.projectors);
            let entries = projectors
                .entry(event.task_id.clone())
                .or_default()
                .project(event);
            if event.kind == "task.closed" {
                projectors.remove(&event.task_id);
            }
            entries
        };
        if !entries.is_empty() {
            self.send(Update::Entries {
                task_id: event.task_id.clone(),
                seq: event.seq,
                entries,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn updates_match_the_frontend_wire_contract() {
        let status = serde_json::to_value(Update::Status {
            task_id: "desk-1".into(),
            state: TaskState::Idle,
            error: None,
        })
        .unwrap();
        assert_eq!(
            status,
            json!({ "type": "status", "taskId": "desk-1", "state": "idle", "error": null })
        );
        let delta = serde_json::to_value(Update::Delta {
            task_id: "desk-1".into(),
            kind: DeltaKind::Reasoning,
            text: "Je ".into(),
        })
        .unwrap();
        assert_eq!(
            delta,
            json!({ "type": "delta", "taskId": "desk-1", "kind": "reasoning", "text": "Je " })
        );
        let closed = serde_json::to_value(Update::CardClosed {
            task_id: "desk-1".into(),
            card_id: "card-3".into(),
        })
        .unwrap();
        assert_eq!(
            closed,
            json!({ "type": "cardClosed", "taskId": "desk-1", "cardId": "card-3" })
        );
    }

    /// Two orcli sessions on one daemon: both get every update, a client that subscribes
    /// again replaces only its own channel, and a gone one is dropped.
    #[test]
    fn every_client_gets_the_updates_and_resubscribing_replaces_only_its_own() {
        let hub = Hub::default();
        let (first, from_first) = std::sync::mpsc::channel();
        let (second, from_second) = std::sync::mpsc::channel();
        let (again, from_again) = std::sync::mpsc::channel();
        hub.subscribe_as(1, move |update| first.send(update).is_ok());
        hub.subscribe_as(2, move |update| second.send(update).is_ok());
        let delta = |text: &str| Update::Delta {
            task_id: "desk-1".into(),
            kind: DeltaKind::Text,
            text: text.into(),
        };
        let text = |update: Update| match update {
            Update::Delta { text, .. } => text,
            other => panic!("{other:?}"),
        };
        hub.send(delta("a"));
        assert_eq!(text(from_first.try_recv().unwrap()), "a");
        assert_eq!(text(from_second.try_recv().unwrap()), "a");
        hub.subscribe_as(1, move |update| again.send(update).is_ok());
        drop(from_second);
        hub.send(delta("b"));
        assert!(from_first.try_recv().is_err());
        assert_eq!(text(from_again.try_recv().unwrap()), "b");
        assert_eq!(lock(&hub.channels).len(), 1);
    }

    #[test]
    fn a_committed_plan_reaches_the_client_as_one_plan_block() {
        let hub = Hub::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        hub.subscribe(move |update| sender.send(update).is_ok());
        hub.publish(&Event {
            seq: 1,
            ts_ms: 0,
            task_id: "desk-1".into(),
            turn: Some(1),
            kind: "engine.plan".into(),
            payload: json!({"text": "# Plan"}),
        });
        let update = serde_json::to_value(receiver.try_recv().unwrap()).unwrap();
        assert_eq!(update["type"], "entries");
        assert_eq!(update["entries"][0]["role"], "assistant");
        assert_eq!(
            update["entries"][0]["content"],
            json!([{"type": "plan", "text": "# Plan"}])
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn run_code_preserves_optional_titles_in_live_and_stored_tool_uses() {
        use orcharness_kernel_core::engine::{tool_input_schema, EngineStep, ScriptedEngine};
        use orcharness_kernel_core::permissions::{Decision, PermissionMode, StaticApprover};
        use orcharness_kernel_core::{Harness, HarnessConfig};
        use orcharness_kernel_store::transcript;
        use std::sync::Arc;

        let schema = tool_input_schema();
        assert_eq!(schema["required"], json!(["code"]));
        assert_eq!(schema["properties"]["title"]["type"], "string");
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let hub = Arc::new(Hub::default());
        let (sender, receiver) = std::sync::mpsc::channel();
        hub.subscribe(move |update| sender.send(update).is_ok());
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            hub,
        )
        .unwrap();
        let mut task = harness.create_task_in_folder(&project, "desk-1").unwrap();
        harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
        let inputs = [
            json!({"code": "1 + 1", "title": "Compute the sum"}),
            json!({"code": "2 + 2"}),
        ];
        let mut engine = ScriptedEngine::new(
            inputs
                .iter()
                .enumerate()
                .map(|(i, input)| EngineStep::UseTool {
                    id: format!("cell-{i}"),
                    name: "run_code".into(),
                    input: input.clone(),
                })
                .collect(),
        );
        let summary = harness
            .run_turn(&mut task, "Calculate", &mut engine)
            .unwrap();
        assert_eq!((summary.executed, summary.denied), (2, 0));

        let live = receiver
            .try_iter()
            .filter_map(|update| match update {
                Update::Entries { entries, .. } => Some(entries),
                _ => None,
            })
            .flatten();
        let path = transcript::path(harness.transcripts().dir(), &task.id).unwrap();
        let stored = std::fs::read_to_string(path).unwrap();
        let stored = stored
            .lines()
            .map(|line| serde_json::from_str::<Entry>(line).unwrap());
        for entries in [live.collect::<Vec<_>>(), stored.collect()] {
            let actual: Vec<_> = entries
                .into_iter()
                .flat_map(|entry| entry.content)
                .filter_map(|block| match block {
                    transcript::Block::ToolUse { name, input, .. } if name == "run_code" => {
                        Some(input)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(actual, inputs);
        }
        harness.close_task(task).unwrap();
    }

    #[test]
    fn cell_activity_shares_only_the_parent_method_host_and_result_counters() {
        let hub = Hub::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        hub.subscribe(move |update| sender.send(update).is_ok());
        let events = [
            (
                "kernel.exec",
                json!({"toolId":"c1","requestSeq":7,"code":"private"}),
            ),
            (
                "host.call",
                json!({"method":"web.fetch","params":{"url":"https://example.org/private?hidden=1"}}),
            ),
            (
                "host.result",
                json!({"method":"web.fetch","ok":true,"summary":{"status":200,"private":"private"}}),
            ),
            (
                "host.call",
                json!({"method":"web.search","params":{"query":"private"}}),
            ),
            (
                "host.result",
                json!({"method":"web.search","ok":true,"summary":{"count":5}}),
            ),
            (
                "host.call",
                json!({"method":"fs.write","params":{"text":"private"}}),
            ),
            (
                "host.result",
                json!({"method":"fs.write","ok":false,"error":"private"}),
            ),
            (
                "host.call",
                json!({"method":"mcp.call","params":{"server":"docs","tool":"read_page","arguments":{"path":"private"}}}),
            ),
            // The words are the model's: what is no name stays here.
            (
                "host.call",
                json!({"method":"mcp.call","params":{"server":"docs","tool":"read private/file"}}),
            ),
            (
                "host.call",
                json!({"method":"mcp.call","params":{"server":"docs","tool":"sk_test_example"}}),
            ),
            (
                "host.call",
                json!({"method":"mcp.call","params":{"server":"a1".repeat(16),"tool":"read_page"}}),
            ),
        ];
        for (i, (kind, payload)) in events.into_iter().enumerate() {
            hub.publish(&Event {
                task_id: "desk-1".into(),
                seq: i as i64 + 8,
                turn: Some(1),
                ts_ms: 0,
                kind: kind.into(),
                payload,
            });
        }
        let actual: Vec<_> = receiver
            .try_iter()
            .map(|event| {
                let Update::Activity {
                    seq,
                    task_id,
                    kind,
                    payload,
                } = event
                else {
                    panic!("unexpected transcript entry for a nested call")
                };
                assert_eq!(task_id, "desk-1");
                json!([seq, kind, payload])
            })
            .collect();
        assert_eq!(
            actual,
            [
                json!([8,"kernel.exec",{"toolId":"c1","requestSeq":7}]),
                json!([9,"host.call",{"method":"web.fetch","params":{"url":"https://example.org"}}]),
                json!([10,"host.result",{"method":"web.fetch","ok":true,"summary":{"status":200}}]),
                json!([11,"host.call",{"method":"web.search"}]),
                json!([12,"host.result",{"method":"web.search","ok":true,"summary":{"count":5}}]),
                json!([13,"host.call",{"method":"fs.write"}]),
                json!([14,"host.result",{"method":"fs.write","ok":false}]),
                json!([15,"host.call",{"method":"mcp.call","params":{"server":"docs","tool":"read_page"}}]),
                json!([16,"host.call",{"method":"mcp.call"}]),
                json!([17,"host.call",{"method":"mcp.call"}]),
                json!([18,"host.call",{"method":"mcp.call"}]),
            ]
        );
    }

    /// Usage and tool requests reach the client as they are committed.
    #[test]
    fn activity_sends_usage_tools_and_the_claude_model_without_session_metadata() {
        let hub = Hub::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        hub.subscribe(move |update| sender.send(update).is_ok());
        let event = |seq, kind: &str, payload| Event {
            seq,
            ts_ms: 0,
            task_id: "desk-1".into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        };
        hub.publish(&event(
            3,
            "budget.usage",
            json!({ "tokens": 120, "usd": 0.01 }),
        ));
        hub.publish(&event(
            4,
            "engine.codex.usage",
            json!({ "modelContextWindow": 475000 }),
        ));
        hub.publish(&event(
            5,
            "engine.codex.isolation",
            json!({ "isolation": "kernel" }),
        ));
        hub.publish(&event(
            6,
            "engine.claude.init",
            json!({"model":"claude-sonnet-5-5","sessionId":"fixture","plugins":["private"]}),
        ));
        hub.publish(&event(
            7,
            "engine.claude.model_ran",
            json!({"model":"claude-opus-5-5","source":"message","notice":false}),
        ));
        let sent: Vec<serde_json::Value> = receiver
            .try_iter()
            .map(|update| serde_json::to_value(update).unwrap())
            .collect();
        assert_eq!(
            sent,
            [
                json!({ "type": "activity", "taskId": "desk-1", "seq": 3, "kind": "budget.usage",
                        "payload": { "tokens": 120, "usd": 0.01 } }),
                json!({ "type": "activity", "taskId": "desk-1", "seq": 4, "kind": "engine.codex.usage",
                        "payload": { "modelContextWindow": 475000 } }),
                json!({ "type":"activity","taskId":"desk-1","seq":6,"kind":"engine.claude.init",
                        "payload":{"model":"claude-sonnet-5-5"}}),
                json!({ "type":"activity","taskId":"desk-1","seq":7,"kind":"engine.claude.model_ran",
                        "payload":{"model":"claude-opus-5-5","source":"message","notice":false}}),
            ]
        );
        assert!(is_activity("tool.requested") && is_activity("engine.claude.usage"));
        assert!(!is_activity("engine.codex.tools"));
    }

    #[test]
    fn a_published_event_without_a_window_is_dropped_quietly() {
        let hub = Hub::default();
        hub.publish(&Event {
            seq: 1,
            ts_ms: 0,
            task_id: "desk-1".into(),
            turn: Some(1),
            kind: "turn.started".into(),
            payload: json!({ "consigne": "Hello", "engine": "orcharness" }),
        });
        hub.publish(&Event {
            seq: 2,
            ts_ms: 0,
            task_id: "desk-1".into(),
            turn: None,
            kind: "task.closed".into(),
            payload: json!({}),
        });
        assert!(lock(&hub.projectors).is_empty());
    }
}
