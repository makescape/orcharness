//! A plan read back from the journal, and nothing else: its declaration and the
//! transitions of its nodes under the coordinator, and where a started node stands
//! from its worker's own journal and session. Pure functions, so that a restart, the
//! model and the window read the same state.
use super::graph::PlanNode;
use crate::harness::workers::{pending_card, WorkerState};
use orcharness_kernel_store::journal::Event;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Where a node of a plan stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum NodeState {
    /// Not started: some task it comes after is not done yet.
    Pending,
    /// A launch was reserved, but no worker is durably associated with it yet.
    Uncertain,
    /// The node is associated with a worker that is still in progress.
    Working,
    /// A card of its worker waits for the user: what it asks.
    WaitingForUser {
        /// Summary of the worker action awaiting approval.
        request: String,
    },
    /// Its worker's last turn ended.
    Done,
    /// Its worker's last turn failed, or the node could not start (then it has no task).
    Failed {
        /// Reason the node could not start or its last turn failed.
        error: String,
    },
    /// Its worker's session stopped before the end of its turn (the app stopped, or the
    /// user): it does not start again by itself, the user resumes it.
    Interrupted,
}

impl NodeState {
    /// The word of `plan.node`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Uncertain => "uncertain",
            Self::Working => "working",
            Self::WaitingForUser { .. } => "waiting_for_user",
            Self::Done => "done",
            Self::Failed { .. } => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    /// From a `plan.node` payload; `None` for a state this version does not know.
    fn read(payload: &Value) -> Option<Self> {
        let text = |key: &str| payload[key].as_str().unwrap_or_default().to_owned();
        Some(match payload["state"].as_str()? {
            "pending" => Self::Pending,
            "uncertain" => Self::Uncertain,
            "working" => Self::Working,
            "waiting_for_user" => Self::WaitingForUser {
                request: text("request"),
            },
            "done" => Self::Done,
            "failed" => Self::Failed {
                error: text("error"),
            },
            "interrupted" => Self::Interrupted,
            _ => return None,
        })
    }

    /// What `plan.node` keeps of it, beside the plan, the node and the task.
    pub(super) fn payload(&self, plan: &str, node: &str, task: Option<&str>) -> Value {
        let mut payload = json!({ "plan": plan, "node": node, "task": task, "state": self.name() });
        match self {
            Self::WaitingForUser { request } => payload["request"] = json!(request),
            Self::Failed { error } => payload["error"] = json!(error),
            _ => {}
        }
        payload
    }
}

/// A node, the task of its worker once started, and its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeView {
    /// Node declaration from the coordinator's plan.
    pub node: PlanNode,
    /// Worker task identifier after a launch is recorded.
    pub task: Option<String>,
    /// Current execution state reconstructed for the node.
    pub state: NodeState,
}

/// A plan of a coordinator, as its journal says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanView {
    /// Identifier of the declared coordinator plan.
    pub id: String,
    /// Nodes with their observed task associations and states.
    pub nodes: Vec<NodeView>,
}

pub(super) struct ReplayedPlan {
    pub view: PlanView,
    /// Declared as automatic, with a combining node, or revised by an earlier
    /// version: read back, never advanced again.
    pub retired: bool,
}

/// The plans of a coordinator, oldest first, from its own journal: each node with the
/// last state journaled for it. A node is started once a `worker.spawned` or a
/// `plan.node` names its task, and never again.
pub fn replay(events: &[Event]) -> Vec<PlanView> {
    replayed(events).into_iter().map(|plan| plan.view).collect()
}

