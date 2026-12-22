//! A task as the window lists it, a fork of one, and the files joined to a consigne.
use serde::{Deserialize, Serialize};

/// `harness_card_payload`: the full request behind a permission card.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CardPayloadCall {
    /// The card, as the `card` event named it.
    pub card_id: String,
}

/// What the card asks to do, in full, for a client that shows its detail.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CardPayloadView {
    /// JSON text, possibly a prefix when truncated.
    pub payload: String,
    /// `payload` was cut at the host's limit.
    pub truncated: bool,
    /// For a card that writes a file: the change it would make.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub write_diff: Option<CardWriteDiffView>,
    /// For an MCP tool card: what a project rule would match.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub project_rule: Option<ProjectRuleMatchView>,
}

/// The change a write card would make to its file.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CardWriteDiffView {
    /// A text file: its unified diff.
    Text {
        /// The unified diff.
        diff: String,
        /// The diff was cut at the host's limit.
        truncated: bool,
    },
    /// A binary file: no diff to show.
    Binary,
    /// The diff could not be computed (the file changed, or it is too large).
    Unavailable {
        /// The file was larger than the host reads for a diff.
        truncated: bool,
    },
}

/// `harness_answer_card`: the user's answer to a permission card.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AnswerCard {
    /// The card answered.
    pub card_id: String,
    /// `allow` or `deny`.
    #[cfg_attr(test, ts(type = "\"allow\" | \"deny\""))]
    pub decision: String,
    /// How long the answer holds: `once`, `turn`, `task` or `project`.
    #[cfg_attr(test, ts(type = "\"once\" | \"turn\" | \"task\" | \"project\""))]
    pub scope: String,
    /// With `deny` only: what the user tells the model, 1 to 2,000 characters.
    #[cfg_attr(test, ts(optional = nullable))]
    pub note: Option<String>,
    /// With `deny` only: nobody is there to answer (`orcli -p`). The refusal is then nobody's,
    /// never « the user refused ». An older harness ignores it.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub unattended: bool,
}

/// The versions of the card features this host speaks, announced in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCapabilities {
    /// `harness_card_payload`.
    pub card_payload_protocol: u32,
    /// The write diff of `CardPayloadView`.
    pub card_write_diff_protocol: u32,
    /// The `note` of a refusal.
    pub denial_note_protocol: u32,
    /// Project rules for MCP tools.
    pub project_rule_protocol: u32,
}

/// `harness_project_rules`: the rules kept for one project.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRulesCall {
    /// The project's folder.
    pub project: String,
}

/// `harness_project_rule_revoke`: removes one rule of a project.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuleRevoke {
    /// The project's folder.
    pub project: String,
    /// The rule, as `harness_project_rules` lists it.
    pub rule_id: String,
}

/// What a project rule for an MCP tool matches.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuleMatchView {
    /// The MCP server.
    pub server: String,
    /// The tool of that server.
    pub tool: String,
    /// Digest of the server's endpoint: the rule no longer holds if it changes.
    pub endpoint_sha256: String,
}

/// One project rule.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRuleView {
    /// Its identifier.
    pub id: String,
    /// What it matches.
    #[serde(flatten)]
    pub rule: ProjectRuleMatchView,
}

/// `harness_steer`: a message added to the running turn, without waiting for its end.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SteerTurn {
    /// The task.
    pub task_id: String,
    /// The turn the user saw running; a later turn refuses the message.
    pub expected_turn: u32,
    /// The message.
    pub text: String,
}

/// An isolated question about the current snapshot of one session.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SideQuestionCall {
    /// The session whose journal supplies the context.
    pub task_id: String,
    /// The operator's question, kept outside the session's transcript.
    pub question: String,
}

/// The isolated answer sent only to the requesting client.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SideQuestionAnswer {
    /// Plain text from the isolated model request.
    pub answer: String,
}

/// The operator's choice for a completed plan proposal.
#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ProposedPlanDecision {
    /// Start a turn to implement the exact proposal in explicitly chosen Auto mode.
    Approve,
    /// Start another Plan-mode turn using the operator's remarks.
    KeepPlanning,
}

/// `harness_plan_decide`: act on the session's current `plan.proposed` event.
#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProposedPlanDecisionCall {
    /// The session that proposed the plan.
    pub task_id: String,
    /// Opaque identifier from the proposal.
    pub plan_id: String,
    /// What the operator chose.
    pub decision: ProposedPlanDecision,
    /// Required as `auto` for approval, absent when remaining in Plan mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable, type = "\"auto\" | null"))]
    pub mode: Option<String>,
    /// Optional feedback when remaining in Plan mode, up to 4096 bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub note: Option<String>,
}

