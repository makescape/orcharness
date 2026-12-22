//! The goal loop (`docs/agents/goal-loop.md`): an objective that persists across turns.
//!
//! The journal is the only state: `goal.*` events, folded by [`GoalState::fold`]. One
//! decision, [`Harness::goal_next`], is called by every driver (the host's session thread,
//! the CLI) after a turn of a task whose goal is active; neither decides anything itself.
mod checks;
mod prompts;

use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// Commands a goal may declare as its checks.
pub const MAX_CHECKS: usize = 8;
/// Identical idle or empty turns in a row before the goal stops.
const MAX_STREAK: u32 = 3;
/// Checks refused in a row on a worktree that did not change before the goal is blocked.
const MAX_UNCHANGED_CHECKS: u32 = 3;
/// A blocker's or an answer's text kept as the reason.
const REASON_CHARS: usize = 500;
/// What the model's claim keeps of its summary.
const CLAIM_CHARS: usize = 2000;

/// Bounds on wall time, token use and autonomous continuation turns for one goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalLimits {
    /// Continuation turns the harness may start.
    pub continuations: u32,
    /// Wall time from the goal's creation.
    pub seconds: u64,
    /// Tokens of the task spent since the goal's creation; `None`: no cap.
    #[serde(default)]
    pub tokens: Option<u64>,
}

impl Default for GoalLimits {
    fn default() -> Self {
        Self {
            continuations: 40,
            seconds: 4 * 60 * 60,
            tokens: None,
        }
    }
}

/// What a user or the CLI asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalSpec {
    /// User objective that persists across turns until the goal ends.
    pub objective: String,
    /// Commands run, in order, when the model claims the goal done.
    #[serde(default)]
    pub checks: Vec<String>,
    /// Optional custom bounds used instead of the default limits.
    #[serde(default)]
    pub limits: Option<GoalLimits>,
}

/// Durable lifecycle state of a goal, replayed from the task journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// The harness may keep scheduling turns for the goal.
    Active,
    /// The user paused automatic continuation.
    Paused,
    /// The goal is waiting for the user to clear a reported blocker.
    Blocked,
    /// A goal limit or provider budget is stopping automatic continuation.
    BudgetLimited,
    /// The harness accepted completion and the required checks.
    Completed,
    /// The goal ended through the runtime's failure path.
    Error,
    /// The user removed the goal from the task.
    Cleared,
}

impl GoalStatus {
    fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::BudgetLimited => "budget_limited",
            Self::Completed => "completed",
            Self::Error => "error",
            Self::Cleared => "cleared",
        }
    }

    /// A goal that still holds the task: no other may be set.
    pub fn open(self) -> bool {
        matches!(
            self,
            Self::Active | Self::Paused | Self::Blocked | Self::BudgetLimited
        )
    }
}

/// Operator action for a goal already bound to the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    /// Pause autonomous turns for the current goal.
    Pause,
    /// Resume an existing goal after pause or a resolvable blockage.
    Resume,
    /// Remove the existing goal.
    Clear,
}

/// The goal of a task as its journal says.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalState {
    /// Journal identifier of the current goal.
    pub id: String,
    /// The persisted user objective.
    pub objective: String,
    /// Shell checks required when the model claims completion.
    pub checks: Vec<String>,
    /// Effective autonomy, time and token limits applied to the goal.
    pub limits: GoalLimits,
    /// Latest recorded lifecycle state.
    pub status: GoalStatus,
    /// Operator-visible diagnostic attached to the latest state change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Count of autonomous turns admitted so far for the goal.
    pub continuations: u32,
    /// Unix milliseconds when the goal was created.
    pub created_ms: i64,
    /// Measured token usage charged to the goal.
    pub tokens_used: u64,
    #[serde(skip)]
    created_seq: i64,
    #[serde(skip)]
    tokens_at_start: u64,
    /// A claim not yet checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    #[serde(skip)]
    judged: Vec<(u32, String)>,
    /// Where the streaks start: a resume restarts them, never the record of judged turns.
    #[serde(skip)]
    streak_start: usize,
    #[serde(skip)]
    last_failed_tree: Option<String>,
    #[serde(skip)]
    unchanged_checks: u32,
    #[serde(skip)]
    wrap_up_sent: bool,
}

