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
    /// Time spent active in an open session.
    pub seconds: u64,
    /// Tokens of turns started while active; `None`: no cap.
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

/// Whether everything charged to a goal so far has a price.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Priced {
    Nothing,
    All,
    Partly,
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
    /// Count of autonomous work turns that actually started for the goal.
    pub continuations: u32,
    /// Unix milliseconds when the goal was created.
    pub created_ms: i64,
    /// How long the goal has been active, in seconds: neither paused, blocked nor over, and
    /// not while orcharness was stopped. As of the reading; it goes on while active.
    pub elapsed_seconds: u64,
    /// Measured token usage charged to the goal: of the turns that started while it was active.
    pub tokens_used: u64,
    /// Equivalent API cost charged to the goal. Absent before its first usage report, and once
    /// one of its turns used a model without a price: a partial sum would read as the whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Part of that cost is estimated.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cost_estimated: bool,
    #[serde(skip)]
    priced: Priced,
    #[serde(skip)]
    created_seq: i64,
    #[serde(skip)]
    clock: Clock,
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

/// The time a goal was active, from the journal alone.
///
/// A stop at once (a crash, a machine that goes off) leaves no trace of when it came: the time
/// since the last event only a session at work writes is held as unproven, then counted at the
/// next such event, or dropped when the session opens again instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Clock {
    /// Proven, in milliseconds.
    counted: u64,
    /// Since the last proof.
    unproven: u64,
    /// The time of the last event read while it ran; `None`: it does not run.
    from: Option<i64>,
}

impl Clock {
    /// A clock set back counts nothing, and what follows counts from there.
    fn tick(&mut self, now_ms: i64) {
        if let Some(from) = self.from.replace(now_ms) {
            self.unproven = self
                .unproven
                .saturating_add(now_ms.saturating_sub(from).max(0) as u64);
        } else {
            self.from = None;
        }
    }

    fn prove(&mut self) {
        self.counted = self
            .counted
            .saturating_add(std::mem::take(&mut self.unproven));
    }
}

/// What only a session at work writes: orcharness ran until then. A client can do the rest on
/// a closed session (pause its goal, rename it), or a reopening writes it for the cut turn.
fn at_work(event: &Event) -> bool {
    let kind = event.kind.as_str();
    match kind {
        "turn.started" | "turn.finished" | "turn.failed" | "turn.admission_dispatched" => true,
        "session.engine_ready" | "question.asked" => true,
        "budget.usage" => event.payload["source"] != "session_title",
        "goal.continued" | "goal.judged" | "goal.claimed" | "goal.checked" => true,
        "goal.status" => {
            event.turn.is_some()
                || event.payload["wrapUp"] == true
                || event.payload["sessionOpen"] == true
        }
        _ => {
            event.turn.is_some()
                && ["engine.", "tool.", "cell.", "kernel.", "permission."]
                    .iter()
                    .any(|family| kind.starts_with(family))
        }
    }
}

