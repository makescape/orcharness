//! Operator-reviewed revisions. No backend currently proves that a mission's engine,
//! kernel and commands all stopped, including after a supervisor crash.
mod application;
mod budget;
mod coordinator;
mod evidence;
mod execution;
mod limits;
mod report;
mod restriction;
mod verification;
pub use budget::{MissionAmounts, MissionBudgetPolicy};
pub use coordinator::MissionCoordinatorTurn;
pub use evidence::{
    MissionCheck, MissionCheckpoint, MissionFinding, MissionFindingSeverity, MissionReview,
    MissionStopProof, MissionVerdict, MissionVerification,
};
pub use execution::{
    MissionAttempt, MissionCandidate, MissionContinuation, MissionDecisionAnswer,
    MissionDecisionReceipt, MissionDecisionResult, MissionDecisionTopic, MissionDecisionTurn,
    MissionExecutor, MissionOutcome, MissionQuestionContext, MissionReport, MissionReviewPoll,
    MissionWorkerReport,
};
pub use limits::MissionLimits;
pub use verification::{
    MissionCheckDefinition, MissionCheckRequest, MissionEvidenceBinding, MissionReviewLimits,
    MissionReviewObjective, MissionReviewRequest, MissionReviewTarget, MissionReviewer,
    MissionVerificationPolicy,
};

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
use std::path::Path;
use verification::VerificationMode;

const EVENT_KINDS: &[&str] = &[
    "mission.revision_proposed",
    "mission.operator_decided",
    restriction::APPLIED_EVENT,
    execution::STATE_EVENT,
    application::UNCERTAIN,
    "task.apply_intent",
    "task.changes_applied",
];
const STOP_UNAVAILABLE: &str =
    "No engine and sandbox combination proves that every process stops after a supervisor failure.";
const MAX_PROMPT: usize = 12 * 1024;
const MAX_NOTE: usize = 6 * 1024;
const DAY: u64 = 24 * 60 * 60;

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
    #[serde(default)]
    final_checks: Vec<String>,
    budget: MissionAmounts,
}

