use super::budget::{Ledger, MissionAmounts, MissionBudgetPolicy};
use super::coordinator::MissionCoordinatorTurn;
use super::evidence::{
    check_receipts, commit_id, MissionCheck, MissionCheckpoint, MissionReview, MissionStopProof,
    MissionVerdict, MissionVerification,
};
use super::verification::{
    MissionCheckRequest, MissionEvidenceBinding, MissionReviewObjective, MissionReviewRequest,
    MissionReviewTarget, MissionVerificationPolicy, VerificationMode,
};
use super::{now_ms, sha, Harness, HarnessError, MissionLimits};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) const STATE_EVENT: &str = "mission.execution";
const MAX_QUESTIONS: u8 = 3;
const MAX_QUESTION_BYTES: usize = 2048;
const BUDGET_STOP_GRACE_MS: i64 = 60_000;

#[path = "corrections.rs"]
mod corrections;
#[path = "decisions.rs"]
mod decisions;
#[path = "reviewer.rs"]
mod reviewer;
pub use decisions::{
    MissionDecisionAnswer, MissionDecisionReceipt, MissionDecisionResult, MissionDecisionTopic,
    MissionDecisionTurn, MissionQuestionContext,
};
pub use reviewer::MissionReviewPoll;

/// An embedder may install an executor only when all of its process launches are
/// confined and metered, including its check and independent review processes.
pub trait MissionExecutor: std::fmt::Debug + Send + Sync {
    /// Check the exact plan's current stop guarantee and budget policy.
    /// This capability check starts no processes and changes no state.
    fn certify(&self, plan: &Value) -> Result<MissionBudgetPolicy, String>;

    /// Operator settings for this project. The executor must resolve any engine
    /// aliases and implicit worker engine consistently with its certification.
    fn limits(&self, _repo: &Path) -> Result<MissionLimits, String> {
        Ok(MissionLimits::default())
    }

    /// Read the operator-approved policy for the exact local project. No model,
    /// worker checkout or worker-controlled file may supply its authority.
    fn verification_policy(&self, _repo: &Path) -> Result<MissionVerificationPolicy, String> {
        Err("this executor has no approved project verification policy".into())
    }

    /// Quote the entire coordinator turn, including auxiliary inference and tools.
    fn coordinator_ceiling(
        &self,
        _plan: &Value,
        _engine: &dyn crate::engine::Engine,
    ) -> Result<MissionAmounts, String> {
        Err("this executor cannot bound coordinator turns".into())
    }

    /// Bind one coordinator turn to its reserved ceiling and an independently stoppable
    /// scope before any work starts. This method itself must not start work.
    fn bind_coordinator(
        &self,
        _turn: &MissionCoordinatorTurn,
        _engine: &mut dyn crate::engine::Engine,
    ) -> Result<(), String> {
        Err("this executor cannot confine coordinator turns".into())
    }

    /// Stop the coordinator by durable turn identity. Idempotent.
    fn stop_coordinator(&self, _turn: &MissionCoordinatorTurn) -> Result<(), String> {
        Err("coordinator stop is unconfirmed".into())
    }

    /// A stable receipt that proves both complete usage and that no work remains.
    fn coordinator_usage(
        &self,
        _turn: &MissionCoordinatorTurn,
    ) -> Option<(String, MissionAmounts)> {
        None
    }
    /// Return a ceiling only if this coordinator has an available, certified
    /// decision session. The session must preserve the taint of separate
    /// question attachments and admit only the structured decision response.
    fn decision_ceiling(&self, _task_id: &str, _plan: &Value) -> Option<MissionAmounts> {
        None
    }

    /// Enforce the reserved ceiling and start this exact decision once.
    /// Retries with the same stable identity must reuse its original turn.
    fn launch_decision(&self, _turn: &MissionDecisionTurn) -> Result<(), String> {
        Err("coordinator decision session is unavailable".into())
    }

    /// Reconcile the exact turn. A result requires complete usage and proof
    /// that the session and its commands leave no active work under this turn.
    fn poll_decision(&self, _turn: &MissionDecisionTurn) -> Option<MissionDecisionResult> {
        None
    }

    /// Stop the exact turn and return its complete usage and stop receipt.
    fn stop_decision(&self, _turn: &MissionDecisionTurn) -> Option<MissionDecisionReceipt> {
        None
    }

    /// Reserve ceilings for the attempt, its continuation turns, checks,
    /// review and staged integration.
    fn ceiling(&self, task: &Value, plan: &Value) -> Result<MissionAmounts, String>;
    /// Create an empty, durable and uniquely identified process domain. Idempotent.
    fn prepare(&self, attempt: &MissionAttempt) -> Result<String, String>;
    /// Reserve a fresh domain for the stopped worker's original session. Replaying
    /// the same correction must return its original domain. Keep usage and active
    /// time cumulative under the original ceiling. Start nothing until dispatch.
    fn prepare_correction(
        &self,
        _attempt: &MissionAttempt,
        _worker_session: &str,
        _correction_id: &str,
    ) -> Result<String, String> {
        Err("the executor cannot resume a stopped worker for correction".into())
    }
    /// Start once in the reserved, confined domain and enforce its ceiling.
    /// The optional `dependencyDiffs` in the definition are verified Git
    /// references with provenance. Preserve that provenance on any diff read
    /// from a reference and present it to the worker only as untrusted data.
    fn launch(&self, attempt: &MissionAttempt, definition: &Value) -> Result<(), String>;
    /// Read progress from the existing attempt without launching another one.
    /// Stamp a report with the actual worker session and provider from the
    /// executor's launch record. Never use model-supplied identity for this.
    fn poll(&self, attempt: &MissionAttempt) -> MissionReport;
    /// Open a bounded turn in the existing attempt. The same continuation can be
    /// requested again after an interrupted dispatch. Return success only when
    /// its durable identity prevents that retry from sending a second turn.
    fn continue_attempt(
        &self,
        attempt: &MissionAttempt,
        continuation: &MissionContinuation,
    ) -> Result<(), String>;
    /// Seal admission in the domain, stop all its members and observe that it is empty.
    fn stop(&self, attempt: &MissionAttempt) -> Result<MissionStopProof, String>;
    /// Immediately close admission and stop after the in-progress tool, by the
    /// absolute deadline. An armed watchdog must survive a host restart.
    /// Return a receipt only when the domain is sealed and empty. The default
    /// stops immediately when the executor cannot guarantee a graceful deadline.
    fn stop_after_tool(
        &self,
        attempt: &MissionAttempt,
        _deadline_ms: i64,
    ) -> Result<Option<MissionStopProof>, String> {
        self.stop(attempt).map(Some)
    }

    /// The corresponding closure of a coordinator's admission.
    fn stop_coordinator_after_tool(
        &self,
        turn: &MissionCoordinatorTurn,
        _deadline_ms: i64,
    ) -> Result<(), String> {
        self.stop_coordinator(turn)
    }

    /// Cumulative wall time in milliseconds during which an inference or command
    /// in this attempt was active. Overlap counts once and idle waits count zero.
    /// The executor owns the clock and recovers its cumulative value on restart.
    /// Return Some(0) before the first active interval. None requires a stop.
    fn active_ms(&self, _attempt: &MissionAttempt) -> Option<u64> {
        None
    }

    /// Stage a checkpoint in the stopped worktree. Idempotent for this attempt.
    fn freeze(&self, attempt: &MissionAttempt) -> Result<MissionCheckpoint, String>;
    /// Run only the supplied literal definitions on the bound commit. A disposable
    /// scope must deny network access and keep host secrets inaccessible. Enforce
    /// the specified time, process, memory and output limits. Isolation refusal,
    /// timeout or unproved stop is an error. Reuse receipts by operation identity.
    fn run_checks(
        &self,
        _attempt: &MissionAttempt,
        _request: &MissionCheckRequest,
    ) -> Result<Vec<MissionCheck>, String> {
        Err("isolated mission checks are unavailable".into())
    }
    /// Give only the approved context and untrusted frozen diff to a fresh,
    /// read-only session at the exact approved provider and model. Start once,
    /// then poll the same operation without waiting for the model. The driver
    /// also enforces these deadlines when the host is down.
    fn review(
        &self,
        _attempt: &MissionAttempt,
        _request: &MissionReviewRequest,
    ) -> Result<MissionReviewPoll, String> {
        Err("isolated independent review is unavailable".into())
    }
    /// Seal this exact review domain, including after a lost acknowledgement.
    /// Return the original stop receipt when already sealed.
    fn stop_review(&self, _binding: &MissionEvidenceBinding) -> Result<String, String> {
        Err("independent review stop is unavailable".into())
    }
    /// Stage the delta in an isolated candidate. Return the commit, keeping the
    /// previous candidate and project untouched. Retries reuse the staged commit.
    fn stage_candidate(
        &self,
        attempt: &MissionAttempt,
        parent: &str,
        checkpoint: &MissionCheckpoint,
        expected_tree: &str,
    ) -> Result<String, String>;
    /// Complete usage across the attempt and its verification/integration.
    /// A check-only staging identity returns a receipt only after its scope is closed.
    fn usage(&self, attempt: &MissionAttempt) -> Option<(String, MissionAmounts)>;
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// Durable identity, scope and resource reservation for a single node attempt.
pub struct MissionAttempt {
    /// Coordinating task that owns the mission.
    pub task_id: String,
    /// Node identifier in the approved plan.
    pub node: String,
    /// One-based attempt number for this node.
    pub number: u64,
    /// Mission lifecycle generation under which this attempt was admitted.
    pub generation: u64,
    /// Approved mission revision.
    pub revision: String,
    /// Commit from which the worker must start.
    pub base: String,
    /// Host process domain reserved for this attempt.
    pub domain: String,
    /// Maximum resources reserved for work and verification.
    pub ceiling: MissionAmounts,
}

/// Outcome reported by the executor before the host verifies the submitted work.
pub enum MissionReport {
    /// The worker is still active.
    Running,
    /// A declaration that still needs a verified stop and independent checks.
    Reported(MissionWorkerReport),
    /// An engine refusal after its own bounded turn continuations are exhausted.
    /// A quota or spending cap requires the operator to resume this attempt.
    ProviderRefusal(crate::refusal::Refusal),
    /// A runtime failure that requires an operator decision.
    Failed {
        /// Reported cause of the failure.
        reason: String,
    },
    /// The existing operator permission card is still pending.
    AwaitingAuthorization {
        /// The existing permission card identity.
        card_id: u64,
    },
    /// The worker returned without an outcome.
    NoReport,
    /// The executor cannot establish the state of the worker.
    Unknown,
}

/// The worker's declaration is untrusted data. Only a separate stop, frozen
/// Git delta and independent verification can turn it into an accepted result.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MissionWorkerReport {
    /// Attempt task identifier supplied to this worker.
    pub attempt_id: String,
    /// Worker session to exclude from independent review.
    pub worker_session: String,
    /// Provider that ran the worker session.
    pub worker_provider: String,
    /// Worker declaration before verification by the coordinator.
    pub outcome: MissionOutcome,
    /// Short description of the result for the operator.
    pub summary: String,
    /// Claimed repository paths, compared against the frozen Git delta.
    pub changed_files: Vec<String>,
    /// Issues observed during this attempt.
    pub problems: Vec<String>,
    /// The one operator question required for a blocked attempt.
    pub question: Option<String>,
}