pub(super) fn replayed(events: &[Event]) -> Vec<ReplayedPlan> {
    let mut plans: Vec<ReplayedPlan> = Vec::new();
    for event in events {
        let p = &event.payload;
        match event.kind.as_str() {
            "plan.declared" => {
                let (Some(id), Ok(nodes)) = (
                    p["plan"].as_str(),
                    serde_json::from_value::<Vec<PlanNode>>(p["nodes"].clone()),
                ) else {
                    continue;
                };
                let retired = p.get("automatic").is_some() || nodes.iter().any(|node| node.combine);
                plans.push(ReplayedPlan {
                    view: PlanView {
                        id: id.to_owned(),
                        nodes: nodes
                            .into_iter()
                            .map(|node| NodeView {
                                node,
                                task: None,
                                state: NodeState::Pending,
                            })
                            .collect(),
                    },
                    retired,
                });
            }
            "plan.revised" => {
                let Some(plan) = plans.iter_mut().find(|plan| p["plan"] == plan.view.id) else {
                    continue;
                };
                plan.retired = true;
                // The step the human approved joined the plan: read back with it, so its
                // events and its worker keep their node.
                let proposed = events.iter().find(|e| {
                    e.seq < event.seq
                        && e.kind == "plan.revision_proposed"
                        && e.payload["proposalId"] == p["proposalId"]
                });
                let revision = proposed.map(|e| &e.payload["proposal"]["revision"]);
                let node = revision
                    .filter(|revision| revision["plan"] == plan.view.id)
                    .and_then(|revision| {
                        serde_json::from_value::<PlanNode>(revision["task"].clone()).ok()
                    });
                if let Some(node) = node {
                    let known = |id: &str| plan.view.nodes.iter().any(|n| n.node.id == id);
                    if !known(&node.id) && node.after.iter().all(|after| known(after)) {
                        plan.view.nodes.push(NodeView {
                            node,
                            task: None,
                            state: NodeState::Pending,
                        });
                    }
                }
            }
            "plan.attempt_intent" | "worker.spawned" | "plan.node" => {
                let Some((plan, node)) = find(&mut plans, p) else {
                    continue;
                };
                let view = &mut plan.view.nodes[node];
                let completion = event.kind == "plan.node" && p["state"] == "done";
                if completion && (view.task.is_none() || p["task"].as_str() != view.task.as_deref())
                {
                    continue;
                }
                if let Some(task) = p["task"].as_str() {
                    if view.task.as_deref().is_some_and(|known| known != task) {
                        // A late event from another attempt cannot change the
                        // state of the worker already assigned to this node.
                        continue;
                    }
                    view.task.get_or_insert_with(|| task.to_owned());
                }
                match (event.kind.as_str(), NodeState::read(p)) {
                    ("plan.node", Some(state)) => view.state = state,
                    ("plan.attempt_intent", _) if view.state == NodeState::Pending => {
                        view.state = NodeState::Uncertain;
                    }
                    ("worker.spawned", _)
                        if matches!(view.state, NodeState::Pending | NodeState::Uncertain) =>
                    {
                        view.state = NodeState::Working;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    plans
}

fn find<'a>(
    plans: &'a mut [ReplayedPlan],
    payload: &Value,
) -> Option<(&'a mut ReplayedPlan, usize)> {
    let (plan, node) = (payload["plan"].as_str()?, payload["node"].as_str()?);
    let plan = plans.iter_mut().find(|p| p.view.id == plan)?;
    let index = plan.view.nodes.iter().position(|n| n.node.id == node)?;
    Some((plan, index))
}

/// How the last turn of a worker ended, from its journal.
enum End {
    Open,
    Finished,
    Failed(String),
    Interrupted,
}

/// Where the node a worker runs stands: `events` are the worker's journal, `state` its
/// session as the host runs it ([`WorkerState::Closed`] when nothing runs it).
pub fn worker_node_state(events: &[Event], state: &WorkerState) -> NodeState {
    let end = events.iter().rev().find_map(|e| match e.kind.as_str() {
        "turn.started" => Some(End::Open),
        "turn.finished" => Some(End::Finished),
        // Stopped from outside before its end: cut, not failed.
        "turn.failed" if e.payload["reason"] == "interrupted" => Some(End::Interrupted),
        "turn.failed" => Some(End::Failed(
            e.payload["error"]
                .as_str()
                .unwrap_or("unknown reason")
                .to_owned(),
        )),
        "turn.interrupted" => Some(End::Interrupted),
        _ => None,
    });
    match (state, end) {
        (WorkerState::Working, _) => match pending_card(events) {
            Some(request) => NodeState::WaitingForUser { request },
            None => NodeState::Working,
        },
        (WorkerState::Failed(error), _) => NodeState::Failed {
            error: error.clone(),
        },
        (_, Some(End::Finished)) => NodeState::Done,
        (_, Some(End::Failed(error))) => NodeState::Failed { error },
        // Cut, or reopened without having done its work: the user resumes it.
        (_, Some(End::Open | End::Interrupted) | None) => NodeState::Interrupted,
    }
}

impl PlanView {
    /// The nodes to start now: not started, and every node they come after done.
    pub fn ready(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].state == NodeState::Pending && self.blockers(i).is_empty())
            .collect()
    }

    /// The nodes `i` comes after that are not done.
    pub fn blockers(&self, i: usize) -> Vec<&NodeView> {
        self.nodes[i]
            .node
            .after
            .iter()
            .filter_map(|dep| self.nodes.iter().find(|n| &n.node.id == dep))
            .filter(|n| n.state != NodeState::Done)
            .collect()
    }

    /// Every node done.
    pub fn finished(&self) -> bool {
        self.nodes.iter().all(|n| n.state == NodeState::Done)
    }

    /// Nothing left that can still happen: every node is done, could not start, or
    /// comes after one that could not. A node failed or stopped with a task can still
    /// end, once the user resumes it.
    pub fn over(&self) -> bool {
        let mut alive: HashMap<&str, bool> = HashMap::new();
        (0..self.nodes.len())
            .all(|i| self.nodes[i].state == NodeState::Done || !self.alive(i, &mut alive))
    }

    fn alive<'a>(&'a self, i: usize, memo: &mut HashMap<&'a str, bool>) -> bool {
        let view = &self.nodes[i];
        if let Some(known) = memo.get(view.node.id.as_str()) {
            return *known;
        }
        let alive = match &view.state {
            NodeState::Done => false,
            NodeState::Pending => view.node.after.iter().all(|dep| {
                self.nodes
                    .iter()
                    .position(|n| &n.node.id == dep)
                    .is_some_and(|j| self.nodes[j].state == NodeState::Done || self.alive(j, memo))
            }),
            NodeState::Failed { .. } | NodeState::Interrupted => view.task.is_some(),
            NodeState::Working | NodeState::WaitingForUser { .. } | NodeState::Uncertain => true,
        };
        memo.insert(view.node.id.as_str(), alive);
        alive
    }

    /// What the coordinator's model reads of the plan.
    pub fn lines(&self) -> String {
        let done = self
            .nodes
            .iter()
            .filter(|n| n.state == NodeState::Done)
            .count();
        let mut lines = vec![format!(
            "Plan {} ({done} of {} task(s) done):",
            self.id,
            self.nodes.len()
        )];
        for (i, view) in self.nodes.iter().enumerate() {
            let worker = view.task.as_deref().unwrap_or("none");
            let state = match &view.state {
                NodeState::Pending => {
                    let waits: Vec<String> = self
                        .blockers(i)
                        .iter()
                        .map(|b| format!("{} ({})", b.node.id, b.state.name().replace('_', " ")))
                        .collect();
                    format!("not started, waits for {}", waits.join(", "))
                }
                NodeState::Working => format!("working (worker {worker})"),
                NodeState::Uncertain => "launch outcome unknown: reconcile the original attempt before starting a replacement".to_owned(),
                NodeState::WaitingForUser { request } => format!(
                    "worker {worker} waits for the user's approval of \"{request}\": only the user can answer it, \
in its session; tell them"
                ),
                NodeState::Done => format!("done (worker {worker}): read it with `result`"),
                NodeState::Failed { error } if view.task.is_none() => {
                    format!("could not start: {error}")
                }
                NodeState::Failed { error } => format!(
                    "failed (worker {worker}): {error}. It does not start again by itself: only the user can \
take it up, in its session; tell them"
                ),
                NodeState::Interrupted => format!(
                    "stopped before the end of its turn (worker {worker}). It does not start again by itself: \
only the user can resume its session; tell them"
                ),
            };
            lines.push(format!("- {} · {}: {state}", view.node.id, view.node.title));
        }
        lines.join("\n")
    }
}

/// For the recap of a reopened coordinator: its plan is not finished, as last journaled.
pub fn recap_line(events: &[Event]) -> Option<String> {
    let replayed = replayed(events).into_iter().last()?;
    let plan = replayed.view;
    if plan.finished() {
        return None;
    }
    let ids: Vec<&str> = plan.nodes.iter().map(|n| n.node.id.as_str()).collect();
    let instructions = if replayed.retired {
        "It uses an orchestration feature that was removed, so it no longer advances: tell the user."
    } else {
        "Call `wait` to carry it on, then read each `result`."
    };
    Some(format!(
        "Your plan of workers {} ({}) is not finished, and it was kept: do not declare it again. {instructions}",
        plan.id,
        ids.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::super::graph::node;
    use super::*;

    fn event(seq: i64, task: &str, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: task.into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        }
    }

    fn declared() -> Event {
        let nodes = vec![node("a", &[]), node("b", &[]), node("c", &["a", "b"])];
        event(
            1,
            "co",
            "plan.declared",
            json!({ "plan": "p1", "nodes": nodes }),
        )
    }

    fn spawned(seq: i64, node: &str, task: &str) -> Event {
        event(
            seq,
            "co",
            "worker.spawned",
            json!({ "plan": "p1", "node": node, "task": task }),
        )
    }

    fn moved(seq: i64, node: &str, state: NodeState) -> Event {
        let task = format!("co-{node}");
        event(
            seq,
            "co",
            "plan.node",
            state.payload("p1", node, Some(&task)),
        )
    }

    #[test]
    fn a_plan_is_rebuilt_from_the_journal_alone() {
        let plans = replay(&[declared()]);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].ready(), [0, 1], "a and b start at once");
        assert!(plans[0]
            .lines()
            .contains("c · Task c: not started, waits for a (pending), b (pending)"));

        // Started, then a done: c still waits for b.
        let mut events = vec![declared(), spawned(2, "a", "co-a"), spawned(3, "b", "co-b")];
        events.push(moved(4, "a", NodeState::Done));
        let plan = &replay(&events)[0];
        assert_eq!(plan.nodes[0].state, NodeState::Done);
        assert_eq!(plan.nodes[1].state, NodeState::Working);
        assert_eq!(plan.nodes[1].task.as_deref(), Some("co-b"));
        assert!(plan.ready().is_empty(), "started nodes never start again");
        assert!(!plan.over());

        // b stopped by a restart: c waits, nothing starts, the plan is not over.
        events.push(moved(5, "b", NodeState::Interrupted));
        let plan = &replay(&events)[0];
        assert!(plan.ready().is_empty());
        assert!(!plan.over(), "the user can still resume b");
        assert!(plan
            .lines()
            .contains("only the user can resume its session"));

        // b resumed and done: c is ready, once.
        events.push(moved(6, "b", NodeState::Done));
        assert_eq!(replay(&events)[0].ready(), [2]);
        events.push(spawned(7, "c", "co-c"));
        events.push(moved(8, "c", NodeState::Done));
        let plan = &replay(&events)[0];
        assert!(plan.finished() && plan.over());
        assert!(recap_line(&events).is_none());
        assert!(recap_line(&events[..5])
            .unwrap()
            .contains("do not declare it again"));
    }

    #[test]
    fn stale_worker_result_cannot_complete_or_release_a_node() {
        let events = vec![
            declared(),
            spawned(2, "a", "co-a"),
            spawned(3, "b", "co-b"),
            event(
                4,
                "co",
                "plan.node",
                json!({"plan":"p1", "node":"a", "task":"other-attempt", "state":"done"}),
            ),
            event(
                5,
                "co",
                "plan.node",
                json!({"plan":"p1", "node":"b", "task":null, "state":"done"}),
            ),
        ];
        let plan = &replay(&events)[0];
        assert_eq!(plan.nodes[0].state, NodeState::Working);
        // A terminal state with no identity cannot complete the assigned worker.
        assert_eq!(plan.nodes[1].state, NodeState::Working);
        assert!(plan.ready().is_empty());
        let without_worker = replay(&[
            declared(),
            event(
                2,
                "co",
                "plan.node",
                json!({"plan":"p1", "node":"a", "task":"unknown", "state":"done"}),
            ),
        ]);
        assert_eq!(without_worker[0].nodes[0].state, NodeState::Pending);
    }

    #[test]
    fn a_node_that_could_not_start_ends_the_plan_with_those_after_it() {
        let failed = NodeState::Failed {
            error: "no engine".into(),
        };
        let mut no_task = moved(2, "a", failed.clone());
        no_task.payload["task"] = Value::Null;
        let plan = &replay(&[declared(), no_task])[0];
        assert!(plan.nodes[0].task.is_none());
        assert!(!plan.over(), "b can still run");
        let events = [
            declared(),
            {
                let mut e = moved(2, "a", failed);
                e.payload["task"] = Value::Null;
                e
            },
            spawned(3, "b", "co-b"),
            moved(4, "b", NodeState::Done),
        ];
        let plan = &replay(&events)[0];
        assert!(plan.over(), "c comes after a, which never starts");
        assert!(!plan.finished());
        assert!(plan
            .lines()
            .contains("a · Task a: could not start: no engine"));
    }

    #[test]
    fn a_started_node_is_read_from_its_worker() {
        let worker = |kind: &str, payload: Value| event(0, "co-a", kind, payload);
        let started = worker("turn.started", json!({}));
        let state = |events: &[Event], live: WorkerState| worker_node_state(events, &live);
        assert_eq!(
            state(std::slice::from_ref(&started), WorkerState::Working),
            NodeState::Working
        );
        let card = worker(
            "permission.card",
            json!({ "id": "k1", "summary": "pip install" }),
        );
        assert_eq!(
            state(&[started.clone(), card], WorkerState::Working),
            NodeState::WaitingForUser {
                request: "pip install".into()
            }
        );
        // The app stopped mid-turn: nothing runs it any more.
        assert_eq!(
            state(std::slice::from_ref(&started), WorkerState::Closed),
            NodeState::Interrupted
        );
        let cut = worker("turn.interrupted", json!({}));
        assert_eq!(
            state(&[started.clone(), cut], WorkerState::Idle),
            NodeState::Interrupted,
            "reopened, its work not done yet"
        );
        let finished = worker("turn.finished", json!({}));
        assert_eq!(
            state(&[started.clone(), finished.clone()], WorkerState::Closed),
            NodeState::Done
        );
        assert_eq!(
            state(&[started.clone(), finished], WorkerState::Idle),
            NodeState::Done
        );
        let failed = worker("turn.failed", json!({ "error": "quota" }));
        assert_eq!(
            state(&[started, failed], WorkerState::Closed),
            NodeState::Failed {
                error: "quota".into()
            }
        );
        assert_eq!(state(&[], WorkerState::Closed), NodeState::Interrupted);
    }

    /// Plans an earlier version declared automatic, combining or revised are read
    /// back without failing, and marked so that nothing advances them.
    #[test]
    fn a_plan_of_a_removed_feature_is_read_back_and_retired() {
        let declare = |seq: i64, plan: &str, extra: Value| {
            let mut payload = json!({ "plan": plan, "nodes": [node("a", &[]), node("b", &["a"])] });
            if let (Some(payload), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
                payload.extend(extra.clone());
            }
            event(seq, "co", "plan.declared", payload)
        };
        let mut combining = node("b", &["a"]);
        combining.combine = true;
        let events = [
            declare(1, "p1", json!({ "automatic": {} })),
            declare(2, "p2", json!({ "nodes": [node("a", &[]), combining] })),
            declare(3, "p3", json!({})),
            event(4, "co", "plan.revised", json!({ "plan": "p3" })),
            declare(5, "p4", json!({})),
        ];
        let retired: Vec<(String, bool)> = replayed(&events)
            .into_iter()
            .map(|plan| (plan.view.id, plan.retired))
            .collect();
        assert_eq!(
            retired,
            [
                ("p1".to_owned(), true),
                ("p2".to_owned(), true),
                ("p3".to_owned(), true),
                ("p4".to_owned(), false)
            ]
        );
        assert!(recap_line(&events[..4])
            .unwrap()
            .contains("no longer advances"));
        assert!(!recap_line(&events).unwrap().contains("no longer advances"));
    }

    /// Historical SQLite journal from fad3b739f8dd7bc6409c7e7d6359683c31194f70.
    /// Append historical_revision_fixture.rs to crates/termorcharness-core/src/harness/plan/revision.rs
    /// in that checkout, then run:
    /// ORCHARNESS_REVISION_FIXTURE_OUTPUT="$PWD/historical_revision.json" cargo test -j 3
    ///   -p termorcharness-core --lib export_durable_revision_receipt_fixture
    /// The test seeds plan and worker metadata without a worker process. The old code
    /// computes the identifier, creates the card, records the answer and verifies its replay.
    #[test]
    fn an_approved_revision_step_is_read_back_with_its_worker() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Row {
            seq: i64,
            ts_ms: i64,
            task_id: String,
            turn: Option<u32>,
            kind: String,
            payload: Value,
        }
        let rows: Vec<Row> =
            serde_json::from_str(include_str!("historical_revision.json")).unwrap();
        let events: Vec<_> = rows
            .into_iter()
            .map(|row| Event {
                seq: row.seq,
                ts_ms: row.ts_ms,
                task_id: row.task_id,
                turn: row.turn,
                kind: row.kind,
                payload: row.payload,
            })
            .collect();
        let proposed = events
            .iter()
            .find(|e| e.kind == "plan.revision_proposed")
            .unwrap();
        let decision = events
            .iter()
            .find(|e| e.kind == "permission.decided")
            .unwrap();
        let revised = events.iter().find(|e| e.kind == "plan.revised").unwrap();
        let id = proposed.payload["proposalId"].as_str().unwrap();
        assert_eq!(id.len(), 64);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(proposed.seq < decision.seq && decision.seq < revised.seq);
        assert_eq!(decision.payload["by"], "human");
        assert_eq!(decision.payload["decision"]["decision"], "allow");
        assert_eq!(decision.payload["proposalId"], id);
        assert_eq!(decision.payload["cardId"], revised.payload["cardId"]);
        let plans = replayed(&events);
        assert_eq!(plans.len(), 1);
        assert!(plans[0].retired);
        let a = &plans[0].view.nodes[0];
        assert_eq!(
            (a.node.id.as_str(), a.task.as_deref(), &a.state),
            ("a", Some("w-a"), &NodeState::Done)
        );
        let fix = plans[0]
            .view
            .nodes
            .iter()
            .find(|n| n.node.id == "fix")
            .expect("approved step lost");
        assert_eq!(fix.task.as_deref(), Some("w-fix"));
        assert_eq!(fix.state, NodeState::Working);
    }
}