const fn one_day() -> u64 {
    DAY
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Approve,
    Reject,
    Pause,
    Resume,
    ReviseBudget,
    SetRestrictionPolicy,
    Retry,
    Abandon,
    ForceStop,
    Answer,
    Stop,
    Cancel,
    PrepareApply,
    Apply,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Operator action bound to one revision and an idempotency key.
pub struct OperatorDecision {
    operator: String,
    idempotency_key: String,
    revision: String,
    action: Action,
    question_id: Option<String>,
    answer: Option<String>,
    confirmation: Option<String>,
    budget: Option<MissionAmounts>,
    restriction_policy: Option<bool>,
    attempt_id: Option<String>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

fn sha(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn reserved_worker_id(task_id: &str) -> bool {
    task_id
        .strip_prefix("mission-")
        .is_some_and(|id| id.len() == 48 && id.bytes().all(|c| c.is_ascii_hexdigit()))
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

fn valid_checks(checks: &[String]) -> bool {
    checks.len() <= 16
        && checks.iter().all(|id| valid_label(id, 64))
        && checks
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == checks.len()
}

fn valid_label(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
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
        let checks = entry
            .remove("checks")
            .map(serde_json::from_value::<Vec<String>>)
            .transpose()
            .map_err(|_| "checks must contain approved identifiers")?
            .unwrap_or_default();
        if !valid_checks(&checks) {
            return Err("mission checks must name distinct approved identifiers".into());
        }
        let verify = entry
            .remove("verify")
            .map(serde_json::from_value::<VerificationMode>)
            .transpose()
            .map_err(|_| "mission verify must be checks or review")?
            .unwrap_or_default();
        if verify == VerificationMode::Checks && checks.is_empty() {
            return Err("checks verification must name a check for done_when".into());
        }
        let max_attempts = match entry.remove("max_attempts") {
            None => 2,
            Some(value) => value
                .as_u64()
                .filter(|attempts| (1..=3).contains(attempts))
                .ok_or("a model may propose 1 to 3 attempts")?,
        };
        nodes.push(serde_json::from_value(Value::Object(entry)).map_err(|e| e.to_string())?);
        extras.push((done_when, touches, checks, max_attempts, verify));
    }
    let nodes = plan::graph::check(nodes, max_nodes)?;
    Ok(nodes
        .into_iter()
        .zip(extras)
        .map(
            |(node, (done_when, touches, checks, max_attempts, verify))| {
                let mut value = serde_json::to_value(node).expect("plan node is serializable");
                value["done_when"] = json!(done_when);
                value["max_attempts"] = json!(max_attempts);
                value["checks"] = json!(checks);
                value["verify"] = json!(verify);
                if let Some(paths) = touches {
                    value["touches"] = json!(paths);
                }
                value
            },
        )
        .collect())
}

fn revision_changes(previous: &Value, current: &Value) -> Value {
    let instructions = |plan: &Value| {
        plan["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|task| task["id"].as_str().map(|id| (id.to_owned(), task.clone())))
            .collect::<Map<String, Value>>()
    };
    let before = instructions(previous);
    let after = instructions(current);
    let nodes: std::collections::BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let tasks = nodes
        .into_iter()
        .filter_map(|id| {
            let old = before.get(id);
            let new = after.get(id);
            (old != new).then(|| (id.to_owned(), json!({"before":old,"after":new})))
        })
        .collect::<Map<String, Value>>();
    let keys: std::collections::BTreeSet<_> = [previous, current]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        .collect();
    let fields = keys
        .into_iter()
        .filter(|name| name.as_str() != "tasks" && previous.get(*name) != current.get(*name))
        .map(|name| {
            (
                name.to_owned(),
                json!({"before":previous.get(name),"after":current.get(name)}),
            )
        })
        .collect::<Map<String, Value>>();
    json!({"tasks":tasks,"fields":fields})
}

fn next_revision_number(events: &[Event]) -> Option<u64> {
    events
        .iter()
        .filter_map(|event| match event.kind.as_str() {
            "mission.revision_proposed" => event.payload["number"].as_u64(),
            "mission.operator_decided" => event.payload["updatedRevision"]["number"].as_u64(),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        .checked_add(1)
}

fn keep_revision_owner(view: &mut Value, previous: &Value, operator: &Value) {
    if operator.is_string() {
        view["approvedBy"] = operator.clone();
    }
    if previous["restrictionApproval"]["operator"].is_string()
        && previous["restrictionApproval"]["operator"] == *operator
    {
        view["restrictionApproval"] = previous["restrictionApproval"].clone();
    }
}

fn can_replan(view: &Value) -> bool {
    view["execution"].is_object()
        && matches!(
            view["state"].as_str(),
            Some("running" | "paused" | "stopped" | "budget_held" | "held" | "verified")
        )
}

/// Reads the latest draft and its decisions from the journal only.
fn project(events: &[Event]) -> Value {
    let mut view = Value::Null;
    for event in events {
        match event.kind.as_str() {
            "mission.revision_proposed" => {
                let changes = (view["revision"].is_string()
                    && view["revision"] == event.payload["previous"])
                    .then(|| revision_changes(&view["plan"], &event.payload["plan"]));
                let mut draft = event.payload.clone();
                draft["proposalSeq"] = json!(event.seq);
                if let Some(changes) = changes {
                    draft["changes"] = changes;
                }
                if can_replan(&view) && draft["previous"] == view["revision"] {
                    if let (Some(prior), Some(proposed)) = (
                        view["plan"]["tasks"].as_array(),
                        draft["plan"]["tasks"].as_array(),
                    ) {
                        draft["invalidatedNodes"] = json!(execution::invalidated_nodes(
                            prior,
                            proposed,
                            view["plan"]["base"] != draft["plan"]["base"]
                                || view["plan"]["verificationPolicy"]
                                    != draft["plan"]["verificationPolicy"],
                        ));
                    }
                    view["pendingRevision"] = draft;
                    continue;
                }
                view = draft;
                view["state"] = json!("awaiting_approval");
                view["executionAvailable"] = json!(false);
            }
            "mission.operator_decided" | restriction::APPLIED_EVENT
                if view["pendingRevision"]["revision"].is_string()
                    && view["pendingRevision"]["revision"] == event.payload["revision"] =>
            {
                if let Some(revision) = event.payload.get("updatedRevision") {
                    let prior = std::mem::replace(&mut view, revision.clone());
                    keep_revision_owner(&mut view, &prior, &event.payload["operator"]);
                    view["execution"] = event.payload["execution"].clone();
                    view["executionAvailable"] = json!(true);
                    view["state"] = event.payload["state"].clone();
                } else if event.payload["action"] == "reject" {
                    view.as_object_mut()
                        .expect("projected mission")
                        .remove("pendingRevision");
                }
                view["lastRevisionDecision"] = event.payload.clone();
            }
            "mission.operator_decided" if view["revision"] == event.payload["revision"] => {
                if let Some(revision) = event.payload.get("updatedRevision") {
                    let changes = revision_changes(&view["plan"], &revision["plan"]);
                    let prior = std::mem::replace(&mut view, revision.clone());
                    keep_revision_owner(&mut view, &prior, &prior["approvedBy"]);
                    view["changes"] = changes;
                }
                view["state"] = event.payload["state"].clone();
                if event.payload["action"] == "cancel" {
                    view.as_object_mut()
                        .expect("projected mission")
                        .remove("pendingRevision");
                }
                if event.payload["approved"] == true {
                    view["approvedBy"] = event.payload["operator"].clone();
                }
                if event.payload["action"] == "set_restriction_policy" {
                    if event.payload["restrictionPolicy"] == true {
                        view["restrictionApproval"] = json!({
                            "operator":event.payload["operator"],
                            "idempotencyKey":event.payload["idempotencyKey"],
                            "activatedSeq":event.seq,
                        });
                    } else {
                        view.as_object_mut()
                            .expect("projected mission")
                            .remove("restrictionApproval");
                    }
                }
                view["lastDecision"] = event.payload.clone();
                if let Some(run) = event.payload.get("execution") {
                    view["execution"] = run.clone();
                    view["executionAvailable"] = json!(true);
                }
                if let Some(reason) = event.payload.get("reason") {
                    view["reason"] = reason.clone();
                }
            }
            "task.apply_intent"
                if view["revision"].is_string()
                    && view["revision"] == event.payload["missionRevision"] =>
            {
                view["state"] = json!("applying");
            }
            "task.changes_applied"
                if view["revision"].is_string()
                    && view["revision"] == event.payload["missionRevision"] =>
            {
                view["state"] = json!("applied");
                view.as_object_mut()
                    .expect("projected mission")
                    .remove("pendingRevision");
            }
            application::UNCERTAIN
                if view["revision"].is_string()
                    && view["revision"] == event.payload["missionRevision"] =>
            {
                view["state"] = json!("application_uncertain");
                view["reason"] = event.payload["reason"].clone();
            }
            execution::STATE_EVENT if view["revision"] == event.payload["revision"] => {
                view["execution"] = event.payload.clone();
                view["state"] = event.payload["state"].clone();
                if matches!(
                    view["state"].as_str(),
                    Some("cancelled" | "deadline" | "unattended_failed")
                ) {
                    view.as_object_mut()
                        .expect("projected mission")
                        .remove("pendingRevision");
                }
                if let Some(reason) = event.payload["certificationReason"].as_str() {
                    view["reason"] = json!(reason);
                }
                if view["state"] == "executor_unavailable" {
                    view["executionAvailable"] = json!(false);
                }
            }
            _ => {}
        }
    }
    view
}

fn opened(view: &Value) -> bool {
    if view["pendingRevision"].is_object() {
        return true;
    }
    matches!(
        view["state"].as_str(),
        Some(
            "awaiting_approval"
                | "held"
                | "running"
                | "paused"
                | "stopping"
                | "stopped"
                | "budget_held"
                | "cancelling"
                | "applying"
                | "application_uncertain"
                | "executor_unavailable"
                | "replanning"
        )
    ) || view["execution"].as_object().is_some_and(|_| {
        serde_json::from_value::<execution::Run>(view["execution"].clone())
            .map_or(true, |run| run.unreconciled_work())
    })
}

impl Harness {
    /// Whether this harness accepts mission proposals and operator decisions.
    pub fn missions_enabled(&self) -> bool {
        self.config.flags.on(Flag::Missions)
    }

    fn mission_events(&self, task_id: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal.task_kinds(&[task_id], EVENT_KINDS)?)
    }

    pub(super) fn register_mission_worker(
        &self,
        coordinator: &str,
        attempt: &MissionAttempt,
        repo: &std::path::Path,
    ) -> Result<(), HarnessError> {
        let task_id = &attempt.task_id;
        let expected = json!({"coordinator":coordinator,"repo":repo,"base":attempt.base});
        let events = self
            .journal
            .task_kinds(&[task_id], &["mission.worker_assigned", "task.created"])?;
        match events.first() {
            Some(event) if event.kind == "mission.worker_assigned" && event.payload == expected => {
                Ok(())
            }
            Some(_) => Err(HarnessError::Plan(
                "mission attempt task already belongs to another launch".into(),
            )),
            None => self
                .record(task_id, None, "mission.worker_assigned", expected)
                .map(drop),
        }
    }

    pub(in crate::harness) fn guard_mission_checkout(
        &self,
        task_id: &str,
        checkout: &orcharness_kernel_git::Worktree,
        mode: PermissionMode,
    ) -> Result<(), HarnessError> {
        let Some(event) = self.mission_worker_owner(task_id)? else {
            return Ok(());
        };
        // The checkout's path is resolved (`Worktree::create_at`, `reopen`) while the data
        // directory keeps the spelling it was given: one reached through a link (`/var` is
        // `/private/var` on macOS, a linked home) is compared where it leads. Its last two
        // components stay literal: a slot replaced by a link still refuses the worker.
        let expected_path = orcharness_kernel_platform::canonicalize(&self.config.data_dir)
            .ok()
            .map(|data| data.join("worktrees").join(task_id));
        if !mode.sandboxed()
            || expected_path.as_ref() != Some(&checkout.path)
            || event.payload["repo"] != json!(checkout.repo)
            || event.payload["base"] != checkout.base
        {
            return Err(HarnessError::Plan(
                "mission workers require their pinned sandboxed worktree and base".into(),
            ));
        }
        Ok(())
    }

    fn mission_worker_owner(&self, task_id: &str) -> Result<Option<Event>, HarnessError> {
        if !reserved_worker_id(task_id) {
            return Ok(None);
        }
        Ok(self
            .journal
            .task_kinds(&[task_id], &["mission.worker_assigned"])?
            .into_iter()
            .next())
    }

    pub(in crate::harness) fn is_mission_worker(
        &self,
        task_id: &str,
    ) -> Result<bool, HarnessError> {
        Ok(self.mission_worker_owner(task_id)?.is_some())
    }

    /// The coordinator journal owns worker stop receipts and outstanding
    /// reservations. A normal task deletion must not erase those obligations.
    pub fn guard_mission_deletion(&self, task_id: &str) -> Result<(), HarnessError> {
        self.guard_mission_worker_mutation(task_id, false)?;
        if self.mission_open(task_id)? {
            return Err(HarnessError::Plan(
                "end the mission and reconcile all worker stops and reservations before deleting its coordinator".into(),
            ));
        }
        Ok(())
    }

    /// Reject ordinary mutation of a mission worktree until its owner is final
    /// and the exact attempt has a durable proof that its scope was sealed.
    /// New operator sessions cannot claim the mission worker identifier space.
    pub fn guard_mission_worker_mutation(
        &self,
        task_id: &str,
        new_task: bool,
    ) -> Result<(), HarnessError> {
        if new_task && reserved_worker_id(task_id) {
            return Err(HarnessError::Plan(
                "this task identifier is reserved for mission workers".into(),
            ));
        }
        let Some(event) = self.mission_worker_owner(task_id)? else {
            return Ok(());
        };
        let denied = || {
            HarnessError::Plan(
                "mission worker is locked until its mission ends and its stop is proved".into(),
            )
        };
        let coordinator = event.payload["coordinator"].as_str().ok_or_else(denied)?;
        let current = self.mission_state(coordinator)?;
        if !matches!(
            current["state"].as_str(),
            Some(
                "verified"
                    | "applied"
                    | "cancelled"
                    | "deadline"
                    | "authority_changed"
                    | "unattended_failed"
                    | "abandoned"
            )
        ) {
            return Err(denied());
        }
        let stopped = current["execution"]["trials"]
            .as_array()
            .is_some_and(|trials| {
                trials.iter().any(|trial| {
                    trial["attempt"]["taskId"] == task_id
                        && trial["proof"].is_object()
                        && trial["review_watch"].is_null()
                })
            });
        if !stopped {
            return Err(denied());
        }
        Ok(())
    }

    /// Reconstruct the current mission and its approvals from journaled events.
    pub fn mission_state(&self, task_id: &str) -> Result<Value, HarnessError> {
        let mut view = project(&self.mission_events(task_id)?);
        if view["executionAvailable"] == true {
            let policy = serde_json::from_value::<execution::Run>(view["execution"].clone())
                .map(|run| run.ledger.policy)
                .map_err(|error| error.to_string());
            if let Err(reason) =
                policy.and_then(|policy| self.ensure_mission_executor(&view["plan"], policy))
            {
                view["executionAvailable"] = json!(false);
                view["reason"] = json!(reason);
            }
        }
        Ok(view)
    }

    fn ensure_mission_executor(
        &self,
        plan: &Value,
        policy: MissionBudgetPolicy,
    ) -> Result<(), String> {
        let backend = self
            .config
            .mission_executor
            .as_deref()
            .filter(|_| self.missions_enabled())
            .ok_or_else(|| STOP_UNAVAILABLE.to_owned())?;
        self.ensure_mission_policy(backend, plan)?;
        if backend.certify(plan)? != policy {
            return Err("the executor no longer certifies the approved budget guarantee".into());
        }
        Ok(())
    }

    fn ensure_mission_policy(
        &self,
        backend: &dyn MissionExecutor,
        plan: &Value,
    ) -> Result<(), String> {
        let pinned = MissionVerificationPolicy::from_plan(plan)?;
        let repo = plan["repo"].as_str().ok_or("approved repository missing")?;
        if backend.verification_policy(Path::new(repo))? != pinned {
            return Err("the project no longer approves the pinned verification policy".into());
        }
        let system = self.mission_system(plan)?;
        let limits = MissionLimits::for_project(Some(backend), Path::new(repo), system.as_ref())?;
        if MissionLimits::from_plan(plan)? != limits {
            return Err("the approved mission limits changed".into());
        }
        limits.check_tasks(
            plan["tasks"].as_array().ok_or("missing approved tasks")?,
            system.as_ref(),
        )?;
        Ok(())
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
        if input.note.len() > MAX_NOTE || input.deadline_secs == 0 || !input.budget.all_positive() {
            return Err(reject(
                "mission note is too long or a budget or deadline is zero",
            ));
        }
        if !valid_checks(&input.final_checks) {
            return Err(reject(
                "candidate checks must name distinct approved identifiers",
            ));
        }
        let limits = MissionLimits::for_project(
            self.config.mission_executor.as_deref(),
            &task.worktree.repo,
            task.system.as_ref(),
        )
        .map_err(Refusal::Model)?;
        let tasks = checked_tasks(input.tasks, limits.max_nodes).map_err(Refusal::Model)?;
        limits
            .check_tasks(&tasks, task.system.as_ref())
            .map_err(Refusal::Model)?;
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
        let events = self.mission_events(&task.id)?;
        let current = project(&events);
        if opened(&current) && current["execution"].is_object() && !can_replan(&current) {
            return Err(reject(
                "resolve the current mission state before proposing a revision",
            ));
        }
        let common = task.worktree.common_dir().map_err(HarnessError::from)?;
        let repo_identity =
            orcharness_kernel_platform::directory_identity(&common).map_err(HarnessError::from)?;
        let verification_policy = self
            .config
            .mission_executor
            .as_deref()
            .map(|executor| executor.verification_policy(&task.worktree.repo))
            .transpose()
            .map_err(Refusal::Model)?
            .unwrap_or_default();
        let mut plan = json!({
            "tasks": tasks, "note": input.note, "unattended": input.unattended,
            "deadlineSecs": input.deadline_secs, "budget": input.budget, "finalChecks": input.final_checks,
            "repo": task.worktree.repo, "repoIdentity": repo_identity,
            "base": task.worktree.base, "permissionMode": task.mode(),
            "verificationPolicy": verification_policy,
            "system":task.system_binding(), "limits":limits,
            "tainted": !task.taint.sources().is_empty()
        });
        MissionVerificationPolicy::from_plan(&plan).map_err(Refusal::Model)?;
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
        if current["pendingRevision"]["planDigest"] == hash {
            return Ok((
                format!(
                    "Mission revision {} still awaits operator approval.",
                    current["pendingRevision"]["revision"]
                ),
                Vec::new(),
            ));
        }
        if (opened(&current) || can_replan(&current)) && current["planDigest"] == hash {
            return Ok((
                format!(
                    "Mission revision {} already describes this plan.",
                    current["revision"]
                ),
                Vec::new(),
            ));
        }
        let number = next_revision_number(&events).ok_or_else(|| reject("too many revisions"))?;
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

    fn check_mission_answer(&self, task_id: &str, text: &str) -> Result<(), HarnessError> {
        if text.trim().is_empty()
            || text.len() > 2048
            || orcharness_kernel_store::redact::redact(text) != text
            || self
                .secret_values(task_id)
                .is_some_and(|values| !values.find(text).is_empty())
        {
            return Err(HarnessError::Plan(
                "invalid mission question or answer".into(),
            ));
        }
        Ok(())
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
            valid_label(value, 128)
                && orcharness_kernel_store::redact::redact(value) == value
                && self
                    .secret_values(task_id)
                    .is_none_or(|values| values.find(value).is_empty())
        };
        let answer = match (
            call.action,
            call.question_id.as_deref(),
            call.answer.as_deref(),
        ) {
            (Action::Answer, Some(id), Some(text))
                if valid_label(id, 64) && self.check_mission_answer(task_id, text).is_ok() =>
            {
                Some((id, text))
            }
            (Action::Answer, _, _) => return Err(invalid("invalid mission question or answer")),
            (_, None, None) => None,
            _ => return Err(invalid("question data requires an answer decision")),
        };
        let budget = match (call.action, call.budget) {
            (Action::ReviseBudget, Some(amount)) if amount.all_positive() => Some(amount),
            (Action::ReviseBudget, _) => {
                return Err(invalid("a budget revision needs three positive limits"))
            }
            (_, None) => None,
            _ => return Err(invalid("budget data requires a revise_budget decision")),
        };
        let restriction_policy = match (call.action, call.restriction_policy) {
            (Action::SetRestrictionPolicy, Some(value)) => Some(value),
            (Action::SetRestrictionPolicy, None) => {
                return Err(invalid("choose whether to enable the restriction policy"))
            }
            (_, None) => None,
            _ => {
                return Err(invalid(
                    "restrictionPolicy requires a set_restriction_policy decision",
                ))
            }
        };
        let attempt_id = match (call.action, call.attempt_id.as_deref()) {
            (Action::Retry | Action::Abandon | Action::ForceStop, Some(id))
                if reserved_worker_id(id) =>
            {
                Some(id)
            }
            (Action::Retry | Action::Abandon | Action::ForceStop, _) => {
                return Err(invalid("this mission control requires an exact attemptId"))
            }
            (_, None) => None,
            _ => return Err(invalid("attemptId requires a node control")),
        };
        let answer_digest = answer.map(|(_, text)| sha(&json!(text)));
        match (call.action, call.confirmation.as_deref()) {
            (Action::Apply, Some(value))
                if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) => {}
            (Action::Apply, _) => {
                return Err(invalid("mission application needs an exact confirmation"))
            }
            (_, None) => {}
            _ => {
                return Err(invalid(
                    "confirmation is only accepted for mission application",
                ))
            }
        }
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
                && previous.payload["questionId"] == json!(call.question_id)
                && previous.payload["answerDigest"] == json!(answer_digest)
                && previous.payload["confirmation"] == json!(call.confirmation)
                && previous.payload["budget"] == json!(budget)
                && previous.payload["attemptId"] == json!(attempt_id)
                && previous.payload["restrictionPolicy"] == json!(restriction_policy)
            {
                return Ok(previous.payload.clone());
            }
            return Err(invalid(
                "idempotency key already belongs to another decision",
            ));
        }
        let current = project(&events);
        let pending = &current["pendingRevision"];
        let pending_decision = pending["revision"] == call.revision
            && matches!(call.action, Action::Approve | Action::Reject);
        let application = matches!(call.action, Action::PrepareApply | Action::Apply);
        let policy_decision = match restriction_policy {
            Some(true) => can_replan(&current),
            Some(false) => current["execution"].is_object(),
            None => false,
        };
        if !pending_decision
            && (current["revision"] != call.revision
                || (!application && !policy_decision && !opened(&current)))
        {
            return Err(invalid("mission revision is missing, closed or stale"));
        }
        let _application_turn = application
            .then(|| plan::run::coordinator_turn_file_lock(&self.config.data_dir, task_id))
            .transpose()
            .map_err(|reason| {
                invalid(&format!(
                    "coordinator turn must be idle before application: {reason}"
                ))
            })?;
        if application {
            self.mission_authority_current(task_id, &events, &current["plan"])?
                .map_err(HarnessError::Plan)?;
            if current.get("execution").is_some_and(|run| {
                serde_json::from_value::<execution::Run>(run.clone())
                    .map_or(true, |run| run.unreconciled_work())
            }) {
                return Err(invalid(
                    "coordinator or worker work is not fully reconciled",
                ));
            }
        } else if matches!(
            current["state"].as_str(),
            Some("applying" | "application_uncertain")
        ) {
            return Err(invalid(
                "reconcile the current application before another mission decision",
            ));
        }
        let mut next = None;
        let mut stop = None;
        let mut action_receipt = Value::Null;
        let mut updated_revision = None;
        let backend = self.config.mission_executor.as_deref();
        let existing_run = || {
            serde_json::from_value::<execution::Run>(current["execution"].clone())
                .map_err(|error| HarnessError::Plan(error.to_string()))
        };
        let (state, reason) = match (call.action, backend) {
            (Action::Approve, Some(_)) if pending_decision && can_replan(&current) => {
                let _turn = plan::run::coordinator_turn_file_lock(&self.config.data_dir, task_id)
                    .map_err(|reason| {
                    invalid(&format!(
                        "coordinator turn must be idle before approving: {reason}"
                    ))
                })?;
                let run = self.prepare_mission_revision(
                    task_id,
                    &events,
                    &current,
                    pending,
                    existing_run()?,
                )?;
                next = Some(run);
                updated_revision = Some(pending.clone());
                ("replanning", None)
            }
            (Action::SetRestrictionPolicy, _) if policy_decision => {
                if current["approvedBy"] != call.operator {
                    return Err(invalid(
                        "only the approving operator may configure this restriction policy",
                    ));
                }
                (
                    current["state"]
                        .as_str()
                        .ok_or_else(|| invalid("mission state missing"))?,
                    None,
                )
            }
            (Action::Reject, _) if pending_decision => (
                current["state"]
                    .as_str()
                    .ok_or_else(|| invalid("mission state missing"))?,
                None,
            ),
            (Action::Approve, Some(backend)) if current["execution"].is_null() => {
                let _turn = plan::run::coordinator_turn_file_lock(&self.config.data_dir, task_id)
                    .map_err(|reason| {
                    invalid(&format!(
                        "coordinator turn must be idle before approving: {reason}"
                    ))
                })?;
                let plan = &current["plan"];
                match self
                    .mission_authority_current(task_id, &events, plan)?
                    .and_then(|()| {
                        if plan["finalChecks"].as_array().is_none_or(Vec::is_empty) {
                            return Err("the revision names no approved candidate check".into());
                        }
                        self.ensure_mission_policy(backend, plan)?;
                        backend.certify(plan)
                    }) {
                    Ok(policy) => {
                        next = Some(
                            execution::Run::approved(&call.revision, plan, now_ms(), policy)
                                .map_err(HarnessError::Plan)?,
                        );
                        ("running", None)
                    }
                    Err(reason) => ("held", Some(reason)),
                }
            }
            (Action::Approve, _) if current["execution"].is_null() => {
                ("held", Some(STOP_UNAVAILABLE.to_owned()))
            }
            (Action::Reject, _) if current["execution"].is_null() => ("rejected", None),
            (Action::Pause, Some(_)) if current["state"] == "running" => {
                let mut run = existing_run()?;
                run.change_state("paused")?;
                next = Some(run);
                ("paused", None)
            }
            (Action::Resume, Some(_))
                if matches!(current["state"].as_str(), Some("paused" | "stopped")) =>
            {
                let mut run = existing_run()?;
                if current["state"] == "stopped" && run.unreconciled_work() {
                    return Err(invalid(
                        "the stopped attempt awaits proof or a usage receipt",
                    ));
                }
                self.ensure_mission_executor(&current["plan"], run.ledger.policy)
                    .map_err(HarnessError::Plan)?;
                self.mission_authority_current(task_id, &events, &current["plan"])?
                    .map_err(HarnessError::Plan)?;
                run.check_deadline(now_ms())?;
                run.certification_reason = None;
                run.coordinator_closed = false;
                run.change_state("running")?;
                next = Some(run);
                ("running", None)
            }
            (Action::ReviseBudget, Some(backend))
                if matches!(
                    current["state"].as_str(),
                    Some("paused" | "stopped" | "budget_held")
                ) =>
            {
                if pending.is_object() {
                    return Err(invalid(
                        "decide the pending structural revision before revising the budget",
                    ));
                }
                let mut run = existing_run()?;
                if run.unreconciled_work() || run.ledger.violated {
                    return Err(invalid(
                        "resolve all work and enforced budget violations before revising the limit",
                    ));
                }
                self.mission_authority_current(task_id, &events, &current["plan"])?
                    .map_err(HarnessError::Plan)?;
                let raised = budget.ok_or_else(|| invalid("mission budget is missing"))?;
                let previous: MissionAmounts =
                    serde_json::from_value(current["plan"]["budget"].clone())
                        .map_err(|error| invalid(&error.to_string()))?;
                if raised == previous || !previous.fits(raised) {
                    return Err(invalid("a mission budget revision may only raise limits"));
                }
                let mut plan = current["plan"].clone();
                plan["budget"] = json!(raised);
                if backend.certify(&plan).map_err(HarnessError::Plan)? != run.ledger.policy {
                    return Err(invalid(
                        "the revised budget must retain the approved guarantee",
                    ));
                }
                let number =
                    next_revision_number(&events).ok_or_else(|| invalid("too many revisions"))?;
                let plan_digest = sha(&plan);
                let revision =
                    sha(&json!({"task":task_id,"number":number,"planDigest":plan_digest}));
                run.revision = revision.clone();
                run.set_budget(raised);
                run.admission_holds.clear();
                run.budget_stop_deadline_ms = None;
                run.change_state("paused")?;
                updated_revision = Some(json!({
                    "number":number,"previous":call.revision,"revision":revision,
                    "plan":plan,"planDigest":plan_digest,
                }));
                next = Some(run);
                ("paused", None)
            }
            (Action::Answer, Some(backend))
                if matches!(current["state"].as_str(), Some("running" | "paused")) =>
            {
                let (id, text) = answer.ok_or_else(|| invalid("mission answer is missing"))?;
                let mut run = existing_run()?;
                self.ensure_mission_executor(&current["plan"], run.ledger.policy)
                    .map_err(HarnessError::Plan)?;
                run.answer_question(id, text.to_owned(), now_ms(), backend)?;
                let state = if run.state == "paused" {
                    "paused"
                } else {
                    "running"
                };
                next = Some(run);
                (state, None)
            }
            (Action::Retry | Action::Abandon | Action::ForceStop, Some(_)) => {
                let mut run = existing_run()?;
                let control = match call.action {
                    Action::Retry => execution::NodeControl::Retry,
                    Action::Abandon => execution::NodeControl::Abandon,
                    _ => execution::NodeControl::ForceStop,
                };
                if call.action == Action::Retry
                    || call.action == Action::Abandon && run.state == "held"
                {
                    run.check_deadline(now_ms())?;
                    self.mission_authority_current(task_id, &events, &current["plan"])?
                        .map_err(HarnessError::Plan)?;
                    self.ensure_mission_executor(&current["plan"], run.ledger.policy)
                        .map_err(HarnessError::Plan)?;
                }
                let id = attempt_id
                    .ok_or_else(|| invalid("this mission control requires an exact attemptId"))?;
                run.control_node(control, id, &current["plan"])?;
                let state = if run.state == "running" {
                    "running"
                } else {
                    current["state"]
                        .as_str()
                        .ok_or_else(|| invalid("mission state missing"))?
                };
                next = Some(run);
                (state, None)
            }
            (Action::Stop | Action::Cancel, Some(backend)) if current["execution"].is_object() => {
                let mut run = existing_run()?;
                let state = if call.action == Action::Cancel {
                    "cancelling"
                } else {
                    "stopping"
                };
                let settled = if call.action == Action::Cancel {
                    "cancelled"
                } else {
                    "stopped"
                };
                run.change_state(state)?;
                next = Some(run);
                stop = Some((backend, settled));
                (state, None)
            }
            (Action::Cancel, _) if current["execution"].is_null() => ("cancelled", None),
            (Action::PrepareApply, _) if current["state"] == "verified" => {
                self.ensure_mission_executor(&current["plan"], existing_run()?.ledger.policy)
                    .map_err(HarnessError::Plan)?;
                let preview = self.preview_mission_apply(task_id, &current)?;
                action_receipt = json!({"preview":preview,"previewDigest":preview.confirmation()});
                ("verified", None)
            }
            (Action::Apply, _)
                if matches!(
                    current["state"].as_str(),
                    Some("verified" | "applying" | "applied" | "application_uncertain")
                ) =>
            {
                if current["state"] == "verified" {
                    self.ensure_mission_executor(&current["plan"], existing_run()?.ledger.policy)
                        .map_err(HarnessError::Plan)?;
                }
                let confirmation = call
                    .confirmation
                    .as_deref()
                    .ok_or_else(|| invalid("mission application needs an exact confirmation"))?;
                let prepared = events
                    .iter()
                    .rev()
                    .find(|event| {
                        event.kind == "mission.operator_decided"
                            && event.payload["action"] == "prepare_apply"
                            && event.payload["revision"] == call.revision
                            && event.payload["operator"] == call.operator
                            && event.payload["application"]["previewDigest"] == confirmation
                    })
                    .ok_or_else(|| invalid("no exact application preview for this operator"))?;
                let preview: application::Preview =
                    serde_json::from_value(prepared.payload["application"]["preview"].clone())
                        .map_err(|error| invalid(&error.to_string()))?;
                if preview.confirmation() != confirmation {
                    return Err(invalid("application preview was modified"));
                }
                action_receipt = self.confirmed_mission_apply(
                    task_id,
                    &current,
                    &preview,
                    &call.idempotency_key,
                )?;
                ("applied", None)
            }
            _ => {
                return Err(invalid(
                    "this mission state does not allow that operator decision",
                ))
            }
        };
        let approved = call.action == Action::Approve && next.is_some();
        let mut payload = json!({
            "revision":call.revision,"operator":call.operator,"idempotencyKey":call.idempotency_key,
            "action":call.action,"state":state,"approved":approved,"reason":reason,
            "questionId":call.question_id, "answerDigest":answer_digest,
            "confirmation":call.confirmation, "application":action_receipt, "budget":budget,
            "restrictionPolicy":restriction_policy, "attemptId":attempt_id,
        });
        if let Some(run) = &mut next {
            payload["execution"] = run.journal_payload();
        }
        if let Some(revision) = updated_revision {
            payload["updatedRevision"] = revision;
        }
        let decided = self.record(task_id, None, "mission.operator_decided", payload)?;
        if let (Some((backend, state)), Some(mut run)) = (stop, next) {
            self.stop_mission_run(task_id, &mut run, backend, state)?;
        }
        Ok(decided.payload)
    }

    fn prepare_mission_revision(
        &self,
        task_id: &str,
        events: &[Event],
        current: &Value,
        draft: &Value,
        mut run: execution::Run,
    ) -> Result<execution::Run, HarnessError> {
        let plan = &draft["plan"];
        if draft["planDigest"] != sha(plan)
            || draft["previous"] != current["revision"]
            || plan["repo"] != current["plan"]["repo"]
            || plan["repoIdentity"] != current["plan"]["repoIdentity"]
            || plan["permissionMode"] != current["plan"]["permissionMode"]
            || plan["finalChecks"].as_array().is_none_or(Vec::is_empty)
        {
            return Err(HarnessError::Plan(
                "the pending revision no longer proves the approved project and permission boundary".into(),
            ));
        }
        let revision = draft["revision"]
            .as_str()
            .ok_or_else(|| HarnessError::Plan("pending revision identifier is missing".into()))?;
        self.mission_authority_current(task_id, events, plan)?
            .map_err(HarnessError::Plan)?;
        self.ensure_mission_executor(plan, run.ledger.policy)
            .map_err(HarnessError::Plan)?;
        run.revise(revision, &current["plan"], plan)?;
        Ok(run)
    }

    fn mission_authority_current(
        &self,
        task_id: &str,
        events: &[Event],
        plan: &Value,
    ) -> Result<Result<(), String>, HarnessError> {
        let changes = self.journal.task_kinds(
            &[task_id],
            &[
                "task.mode_changed",
                "task.rebased",
                "task.engine_changed",
                "task.tainted",
                "task.rules_changed",
            ],
        )?;
        let since = events
            .iter()
            .rev()
            .find(|event| {
                (event.kind == "mission.revision_proposed"
                    && event.payload.get("plan") == Some(plan))
                    || (event.kind == "mission.operator_decided"
                        && event.payload["updatedRevision"].get("plan") == Some(plan))
            })
            .map_or(0, |event| event.seq);
        if let Err(reason) = self.mission_system(plan) {
            return Ok(Err(reason));
        }
        if plan["permissionMode"] != "auto" || changes.iter().any(|e| e.seq > since) {
            return Ok(Err(
                "coordinator authority changed after the proposal".into()
            ));
        }
        Ok(Ok(()))
    }

    /// Whether a configured executor may reconcile and launch approved work.
    pub fn mission_execution_enabled(&self) -> bool {
        self.missions_enabled() && self.config.mission_executor.is_some()
    }

    /// Reconcile one step per approved mission from durable facts.
    pub fn sweep_missions(&self) -> Result<(), HarnessError> {
        self.sweep_mission_steps(1)
    }

    /// Process one host wake, including the local work after a report. A
    /// report, stop, freeze and verification each take their own journal step.
    /// Release the coordinator lock between them so operator controls can win.
    pub fn sweep_ready_missions(&self) -> Result<(), HarnessError> {
        self.sweep_mission_steps(4)
    }

    fn sweep_mission_steps(&self, steps: usize) -> Result<(), HarnessError> {
        if !self.mission_execution_enabled() {
            return Ok(());
        }
        let tasks: std::collections::BTreeSet<_> = self
            .journal
            .kinds_since(0, &["mission.operator_decided"])?
            .into_iter()
            .filter(|event| event.payload["approved"] == true)
            .map(|event| event.task_id)
            .collect();
        let mut failure = None;
        for task in tasks {
            for _ in 0..steps {
                match self.reconcile_mission_step(&task, now_ms()) {
                    Ok(false) => break,
                    Ok(true) => {}
                    Err(error) => {
                        failure.get_or_insert(error);
                        break;
                    }
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Reconcile approved work from SQLite, whether the coordinator is open or closed.
    pub fn reconcile_mission(&self, task_id: &str) -> Result<Value, HarnessError> {
        self.reconcile_mission_at(task_id, now_ms())
    }

    fn reconcile_mission_at(
        &self,
        task_id: &str,
        decision_at_ms: i64,
    ) -> Result<Value, HarnessError> {
        self.reconcile_mission_step(task_id, decision_at_ms)?;
        self.mission_state(task_id)
    }

    fn reconcile_mission_step(
        &self,
        task_id: &str,
        decision_at_ms: i64,
    ) -> Result<bool, HarnessError> {
        if !self.missions_enabled() || self.config.mission_executor.is_none() {
            return Ok(false);
        }
        let lock = plan::run::coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = plan::run::coordinator_file_lock(&self.config.data_dir, task_id)
            .map_err(HarnessError::Plan)?;
        let events = self.mission_events(task_id)?;
        let view = project(&events);
        if self.apply_restriction_policy(task_id, &events, &view)? {
            return Ok(false);
        }
        if let (Some(backend), Some(run)) = (&self.config.mission_executor, view.get("execution")) {
            let mut run: execution::Run = serde_json::from_value(run.clone())
                .map_err(|error| HarnessError::Plan(error.to_string()))?;
            self.reconcile_node_stops(task_id, &mut run, backend.as_ref())?;
            if self.settle_mission_coordinator(&mut run, backend.as_ref()) {
                self.persist_mission_run(task_id, &mut run)?;
            }
            if view["state"] == "cancelling"
                || (view["state"] == "cancelled" && run.unreconciled_work())
            {
                self.stop_mission_run(task_id, &mut run, backend.as_ref(), "cancelled")?;
            } else if view["state"] == "budget_held" && run.unreconciled_work() {
                self.stop_budget_mission(task_id, &mut run, backend.as_ref(), now_ms())?;
            } else if view["state"] == "stopping"
                || (view["state"] == "stopped" && run.unreconciled_work())
            {
                self.stop_mission_run(task_id, &mut run, backend.as_ref(), "stopped")?;
            } else if view["state"] == "replanning" {
                if run.check_deadline(now_ms()).is_err() {
                    self.stop_mission_run(task_id, &mut run, backend.as_ref(), "deadline")?;
                } else {
                    self.reconcile_mission_revision(task_id, &mut run, backend.as_ref())?;
                }
            } else if matches!(
                run.state.as_str(),
                "executor_unavailable" | "unattended_failed" | "authority_changed" | "deadline"
            ) && run.unreconciled_work()
            {
                let state = run.state.clone();
                self.stop_mission_run(task_id, &mut run, backend.as_ref(), &state)?;
            } else if (run.state == "running" || run.unreconciled_work())
                && self
                    .mission_authority_current(task_id, &events, &view["plan"])?
                    .is_err()
            {
                self.stop_mission_run(task_id, &mut run, backend.as_ref(), "authority_changed")?;
            } else {
                self.reconcile_approved_mission(
                    task_id,
                    &view["plan"],
                    &mut run,
                    backend.as_ref(),
                )?;
            }
            let authority_current = self
                .mission_authority_current(task_id, &events, &view["plan"])?
                .is_ok();
            self.reconcile_mission_decisions(
                task_id,
                &view["plan"],
                &mut run,
                backend.as_ref(),
                authority_current,
                decision_at_ms,
            )?;
            return Ok(run.has_local_step());
        }
        Ok(false)
    }

    pub(super) fn mission_open(&self, task_id: &str) -> Result<bool, HarnessError> {
        Ok(opened(&self.mission_state(task_id)?))
    }
}

#[cfg(test)]
#[path = "mission/execution_tests.rs"]
mod execution_tests;