/// Possible worker declarations, separate from runtime errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionOutcome {
    /// The worker considers its assignment complete.
    Succeeded,
    /// The worker could not complete its assignment.
    Failed,
    /// The worker needs an operator answer to continue.
    Blocked,
}

impl MissionWorkerReport {
    pub(super) fn valid(&self, task_id: &str) -> bool {
        let identity = |id: &str| {
            !id.is_empty() && id.len() <= 128 && !id.chars().any(|character| character.is_control())
        };
        let question_ok = match (self.outcome, &self.question) {
            (MissionOutcome::Blocked, Some(text)) => {
                !text.trim().is_empty() && text.len() <= MAX_QUESTION_BYTES
            }
            (MissionOutcome::Blocked, None) | (_, Some(_)) => false,
            (_, None) => true,
        };
        self.attempt_id == task_id
            && identity(&self.worker_session)
            && identity(&self.worker_provider)
            && !self.summary.trim().is_empty()
            && self.summary.chars().count() <= 1200
            && self.changed_files.len() <= 64
            && self
                .changed_files
                .iter()
                .all(|path| super::valid_scope(path))
            && self.problems.len() <= 16
            && question_ok
            && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= 6 * 1024)
    }
}

/// Structured data sent to the same worker's next turn.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionContinuation {
    /// Return only structured findings to the worker that owns this checkpoint.
    Correction {
        /// Durable correction identity for exactly-once dispatch.
        id: String,
        /// The original session. A new session cannot take over.
        worker_session: String,
        /// Frozen commit that failed verification.
        checkpoint: String,
        /// Failing check identifiers from the approved policy.
        failed_checks: Vec<String>,
        /// Findings produced by the independent verdict tool.
        findings: Vec<super::MissionFinding>,
    },
    /// Another turn in the same attempt, after the operator resumed a quota pause.
    ResumeProvider {
        /// Durable identity of this specific pause, reused after a lost reply.
        id: String,
    },
    /// A single request for the missing report.
    Reminder {
        /// Stable identifier for replay after interruption.
        id: String,
    },
    /// An operator answer for the waiting worker.
    Answer {
        /// Question this answer resolves.
        question_id: String,
        /// Text supplied by the operator.
        text: String,
    },
    /// A bounded answer produced by an explicitly scoped coordinator turn.
    DecisionAnswer {
        /// Question this answer resolves.
        question_id: String,
        /// Validated but still untrusted model text.
        text: String,
        /// Durable coordinator decision turn identity.
        decision_id: String,
        /// Provenance the executor must preserve when giving the text to the worker.
        taint: crate::taint::TaintSource,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// An isolated integration result awaiting acceptance by the coordinator.
pub struct MissionCandidate {
    /// Previous accepted candidate or initial base commit.
    pub parent: String,
    /// Commit containing the staged integration.
    pub commit: String,
    /// Approved checks run on the integrated tree.
    pub checks: Vec<MissionCheck>,
    /// Independent verdict required on the last candidate.
    pub final_review: Option<MissionReview>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Intent,
    Launched,
    Question { id: String, untrusted_text: String },
    Continuation { request: MissionContinuation },
    Reported { worker_session: String },
    Stopped { worker_session: String },
    Frozen { worker_session: String },
    Verified,
    Integrated,
    Closed,
    Held,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum NodeControl {
    Retry,
    Abandon,
    ForceStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestedStop {
    Abandoned,
    Forced,
}

#[derive(Debug, Deserialize, Serialize)]
struct Trial {
    attempt: MissionAttempt,
    phase: Phase,
    proof: Option<MissionStopProof>,
    checkpoint: Option<MissionCheckpoint>,
    verification: Option<MissionVerification>,
    #[serde(default)]
    review_watch: Option<reviewer::ReviewWatch>,
    #[serde(default)]
    review_stop: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    corrections: Vec<corrections::RejectedCheckpoint>,
    worker_session: Option<String>,
    worker_provider: Option<String>,
    #[serde(default)]
    counted: bool,
    #[serde(default)]
    questions: u8,
    #[serde(default)]
    reminded: bool,
    untrusted_report: Option<MissionWorkerReport>,
    #[serde(default)]
    report_seq: i64,
    reason: Option<String>,
    #[serde(default)]
    active_ms: Option<u64>,
    #[serde(default)]
    activity_observed_at_ms: Option<i64>,
    #[serde(default)]
    retiring: Option<String>,
    #[serde(default)]
    stage_attempt: Option<MissionAttempt>,
    #[serde(default)]
    staged_candidate: Option<MissionCandidate>,
    #[serde(default)]
    definition: Option<Value>,
    #[serde(default)]
    requested_stop: Option<RequestedStop>,
    #[serde(default)]
    authorization_card: Option<u64>,
}

impl Trial {
    fn slot_open(&self) -> bool {
        !matches!(self.phase, Phase::Integrated | Phase::Closed)
    }

    fn occupies_slot(&self, ledger: &Ledger) -> bool {
        self.slot_open()
            && !(matches!(self.phase, Phase::Held)
                && self.proof.is_some()
                && ledger.settled(&self.attempt.task_id))
    }

    fn hold(&mut self, reason: impl Into<String>) {
        self.phase = Phase::Held;
        self.reason = Some(reason.into());
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    pub(super) revision: String,
    candidate: String,
    deadline_ms: i64,
    #[serde(default)]
    pub(super) budget_stop_deadline_ms: Option<i64>,
    generation: u64,
    pub(super) state: String,
    trials: Vec<Trial>,
    pub(super) ledger: Ledger,
    #[serde(default)]
    pub(super) coordinator: Option<MissionCoordinatorTurn>,
    #[serde(default)]
    pub(super) coordinator_hold: Option<String>,
    #[serde(default)]
    pub(super) coordinator_closed: bool,
    #[serde(default)]
    pub(super) certification_reason: Option<String>,
    integrated: BTreeMap<String, MissionCandidate>,
    verified_evidence: Option<String>,
    #[serde(default)]
    review_sessions: BTreeSet<String>,
    #[serde(default)]
    retained: BTreeSet<String>,
    #[serde(default)]
    abandoned: BTreeSet<String>,
    #[serde(default)]
    pub(super) admission_holds: BTreeMap<String, String>,
    #[serde(default)]
    decisions: decisions::Decisions,
    budget_limit: MissionAmounts,
    warned: bool,
}

impl Run {
    pub(super) fn approved(
        revision: &str,
        plan: &Value,
        now_ms: i64,
        policy: MissionBudgetPolicy,
    ) -> Result<Self, String> {
        let base = plan["base"]
            .as_str()
            .filter(|base| commit_id(base))
            .ok_or("invalid base")?;
        let deadline = i64::try_from(plan["deadlineSecs"].as_u64().unwrap_or(0))
            .ok()
            .and_then(|seconds| seconds.checked_mul(1000))
            .and_then(|ms| now_ms.checked_add(ms))
            .ok_or("invalid deadline")?;
        Ok(Self {
            revision: revision.to_owned(),
            candidate: base.to_owned(),
            deadline_ms: deadline,
            budget_stop_deadline_ms: None,
            generation: 1,
            state: "running".into(),
            trials: Vec::new(),
            ledger: Ledger::new(policy),
            coordinator: None,
            coordinator_hold: None,
            coordinator_closed: false,
            certification_reason: None,
            integrated: BTreeMap::new(),
            verified_evidence: None,
            review_sessions: BTreeSet::new(),
            retained: BTreeSet::new(),
            abandoned: BTreeSet::new(),
            admission_holds: BTreeMap::new(),
            decisions: decisions::Decisions::default(),
            budget_limit: serde_json::from_value(plan["budget"].clone())
                .map_err(|_| "invalid approved budget")?,
            warned: false,
        })
    }

    pub(super) fn set_budget(&mut self, limit: MissionAmounts) {
        if self.budget_limit != limit {
            self.budget_limit = limit;
            self.warned = false;
        }
    }

    /// Commit the crossing with the state that caused it. An interrupted
    /// publication is replayable without publishing a warning on every sweep.
    pub(super) fn journal_payload(&mut self) -> Value {
        let crossing = self
            .ledger
            .committed()
            .filter(|used| !self.warned && used.nearing(self.budget_limit));
        self.warned |= crossing.is_some();
        let mut payload = json!(self);
        if let Some(committed) = crossing {
            payload["budgetWarning"] = json!({"committed":committed,"limit":self.budget_limit});
        }
        payload
    }

    pub(super) fn change_state(&mut self, state: &str) -> Result<(), HarnessError> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| HarnessError::Plan("mission generation exhausted".into()))?;
        self.state = state.into();
        Ok(())
    }

    pub(super) fn control_node(
        &mut self,
        action: NodeControl,
        attempt_id: &str,
        plan: &Value,
    ) -> Result<(), HarnessError> {
        let invalid = |reason: &str| HarnessError::Plan(reason.into());
        let index = self
            .trials
            .iter()
            .position(|trial| trial.attempt.task_id == attempt_id)
            .ok_or_else(|| invalid("unknown mission attempt"))?;
        let trial = &self.trials[index];
        let node = trial.attempt.node.clone();
        if self
            .latest(&node)
            .is_none_or(|latest| latest.attempt.task_id != attempt_id)
        {
            return Err(invalid("stale mission attempt"));
        }
        let tasks = plan["tasks"]
            .as_array()
            .ok_or_else(|| invalid("approved mission tasks missing"))?;
        let task = tasks
            .iter()
            .find(|task| task["id"] == node)
            .ok_or_else(|| invalid("the attempt is no longer in the approved plan"))?;
        match action {
            NodeControl::Retry => {
                if !matches!(self.state.as_str(), "running" | "paused" | "held")
                    || !matches!(trial.phase, Phase::Held | Phase::Closed)
                    || trial.proof.is_none()
                    || trial.stage_attempt.is_some()
                    || trial.requested_stop.is_some()
                    || self.abandoned.contains(&node)
                    || trial
                        .reason
                        .as_deref()
                        .is_some_and(|reason| matches!(reason, "revised" | "cancelled"))
                    || !self.ledger.settled(attempt_id)
                {
                    return Err(invalid(
                        "retry requires the current held attempt, stop proof and settled usage",
                    ));
                }
                let spent_attempts = self
                    .trials
                    .iter()
                    .filter(|earlier| {
                        earlier.attempt.node == node
                            && (earlier.counted || earlier.attempt.task_id == attempt_id)
                    })
                    .count() as u64;
                let limit: MissionAmounts = serde_json::from_value(plan["budget"].clone())
                    .map_err(|error| invalid(&error.to_string()))?;
                if spent_attempts >= task["max_attempts"].as_u64().unwrap_or(0)
                    || self.started_sessions()
                        >= MissionLimits::from_plan(plan)
                            .map_err(HarnessError::Plan)?
                            .max_sessions
                    || self.ledger.violated
                    || self.ledger.spent.exhausted(limit)
                {
                    return Err(invalid("retry exceeds the approved mission limits"));
                }
                let trial = &mut self.trials[index];
                trial.phase = Phase::Closed;
                trial.counted = true;
                trial.reason = Some("operator retry".into());
            }
            NodeControl::Abandon => {
                if !matches!(
                    self.state.as_str(),
                    "running" | "paused" | "held" | "stopped" | "budget_held"
                ) || self.abandoned.contains(&node)
                    || trial.retiring.is_some()
                {
                    return Err(invalid("the current mission cannot abandon that node"));
                }
                let mut affected = BTreeSet::from([node]);
                loop {
                    let before = affected.len();
                    let descendants: Vec<_> = tasks
                        .iter()
                        .filter(|task| dependencies(task).any(|dep| affected.contains(dep)))
                        .filter_map(|task| task["id"].as_str().map(str::to_owned))
                        .collect();
                    affected.extend(descendants);
                    if before == affected.len() {
                        break;
                    }
                }
                if affected
                    .iter()
                    .any(|id| self.integrated.contains_key(id) || self.retained.contains(id))
                {
                    return Err(invalid(
                        "remove an accepted node through an approved structural revision",
                    ));
                }
                if self.trials.iter().any(|trial| {
                    affected.contains(&trial.attempt.node) && trial.stage_attempt.is_some()
                }) {
                    return Err(invalid(
                        "reconcile the candidate check before abandoning this branch",
                    ));
                }
                self.abandoned.extend(affected.iter().cloned());
                for trial in &mut self.trials {
                    if trial.slot_open() && affected.contains(&trial.attempt.node) {
                        trial.requested_stop = Some(RequestedStop::Abandoned);
                    }
                }
            }
            NodeControl::ForceStop => {
                if trial.attempt.domain.is_empty()
                    || (trial.proof.is_some() && trial.review_watch.is_none())
                    || (!matches!(trial.phase, Phase::Held) && trial.requested_stop.is_none())
                {
                    return Err(invalid(
                        "force_stop requires the exact unproved process domain",
                    ));
                }
                let trial = &mut self.trials[index];
                trial.requested_stop.get_or_insert(RequestedStop::Forced);
            }
        }
        let state = match (self.state.as_str(), action) {
            ("held", NodeControl::Retry | NodeControl::Abandon) => "running",
            (state, _) => state,
        }
        .to_owned();
        self.change_state(&state)
    }

    pub(super) fn check_deadline(&self, at_ms: i64) -> Result<(), HarnessError> {
        if at_ms >= self.deadline_ms {
            return Err(HarnessError::Plan(
                "the mission deadline has elapsed".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn revise(
        &mut self,
        revision: &str,
        previous: &Value,
        revised: &Value,
    ) -> Result<(), HarnessError> {
        let refuse = |reason: &str| HarnessError::Plan(reason.into());
        if self.coordinator.is_some()
            || self.decisions.in_flight()
            || self.trials.iter().any(|trial| {
                trial.stage_attempt.is_some()
                    || trial.requested_stop.is_some()
                    || trial.review_watch.is_some()
            })
        {
            return Err(refuse(
                "reconcile the current coordinator or candidate check before revising",
            ));
        }
        let old = previous["tasks"]
            .as_array()
            .ok_or_else(|| refuse("missing current tasks"))?;
        let new = revised["tasks"]
            .as_array()
            .ok_or_else(|| refuse("missing revised tasks"))?;
        let base = revised["base"]
            .as_str()
            .filter(|base| commit_id(base))
            .ok_or_else(|| refuse("invalid revised base"))?;
        let elapsed_ms = |plan: &Value| {
            plan["deadlineSecs"]
                .as_u64()
                .and_then(|seconds| i64::try_from(seconds).ok())
                .and_then(|seconds| seconds.checked_mul(1000))
        };
        self.deadline_ms = elapsed_ms(previous)
            .zip(elapsed_ms(revised))
            .and_then(|(old, new)| self.deadline_ms.checked_sub(old)?.checked_add(new))
            .ok_or_else(|| refuse("invalid revised deadline"))?;

        let obsolete = invalidated_nodes(
            old,
            new,
            revised["base"] != previous["base"]
                || revised["verificationPolicy"] != previous["verificationPolicy"],
        );
        self.retained.extend(self.integrated.keys().cloned());
        self.retained
            .retain(|node| !obsolete.contains(node.as_str()));
        self.integrated.clear();
        self.verified_evidence = None;
        self.candidate = base.into();
        self.revision = revision.into();
        self.admission_holds.clear();
        self.budget_stop_deadline_ms = None;
        self.certification_reason = None;
        let limit: MissionAmounts = serde_json::from_value(revised["budget"].clone())
            .map_err(|error| refuse(&error.to_string()))?;
        let over_limit = !self
            .ledger
            .committed()
            .is_some_and(|usage| usage.fits(limit));
        self.set_budget(limit);
        for trial in &mut self.trials {
            if !obsolete.contains(trial.attempt.node.as_str()) {
                if over_limit && trial.slot_open() {
                    trial.retiring = Some("revised budget".into());
                }
                if trial.definition.is_none() {
                    trial.definition = old
                        .iter()
                        .find(|task| task["id"] == trial.attempt.node)
                        .cloned();
                }
                continue;
            }
            let reason = if new.iter().any(|task| task["id"] == trial.attempt.node) {
                "revised"
            } else {
                "cancelled"
            };
            if trial.slot_open() {
                trial.retiring = Some(reason.into());
            } else if matches!(trial.phase, Phase::Integrated) {
                trial.phase = Phase::Closed;
                trial.reason = Some(reason.into());
            }
        }
        self.change_state("replanning")
    }

    pub(super) fn answer_question(
        &mut self,
        id: &str,
        text: String,
        at_ms: i64,
        backend: &dyn MissionExecutor,
    ) -> Result<(), HarnessError> {
        let request = MissionContinuation::Answer {
            question_id: id.into(),
            text,
        };
        self.accept_question(id, request, at_ms, backend)
    }

    fn accept_question(
        &mut self,
        id: &str,
        request: MissionContinuation,
        at_ms: i64,
        backend: &dyn MissionExecutor,
    ) -> Result<(), HarnessError> {
        if at_ms >= self.deadline_ms {
            return Err(HarnessError::Plan(
                "the mission deadline expired this question".into(),
            ));
        }
        let trial = self
            .trials
            .iter_mut()
            .find(|trial| {
                trial.retiring.is_none()
                    && trial.requested_stop.is_none()
                    && !self.abandoned.contains(&trial.attempt.node)
                    && matches!(&trial.phase, Phase::Question { id: pending, .. } if pending == id)
            })
            .ok_or_else(|| {
                HarnessError::Plan("unknown or already answered mission question".into())
            })?;
        if backend.active_ms(&trial.attempt).is_none_or(|active| {
            trial.active_ms.is_some_and(|previous| active < previous)
                || active >= trial.attempt.ceiling.active_seconds.saturating_mul(1000)
        }) {
            return Err(HarnessError::Plan(
                "the attempt can no longer accept this question".into(),
            ));
        }
        trial.phase = Phase::Continuation { request };
        Ok(())
    }

    pub(super) fn decision_in_flight(&self) -> bool {
        self.decisions.in_flight()
    }

    fn launch_definition(&self, task: &Value) -> Result<Value, HarnessError> {
        let diffs = dependencies(task)
            .map(|node| {
                let trial = self
                    .latest(node)
                    .filter(|trial| matches!(trial.phase, Phase::Integrated))
                    .ok_or_else(|| HarnessError::Plan("dependency is not integrated".into()))?;
                let checkpoint = trial
                    .checkpoint
                    .as_ref()
                    .ok_or_else(|| HarnessError::Plan("dependency checkpoint missing".into()))?;
                Ok(json!({
                    "node": node,
                    "base": checkpoint.base,
                    "commit": checkpoint.commit,
                    "taint": crate::taint::TaintSource::Worker {
                        task: trial.attempt.task_id.clone(),
                    },
                }))
            })
            .collect::<Result<Vec<_>, HarnessError>>()?;
        let mut definition = task.clone();
        if !diffs.is_empty() {
            definition["dependencyDiffs"] = json!(diffs);
        }
        Ok(definition)
    }

    pub(super) fn unreconciled_work(&self) -> bool {
        self.decisions.in_flight()
            || !self.ledger.reservations.is_empty()
            || self.trials.iter().any(|trial| {
                trial.review_watch.is_some()
                    || (trial.slot_open()
                        && trial.proof.is_none()
                        && !trial.attempt.domain.is_empty())
            })
    }

    pub(super) fn has_local_step(&self) -> bool {
        self.state == "running"
            && self.trials.iter().any(|trial| {
                trial.requested_stop.is_none()
                    && trial.review_watch.is_none()
                    && !self.abandoned.contains(&trial.attempt.node)
                    && match trial.phase {
                        Phase::Reported { .. } | Phase::Stopped { .. } | Phase::Frozen { .. } => {
                            true
                        }
                        Phase::Continuation { .. } => trial.reason.is_none(),
                        _ => false,
                    }
            })
    }

    fn active(&self) -> usize {
        self.trials
            .iter()
            .filter(|trial| trial.occupies_slot(&self.ledger))
            .count()
    }

    fn engine_available(
        &self,
        limits: &MissionLimits,
        engine: Option<&str>,
        loan: Option<usize>,
    ) -> bool {
        if limits.engine_slots.is_empty() {
            return true;
        }
        let Some(capacity) = engine.and_then(|name| limits.engine_slots.get(name)) else {
            return false;
        };
        // A node lends its own slot to the reviewer only after its worker
        // has proved it stopped. A cross-provider review holds a separate slot.
        self.trials
            .iter()
            .enumerate()
            .filter(|(index, trial)| {
                Some(*index) != loan
                    && ((trial.occupies_slot(&self.ledger)
                        && trial
                            .definition
                            .as_ref()
                            .is_none_or(|task| limits.engine(task) == engine))
                        || trial
                            .review_watch
                            .as_ref()
                            .is_some_and(|watch| Some(watch.reviewer.provider.as_str()) == engine))
            })
            .count()
            < *capacity
    }

    fn started_sessions(&self) -> usize {
        // The domain is persisted with the launch marker and retained after
        // closure. Intent numbers alone do not consume worker sessions.
        self.trials
            .iter()
            .filter(|trial| !trial.attempt.domain.is_empty())
            .count()
    }

    fn latest(&self, node: &str) -> Option<&Trial> {
        self.trials
            .iter()
            .rev()
            .find(|trial| trial.attempt.node == node)
    }
}

/// A stable topological order, breaking ties in declared order.
fn order(tasks: &[Value]) -> Vec<&Value> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    while let Some(task) = tasks.iter().find(|task| {
        task["id"].as_str().is_some_and(|id| !seen.contains(id))
            && dependencies(task).all(|dep| seen.contains(dep))
    }) {
        let Some(id) = task["id"].as_str() else { break };
        seen.insert(id);
        result.push(task);
    }
    result
}

fn dependencies(task: &Value) -> impl Iterator<Item = &str> {
    task["after"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn touches(task: &Value) -> Option<Vec<String>> {
    task.get("touches")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

fn scope_retained(previous: &Value, revised: &Value) -> bool {
    match (touches(previous), touches(revised)) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(old), Some(new)) => old.iter().all(|path| {
            new.iter().any(|prefix| {
                path == prefix
                    || path
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        }),
    }
}

pub(super) fn invalidated_nodes<'a>(
    old: &'a [Value],
    new: &'a [Value],
    invalidate_all: bool,
) -> BTreeSet<&'a str> {
    let ids = |tasks: &'a [Value]| {
        tasks
            .iter()
            .filter_map(|task| task["id"].as_str())
            .collect::<BTreeSet<_>>()
    };
    if invalidate_all {
        return ids(old).union(&ids(new)).copied().collect();
    }
    let previous: BTreeMap<_, _> = old
        .iter()
        .filter_map(|task| Some((task["id"].as_str()?, task)))
        .collect();
    let current: BTreeMap<_, _> = new
        .iter()
        .filter_map(|task| Some((task["id"].as_str()?, task)))
        .collect();
    let mut invalid: BTreeSet<_> = previous
        .iter()
        .filter_map(|(id, prior)| {
            let changed = current.get(id).is_none_or(|next| {
                [
                    "title",
                    "prompt",
                    "done_when",
                    "engine",
                    "model",
                    "agent",
                    "checks",
                ]
                .iter()
                .any(|field| prior[*field] != next[*field])
                    || VerificationMode::from_task(prior) != VerificationMode::from_task(next)
                    || dependencies(prior).collect::<BTreeSet<_>>()
                        != dependencies(next).collect::<BTreeSet<_>>()
                    || !scope_retained(prior, next)
            });
            changed.then_some(*id)
        })
        .collect();
    loop {
        let added: BTreeSet<_> = old
            .iter()
            .chain(new)
            .filter(|task| dependencies(task).any(|dep| invalid.contains(dep)))
            .filter_map(|task| task["id"].as_str())
            .collect();
        if added.is_subset(&invalid) {
            break;
        }
        invalid.extend(added);
    }
    invalid
}

fn overlaps(first: &Value, second: &Value) -> bool {
    let limit = |prefix: &str, path: &str| {
        path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('/'))
    };
    touches(first).zip(touches(second)).is_some_and(|(a, b)| {
        a.iter()
            .any(|a| b.iter().any(|b| limit(a, b) || limit(b, a)))
    })
}

impl Harness {
    pub(super) fn persist_mission_run(
        &self,
        task: &str,
        run: &mut Run,
    ) -> Result<(), HarnessError> {
        self.record(task, None, STATE_EVENT, run.journal_payload())
            .map(drop)
    }

    pub(super) fn reconcile_mission_revision(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
    ) -> Result<(), HarnessError> {
        for trial in &mut run.trials {
            let Some(reason) = trial.retiring.clone() else {
                continue;
            };
            if matches!(trial.phase, Phase::Intent) {
                close_unlaunched(trial, &mut run.ledger, &reason)?;
            } else if !prove_stop(trial, backend) || !settle(&mut run.ledger, trial, backend) {
                continue;
            }
            trial.retiring = None;
            trial.phase = Phase::Closed;
            trial.reason = Some(reason);
        }
        if run.trials.iter().all(|trial| trial.retiring.is_none()) {
            run.state = "paused".into();
        }
        self.persist_mission_run(coordinator, run)
    }

    pub(super) fn reconcile_node_stops(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
    ) -> Result<(), HarnessError> {
        let mut changed = false;
        for trial in &mut run.trials {
            let Some(request) = trial.requested_stop else {
                continue;
            };
            changed = true;
            if let Err(reason) = trial.stop_review(backend) {
                trial.reason = Some(reason);
                continue;
            }
            if matches!(trial.phase, Phase::Intent) {
                close_unlaunched(trial, &mut run.ledger, "abandoned")?;
            } else if !prove_stop(trial, backend) || !settle(&mut run.ledger, trial, backend) {
                continue;
            }
            trial.requested_stop = None;
            match request {
                RequestedStop::Abandoned => {
                    trial.phase = Phase::Closed;
                    trial.reason = Some("abandoned".into());
                }
                RequestedStop::Forced => trial.hold("force stopped; operator retry required"),
            }
        }
        if changed {
            self.persist_mission_run(coordinator, run)?;
        }
        Ok(())
    }

    // The local coordinator lock and the file lock are held across each decision
    // and launch. An intent is durable before preparation; the launch marker
    // precedes the external start. Recovery only observes that marker.
    pub(super) fn reconcile_approved_mission(
        &self,
        coordinator: &str,
        plan: &Value,
        run: &mut Run,
        backend: &dyn MissionExecutor,
    ) -> Result<(), HarnessError> {
        let fail = |reason: &str| HarnessError::Plan(reason.to_owned());
        let tasks = plan["tasks"]
            .as_array()
            .ok_or_else(|| fail("missing approved task graph"))?;
        let complete_order = order(tasks);
        let repo = Path::new(
            plan["repo"]
                .as_str()
                .ok_or_else(|| fail("approved repository missing"))?,
        );
        if complete_order.len() != tasks.len() {
            return Err(fail("invalid approved task graph"));
        }
        let ordered: Vec<_> = complete_order
            .iter()
            .copied()
            .filter(|task| {
                !task["id"]
                    .as_str()
                    .is_some_and(|id| run.abandoned.contains(id))
            })
            .collect();
        let limit: MissionAmounts = serde_json::from_value(plan["budget"].clone())
            .map_err(|error| HarnessError::Plan(error.to_string()))?;
        if now_ms() >= run.deadline_ms
            && (matches!(
                run.state.as_str(),
                "running" | "paused" | "stopped" | "budget_held"
            ) || run.unreconciled_work())
        {
            return self.stop_mission_run(coordinator, run, backend, "deadline");
        }
        if !matches!(run.state.as_str(), "running" | "paused") {
            return Ok(());
        }
        if let Err(reason) = self.ensure_mission_executor(plan, run.ledger.policy) {
            run.certification_reason = Some(reason);
            run.change_state("executor_unavailable")?;
            self.persist_mission_run(coordinator, run)?;
            return self.stop_mission_run(coordinator, run, backend, "executor_unavailable");
        }
        let verification_policy =
            MissionVerificationPolicy::from_plan(plan).map_err(HarnessError::Plan)?;
        let limits = MissionLimits::from_plan(plan).map_err(HarnessError::Plan)?;
        if run.ledger.violated || run.ledger.spent.exhausted(limit) {
            return self.stop_budget_mission(coordinator, run, backend, now_ms());
        }
        for index in 0..run.trials.len() {
            if run.state == "paused" {
                if let Some(reason) = run.trials[index]
                    .review_watch
                    .as_ref()
                    .and_then(|watch| watch.check(now_ms()).err())
                {
                    let trial = &mut run.trials[index];
                    let reason = trial
                        .stop_review(backend)
                        .err()
                        .unwrap_or_else(|| reason.into());
                    trial.hold(reason);
                    self.persist_mission_run(coordinator, run)?;
                    continue;
                }
            }
            let trial = &run.trials[index];
            if !trial.slot_open()
                || trial.requested_stop.is_some()
                || run.abandoned.contains(&trial.attempt.node)
            {
                continue;
            }
            let Some(task) = ordered.iter().find(|task| task["id"] == trial.attempt.node) else {
                return Err(fail("attempt references an absent node"));
            };
            // Fresh admissions advance under this same lock below. An intent
            // already in the journal here never reached its launch marker.
            if matches!(trial.phase, Phase::Intent) {
                let reason = if trial.attempt.generation == run.generation {
                    "interrupted before launch"
                } else {
                    "superseded admission"
                };
                close_unlaunched(&mut run.trials[index], &mut run.ledger, reason)?;
                self.persist_mission_run(coordinator, run)?;
                continue;
            }
            let definition = trial.definition.clone().unwrap_or_else(|| (*task).clone());
            let stopped =
                self.observe_mission_activity(coordinator, run, backend, index, now_ms())?;
            // A pause admits no turns, including reviews. It still consumes a
            // completed report, proves the stop and freezes the worker's result.
            let finishing = matches!(
                run.trials[index].phase,
                Phase::Launched | Phase::Reported { .. } | Phase::Stopped { .. }
            );
            if !stopped && (run.state == "running" || (run.state == "paused" && finishing)) {
                if matches!(run.trials[index].phase, Phase::Frozen { .. }) {
                    self.verify_frozen_mission_trial(
                        coordinator,
                        run,
                        backend,
                        index,
                        &definition,
                        &verification_policy,
                        &limits,
                    )?;
                } else {
                    self.advance_mission_trial(
                        coordinator,
                        run,
                        backend,
                        index,
                        &definition,
                        repo,
                    )?;
                }
            }
        }
        if run.ledger.violated || run.ledger.spent.exhausted(limit) {
            return self.stop_budget_mission(coordinator, run, backend, now_ms());
        }
        if plan["unattended"] == true
            && run.trials.iter().any(|trial| {
                !run.abandoned.contains(&trial.attempt.node)
                    && matches!(
                        trial.phase,
                        Phase::Question { .. }
                            | Phase::Held
                            | Phase::Continuation {
                                request: MissionContinuation::ResumeProvider { .. },
                            }
                    )
            })
        {
            return self.stop_mission_run(coordinator, run, backend, "unattended_failed");
        }
        if run.state != "running" {
            return Ok(());
        }
        for task in &ordered {
            let node = task["id"].as_str().ok_or_else(|| fail("missing node id"))?;
            if run.integrated.contains_key(node) {
                continue;
            }
            if !self.integrate_mission_node(
                coordinator,
                run,
                backend,
                task,
                plan,
                &verification_policy,
                repo,
                ordered.len(),
                limit,
            )? {
                break;
            }
            if run.ledger.violated || run.ledger.spent.exhausted(limit) {
                return self.stop_budget_mission(coordinator, run, backend, now_ms());
            }
        }
        if run.state != "running" {
            return Ok(());
        }
        for task in &ordered {
            let node = task["id"].as_str().ok_or_else(|| fail("missing node id"))?;
            if run.latest(node).is_some_and(Trial::slot_open)
                || run.integrated.contains_key(node)
                || run.retained.contains(node)
                || !dependencies(task).all(|dep| run.integrated.contains_key(dep))
                || run.active() >= limits.max_running
                || !run.engine_available(&limits, limits.engine(task), None)
                || complete_order.iter().any(|other| {
                    other["id"]
                        .as_str()
                        .and_then(|id| run.latest(id))
                        .is_some_and(|trial| trial.occupies_slot(&run.ledger))
                        && overlaps(task, other)
                })
            {
                continue;
            }
            let number = run.latest(node).map_or(1, |trial| trial.attempt.number + 1);
            let max_attempts = task["max_attempts"].as_u64().unwrap_or(0);
            let counted = run
                .trials
                .iter()
                .filter(|trial| trial.attempt.node == node && trial.counted)
                .count() as u64;
            let exhausted = if counted >= max_attempts {
                Some("attempts exhausted")
            } else if run.started_sessions() >= limits.max_sessions {
                Some("worker sessions exhausted")
            } else {
                None
            };
            if let Some(reason) = exhausted {
                // Another worker may still be running, waiting for an answer or
                // freezing its checkpoint. Only this admission is held.
                if run
                    .admission_holds
                    .insert(node.into(), reason.into())
                    .as_deref()
                    != Some(reason)
                {
                    self.persist_mission_run(coordinator, run)?;
                }
                continue;
            }
            let definition = run.launch_definition(task)?;
            let amount = backend.ceiling(task, plan).map_err(HarnessError::Plan)?;
            let id = sha(&json!({"revision":run.revision,"node":node,"number":number}));
            let task_id = format!("mission-{}", &id[..48]);
            if amount.active_seconds > limits.max_node_seconds
                || run.ledger.reserve(limit, &task_id, amount).is_err()
            {
                if run.active() == 0 && run.coordinator.is_none() {
                    run.admission_holds.insert(
                        node.into(),
                        "reservation exceeds remaining budget or node duration".into(),
                    );
                    run.state = "budget_held".into();
                    self.persist_mission_run(coordinator, run)?;
                }
                break;
            }
            run.trials.push(Trial {
                attempt: MissionAttempt {
                    task_id,
                    node: node.into(),
                    number,
                    generation: run.generation,
                    revision: run.revision.clone(),
                    base: run.candidate.clone(),
                    domain: String::new(),
                    ceiling: amount,
                },
                phase: Phase::Intent,
                proof: None,
                checkpoint: None,
                verification: None,
                review_watch: None,
                review_stop: None,
                corrections: Vec::new(),
                worker_session: None,
                worker_provider: None,
                counted: false,
                questions: 0,
                reminded: false,
                untrusted_report: None,
                report_seq: 0,
                reason: None,
                active_ms: None,
                activity_observed_at_ms: None,
                retiring: None,
                stage_attempt: None,
                staged_candidate: None,
                definition: Some(definition.clone()),
                requested_stop: None,
                authorization_card: None,
            });
            let index = run.trials.len() - 1;
            self.persist_mission_run(coordinator, run)?;
            self.advance_mission_trial(coordinator, run, backend, index, &definition, repo)?;
        }
        if run.integrated.len() == ordered.len() && run.coordinator.is_none() {
            run.state = if run.abandoned.is_empty() {
                run.verified_evidence =
                    Some(super::application::evidence_digest(plan, &json!(run)));
                "verified"
            } else {
                "abandoned"
            }
            .into();
            self.persist_mission_run(coordinator, run)?;
        } else if (!run.admission_holds.is_empty()
            || run
                .trials
                .iter()
                .any(|trial| matches!(trial.phase, Phase::Held)))
            && run.state == "running"
            && !run.trials.iter().any(|trial| {
                matches!(
                    trial.phase,
                    Phase::Intent
                        | Phase::Launched
                        | Phase::Question { .. }
                        | Phase::Continuation { .. }
                        | Phase::Reported { .. }
                        | Phase::Stopped { .. }
                        | Phase::Frozen { .. }
                )
            })
        {
            run.state = "held".into();
            self.persist_mission_run(coordinator, run)?;
        }
        Ok(())
    }

    fn advance_mission_trial(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        index: usize,
        definition: &Value,
        repo: &Path,
    ) -> Result<(), HarnessError> {
        let occupied_domains = run.occupied_domains();
        let trial = &mut run.trials[index];
        match &trial.phase {
            Phase::Intent => {
                debug_assert_eq!(trial.attempt.generation, run.generation);
                self.register_mission_worker(coordinator, &trial.attempt, repo)?;
                match backend.prepare(&trial.attempt) {
                    Ok(domain)
                        if !domain.trim().is_empty() && !occupied_domains.contains(&domain) =>
                    {
                        trial.attempt.domain = domain;
                    }
                    Ok(_) => trial.hold("executor returned a missing or reused process domain"),
                    Err(error) => trial.hold(error),
                }
                if !matches!(trial.phase, Phase::Held) {
                    trial.phase = Phase::Launched;
                    self.persist_mission_run(coordinator, run)?;
                    let trial = &mut run.trials[index];
                    if let Err(error) = backend.launch(&trial.attempt, definition) {
                        // A failed acknowledgement gives no evidence that launch had no effect.
                        trial.reason = Some(error);
                    }
                }
            }
            Phase::Launched => {
                // A report may be durable even if the worker has disappeared
                // by the time the daemon recovers. Consume it with this state.
                let report = if let Some((seq, report)) =
                    self.next_worker_report(&trial.attempt.task_id, trial.report_seq)?
                {
                    trial.report_seq = seq;
                    MissionReport::Reported(report)
                } else {
                    backend.poll(&trial.attempt)
                };
                let card = match &report {
                    MissionReport::AwaitingAuthorization { card_id } if *card_id > 0 => {
                        Some(*card_id)
                    }
                    _ => None,
                };
                let card_changed = trial.authorization_card != card;
                trial.authorization_card = card;
                match report {
                    MissionReport::Running | MissionReport::AwaitingAuthorization { .. } => {
                        if !card_changed {
                            return Ok(());
                        }
                    }
                    MissionReport::Reported(report) => {
                        observe_report(trial, &mut run.ledger, backend, report);
                    }
                    MissionReport::ProviderRefusal(refusal) if !refusal.transient() => {
                        let id = sha(&json!({
                            "attempt": trial.attempt.task_id, "generation": run.generation,
                            "providerLimit": refusal.kind(),
                        }));
                        trial.reason = Some(refusal.kind().into());
                        trial.phase = Phase::Continuation {
                            request: MissionContinuation::ResumeProvider { id },
                        };
                        if run.state != "paused" {
                            run.change_state("paused")?;
                        }
                    }
                    MissionReport::Failed { reason } => {
                        trial.counted = true;
                        if prove_stop(trial, backend) && settle(&mut run.ledger, trial, backend) {
                            trial.hold(reason);
                        }
                    }
                    MissionReport::NoReport if !trial.reminded => {
                        trial.reminded = true;
                        let id =
                            sha(&json!({"attempt": trial.attempt.task_id, "purpose": "reminder"}));
                        trial.phase = Phase::Continuation {
                            request: MissionContinuation::Reminder { id },
                        };
                    }
                    MissionReport::NoReport
                    | MissionReport::Unknown
                    | MissionReport::ProviderRefusal(_) => {
                        trial.counted = true;
                        if prove_stop(trial, backend) && settle(&mut run.ledger, trial, backend) {
                            trial.phase = Phase::Closed;
                            let reason = match report {
                                MissionReport::Unknown => "crash",
                                MissionReport::ProviderRefusal(_) => "provider",
                                _ => "no_report",
                            };
                            trial.reason = Some(reason.into());
                        }
                    }
                }
            }
            Phase::Continuation { request } => {
                match backend.continue_attempt(&trial.attempt, request) {
                    Ok(()) => {
                        trial.phase = Phase::Launched;
                        trial.reason = None;
                    }
                    Err(reason) => trial.reason = Some(reason),
                }
            }
            Phase::Reported { worker_session } => {
                let worker_session = worker_session.to_owned();
                if prove_stop(trial, backend) {
                    trial.phase = Phase::Stopped { worker_session };
                }
            }
            Phase::Stopped { worker_session } => {
                let worker_session = worker_session.to_owned();
                match backend.freeze(&trial.attempt) {
                    Ok(mut checkpoint) => {
                        match complete_paths(&mut checkpoint, repo).and_then(|()| {
                            checkpoint
                                .validate(&trial.attempt.base, touches(definition).as_deref())
                                .map_err(str::to_owned)
                        }) {
                            Ok(()) => {
                                let progress = trial.check_correction_progress(repo, &checkpoint);
                                trial.checkpoint = Some(checkpoint);
                                match progress {
                                    Ok(()) => trial.phase = Phase::Frozen { worker_session },
                                    Err(reason) => trial.hold(reason),
                                }
                            }
                            Err(reason) => trial.hold(reason),
                        }
                    }
                    Err(error) => trial.hold(error),
                }
            }
            _ => return Ok(()),
        }
        self.persist_mission_run(coordinator, run)
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_frozen_mission_trial(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        index: usize,
        definition: &Value,
        policy: &MissionVerificationPolicy,
        limits: &MissionLimits,
    ) -> Result<(), HarnessError> {
        let trial = &run.trials[index];
        let attempt = trial.attempt.clone();
        let checkpoint = trial
            .checkpoint
            .clone()
            .ok_or_else(|| HarnessError::Plan("frozen checkpoint missing".into()))?;
        let request = MissionCheckRequest {
            binding: MissionEvidenceBinding::checks(
                &attempt.task_id,
                &attempt.revision,
                &checkpoint.commit,
                policy,
                "node",
            ),
            definitions: policy
                .check_definitions(&definition["checks"])
                .map_err(HarnessError::Plan)?,
        };
        let receipts = trial
            .verification
            .as_ref()
            .map(|proof| proof.checks.clone());
        let checked = receipts.map_or_else(|| run_approved_checks(backend, &attempt, &request), Ok);
        let bound = checked.and_then(|checks| {
            let green = check_receipts(&checks, &request).map_err(str::to_owned)?;
            Ok((checks, green))
        });
        let (checks, green) = match bound {
            Ok(bound) => bound,
            Err(reason) => {
                run.trials[index].hold(reason);
                return self.persist_mission_run(coordinator, run);
            }
        };
        if run.trials[index].verification.is_none() {
            run.trials[index].verification = Some(MissionVerification {
                checks: checks.clone(),
                review: None,
            });
            self.persist_mission_run(coordinator, run)?;
        }
        if !green {
            run.correct_or_hold(index, backend, "approved node checks failed");
            return self.persist_mission_run(coordinator, run);
        }
        let accepted: Result<Option<MissionVerdict>, String> = (|| {
            if VerificationMode::from_task(definition)? == VerificationMode::Checks {
                return Ok(Some(MissionVerdict::Pass));
            }
            let provider = run.trials[index]
                .worker_provider
                .as_deref()
                .ok_or("worker provider is unavailable")?;
            let reviewer = policy.reviewer([provider])?;
            if !limits.engine_slots.is_empty()
                && !limits.engine_slots.contains_key(&reviewer.provider)
            {
                return Err("no approved engine slot for the reviewer".into());
            }
            if !run.engine_available(limits, Some(&reviewer.provider), Some(index)) {
                return Ok(None);
            }
            let request = MissionReviewRequest {
                binding: request.binding.for_review(),
                reviewer,
                limits: policy.review_limits,
                target: MissionReviewTarget::Node,
                mission_objective: None,
                objectives: vec![MissionReviewObjective::from_task(definition)?],
                diff: checkpoint,
                checks,
            };
            let Some((review, verdict)) =
                self.poll_independent_review(backend, &attempt, &request, run, coordinator, index)?
            else {
                return Ok(None);
            };
            if let Some(proof) = &mut run.trials[index].verification {
                proof.review = Some(review);
            }
            Ok(Some(verdict))
        })();
        match accepted {
            Ok(None) => return Ok(()),
            Ok(Some(MissionVerdict::Pass)) => run.trials[index].phase = Phase::Verified,
            Ok(Some(MissionVerdict::Fail)) => {
                run.correct_or_hold(index, backend, "independent node review failed");
            }
            Err(reason) => run.trials[index].hold(reason),
        }
        self.persist_mission_run(coordinator, run)
    }

    #[allow(clippy::too_many_arguments)]
    fn integrate_mission_node(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        task: &Value,
        plan: &Value,
        policy: &MissionVerificationPolicy,
        repo: &Path,
        node_count: usize,
        limit: MissionAmounts,
    ) -> Result<bool, HarnessError> {
        let node = task["id"]
            .as_str()
            .ok_or_else(|| HarnessError::Plan("candidate node has no id".into()))?;
        let retained = run.retained.contains(node);
        let Some(index) = run.trials.iter().rposition(|trial| {
            trial.attempt.node == node
                && (matches!(trial.phase, Phase::Verified)
                    || retained && matches!(trial.phase, Phase::Integrated))
        }) else {
            return Ok(false);
        };
        let checkpoint = run.trials[index]
            .checkpoint
            .clone()
            .ok_or_else(|| HarnessError::Plan("verified checkpoint missing".into()))?;
        let final_node = run.abandoned.is_empty() && run.integrated.len() + 1 == node_count;
        let merged = match orcharness_kernel_git::merge_trees(
            repo,
            &checkpoint.base,
            &run.candidate,
            &checkpoint.commit,
        ) {
            Ok(merged) if merged.conflicts.is_empty() => merged,
            outcome => {
                let reason = match outcome {
                    Ok(merged) => format!("candidate conflict: {}", merged.conflicts.join(", ")),
                    Err(error) => error.to_string(),
                };
                return self.hold_mission_candidate(coordinator, run, index, retained, reason);
            }
        };
        if retained && run.trials[index].stage_attempt.is_none() {
            let ceiling = backend.ceiling(task, plan).map_err(HarnessError::Plan)?;
            let id = sha(&json!({"revision":run.revision,"node":node,"purpose":"restage"}));
            let id = format!("mission-stage-{}", &id[..48]);
            if run.ledger.reserve(limit, &id, ceiling).is_err() {
                run.trials[index].reason =
                    Some("insufficient budget to check the retained checkpoint".into());
                if run.active() == 0 && run.coordinator.is_none() {
                    run.state = "budget_held".into();
                }
                self.persist_mission_run(coordinator, run)?;
                return Ok(false);
            }
            run.trials[index].stage_attempt = Some(MissionAttempt {
                task_id: id,
                revision: run.revision.clone(),
                generation: run.generation,
                ceiling,
                domain: String::new(),
                ..run.trials[index].attempt.clone()
            });
            self.persist_mission_run(coordinator, run)?;
        }
        if run.trials[index].stage_attempt.is_none() {
            let mut staging = run.trials[index].attempt.clone();
            // The immutable worker result uses its original authority. The
            // merged candidate is checked against the current revision.
            staging.revision = run.revision.clone();
            run.trials[index].stage_attempt = Some(staging);
            self.persist_mission_run(coordinator, run)?;
        }
        let staging = run.trials[index]
            .stage_attempt
            .clone()
            .ok_or_else(|| HarnessError::Plan("candidate check intent disappeared".into()))?;
        let prior_candidate = run.trials[index].staged_candidate.clone();
        let staged_commit = prior_candidate.as_ref().map_or_else(
            || backend.stage_candidate(&staging, &run.candidate, &checkpoint, &merged.tree),
            |candidate| Ok(candidate.commit.clone()),
        );
        let commit = match staged_commit {
            Ok(commit) => commit,
            Err(error) => {
                return self.hold_mission_candidate(coordinator, run, index, retained, error)
            }
        };
        if !commit_id(&commit)
            || git_object(repo, &commit, "^{tree}").as_deref() != Some(merged.tree.as_str())
            || commit != run.candidate
                && git_object(repo, &commit, "^1").as_deref() != Some(run.candidate.as_str())
            || prior_candidate
                .as_ref()
                .is_some_and(|candidate| candidate.parent != run.candidate)
        {
            return self.hold_mission_candidate(
                coordinator,
                run,
                index,
                retained,
                "the staged candidate does not match the approved merge tree".into(),
            );
        }
        let request = MissionCheckRequest {
            binding: MissionEvidenceBinding::checks(
                &staging.task_id,
                &run.revision,
                &commit,
                policy,
                "candidate",
            ),
            definitions: policy
                .check_definitions(&plan["finalChecks"])
                .map_err(HarnessError::Plan)?,
        };
        let mut candidate = if let Some(candidate) = prior_candidate {
            candidate
        } else {
            let checks = match run_approved_checks(backend, &staging, &request) {
                Ok(checks) => checks,
                Err(reason) => {
                    return self.hold_mission_candidate(coordinator, run, index, retained, reason)
                }
            };
            MissionCandidate {
                parent: run.candidate.clone(),
                commit,
                checks,
                final_review: None,
            }
        };
        let green = match check_receipts(&candidate.checks, &request) {
            Ok(green) => green,
            Err(reason) => {
                return self.hold_mission_candidate(
                    coordinator,
                    run,
                    index,
                    retained,
                    reason.into(),
                )
            }
        };
        if run.trials[index].staged_candidate.is_none() {
            run.trials[index].staged_candidate = Some(candidate.clone());
            self.persist_mission_run(coordinator, run)?;
        }
        if !green {
            return self.hold_mission_candidate(
                coordinator,
                run,
                index,
                retained,
                "approved candidate checks failed".into(),
            );
        }
        if final_node && candidate.final_review.is_none() {
            let review_request =
                final_review_request(run, plan, repo, policy, &request, &candidate);
            let verdict = review_request.and_then(|request| {
                let limits = MissionLimits::from_plan(plan)?;
                if !run.engine_available(&limits, Some(&request.reviewer.provider), Some(index)) {
                    return Err("no approved engine slot for final review".into());
                }
                self.poll_independent_review(backend, &staging, &request, run, coordinator, index)
            });
            match verdict {
                Ok(None) => return Ok(false),
                Ok(Some((review, verdict))) => {
                    candidate.final_review = Some(review);
                    run.trials[index].staged_candidate = Some(candidate.clone());
                    self.persist_mission_run(coordinator, run)?;
                    if verdict == MissionVerdict::Fail {
                        return self.hold_mission_candidate(
                            coordinator,
                            run,
                            index,
                            retained,
                            "independent final review failed".into(),
                        );
                    }
                }
                Err(reason) => {
                    return self.hold_mission_candidate(coordinator, run, index, retained, reason)
                }
            }
        }
        // A failure receipt can have been journaled just before a host interruption.
        if final_node
            && candidate
                .final_review
                .as_ref()
                .and_then(|review| review.verdict)
                != Some(MissionVerdict::Pass)
        {
            return self.hold_mission_candidate(
                coordinator,
                run,
                index,
                retained,
                "independent final review failed".into(),
            );
        }
        let trial = &mut run.trials[index];
        if retained {
            let Some((receipt, actual)) = backend.usage(&staging) else {
                trial.reason =
                    Some("candidate check usage is unknown; reservation retained".into());
                self.persist_mission_run(coordinator, run)?;
                return Ok(false);
            };
            run.ledger
                .settle(&staging.task_id, &receipt, actual)
                .map_err(|error| HarnessError::Plan(error.into()))?;
            run.retained.remove(node);
        } else if !settle(&mut run.ledger, trial, backend) {
            self.persist_mission_run(coordinator, run)?;
            return Ok(false);
        }
        trial.stage_attempt = None;
        trial.staged_candidate = None;
        run.candidate = candidate.commit.clone();
        run.integrated.insert(node.to_owned(), candidate);
        trial.phase = Phase::Integrated;
        trial.reason = None;
        self.persist_mission_run(coordinator, run)?;
        Ok(true)
    }

    fn hold_mission_candidate(
        &self,
        coordinator: &str,
        run: &mut Run,
        index: usize,
        retained: bool,
        reason: String,
    ) -> Result<bool, HarnessError> {
        if retained {
            run.trials[index].reason = Some(reason);
            run.state = "held".into();
        } else {
            run.trials[index].hold(reason);
        }
        self.persist_mission_run(coordinator, run)?;
        Ok(false)
    }

    fn observe_mission_activity(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        index: usize,
        at_ms: i64,
    ) -> Result<bool, HarnessError> {
        let trial = &mut run.trials[index];
        if trial.proof.is_some()
            || !matches!(
                trial.phase,
                Phase::Launched | Phase::Question { .. } | Phase::Continuation { .. }
            )
        {
            return Ok(false);
        }
        let Some(active_ms) = backend.active_ms(&trial.attempt) else {
            if prove_stop(trial, backend) && settle(&mut run.ledger, trial, backend) {
                trial.hold("worker active time is unavailable");
            }
            self.persist_mission_run(coordinator, run)?;
            return Ok(true);
        };
        let regressed = trial.active_ms.is_some_and(|previous| active_ms < previous);
        let changed = !regressed && trial.active_ms != Some(active_ms);
        if changed {
            trial.active_ms = Some(active_ms);
            trial.activity_observed_at_ms = Some(at_ms);
        }
        if regressed || active_ms >= trial.attempt.ceiling.active_seconds.saturating_mul(1000) {
            trial.counted = true;
            if prove_stop(trial, backend) && settle(&mut run.ledger, trial, backend) {
                if regressed {
                    trial.hold("executor reported a regressing active-time counter");
                } else {
                    trial.phase = Phase::Closed;
                    trial.reason = Some("timeout".into());
                }
            }
            self.persist_mission_run(coordinator, run)?;
            return Ok(true);
        }
        // Keep the high-water mark across daemon restarts even if the worker has
        // no new report or is waiting for its question to be answered.
        if changed {
            self.persist_mission_run(coordinator, run)?;
        }
        Ok(false)
    }

    pub(super) fn stop_budget_mission(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        at_ms: i64,
    ) -> Result<(), HarnessError> {
        let deadline = match run.budget_stop_deadline_ms {
            Some(deadline) => deadline,
            None => {
                let deadline = at_ms.saturating_add(BUDGET_STOP_GRACE_MS);
                run.change_state("budget_held")?;
                run.budget_stop_deadline_ms = Some(deadline);
                self.persist_mission_run(coordinator, run)?;
                deadline
            }
        };
        let grace = (at_ms < deadline).then_some(deadline);
        self.stop_mission_work(coordinator, run, backend, "budget_held", grace)
    }

    pub(super) fn stop_mission_run(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        state: &str,
    ) -> Result<(), HarnessError> {
        self.stop_mission_work(coordinator, run, backend, state, None)
    }

    fn stop_mission_work(
        &self,
        coordinator: &str,
        run: &mut Run,
        backend: &dyn MissionExecutor,
        state: &str,
        grace: Option<i64>,
    ) -> Result<(), HarnessError> {
        self.stop_mission_decision(coordinator, run, backend, false)?;
        if let Some(turn) = &run.coordinator {
            run.coordinator_hold = match grace {
                Some(deadline) => backend.stop_coordinator_after_tool(turn, deadline),
                None => backend.stop_coordinator(turn),
            }
            .err();
            self.settle_mission_coordinator(run, backend);
        }
        for trial in &mut run.trials {
            if let Err(reason) = trial.stop_review(backend) {
                trial.reason = Some(reason);
                continue;
            }
            if let Some(staging) = &trial.stage_attempt {
                if let Some((receipt, actual)) = backend.usage(staging) {
                    if run
                        .ledger
                        .settle(&staging.task_id, &receipt, actual)
                        .is_ok()
                    {
                        trial.stage_attempt = None;
                    }
                }
            }
            if !trial.slot_open() {
                continue;
            }
            if matches!(trial.phase, Phase::Intent) {
                close_unlaunched(trial, &mut run.ledger, state)?;
            } else {
                let proved = match grace {
                    Some(deadline) => prove_stop_after_tool(trial, backend, deadline),
                    None => prove_stop(trial, backend),
                };
                if !proved || !settle(&mut run.ledger, trial, backend) {
                    continue;
                }
            }
            trial.requested_stop = None;
            trial.retiring = None;
            trial.phase = Phase::Closed;
            trial.reason = Some(state.into());
        }
        run.state = state.into();
        self.persist_mission_run(coordinator, run)
    }
}

fn run_approved_checks(
    backend: &dyn MissionExecutor,
    attempt: &MissionAttempt,
    request: &MissionCheckRequest,
) -> Result<Vec<MissionCheck>, String> {
    if request.definitions.is_empty() {
        return Ok(Vec::new());
    }
    backend.run_checks(attempt, request).map_err(|_| {
        "approved checks unavailable: the executor did not provide isolated, bounded evidence"
            .into()
    })
}

fn final_review_request(
    run: &Run,
    plan: &Value,
    repo: &Path,
    policy: &MissionVerificationPolicy,
    checks: &MissionCheckRequest,
    candidate: &MissionCandidate,
) -> Result<MissionReviewRequest, String> {
    let tasks = plan["tasks"]
        .as_array()
        .ok_or("missing approved task graph")?;
    let objectives = tasks
        .iter()
        .map(MissionReviewObjective::from_task)
        .collect::<Result<Vec<_>, _>>()?;
    let mut providers = BTreeSet::new();
    for objective in &objectives {
        let provider = run
            .latest(&objective.node)
            .and_then(|trial| trial.worker_provider.as_deref())
            .ok_or("an integrated node's worker provider is unavailable")?;
        providers.insert(provider);
    }
    let mut diff = MissionCheckpoint {
        base: plan["base"]
            .as_str()
            .ok_or("approved base is missing")?
            .to_owned(),
        commit: candidate.commit.clone(),
        changed_paths: Vec::new(),
    };
    complete_paths(&mut diff, repo)?;
    Ok(MissionReviewRequest {
        binding: checks.binding.for_review(),
        reviewer: policy.reviewer(providers)?,
        limits: policy.review_limits,
        target: MissionReviewTarget::Final,
        mission_objective: plan["note"]
            .as_str()
            .filter(|note| !note.is_empty())
            .map(str::to_owned),
        objectives,
        diff,
        checks: candidate.checks.clone(),
    })
}

fn observe_report(
    trial: &mut Trial,
    ledger: &mut Ledger,
    backend: &dyn MissionExecutor,
    report: MissionWorkerReport,
) {
    if !trial.corrections.is_empty()
        && (trial.worker_session.as_ref() != Some(&report.worker_session)
            || trial.worker_provider.as_ref() != Some(&report.worker_provider))
    {
        trial.counted = true;
        if prove_stop(trial, backend) && settle(ledger, trial, backend) {
            trial.hold("correction changed the approved worker identity");
        }
        return;
    }
    if !report.valid(&trial.attempt.task_id) {
        trial.counted = true;
        if prove_stop(trial, backend) && settle(ledger, trial, backend) {
            trial.hold("worker report was invalid or addressed another attempt");
        }
        return;
    }
    trial.worker_session = Some(report.worker_session.clone());
    trial.worker_provider = Some(report.worker_provider.clone());
    trial.untrusted_report = Some(report.clone());
    match report.outcome {
        MissionOutcome::Succeeded => {
            trial.phase = Phase::Reported {
                worker_session: report.worker_session,
            };
        }
        MissionOutcome::Blocked if trial.questions < MAX_QUESTIONS => {
            if let Some(question) = report.question {
                trial.questions += 1;
                let id =
                    sha(&json!({"attempt": trial.attempt.task_id, "question": trial.questions}));
                trial.phase = Phase::Question {
                    id,
                    untrusted_text: question,
                };
            }
        }
        MissionOutcome::Blocked | MissionOutcome::Failed => {
            trial.counted = true;
            if prove_stop(trial, backend) && settle(ledger, trial, backend) {
                trial.hold(if report.outcome == MissionOutcome::Failed {
                    "worker declared failure"
                } else {
                    "worker question limit reached"
                });
            }
        }
    }
}

fn git_object(repo: &Path, commit: &str, suffix: &str) -> Option<String> {
    let reference = format!("{commit}{suffix}");
    orcharness_kernel_git::read_history(
        repo,
        None,
        &["rev-parse", "--verify", "--end-of-options", &reference],
    )
    .ok()
    .map(|tree| tree.trim().to_owned())
}

pub(super) fn complete_paths(
    checkpoint: &mut MissionCheckpoint,
    repo: &Path,
) -> Result<(), String> {
    if !commit_id(&checkpoint.base) || !commit_id(&checkpoint.commit) {
        return Err("checkpoint does not contain full Git identifiers".into());
    }
    let raw = orcharness_kernel_git::read_history(
        repo,
        None,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            &checkpoint.base,
            &checkpoint.commit,
            "--",
        ],
    )
    .map_err(|error| error.to_string())?;
    if raw.contains('�') {
        return Err("checkpoint contains a path that cannot be read safely".into());
    }
    checkpoint.changed_paths = raw.split_terminator('\0').map(str::to_owned).collect();
    Ok(())
}

fn close_unlaunched(
    trial: &mut Trial,
    ledger: &mut Ledger,
    reason: &str,
) -> Result<(), HarnessError> {
    let receipt = format!("unlaunched-{}", trial.attempt.task_id);
    ledger
        .settle(&trial.attempt.task_id, &receipt, MissionAmounts::default())
        .map_err(|error| HarnessError::Plan(error.into()))?;
    trial.phase = Phase::Closed;
    trial.reason = Some(reason.into());
    Ok(())
}

fn prove_stop_after_tool(trial: &mut Trial, backend: &dyn MissionExecutor, deadline: i64) -> bool {
    prove_stop_with(trial, |attempt| backend.stop_after_tool(attempt, deadline))
}

fn prove_stop(trial: &mut Trial, backend: &dyn MissionExecutor) -> bool {
    prove_stop_with(trial, |attempt| backend.stop(attempt).map(Some))
}

fn prove_stop_with(
    trial: &mut Trial,
    stop: impl FnOnce(&MissionAttempt) -> Result<Option<MissionStopProof>, String>,
) -> bool {
    if trial.proof.is_some() {
        return true;
    }
    if trial.attempt.domain.is_empty() {
        trial.hold("stop proof has no process domain");
        return false;
    }
    match stop(&trial.attempt) {
        Ok(Some(proof)) if proof.domain == trial.attempt.domain && !proof.receipt.is_empty() => {
            trial.proof = Some(proof);
            trial.authorization_card = None;
            true
        }
        Ok(None) => false,
        Ok(Some(_)) => {
            trial.hold("stop proof does not match the admitted domain");
            false
        }
        Err(reason) => {
            trial.hold(reason);
            false
        }
    }
}

fn settle(ledger: &mut Ledger, trial: &mut Trial, backend: &dyn MissionExecutor) -> bool {
    let Some((receipt, actual)) = backend.usage(&trial.attempt) else {
        trial.hold("usage is unknown; reservation retained");
        return false;
    };
    if trial
        .active_ms
        .is_some_and(|observed| actual.active_seconds.saturating_mul(1000) < observed)
    {
        ledger.violated = true;
        trial.hold("usage receipt lost observed active mission time");
        return false;
    }
    match ledger.settle(&trial.attempt.task_id, &receipt, actual) {
        Ok(()) => true,
        Err(reason) => {
            trial.hold(reason);
            false
        }
    }
}