/// What became of a steering message.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SteerStatus {
    /// The engine received it in the running turn.
    Steered,
    /// The engine cannot take a message during a turn.
    Unsupported,
    /// No turn of that number runs any more.
    Unavailable,
    /// Another steering message is still waiting to be sent.
    Busy,
    /// The journal could not record it: nothing was sent.
    Rejected,
    /// Sent, but its outcome could not be recorded.
    Uncertain,
}

/// The answer of `harness_steer`.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SteerResult {
    /// What became of the message.
    pub status: SteerStatus,
}

/// Steering support, announced in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SteeringCapabilities {
    /// The version of `harness_steer` this host speaks.
    pub steer_protocol: u32,
    /// The engines that accept a message during a turn.
    pub steering_engines: Vec<&'static str>,
}

/// `harness_user_shell`: a command the user runs in the task's kernel, outside any turn.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UserShellCall {
    /// The task.
    pub task_id: String,
    /// The shell command.
    pub command: String,
}

/// What the user's command did.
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
    /// How the command ended.
    pub status: String,
    /// What it printed, masked.
    pub output: String,
    /// Why it could not run, when it could not.
    pub error: Option<String>,
    /// Its exit code, when it exited.
    pub exit_code: Option<i32>,
}

/// User shell support, announced in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ShellCapabilities {
    /// The version of `harness_user_shell` this host speaks.
    pub user_shell_protocol: u32,
}

/// `harness_interrupt_agent`: stops one sub-agent of the running turn.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InterruptAgent {
    /// The task.
    pub task_id: String,
    /// The turn the user saw running.
    pub expected_turn: u32,
    /// The sub-agent, as the engine named it.
    pub agent_id: String,
}

/// What became of an interrupt.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum InterruptAgentStatus {
    /// The sub-agent was stopped.
    Interrupted,
    /// It had already ended, or the turn is over.
    NotRunning,
    /// The engine cannot stop one sub-agent.
    Unsupported,
}

/// The answer of `harness_interrupt_agent`.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InterruptAgentResult {
    /// What happened.
    pub status: InterruptAgentStatus,
    /// Why, when it was not interrupted.
    pub reason: Option<String>,
}

/// Sub-agent support, announced in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    /// The version of Codex's checklist events this host speaks.
    pub codex_checklist_protocol: u32,
    /// The version of journal events identifying the model that answered a turn.
    pub model_ran_protocol: u32,
    /// The version of `harness_interrupt_agent` this host speaks.
    pub agent_interrupt_protocol: u32,
}

/// Writing-worker support, announced in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkerCapabilities {
    /// Zero when unavailable. Version 1 accepts explicit worker options and serves
    /// `harness_workers`; a missing value from an older daemon also means unavailable.
    pub workers_protocol: u32,
}

/// Writing workers attached to a coordinator and its saved opt-in.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkerSessions {
    /// The coordinator's saved opt-in.
    pub enabled: bool,
    /// Registered child tasks, oldest first.
    pub workers: Vec<WorkerSession>,
    /// Plan controls and diagnostic holds, if the coordinator declared a plan.
    pub plan: Option<PlanControlState>,
}

/// One child task as seen from its coordinator.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkerSession {
    /// The child task's durable identity.
    pub task_id: String,
    /// The title chosen by the coordinator.
    pub title: String,
    /// The engine that the worker runs on.
    pub engine: String,
    /// One of starting, working, queued, waiting_for_user, done, failed or interrupted.
    pub state: String,
    /// The isolated checkout, when recorded in the journal.
    pub worktree: Option<String>,
    /// The last recorded checkpoint, if any.
    pub checkpoint: Option<String>,
    /// An error, pending request or queue detail when available.
    pub detail: Option<String>,
}

/// A checklist Codex shows, as its plan update sends it.
#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CodexTodoInput {
    /// The items, in order.
    pub todos: Vec<CodexTodo>,
}

/// One item of a Codex checklist.
#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CodexTodo {
    /// What the item is.
    pub content: String,
    /// The same in the present continuous, shown while it runs.
    pub active_form: String,
    /// `pending`, `in_progress` or `completed`.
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

/// Where the model of a session acts, and so which of orcharness's guarantees hold for it.
/// The host derives it from the engine's registry entry alone, and refuses an engine
/// whose tools are not where its entry says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Only through `run_code` in orcharness's isolated kernel: its sandbox, the permission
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
    /// The task.
    pub task_id: String,
    /// The repository, or the folder of a session without a project.
    pub repo: String,
    /// Its engine id (`claude@orcharness`, `codex`…).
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
    /// Where its life stands.
    pub state: TaskState,
    /// Why it failed, when it did.
    pub error: Option<String>,
}

/// A task forked from a checkpoint of another (DEV-ESC-81), closed until its first message.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ForkView {
    /// The new task.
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
    /// The file's name.
    pub name: String,
    /// Its content, as a data URL.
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
    /// The image, as a data URL.
    pub content: String,
}