impl GoalState {
    /// The last goal of these events, `None` without one.
    pub fn fold(events: &[Event]) -> Option<Self> {
        let mut goal: Option<Self> = None;
        let mut tokens = 0;
        for event in events {
            let p = &event.payload;
            if event.kind == "budget.usage" {
                if let Some(total) = p["tokens"].as_u64() {
                    tokens = total.saturating_sub(p["titleUsage"]["tokens"].as_u64().unwrap_or(0));
                }
                if let Some(goal) = goal.as_mut() {
                    goal.tokens_used = tokens.saturating_sub(goal.tokens_at_start);
                }
                continue;
            }
            if event.kind == "goal.created" {
                let spec: GoalSpec = serde_json::from_value(p["spec"].clone()).unwrap_or_default();
                goal = Some(Self {
                    id: p["id"].as_str().unwrap_or_default().to_owned(),
                    objective: spec.objective,
                    checks: spec.checks,
                    limits: spec.limits.unwrap_or_default(),
                    status: GoalStatus::Active,
                    reason: None,
                    continuations: 0,
                    created_ms: event.ts_ms,
                    tokens_used: 0,
                    created_seq: event.seq,
                    tokens_at_start: tokens,
                    claim: None,
                    judged: Vec::new(),
                    streak_start: 0,
                    last_failed_tree: None,
                    unchanged_checks: 0,
                    wrap_up_sent: false,
                });
                continue;
            }
            let Some(goal) = goal.as_mut().filter(|g| p["id"] == g.id.as_str()) else {
                continue;
            };
            match event.kind.as_str() {
                "goal.status" => {
                    if let Ok(status) = serde_json::from_value(p["status"].clone()) {
                        goal.status = status;
                    }
                    goal.reason = p["reason"].as_str().map(str::to_owned);
                    if p["resumed"] == true {
                        goal.streak_start = goal.judged.len();
                        goal.unchanged_checks = 0;
                    }
                    if p["wrapUp"] == true {
                        goal.wrap_up_sent = true;
                    }
                }
                "goal.continued" => goal.continuations = p["n"].as_u64().unwrap_or(0) as u32,
                "goal.claimed" => goal.claim = p["summary"].as_str().map(str::to_owned),
                "goal.checked" => {
                    goal.claim = None;
                    if p["ok"] == true {
                        goal.unchanged_checks = 0;
                    } else {
                        let tree = p["tree"].as_str().map(str::to_owned);
                        if p["skipped"] == true {
                            goal.unchanged_checks += 1;
                        } else {
                            goal.unchanged_checks = 0;
                            goal.last_failed_tree = tree;
                        }
                    }
                }
                "goal.judged" => {
                    if let (Some(turn), Some(outcome)) = (p["turn"].as_u64(), p["outcome"].as_str())
                    {
                        goal.judged.push((turn as u32, outcome.to_owned()));
                    }
                }
                _ => {}
            }
        }
        goal
    }

    /// Outcomes `kind` at the end of the judged turns, in a row.
    fn streak(&self, kind: &str) -> u32 {
        self.judged[self.streak_start.min(self.judged.len())..]
            .iter()
            .rev()
            .take_while(|(_, outcome)| outcome == kind)
            .count() as u32
    }

    fn judged(&self, turn: u32) -> bool {
        self.judged.iter().any(|(t, _)| *t == turn)
    }

    fn elapsed(&self, now_ms: i64) -> Duration {
        Duration::from_millis(now_ms.saturating_sub(self.created_ms).max(0) as u64)
    }

    /// The limit spent, if one is.
    fn spent(&self, now_ms: i64) -> Option<&'static str> {
        if self.continuations >= self.limits.continuations {
            Some("continuations")
        } else if self.elapsed(now_ms) >= Duration::from_secs(self.limits.seconds) {
            Some("time")
        } else if self
            .limits
            .tokens
            .is_some_and(|max| self.tokens_used >= max)
        {
            Some("tokens")
        } else {
            None
        }
    }
}