impl GoalState {
    /// The last goal of these events, `None` without one.
    pub fn fold(events: &[Event]) -> Option<Self> {
        let mut goal: Option<Self> = None;
        let mut tokens = 0;
        let mut usd = 0.0;
        // The session is open, as far as the journal says.
        let mut open = true;
        // The turn running now was started with the goal active: its usage is the goal's,
        // even reported once the model blocked it.
        let mut charged = false;
        for event in events {
            let p = &event.payload;
            match event.kind.as_str() {
                "task.closed" => open = false,
                "task.reopened" => open = true,
                "turn.started" => {
                    charged = goal
                        .as_ref()
                        .is_some_and(|g| g.status == GoalStatus::Active);
                    // A planned continuation can be displaced by a message or cut by a crash.
                    // The wrap-up, after a limit, still costs time and tokens.
                    if let Some(g) = goal
                        .as_mut()
                        .filter(|g| p["goal"]["id"] == g.id && p["goal"]["reason"] != "wrap_up")
                    {
                        g.continuations = g.continuations.saturating_add(1);
                    }
                }
                _ => {}
            }
            if let Some(goal) = goal.as_mut() {
                goal.clock.tick(event.ts_ms);
                if event.kind == "goal.status" && p["id"] == goal.id && p["sessionOpen"] == false {
                    // An operator can act on a task after a crash, before task.reopened.
                    // The gap since its last sign of work is already known to be unproven.
                    open = false;
                    goal.clock.unproven = 0;
                    goal.clock.from = None;
                } else if event.kind == "task.reopened" {
                    // Closed in order, nothing is left to drop.
                    goal.clock.unproven = 0;
                } else if event.kind == "task.closed" || at_work(event) {
                    goal.clock.prove();
                }
            }
            if event.kind == "budget.usage" {
                // The title of the session is not the goal's work, in tokens as in cost.
                let spent = p["usd"].as_f64().map_or(0.0, |total| {
                    let total = (total - p["titleUsage"]["usd"].as_f64().unwrap_or(0.0)).max(0.0);
                    (total - std::mem::replace(&mut usd, total)).max(0.0)
                });
                let used = p["tokens"].as_u64().map_or(0, |total| {
                    let title = p["titleUsage"]["tokens"].as_u64().unwrap_or(0);
                    let total = total.saturating_sub(title);
                    total.saturating_sub(std::mem::replace(&mut tokens, total))
                });
                if let Some(goal) = goal
                    .as_mut()
                    .filter(|_| charged && p["source"] != "session_title")
                {
                    goal.tokens_used = goal.tokens_used.saturating_add(used);
                    let before = match goal.priced {
                        Priced::Nothing => Some(0.0),
                        Priced::All => goal.cost_usd,
                        Priced::Partly => None,
                    };
                    // The session totals can include an unpriced or estimated earlier turn.
                    // Old reports lack the per-report amount. An explicit null is unpriced.
                    let added = &p["added"];
                    let price = match added.get("usd") {
                        Some(value) => value.as_f64(),
                        None => (p["priced"] == true && p["usd"].is_number()).then_some(spent),
                    };
                    goal.cost_usd = before.zip(price).map(|(cost, price)| cost + price);
                    goal.priced = match goal.cost_usd {
                        Some(_) => Priced::All,
                        None => Priced::Partly,
                    };
                    let estimate = added["estimated"]
                        .as_bool()
                        .unwrap_or(p["estimated"] == true);
                    goal.cost_estimated =
                        goal.cost_usd.is_some() && (goal.cost_estimated || estimate);
                }
                continue;
            }
            if event.kind == "goal.created" {
                charged = false;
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
                    elapsed_seconds: 0,
                    tokens_used: 0,
                    cost_usd: None,
                    cost_estimated: false,
                    priced: Priced::Nothing,
                    created_seq: event.seq,
                    clock: Clock {
                        from: open.then_some(event.ts_ms),
                        ..Clock::default()
                    },
                    claim: None,
                    judged: Vec::new(),
                    streak_start: 0,
                    last_failed_tree: None,
                    unchanged_checks: 0,
                    wrap_up_sent: false,
                });
                continue;
            }
            let Some(goal) = goal.as_mut() else {
                continue;
            };
            if event.kind == "task.closed" {
                goal.clock.from = None;
            } else if event.kind == "task.reopened" && goal.status == GoalStatus::Active {
                goal.clock.from = Some(event.ts_ms);
            }
            if p["id"] != goal.id.as_str() {
                continue;
            }
            match event.kind.as_str() {
                "goal.status" => {
                    if let Ok(status) = serde_json::from_value(p["status"].clone()) {
                        goal.status = status;
                    }
                    let active = goal.status == GoalStatus::Active;
                    goal.clock.from = (active && open).then_some(event.ts_ms);
                    goal.reason = p["reason"].as_str().map(str::to_owned);
                    if p["resumed"] == true {
                        goal.streak_start = goal.judged.len();
                        goal.unchanged_checks = 0;
                    }
                    if p["wrapUp"] == true {
                        goal.wrap_up_sent = true;
                    }
                }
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
        if let Some(goal) = goal.as_mut() {
            goal.elapsed_seconds = goal.proven().as_secs();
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

    /// How long the goal was active, for a session open now.
    fn elapsed(&self, now_ms: i64) -> Duration {
        let mut clock = self.clock;
        clock.tick(now_ms);
        clock.prove();
        Duration::from_millis(clock.counted)
    }

    /// The part of it the journal proves, whatever became of the session since.
    fn proven(&self) -> Duration {
        Duration::from_millis(self.clock.counted)
    }

    /// Read for a client: `open` tells whether the session is open now.
    fn read_at(mut self, now_ms: i64, open: bool) -> Self {
        let elapsed = if open {
            self.elapsed(now_ms)
        } else {
            self.proven()
        };
        self.elapsed_seconds = elapsed.as_secs();
        self
    }

    /// The limit spent, if one is.
    fn spent(&self, now_ms: i64) -> Option<&'static str> {
        self.spent_after(self.elapsed(now_ms))
    }

    fn spent_after(&self, elapsed: Duration) -> Option<&'static str> {
        if self.continuations >= self.limits.continuations {
            Some("continuations")
        } else if elapsed >= Duration::from_secs(self.limits.seconds) {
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

/// The client request that set or resumed a goal, by the digests of its idempotency key and
/// of its content. Journaled with what it did, so that a client which lost the answer sends
/// the same request again without a second goal or a second turn.
#[derive(Debug, Clone, Copy)]
pub struct GoalKey<'a> {
    /// SHA-256 of the caller's idempotency key.
    pub key_digest: &'a str,
    /// SHA-256 of the request it was first sent with.
    pub request_digest: &'a str,
}

impl GoalKey<'_> {
    fn journal(key: Option<Self>, payload: &mut Value) {
        if let Some(key) = key {
            payload["idempotencyKeyDigest"] = json!(key.key_digest);
            payload["requestDigest"] = json!(key.request_digest);
        }
    }
}

/// What became of a goal request already journaled ([`Harness::goal_request`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalRequest {
    /// A turn of the goal started since, or the goal moved on: nothing more to do.
    Settled,
    /// The goal is active and no turn of it started since: it was cut before.
    Waiting,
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