/// Optional session controls for `harness_start` and `harness_resume`. Kernel
/// preparation takes the same field. Omission selects the ordinary tool surface.
/// An open session keeps its selection across sends, until the next resume.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CodeModeFields {
    /// Ask for programmatic output selection. Check `codeModeProtocol` first.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub code_mode: Option<bool>,
}

/// Session-level Code Mode support in `harness_status`. Absent on older hosts.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CodeModeCapabilities {
    /// Version 1 accepts an explicit opt-in independently of permission mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub code_mode_protocol: Option<u32>,
}

#[test]
fn code_mode_has_an_unchanged_default_and_validates_the_opt_in() {
    use serde_json::{from_value, json, to_value};
    assert_eq!(
        to_value(CodeModeCapabilities::default()).unwrap(),
        json!({})
    );
    assert_eq!(
        to_value(CodeModeCapabilities {
            code_mode_protocol: Some(1)
        })
        .unwrap(),
        json!({"codeModeProtocol":1})
    );
    assert_eq!(
        from_value::<CodeModeFields>(json!({})).unwrap().code_mode,
        None
    );
    assert!(from_value::<CodeModeFields>(json!({"codeMode": "true"})).is_err());
    let prepared = from_value::<Prepare>(json!({
        "taskId":"desk-fixture", "repo":"/repo", "engine":"codex",
        "placement":"folder", "permissionMode":"plan", "codeMode":true
    }))
    .unwrap();
    assert_eq!(prepared.options.code_mode, Some(true));
    assert_eq!(prepared.permission_mode, "plan");
}

/// Optional limits on a single admitted message, including model continuations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnLimitFields {
    /// Stop at this many tool calls, or the host's lower ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_steps: Option<u32>,
    /// Stop after a usage report reaches this API-equivalent dollar cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_cost_usd: Option<f64>,
}

impl TurnLimitFields {
    /// Check both newly submitted limits and limits recovered from a pending request.
    pub fn checked(self) -> Result<Self, String> {
        if self.max_steps == Some(0) {
            return Err("maxSteps must be a positive integer".into());
        }
        if self
            .max_cost_usd
            .is_some_and(|cost| !cost.is_finite() || cost <= 0.0)
        {
            return Err("maxCostUsd must be a positive finite amount".into());
        }
        Ok(self)
    }
}

/// Per-message limits advertised by `harness_status`.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnLimitCapabilities {
    /// Version 1 accepts maxSteps and maxCostUsd at start, send and resume.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub turn_limits_protocol: Option<u32>,
}

/// Optional caller-defined final reply for `harness_start`, `harness_send` and `harness_resume`.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OutputSchemaFields {
    /// Ask Codex to produce one JSON object. The host checks it before publishing the final
    /// message. Omission or null preserves an ordinary turn.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable, type = "Record<string, unknown> | null"))]
    pub output_schema: Option<serde_json::Value>,
}

/// Caller-defined final replies, announced in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OutputSchemaCapabilities {
    /// Version 1 accepts the documented Codex schema subset. Absent on older hosts.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub output_schema_protocol: Option<u32>,
}

/// Optional request key for `harness_send` and `harness_resume`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Idempotency {
    /// A key of the client's choice: the same key sent twice runs the message once.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub idempotency_key: Option<String>,
}

/// Additional directories requested only on a fresh `harness_start`.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StartDirectories {
    /// Absolute directories, validated and pinned by the host.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub extra_directories: Option<Vec<String>>,
}

/// Session directory support in `harness_status`.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DirectoryCapabilities {
    /// Version 1 accepts grants at start and restores them on resume.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub extra_directories_protocol: Option<u32>,
}

/// Optional retention for a fresh `harness_start`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct StartRetention {
    /// Run one turn with a memory-only journal. Requires `ephemeralSessionProtocol: 1`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub ephemeral: Option<bool>,
}

/// Retention supported by the host in `harness_status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionRetentionCapabilities {
    /// Version 1 accepts `harness_start.ephemeral`. Check before sending a prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub ephemeral_session_protocol: Option<u32>,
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
/// `prepareProtocol` in `harness_status`; an older one answers "unknown method".
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Prepare {
    /// Use the same selection as the eventual `harness_start`.
    #[serde(flatten)]
    #[cfg_attr(test, ts(flatten))]
    pub options: CodeModeFields,
    /// The task to prepare, as `harness_start` will name it.
    pub task_id: String,
    /// The repository or folder.
    pub repo: String,
    /// The engine id.
    pub engine: String,
    /// Its account.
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
    #[cfg_attr(test, ts(type = "\"plan\" | \"auto\" | \"full\""))]
    pub permission_mode: String,
    /// Whether the coordinator may start workers.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workers: Option<bool>,
    /// The orchestration package to bind, by identifier.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub system: Option<String>,
    /// The package's digest the user trusted.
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
    /// See `model`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub effort: Option<String>,
    /// See `model`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub fast: Option<String>,
    /// Optional per-model limits, also accepted by start, resume and send.
    /// Only send controls offered by this engine in `harness_models`.
    #[serde(default)]
    #[cfg_attr(
        test,
        ts(
            optional,
            type = "{ window?: number | null, autoCompact?: 'auto' | 'off' | { percent: number } | { tokens: number } }"
        )
    )]
    pub model_context: Option<serde_json::Value>,
}

