//! A task as the window lists it, a fork of one, and the files joined to a consigne.
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CardPayloadCall {
    pub card_id: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CardPayloadView {
    /// JSON text, possibly a prefix when truncated.
    pub payload: String,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub write_diff: Option<CardWriteDiffView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub project_rule: Option<ProjectRuleMatchView>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CardWriteDiffView {
    Text { diff: String, truncated: bool },
    Binary,
    Unavailable { truncated: bool },
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AnswerCard {
    pub card_id: String,
    #[cfg_attr(test, ts(type = "\"allow\" | \"deny\""))]
    pub decision: String,
    #[cfg_attr(test, ts(type = "\"once\" | \"turn\" | \"task\" | \"project\""))]
    pub scope: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCapabilities {
    pub card_payload_protocol: u32,
    pub card_write_diff_protocol: u32,
    pub denial_note_protocol: u32,
    pub project_rule_protocol: u32,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRulesCall {
    pub project: String,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuleRevoke {
    pub project: String,
    pub rule_id: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuleMatchView {
    pub server: String,
    pub tool: String,
    pub endpoint_sha256: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRuleView {
    pub id: String,
    #[serde(flatten)]
    pub rule: ProjectRuleMatchView,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SteerTurn {
    pub task_id: String,
    pub expected_turn: u32,
    pub text: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SteerStatus {
    Steered,
    Unsupported,
    Unavailable,
    Busy,
    Rejected,
    Uncertain,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SteerResult {
    pub status: SteerStatus,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SteeringCapabilities {
    pub steer_protocol: u32,
    pub steering_engines: Vec<&'static str>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UserShellCall {
    pub task_id: String,
    pub command: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UserShellView {
    #[cfg_attr(
        test,
        ts(
            type = "\"ok\" | \"error\" | \"interrupted\" | \"timed_out\" | \"crashed\" | \"memory_limit\" | \"cpu_limit\" | \"denied\""
        )
    )]
    pub status: String,
    pub output: String,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ShellCapabilities {
    pub user_shell_protocol: u32,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InterruptAgent {
    pub task_id: String,
    pub expected_turn: u32,
    pub agent_id: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum InterruptAgentStatus {
    Interrupted,
    NotRunning,
    Unsupported,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InterruptAgentResult {
    pub status: InterruptAgentStatus,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    pub codex_checklist_protocol: u32,
    pub agent_interrupt_protocol: u32,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CodexTodoInput {
    pub todos: Vec<CodexTodo>,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CodexTodo {
    pub content: String,
    pub active_form: String,
    #[cfg_attr(test, ts(type = "\"pending\" | \"in_progress\" | \"completed\""))]
    pub status: String,
}

/// Life of a desktop task, as the window shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Worktree and engine are being prepared; the kernel waits for the first cell.
    Starting,
    /// A turn is running.
    Running,
    /// Waiting for the next consigne.
    Idle,
    /// The task could not start; nothing runs.
    Failed,
    /// Kernel, if any, and engine stopped; the worktree is kept.
    Closed,
}

/// Where the model of a session acts, and so which of termorcharness's guarantees hold for it.
/// The host derives it from the engine's registry entry alone, and refuses an engine
/// whose tools are not where its entry says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Only through `run_code` in termorcharness's isolated kernel: its sandbox, the permission
    /// mode's cards, the journal of each cell and the task's taint apply, and the engine
    /// process runs under `engine.sandbox` when the machine turns it on.
    Kernel,
    /// Through the engine's own native tools (a native ACP agent, `agy`, authorized by the
    /// user), in the CLI's usual profile: neither the kernel, its sandbox, the engine
    /// sandbox nor taint confine them. Only the engine's own permission requests become
    /// cards; Full access lets them run without one.
    Native,
}

/// State of a task as the window lists it after a reload.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskView {
    pub task_id: String,
    pub repo: String,
    pub engine: &'static str,
    /// The Claude account it runs on; absent for Codex.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub account: Option<String>,
    /// The provider instance it runs on (`providers`), from its engine and account.
    pub instance: String,
    /// Where its model acts. Absent from an older server: a client never reads its
    /// absence as `kernel`, and claims no kernel, sandbox or taint protection then.
    #[cfg_attr(test, ts(as = "Option<Isolation>", optional))]
    pub isolation: Isolation,
    pub state: TaskState,
    pub error: Option<String>,
}

/// A task forked from a checkpoint of another (DEV-ESC-81), closed until its first message.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ForkView {
    pub task_id: String,
    /// The task it was forked from.
    pub source: String,
    /// The commit of the checkpoint it starts from.
    pub checkpoint: String,
    /// The turn that checkpoint closed, 0 for the start of the source; `None` for what a
    /// restore made.
    pub turn: Option<u32>,
    /// The repository of the source for a worktree; its own folder for a session without
    /// a project.
    pub repo: String,
    /// A worktree of the source's repository, or a folder of its own.
    pub worktree: bool,
}

/// As the window sends it: `content` is the data URL of a `FileReader`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AttachmentInput {
    pub name: String,
    pub content: String,
}

/// An image joined to a message (`images` of `harness_start`, `harness_resume` and
/// `harness_send`, optional): shown to the model with its text, never written to the task
/// folder. `content` is a `data:image/png|jpeg|gif|webp;base64,` URL; the host checks the
/// bytes (complete image, 3000 px on its longest side and 3,750,000 bytes at most, 10 per
/// message) and refuses the message otherwise. An engine that cannot show images refuses its turn.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ImageInput {
    /// What the journal and the model call it; absent: `image <n>`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    pub content: String,
}

/// Optional request key for `harness_send` and `harness_resume`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Idempotency {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub idempotency_key: Option<String>,
}

/// The engine a message of `harness_send` goes on with, optional: the same session (its id,
/// worktree, kernel, transcript) switches to that engine between two turns, the new engine
/// starting from a bounded recap of the earlier turns. Absent, or naming the session's own
/// engine and instance: an ordinary send. `model`, `effort` and `fast` of that message are
/// the new engine's; none: the last one this task chose on that engine, else its defaults.
/// A host announces it by `engineSwitchProtocol: 1` in `harness_status`; an older one
/// ignores these fields and sends on the session's engine, so a client checks it first.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SendEngine {
    /// An engine id, as `harness_start` takes it (`claude`, `codex`, …).
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub engine: Option<String>,
    /// Its account; absent: the one this task last ran on with that engine, else the
    /// default. Only with `engine`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub account: Option<String>,
    /// Its provider instance, which wins over `account`. Only with `engine`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub instance: Option<String>,
}

/// `harness_prepare`: a session about to start, set up before its first message. The
/// fields of `harness_start` that make the task, without a message; `harness_start` on the
/// same `taskId` then finds the task and its engine ready. A host announces it by
/// `prepareProtocol` in `harness_status`; an older one answers « méthode inconnue ».
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Prepare {
    pub task_id: String,
    pub repo: String,
    pub engine: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub account: Option<String>,
    /// The provider instance, which wins over `account`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub instance: Option<String>,
    /// `worktree` or `folder`, as `harness_start` takes it.
    #[cfg_attr(test, ts(type = "\"worktree\" | \"folder\""))]
    pub placement: String,
    /// The mode the composer shows. `harness_start` may name another: it then comes
    /// with the first message, the prepared task is kept.
    #[cfg_attr(test, ts(type = "\"plan\" | \"ask\" | \"auto\" | \"full\""))]
    pub permission_mode: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workers: Option<bool>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub system: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub system_digest: Option<String>,
    /// The `runtime` options the first message will bring, when it brings any.
    #[serde(default)]
    #[cfg_attr(test, ts(optional, type = "unknown"))]
    pub runtime: Option<serde_json::Value>,
    /// The model, effort and speed the composer shows: the engine starts on them. A
    /// first message that names others sets them for its turn, as any message does.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub model: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub effort: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub fast: Option<String>,
}

/// Per-session coordinator wake permission, off until explicitly enabled.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WakeSet {
    pub task_id: String,
    pub on: bool,
}

/// A goal for the session (`runtime.goal`): the harness starts turns until it is reached.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalSet {
    pub task_id: String,
    pub objective: String,
    /// Commands run when the model claims the goal done; it ends only if they pass.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub checks: Option<Vec<String>>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub limits: Option<GoalLimits>,
}

/// Every field absent takes the harness's default (40 continuations, 4 hours, no token cap).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalLimits {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub continuations: Option<u32>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub seconds: Option<u64>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub tokens: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalControl {
    pub task_id: String,
    pub action: GoalAction,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    Pause,
    Resume,
    Clear,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanControl {
    pub task_id: String,
    pub action: PlanAction,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    Pause,
    Resume,
    Stop,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PlanControlState {
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub holds: Option<Vec<PlanHold>>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PlanHold {
    pub plan: String,
    pub node: String,
    pub state: String,
    pub reason: String,
    pub action: String,
}

/// Answers a pending engine question. An empty map dismisses it.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AnswerQuestion {
    pub question_id: String,
    #[serde(default)]
    #[cfg_attr(
        test,
        ts(
            as = "Option<std::collections::BTreeMap<String, Vec<String>>>",
            optional
        )
    )]
    pub answers: std::collections::BTreeMap<String, Vec<String>>,
}

/// Task argument of `harness_undo_turn`, `harness_redo_turn` and `harness_compact`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnTask {
    pub task_id: String,
}

/// A turn whose files and conversation visibility changed.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnEdit {
    pub turn: u32,
    pub prompt: String,
}

/// Listing options for `harness_sessions` and `subscribe`.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionList {
    /// Include archived tasks along with visible tasks. Defaults to false.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub include_archived: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionTitleSet {
    pub task_id: String,
    pub title: String,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionArchiveSet {
    pub task_id: String,
    pub archived: bool,
}

/// A durable session, whether or not its engine is currently open.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionListing {
    pub task_id: String,
    pub repo: Option<String>,
    pub engine: Option<String>,
    pub instance: Option<String>,
    pub account: Option<String>,
    pub title: Option<String>,
    pub archived: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A live task with the same metadata as its durable session listing.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SubscribedTask {
    #[serde(flatten)]
    pub task: TaskView,
    pub title: Option<String>,
    pub archived: bool,
}