/// A message that starts with `/goal`: what a client sends, whatever its path to the task
/// (a start, a resume, a send). `None` for any other message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalMessage {
    /// `/goal <objective>`; the objective may be empty, which [`Harness::set_goal`] refuses.
    Set(String),
    /// `/goal pause`, `/goal resume` (`reprendre`), `/goal clear` (`effacer`).
    Control(GoalAction),
}

impl GoalMessage {
    /// Recognizes `/goal` commands and separates actions from objective text.
    pub fn parse(message: &str) -> Option<Self> {
        let rest = message.trim().strip_prefix("/goal")?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        Some(match rest.trim() {
            "pause" => Self::Control(GoalAction::Pause),
            "resume" | "reprendre" => Self::Control(GoalAction::Resume),
            "clear" | "effacer" => Self::Control(GoalAction::Clear),
            objective => Self::Set(objective.to_owned()),
        })
    }
}

/// What a driver does after a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalStep {
    /// No active goal: nothing to do.
    Idle,
    /// Start this turn now, unless a human turn is waiting (it goes first).
    Continue(String),
    /// Ask again after this delay, or once no background command runs (`None`).
    Wait(Option<Duration>),
}

/// What one finished turn did, from its events.
struct TurnFacts {
    turn: u32,
    goal_turn: bool,
    failed: Option<String>,
    executed: usize,
    answered: Option<String>,
    started_job: bool,
}