/// Per-session coordinator wake permission, off until explicitly enabled.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WakeSet {
    /// The coordinating task.
    pub task_id: String,
    /// `true` lets its workers wake it when they end.
    pub on: bool,
}

/// A goal for the session (`runtime.goal`): the harness starts turns until it is reached.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalSet {
    /// The task.
    pub task_id: String,
    /// What the session must reach, in the user's words.
    pub objective: String,
    /// Commands run when the model claims the goal done; it ends only if they pass.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub checks: Option<Vec<String>>,
    /// Bounds of the loop; the harness's defaults when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub limits: Option<GoalLimits>,
}

/// Every field absent takes the harness's default (40 continuations, 4 hours, no token cap).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalLimits {
    /// Most turns started after the first one.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub continuations: Option<u32>,
    /// Most seconds of work.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub seconds: Option<u64>,
    /// Most tokens.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub tokens: Option<u64>,
}

/// `harness_goal_control`: pauses, resumes or clears the session's goal.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalControl {
    /// The task.
    pub task_id: String,
    /// What to do.
    pub action: GoalAction,
}

/// What `harness_goal_control` does.
#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    /// No new turn starts until resumed.
    Pause,
    /// Turns start again.
    Resume,
    /// The goal is removed.
    Clear,
}

/// `harness_plan_control`: pauses, resumes or stops the session's plan.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanControl {
    /// The task.
    pub task_id: String,
    /// What to do.
    pub action: PlanAction,
}

/// What `harness_plan_control` does.
#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    /// No new step starts until resumed.
    Pause,
    /// Steps start again.
    Resume,
    /// The plan ends; running steps finish.
    Stop,
}

/// Where a plan stands after `harness_plan_control`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PlanControlState {
    /// `true` while paused.
    pub paused: bool,
    /// The steps held back, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub holds: Option<Vec<PlanHold>>,
}

/// One step of a plan held back.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PlanHold {
    /// The plan.
    pub plan: String,
    /// The step.
    pub node: String,
    /// Its state.
    pub state: String,
    /// Why it is held, in a sentence.
    pub reason: String,
    /// What the user can do, in a sentence.
    pub action: String,
}

/// Answers a pending engine question. An empty map dismisses it.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AnswerQuestion {
    /// The question, as the `question` event named it.
    pub question_id: String,
    #[serde(default)]
    #[cfg_attr(
        test,
        ts(
            as = "Option<std::collections::BTreeMap<String, Vec<String>>>",
            optional
        )
    )]
    /// The chosen options per question header; empty dismisses the question.
    pub answers: std::collections::BTreeMap<String, Vec<String>>,
}

/// Task argument of `harness_undo_turn`, `harness_redo_turn` and `harness_compact`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnTask {
    /// The task.
    pub task_id: String,
}

/// A turn whose files and conversation visibility changed.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnEdit {
    /// The turn.
    pub turn: u32,
    /// The message that started it.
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

/// `harness_session_title`: renames a session.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionTitleSet {
    /// The task.
    pub task_id: String,
    /// The new title.
    pub title: String,
}

/// `harness_session_archive`: archives or brings back a session.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionArchiveSet {
    /// The task.
    pub task_id: String,
    /// `true` archives it.
    pub archived: bool,
}

/// A durable session, whether or not its engine is currently open.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionListing {
    /// The task.
    pub task_id: String,
    /// Its repository or folder, when known.
    pub repo: Option<String>,
    /// Its engine id, when known.
    pub engine: Option<String>,
    /// Its provider instance, when known.
    pub instance: Option<String>,
    /// Its account, when known.
    pub account: Option<String>,
    /// Its title, when it has one.
    pub title: Option<String>,
    /// `true` when archived.
    pub archived: bool,
    /// When it was created, in Unix milliseconds.
    pub created_at_ms: i64,
    /// When it last changed, in Unix milliseconds.
    pub updated_at_ms: i64,
}

/// A live task with the same metadata as its durable session listing.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SubscribedTask {
    /// The task as listed.
    #[serde(flatten)]
    pub task: TaskView,
    /// Code Mode selected for this opening. Omitted on ordinary sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub code_mode: Option<bool>,
    /// Its title, when it has one.
    pub title: Option<String>,
    /// `true` when archived.
    pub archived: bool,
}
