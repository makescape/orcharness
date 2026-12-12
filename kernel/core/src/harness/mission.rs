//! Operator-reviewed revisions. No backend currently proves that a mission's engine,
//! kernel and commands all stopped, including after a supervisor crash.
use super::plan::{self, PlanNode};
use super::workers::{self, Refusal, WorkerState};
use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use crate::permissions::PermissionMode;
use crate::taint::TaintSource;
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const EVENT_KINDS: &[&str] = &["mission.revision_proposed", "mission.operator_decided"];
const STOP_UNAVAILABLE: &str =
    "No engine and sandbox combination proves that every process stops after a supervisor failure.";
const MAX_NODES: usize = 8;
const MAX_PROMPT: usize = 12 * 1024;
const MAX_NOTE: usize = 6 * 1024;
const DAY: u64 = 24 * 60 * 60;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    tokens: u64,
    micro_dollars: u64,
    active_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    tasks: Vec<Map<String, Value>>,
    #[serde(default)]
    note: String,
    #[serde(default = "one_day")]
    deadline_secs: u64,
    #[serde(default)]
    unattended: bool,
    budget: Envelope,
}

const fn one_day() -> u64 {
    DAY
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Approve,
    Reject,
    Cancel,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperatorDecision {
    operator: String,
    idempotency_key: String,
    revision: String,
    action: Action,
}

fn sha(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn valid_scope(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.contains(['\\', ':'])
        && !path.chars().any(|c| c.is_control())
        && path
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git"))
}

fn checked_tasks(entries: Vec<Map<String, Value>>, max_nodes: usize) -> Result<Vec<Value>, String> {
    let mut nodes: Vec<PlanNode> = Vec::with_capacity(entries.len());
    let mut extras = Vec::with_capacity(entries.len());
    for mut entry in entries {
        let prompt = entry
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if prompt.len() > MAX_PROMPT {
            return Err("mission prompt exceeds 12 KiB".into());
        }
        let done_when = entry
            .remove("done_when")
            .and_then(|value| value.as_str().map(str::trim).map(str::to_owned))
            .filter(|text| !text.is_empty() && text.len() <= MAX_NOTE)
            .ok_or("each mission task needs nonempty done_when of at most 6 KiB")?;
        let touches = entry
            .remove("touches")
            .map(serde_json::from_value::<Vec<String>>)
            .transpose()
            .map_err(|_| "touches must be an array of repository-relative paths")?;
        if touches
            .as_ref()
            .is_some_and(|paths| paths.len() > 64 || paths.iter().any(|path| !valid_scope(path)))
        {
            return Err("touches contains too many paths or a non-normalized path".into());
        }
        let max_attempts = match entry.remove("max_attempts") {
            None => 2,
            Some(value) => value
                .as_u64()
                .filter(|attempts| (1..=3).contains(attempts))
                .ok_or("a model may propose 1 to 3 attempts")?,
        };
        nodes.push(serde_json::from_value(Value::Object(entry)).map_err(|e| e.to_string())?);
        extras.push((done_when, touches, max_attempts));
    }
    let nodes = plan::graph::check(nodes, max_nodes)?;
    Ok(nodes
        .into_iter()
        .zip(extras)
        .map(|(node, (done_when, touches, max_attempts))| {
            let mut value = serde_json::to_value(node).expect("plan node is serializable");
            value["done_when"] = json!(done_when);
            value["max_attempts"] = json!(max_attempts);
            if let Some(paths) = touches {
                value["touches"] = json!(paths);
            }
            value
        })
        .collect())
}

/// Reads the latest draft and its decisions from the journal only.
fn project(events: &[Event]) -> Value {
    let mut view = Value::Null;
    for event in events {
        match event.kind.as_str() {
            "mission.revision_proposed" => {
                view = event.payload.clone();
                view["state"] = json!("awaiting_approval");
                view["executionAvailable"] = json!(false);
            }
            "mission.operator_decided" if view["revision"] == event.payload["revision"] => {
                view["state"] = event.payload["state"].clone();
                view["lastDecision"] = event.payload.clone();
                if let Some(reason) = event.payload.get("reason") {
                    view["reason"] = reason.clone();
                }
            }
            _ => {}
        }
    }
    view
}

fn opened(view: &Value) -> bool {
    matches!(view["state"].as_str(), Some("awaiting_approval" | "held"))
}

impl Harness {
    pub fn missions_enabled(&self) -> bool {
        self.config.flags.on(Flag::Missions)
    }

    fn mission_events(&self, task_id: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal.task_kinds(&[task_id], EVENT_KINDS)?)
    }

    pub fn mission_state(&self, task_id: &str) -> Result<Value, HarnessError> {
        Ok(project(&self.mission_events(task_id)?))
    }

    pub(super) fn propose_mission(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        workers::check_coordinator(task).map_err(Refusal::Model)?;
        let reject = |reason: &str| Refusal::Model(reason.to_owned());
        if task.mode() != PermissionMode::Auto || self.journal.is_ephemeral(&task.id) {
            return Err(reject(
                "mission proposals require a durable Git task in Auto mode",
            ));
        }
        let input: Proposal = serde_json::from_value(input.clone())
            .map_err(|error| Refusal::Model(format!("invalid mission proposal: {error}")))?;
        if input.note.len() > MAX_NOTE
            || input.deadline_secs == 0
            || input.budget.tokens == 0
            || input.budget.micro_dollars == 0
            || input.budget.active_seconds == 0
        {
            return Err(reject(
                "mission note is too long or a budget or deadline is zero",
            ));
        }
        let room = task
            .system
            .as_ref()
            .and_then(|system| system.manifest.delegation.max_workers)
            .map_or(MAX_NODES, |limit| limit.min(MAX_NODES));
        let tasks = checked_tasks(input.tasks, room).map_err(Refusal::Model)?;
        let lock = plan::run::coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = plan::run::coordinator_file_lock(&self.config.data_dir, &task.id)
            .map_err(Refusal::Model)?;
        if self.plans_of(&task.id)?.iter().any(|plan| !plan.finished()) {
            return Err(reject(
                "finish the active manual plan before proposing a mission",
            ));
        }
        if let Some(source) = &task.workers {
            if self.workers_of(&task.id)?.iter().any(|worker| {
                matches!(
                    source.state(&worker.task),
                    WorkerState::Working | WorkerState::Idle
                )
            }) {
                return Err(reject("close manual workers before proposing a mission"));
            }
        }
        let current = self.mission_state(&task.id)?;
        let mut plan = json!({
            "tasks": tasks, "note": input.note, "unattended": input.unattended,
            "deadlineSecs": input.deadline_secs, "budget": input.budget,
            "repo": task.worktree.repo, "base": task.worktree.base, "permissionMode": task.mode(),
            "tainted": !task.taint.sources().is_empty()
        });
        let hash = sha(&plan);
        orcharness_kernel_store::redact::strip_images(&mut plan);
        orcharness_kernel_store::redact::redact_value(&mut plan);
        if let Some(values) = self.secret_values(&task.id) {
            values.sanitize_value(&mut plan);
        }
        if hash != sha(&plan) {
            return Err(reject(
                "mission revision contains data that must be redacted",
            ));
        }
        if opened(&current) && current["planDigest"] == hash {
            return Ok((
                format!(
                    "Mission revision {} awaits an operator decision. No worker was admitted.",
                    current["revision"]
                ),
                Vec::new(),
            ));
        }
        let number = current["number"]
            .as_u64()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| reject("too many revisions"))?;
        let prior = current["revision"].as_str();
        let revision = sha(&json!({"task": task.id, "number": number, "planDigest": hash}));
        self.record(
            &task.id,
            Some(turn),
            "mission.revision_proposed",
            json!({
                "number":number,"previous":prior,"revision":revision,"plan":plan,"planDigest":hash,
                "toolId":tool_id,
            }),
        )?;
        Ok((
            format!(
                "Mission revision {revision} awaits an operator decision. No worker was admitted."
            ),
            Vec::new(),
        ))
    }

    /// The local operator route can record decisions. Model tools cannot call it.
    pub fn decide_mission(
        &self,
        task_id: &str,
        call: OperatorDecision,
    ) -> Result<Value, HarnessError> {
        let invalid = |message: &str| HarnessError::Plan(message.to_owned());
        if !self.missions_enabled() || self.journal.is_ephemeral(task_id) {
            return Err(invalid("missions are unavailable for this task"));
        }
        let valid_id = |value: &str| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                && orcharness_kernel_store::redact::redact(value) == value
                && self
                    .secret_values(task_id)
                    .is_none_or(|values| values.find(value).is_empty())
        };
        if !valid_id(&call.operator) || !valid_id(&call.idempotency_key) {
            return Err(invalid("invalid operator or idempotency key"));
        }
        let lock = plan::run::coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = plan::run::coordinator_file_lock(&self.config.data_dir, task_id)
            .map_err(HarnessError::Plan)?;
        let events = self.mission_events(task_id)?;
        if let Some(previous) = events.iter().find(|e| {
            e.kind == "mission.operator_decided"
                && e.payload["idempotencyKey"] == call.idempotency_key
        }) {
            if previous.payload["operator"] == call.operator
                && previous.payload["revision"] == call.revision
                && previous.payload["action"] == json!(call.action)
            {
                return Ok(previous.payload.clone());
            }
            return Err(invalid(
                "idempotency key already belongs to another decision",
            ));
        }
        let current = project(&events);
        if !opened(&current) || current["revision"] != call.revision {
            return Err(invalid("mission revision is missing, closed or stale"));
        }
        let (state, reason) = match call.action {
            Action::Approve => ("held", Some(STOP_UNAVAILABLE)),
            Action::Reject => ("rejected", None),
            Action::Cancel => ("cancelled", None),
        };
        let decided = self.record(task_id, None, "mission.operator_decided", json!({
            "revision":call.revision,"operator":call.operator,"idempotencyKey":call.idempotency_key,
            "action":call.action,"state":state,"approved":false,"reason":reason,
        }))?;
        Ok(decided.payload)
    }

    pub(super) fn mission_open(&self, task_id: &str) -> Result<bool, HarnessError> {
        Ok(opened(&self.mission_state(task_id)?))
    }
}