fn facts(events: &[Event], turn: u32) -> TurnFacts {
    let of_turn = || events.iter().filter(move |e| e.turn == Some(turn));
    let started = of_turn().find(|e| e.kind == "turn.started");
    TurnFacts {
        turn,
        goal_turn: started.is_some_and(|e| e.payload["goal"].is_object()),
        // An interruption by its code; any other failure by what the thread says of it
        // (`tool_call_limit` alone would not tell the user what to do).
        failed: of_turn().find(|e| e.kind == "turn.failed").map(|e| {
            let reason = e.payload["reason"].as_str();
            reason
                .filter(|reason| *reason == "interrupted")
                .or(e.payload["error"].as_str())
                .or(reason)
                .unwrap_or("failed")
                .to_owned()
        }),
        executed: of_turn().filter(|e| e.kind == "kernel.exec").count(),
        answered: of_turn()
            .filter(|e| e.kind == "engine.message")
            .filter_map(|e| e.payload["text"].as_str())
            .rfind(|text| !text.trim().is_empty())
            .map(str::to_owned),
        started_job: of_turn().any(|e| e.kind == "kernel.job_started"),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

impl Harness {
    /// Whether the harness enables the persistent goals feature.
    pub fn goal_enabled(&self) -> bool {
        self.config.flags.on(Flag::RuntimeGoal)
    }

    /// Reads the current goal state by replaying the task journal.
    pub fn goal(&self, task_id: &str) -> Result<Option<GoalState>, HarnessError> {
        Ok(GoalState::fold(&self.journal.task_events(task_id)?))
    }

    /// A session opened again: its active goal waits for the user rather than spending.
    pub fn goal_reopened(&self, task_id: &str) -> Result<(), HarnessError> {
        if !self.goal_enabled() {
            return Ok(());
        }
        if let Some(goal) = self
            .goal(task_id)?
            .filter(|g| g.status == GoalStatus::Active)
        {
            self.goal_status(
                task_id,
                None,
                &goal.id,
                GoalStatus::Paused,
                Some("session reopened: resume to continue"),
                json!({}),
            )?;
        }
        Ok(())
    }

    /// A new goal for the task. Refused while another one holds it (clear it first).
    pub fn set_goal(&self, task_id: &str, spec: GoalSpec) -> Result<GoalState, HarnessError> {
        if !self.goal_enabled() {
            return Err(goal_error("the goal loop is disabled (runtime.goal)"));
        }
        if spec.objective.trim().is_empty() {
            return Err(goal_error("empty objective"));
        }
        if spec.checks.len() > MAX_CHECKS || spec.checks.iter().any(|c| c.trim().is_empty()) {
            return Err(goal_error(&format!(
                "checks: at most {MAX_CHECKS} non-empty commands"
            )));
        }
        if let Some(limits) = spec.limits {
            if limits.continuations == 0 || limits.seconds == 0 || limits.tokens == Some(0) {
                return Err(goal_error("goal limits: positive values only"));
            }
        }
        let events = self.journal.task_events(task_id)?;
        if !events.iter().any(|e| e.kind == "task.created") {
            return Err(goal_error(&format!("unknown task {task_id}")));
        }
        if let Some(goal) = GoalState::fold(&events).filter(|g| g.status.open()) {
            return Err(goal_error(&format!(
                "a goal is already in progress ({}): clear it first",
                goal.status.name()
            )));
        }
        let spec = GoalSpec {
            objective: spec.objective,
            checks: spec.checks.iter().map(|c| c.trim().to_owned()).collect(),
            limits: Some(spec.limits.unwrap_or_default()),
        };
        let id = format!("g{}", events.last().map_or(0, |e| e.seq) + 1);
        self.record(
            task_id,
            None,
            "goal.created",
            json!({"id": id, "spec": spec}),
        )?;
        self.goal(task_id)?
            .ok_or_else(|| goal_error("goal unreadable once created"))
    }

    /// Pause, resume or clear the task's goal. Resuming restarts its streaks; a goal whose
    /// limit is spent stays `budget_limited`.
    pub fn control_goal(
        &self,
        task_id: &str,
        action: GoalAction,
    ) -> Result<GoalState, HarnessError> {
        self.control_goal_said(task_id, action, None)
    }

    /// [`Self::control_goal`] asked by a message (`/goal pause`): its text is journaled with
    /// the change, and the thread shows it as the user's.
    pub fn control_goal_said(
        &self,
        task_id: &str,
        action: GoalAction,
        said: Option<&str>,
    ) -> Result<GoalState, HarnessError> {
        if !self.goal_enabled() {
            return Err(goal_error("the goal loop is disabled (runtime.goal)"));
        }
        let goal = self
            .goal(task_id)?
            .filter(|g| g.status.open())
            .ok_or_else(|| goal_error("no goal in progress"))?;
        let (status, mut extra) = match action {
            GoalAction::Pause if goal.status == GoalStatus::Active => {
                (GoalStatus::Paused, json!({}))
            }
            GoalAction::Pause => return Ok(goal),
            GoalAction::Resume if goal.spent(now_ms()).is_some() => {
                return Err(goal_error(
                    "goal limit reached: create another one to continue",
                ))
            }
            GoalAction::Resume => (GoalStatus::Active, json!({"resumed": true})),
            GoalAction::Clear => (GoalStatus::Cleared, json!({})),
        };
        if let Some(said) = said {
            extra["message"] = json!(said.trim());
        }
        let reason = match action {
            GoalAction::Pause => Some("paused"),
            GoalAction::Clear => Some("cleared"),
            GoalAction::Resume => None,
        };
        self.goal_status(task_id, None, &goal.id, status, reason, extra)?;
        self.goal(task_id)?
            .ok_or_else(|| goal_error("unreadable goal"))
    }

    fn goal_status(
        &self,
        task_id: &str,
        turn: Option<u32>,
        id: &str,
        status: GoalStatus,
        reason: Option<&str>,
        extra: Value,
    ) -> Result<(), HarnessError> {
        let mut payload = json!({"id": id, "status": status.name(), "reason": reason});
        if let (Some(target), Value::Object(extra)) = (payload.as_object_mut(), extra) {
            target.extend(extra);
        }
        self.record(task_id, turn, "goal.status", payload)?;
        Ok(())
    }

    /// The decision after a turn (or when a wait ends): see `docs/agents/goal-loop.md`.
    /// Records what it decided; a `Continue` marks the next turn of `task` as the goal's.
    pub fn goal_next(&self, task: &mut Task) -> Result<GoalStep, HarnessError> {
        if !self.goal_enabled() {
            return Ok(GoalStep::Idle);
        }
        self.collect_rlm_jobs(task)?;
        let events = self.journal.task_events(&task.id)?;
        let Some(goal) = GoalState::fold(&events) else {
            return Ok(GoalStep::Idle);
        };
        if goal.status != GoalStatus::Active {
            return Ok(GoalStep::Idle);
        }
        let running = task.has_rlm_jobs();
        // The last turn since the goal began, if not judged yet.
        let last = events
            .iter()
            .filter(|e| e.seq > goal.created_seq)
            .filter(|e| matches!(e.kind.as_str(), "turn.finished" | "turn.failed"))
            .filter_map(|e| e.turn)
            .next_back()
            .filter(|turn| !goal.judged(*turn))
            .map(|turn| facts(&events, turn));
        if let Some(turn) = &last {
            if let Some(reason) = &turn.failed {
                let reason = if reason == "interrupted" {
                    "turn interrupted".to_owned()
                } else {
                    format!("the turn failed: {}", cut(reason, REASON_CHARS))
                };
                self.goal_judged(task, &goal, turn.turn, "failed")?;
                self.goal_status(
                    &task.id,
                    Some(turn.turn),
                    &goal.id,
                    GoalStatus::Paused,
                    Some(&reason),
                    json!({}),
                )?;
                return Ok(GoalStep::Idle);
            }
            if goal.wrap_up_sent {
                // The wrap-up turn was the last one.
                self.goal_judged(task, &goal, turn.turn, "wrap_up")?;
                self.goal_status(
                    &task.id,
                    Some(turn.turn),
                    &goal.id,
                    GoalStatus::BudgetLimited,
                    goal.reason.as_deref(),
                    json!({}),
                )?;
                return Ok(GoalStep::Idle);
            }
        }
        // A claim is checked before anything else.
        if goal.claim.is_some() {
            if let Some(turn) = &last {
                self.goal_judged(task, &goal, turn.turn, "claimed")?;
            }
            return self.goal_check(task, &goal);
        }
        if let Some(turn) = &last {
            let outcome = if !turn.goal_turn {
                "human"
            } else if running && (turn.executed == 0 || turn.started_job) {
                "waiting"
            } else if turn.executed == 0 && turn.answered.is_none() {
                "empty"
            } else if turn.executed == 0 {
                "idle"
            } else {
                "progress"
            };
            self.goal_judged(task, &goal, turn.turn, outcome)?;
            let goal = self.goal(&task.id)?.unwrap_or_else(|| goal.clone());
            match outcome {
                "waiting" => return Ok(GoalStep::Wait(None)),
                "empty" if goal.streak("empty") >= MAX_STREAK => {
                    self.goal_status(
                        &task.id,
                        Some(turn.turn),
                        &goal.id,
                        GoalStatus::Error,
                        Some("three turns in a row with no action and no answer"),
                        json!({}),
                    )?;
                    return Ok(GoalStep::Idle);
                }
                "empty" => {
                    let wait = if goal.streak("empty") == 1 { 10 } else { 30 };
                    return Ok(GoalStep::Wait(Some(Duration::from_secs(wait))));
                }
                "idle" if goal.streak("idle") >= MAX_STREAK => {
                    let reason = turn
                        .answered
                        .as_deref()
                        .map(|text| cut(text.trim(), REASON_CHARS))
                        .unwrap_or_else(|| "three turns in a row with no action".into());
                    self.goal_status(
                        &task.id,
                        Some(turn.turn),
                        &goal.id,
                        GoalStatus::Blocked,
                        Some(&reason),
                        json!({}),
                    )?;
                    return Ok(GoalStep::Idle);
                }
                _ => {}
            }
        } else if running && goal.continuations > 0 {
            // A wait for commands ends only when none runs.
            return Ok(GoalStep::Wait(None));
        }
        let goal = self.goal(&task.id)?.unwrap_or(goal);
        if let Some(limit) = goal.spent(now_ms()) {
            let reason = format!("limit reached: {limit}");
            self.goal_status(
                &task.id,
                None,
                &goal.id,
                GoalStatus::Active,
                Some(&reason),
                json!({"wrapUp": true}),
            )?;
            return self.goal_continue(task, &goal, "wrap_up", prompts::wrap_up(&goal));
        }
        let reason = if goal.continuations == 0 {
            "started"
        } else if last.is_none() {
            // After a wait: commands that ended, a back-off, a resume.
            "waited"
        } else {
            "turn_ended"
        };
        let prompt = prompts::continuation(&goal, now_ms());
        self.goal_continue(task, &goal, reason, prompt)
    }

    fn goal_judged(
        &self,
        task: &Task,
        goal: &GoalState,
        turn: u32,
        outcome: &str,
    ) -> Result<(), HarnessError> {
        self.record(
            &task.id,
            Some(turn),
            "goal.judged",
            json!({"id": goal.id, "turn": turn, "outcome": outcome}),
        )?;
        Ok(())
    }

    fn goal_continue(
        &self,
        task: &mut Task,
        goal: &GoalState,
        reason: &str,
        prompt: String,
    ) -> Result<GoalStep, HarnessError> {
        let n = goal.continuations + 1;
        self.record(
            &task.id,
            None,
            "goal.continued",
            json!({"id": goal.id, "n": n, "reason": reason}),
        )?;
        task.goal_turn = Some(json!({"id": goal.id, "n": n, "reason": reason}));
        Ok(GoalStep::Continue(prompt))
    }

    /// A driver's goal turn that failed before it started (`error`: an unreadable
    /// permission file, a trust or rule that does not load). No `turn.failed` tells
    /// [`Self::goal_next`] of it, which would ask for the same turn again: the goal
    /// pauses here, with the error as its reason. A turn that started, or no goal turn
    /// pending, changes nothing: the journal already says how it ended. Whether it paused.
    pub fn goal_turn_unstarted(&self, task: &mut Task, error: &str) -> Result<bool, HarnessError> {
        if task.goal_turn.take().is_none() {
            return Ok(false);
        }
        let events = self.journal.task_events(&task.id)?;
        let Some(goal) = GoalState::fold(&events).filter(|g| g.status == GoalStatus::Active) else {
            return Ok(false);
        };
        let reason = format!("the turn could not start: {}", cut(error, REASON_CHARS));
        self.goal_status(
            &task.id,
            None,
            &goal.id,
            GoalStatus::Paused,
            Some(&reason),
            json!({}),
        )?;
        Ok(true)
    }

    /// `orcharness.goal.*`, from a cell of `task_id`.
    pub(super) fn goal_call(
        &self,
        task_id: &str,
        turn: u32,
        read_only: bool,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let events = self
            .journal
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        let goal = GoalState::fold(&events).filter(|g| g.status.open());
        if method == "goal.get" {
            return Ok(goal.map_or(Value::Null, |g| {
                let mut value = serde_json::to_value(&g).unwrap_or(Value::Null);
                value["continuationsLeft"] =
                    json!(g.limits.continuations.saturating_sub(g.continuations));
                value["elapsedSeconds"] = json!(g.elapsed(now_ms()).as_secs());
                value
            }));
        }
        let goal = goal
            .filter(|g| g.status == GoalStatus::Active)
            .ok_or("no active goal")?;
        let text = |name: &str| {
            params[name]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| cut(t, CLAIM_CHARS))
        };
        match method {
            "goal.complete" => {
                if read_only {
                    return Err("plan mode cannot claim a goal: it may only block it".into());
                }
                let cells = events
                    .iter()
                    .filter(|e| e.seq > goal.created_seq && e.kind == "kernel.exec")
                    .count();
                // This cell is one of them: some work must have come before it.
                if cells < 2 {
                    return Err("nothing was done toward the goal yet: work on it first".into());
                }
                let summary =
                    text("summary").ok_or("give a summary of what was done and checked")?;
                self.record(
                    task_id,
                    Some(turn),
                    "goal.claimed",
                    json!({"id": goal.id, "summary": summary}),
                )
                .map_err(|e| e.to_string())?;
                Ok(json!({"claimed": true, "checks": goal.checks.len()}))
            }
            "goal.block" => {
                let reason = text("reason").ok_or("give the reason of the blocker")?;
                self.goal_status(
                    task_id,
                    Some(turn),
                    &goal.id,
                    GoalStatus::Blocked,
                    Some(&cut(&reason, REASON_CHARS)),
                    json!({}),
                )
                .map_err(|e| e.to_string())?;
                Ok(json!({"blocked": true}))
            }
            _ => Err("unknown goal method".into()),
        }
    }
}

fn goal_error(message: &str) -> HarnessError {
    HarnessError::Goal(message.to_owned())
}

#[cfg(test)]
mod tests;