    /// [`Self::goal`] for a client, its time as of now. `open`: the session is open.
    pub fn goal_read(&self, task_id: &str, open: bool) -> Result<Option<GoalState>, HarnessError> {
        Ok(self.goal(task_id)?.map(|goal| goal.read_at(now_ms(), open)))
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
        self.set_goal_keyed(task_id, spec, None)
    }

    /// Validates the goal before admitting a new task, without writing any events.
    pub fn check_goal(&self, spec: &GoalSpec) -> Result<(), HarnessError> {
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
        Ok(())
    }

    /// [`Self::set_goal`], journaled with the request that asked for it. The caller looks the
    /// key up first ([`Self::goal_request`]).
    pub fn set_goal_keyed(
        &self,
        task_id: &str,
        spec: GoalSpec,
        key: Option<GoalKey>,
    ) -> Result<GoalState, HarnessError> {
        self.check_goal(&spec)?;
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
        let mut created = json!({"id": id, "spec": spec});
        GoalKey::journal(key, &mut created);
        self.record(task_id, None, "goal.created", created)?;
        self.goal(task_id)?
            .ok_or_else(|| goal_error("goal unreadable once created"))
    }

    /// What became of the goal request of this key, `None` when the task has none. The same
    /// key with another request is refused.
    pub fn goal_request(
        &self,
        task_id: &str,
        key: GoalKey,
    ) -> Result<Option<GoalRequest>, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let Some(asked) = events.iter().find(|e| {
            matches!(e.kind.as_str(), "goal.created" | "goal.status")
                && e.payload["idempotencyKeyDigest"] == key.key_digest
        }) else {
            return Ok(None);
        };
        if asked.payload["requestDigest"] != key.request_digest {
            return Err(goal_error(
                "the idempotency key was already used for another request",
            ));
        }
        let id = &asked.payload["id"];
        let started = events.iter().any(|e| {
            e.seq > asked.seq && e.kind == "turn.started" && e.payload["goal"]["id"] == *id
        });
        let waiting = !started
            && GoalState::fold(&events)
                .is_some_and(|goal| *id == goal.id.as_str() && goal.status == GoalStatus::Active);
        Ok(Some(if waiting {
            GoalRequest::Waiting
        } else {
            GoalRequest::Settled
        }))
    }

    /// Pause, resume or clear the task's goal. Resuming restarts its streaks; a goal whose
    /// limit is spent stays `budget_limited`.
    pub fn control_goal(
        &self,
        task_id: &str,
        action: GoalAction,
    ) -> Result<GoalState, HarnessError> {
        self.control_goal_as(task_id, action, None, json!({}))
    }

    /// [`Self::control_goal`], journaled with the request that asked for it, as
    /// [`Self::set_goal_keyed`]. The host knows whether the task is still running, even
    /// after a crash that left no close event.
    pub fn control_goal_keyed(
        &self,
        task_id: &str,
        action: GoalAction,
        key: Option<GoalKey>,
        session_open: bool,
    ) -> Result<GoalState, HarnessError> {
        self.control_goal_if_current(task_id, action, key, session_open, None)
    }

    /// Like [`Self::control_goal_keyed`], with the optional target last read by the caller.
    pub fn control_goal_if_current(
        &self,
        task_id: &str,
        action: GoalAction,
        key: Option<GoalKey>,
        session_open: bool,
        expected_id: Option<&str>,
    ) -> Result<GoalState, HarnessError> {
        let mut asked = json!({"sessionOpen": session_open});
        GoalKey::journal(key, &mut asked);
        self.control_goal_as(task_id, action, expected_id, asked)
    }

    /// [`Self::control_goal`] asked by a message (`/goal pause`): its text is journaled with
    /// the change, and the thread shows it as the user's.
    pub fn control_goal_said(
        &self,
        task_id: &str,
        action: GoalAction,
        said: Option<&str>,
    ) -> Result<GoalState, HarnessError> {
        let mut asked = json!({"sessionOpen": true});
        if let Some(said) = said {
            asked["message"] = json!(said.trim());
        }
        self.control_goal_as(task_id, action, None, asked)
    }

    /// The host checks a named target before restoring a closed session's folder.
    /// The control itself checks again on the very goal whose id it journals.
    pub fn goal_for_control(
        &self,
        task_id: &str,
        expected_id: Option<&str>,
    ) -> Result<GoalState, HarnessError> {
        if !self.goal_enabled() {
            return Err(goal_error("the goal loop is disabled (runtime.goal)"));
        }
        let goal = self.goal(task_id)?;
        if expected_id.is_some_and(|id| goal.as_ref().is_none_or(|g| g.id != id)) {
            return Err(goal_error("the goal changed"));
        }
        goal.filter(|g| g.status.open())
            .ok_or_else(|| goal_error("no goal in progress"))
    }

    /// `asked`: what the change is journaled with besides its status and reason.
    fn control_goal_as(
        &self,
        task_id: &str,
        action: GoalAction,
        expected_id: Option<&str>,
        asked: Value,
    ) -> Result<GoalState, HarnessError> {
        let goal = self.goal_for_control(task_id, expected_id)?;
        let (status, mut extra) = match action {
            GoalAction::Pause if goal.status == GoalStatus::Active => {
                (GoalStatus::Paused, json!({}))
            }
            GoalAction::Pause => return Ok(goal),
            // By what is proven: this session may be closed since a stop nobody saw. Open, the
            // goal loop asks again with the rest.
            GoalAction::Resume if goal.spent_after(goal.proven()).is_some() => {
                return Err(goal_error(
                    "goal limit reached: create another one to continue",
                ))
            }
            GoalAction::Resume => (GoalStatus::Active, json!({"resumed": true})),
            GoalAction::Clear => (GoalStatus::Cleared, json!({})),
        };
        if let (Some(extra), Value::Object(asked)) = (extra.as_object_mut(), asked) {
            extra.extend(asked);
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
            let Some(goal) = self.still_active(task, &goal)? else {
                return Ok(GoalStep::Idle);
            };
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
        let reason = if goal.continuations == 0 {
            "started"
        } else if last.is_none() {
            // After a wait: commands that ended, a back-off, a resume.
            "waited"
        } else {
            "turn_ended"
        };
        self.goal_continue(task, &goal, reason, prompts::continuation)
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

    /// An operator may pause, clear or replace this goal while its turn is being
    /// judged or its checks run. A new goal must never inherit the old one's prompt.
    fn still_active(
        &self,
        task: &Task,
        goal: &GoalState,
    ) -> Result<Option<GoalState>, HarnessError> {
        Ok(self
            .goal(&task.id)?
            .filter(|current| current.id == goal.id && current.status == GoalStatus::Active))
    }

    fn goal_continue(
        &self,
        task: &mut Task,
        goal: &GoalState,
        reason: &str,
        prompt: impl FnOnce(&GoalState, i64) -> String,
    ) -> Result<GoalStep, HarnessError> {
        // A failed check also asks for a work turn. All continuations share the
        // same limits, including time spent waiting for that check to finish.
        let Some(goal) = self.still_active(task, goal)? else {
            return Ok(GoalStep::Idle);
        };
        let now = now_ms();
        let (reason, prompt) = if let Some(limit) = goal.spent(now) {
            self.goal_status(
                &task.id,
                None,
                &goal.id,
                GoalStatus::Active,
                Some(&format!("limit reached: {limit}")),
                json!({"wrapUp": true}),
            )?;
            ("wrap_up", prompts::wrap_up(&goal))
        } else {
            (reason, prompt(&goal, now))
        };
        let n = goal.continuations + 1;
        let announced = self.record(
            &task.id,
            None,
            "goal.continued",
            json!({"id": goal.id, "n": n, "reason": reason}),
        )?;
        // Publication can race a user action. The proposed turn has not yet been
        // given to the driver, and only turn.started will consume its slot.
        if self.journal.last_task_seq(&task.id)? != Some(announced.seq)
            && self.still_active(task, &goal)?.is_none()
        {
            return Ok(GoalStep::Idle);
        }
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
        self.goal_unopened(&task.id, error)
    }

    /// The session opened for its goal's turn did not open (`error`: its folder is gone, its
    /// engine does not start): the active goal pauses with the error as its reason, for the
    /// user to resume. Whether it paused.
    pub fn goal_unopened(&self, task_id: &str, error: &str) -> Result<bool, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let Some(goal) = GoalState::fold(&events).filter(|g| g.status == GoalStatus::Active) else {
            return Ok(false);
        };
        let reason = format!("the turn could not start: {}", cut(error, REASON_CHARS));
        self.goal_status(
            task_id,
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
