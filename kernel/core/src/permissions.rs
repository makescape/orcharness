//! Permission manager: every tool request from the engine and every HostCall
//! from the kernel is evaluated against the policy; `Ask` becomes a card that
//! only a human (through an `Approver`) can resolve. A human may let an
//! answer cover the same request for the rest of the turn or of the task
//! ([`Scope`]); a card about a protected path is never covered that way.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Policy rule applied before a request is executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// Execute without requesting a new decision.
    Allow,
    /// Require a human decision through an approval card.
    Ask,
    /// Refuse the request.
    Deny,
}

/// Concrete answer to a permission request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// Approve the requested action.
    Allow,
    /// Decline the request with a reason.
    Deny {
        /// Diagnostic describing why the action was declined.
        reason: String,
    },
}

/// Source of the request evaluated by the permission policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    /// Tool requested by the engine (Claude Code `canUseTool`, Codex approval…).
    Tool,
    /// `orcharness.*` call made from kernel code.
    HostCall,
    /// The user's trust in what a project declares (skills, MCP servers), asked by the
    /// harness before an engine starts; never a request of the engine or the kernel.
    Trust,
}

/// Request described to the harness permission evaluator.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    /// Request category used to choose the policy namespace.
    pub kind: RequestKind,
    /// Operation name within that category.
    pub name: String,
    /// Arguments the policy may inspect before deciding.
    pub input: Value,
}

impl PermissionRequest {
    /// Namespaced rule key for this kind and operation name.
    pub fn key(&self) -> String {
        match self.kind {
            RequestKind::Tool => format!("tool:{}", self.name),
            RequestKind::HostCall => format!("host:{}", self.name),
            RequestKind::Trust => format!("trust:{}", self.name),
        }
    }
}

/// Approval card shown to the human. Input is already redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    /// Identifier returned by the client when answering the card.
    pub id: String,
    /// Task that issued this approval request.
    pub task_id: String,
    /// Turn number recorded for the request.
    pub turn: u32,
    /// Kind of request that the user is deciding.
    pub kind: RequestKind,
    /// Operation name that appears on the card.
    pub name: String,
    /// Concise action description for the user.
    pub summary: String,
    /// Display-safe request arguments with known secrets removed.
    pub input: Value,
    /// Whether an answer may cover the same request beyond this card.
    pub groupable: bool,
    /// For a request that leaves the machine from a tainted task: why this card
    /// is asked on its own (`context tainted by `.env``, [`crate::taint`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taint: Option<String>,
    /// On a card of `secret.call` whose identity has no value yet: the card also asks
    /// the human for it ([`SecretRequest`]). Absent on every other card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_request: Option<SecretRequest>,
    /// The folder of the task that asks (its repository, or the folder it works in): a
    /// window that shows the cards of every session says whose this one is. Never journaled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// In a session with rights by folder, the folder this request writes in: an approval
    /// must name it back. Absent when the request writes in none of them, and in any other
    /// session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<crate::harness::RootName>,
}

/// A service call under an identity whose value the machine's vault does not hold. The
/// human may give it on the card: their window keeps it in the vault
/// (`harness_secret_value_set`), then allows. The value never passes through the card,
/// its answer or the journal; allowed without one, the call is refused to the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequest {
    /// Identifier of the secret identity named by the request.
    pub identity: String,
    /// The hosts the identity may reach, as declared: what the value will be sent to.
    pub hosts: Vec<String>,
}

/// How far an answer reaches: this card only, or the same request (same
/// key) for the rest of the turn, or of the task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Apply the answer only to the current card.
    #[default]
    Once,
    /// Reuse an eligible decision on matching requests for the current turn.
    Turn,
    /// Reuse an eligible decision on matching requests for the current task.
    Task,
    /// Keep the eligible rule for matching future requests in this project.
    Project,
}

impl Scope {
    /// Parses an approval scope from the client protocol.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "once" => Some(Self::Once),
            "turn" => Some(Self::Turn),
            "task" => Some(Self::Task),
            "project" => Some(Self::Project),
            _ => None,
        }
    }
}

/// How much a task may do without a card: chosen when it is created, changed
/// between two turns (`Harness::set_mode`). The engine stays confined in every mode: everything the
/// agent does goes through the kernel, so only the kernel and the cards change.
/// What holds a task's kernel besides its mode, as its engine must be told
/// ([`PermissionMode::kernel_note`], DEV-ESC-101).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confinement {
    /// Seatbelt, AppContainer or Landlock: in Plan and Auto the kernel does not read the
    /// home directory (but Linux's) and has no network (but macOS's in Auto,
    /// [`KernelReach`]); Full access takes it out.
    Sandbox,
    /// `host` (`orcharness-kernel-server` without Landlock): every kernel runs with the rights of
    /// the account, whatever the mode.
    Host,
}

impl Confinement {
    /// This process's, from its sandbox backend. `None` in a container made for the run
    /// (bench), whose instructions say all of the kernel.
    pub fn current() -> Option<Self> {
        match orcharness_kernel_sandbox::backend() {
            Some(orcharness_kernel_sandbox::CONTAINER) => None,
            Some(orcharness_kernel_sandbox::HOST) => Some(Self::Host),
            _ => Some(Self::Sandbox),
        }
    }
}

/// What a confined kernel in Auto reaches of the network, as its engine must be told
/// ([`PermissionMode::kernel_note`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KernelReach {
    /// Nothing: Linux and Windows.
    #[default]
    Nothing,
    /// Servers of its own on this machine: macOS, when the host has no proxy or web access
    /// is off.
    Local,
    /// Its own servers and, through the host's proxy, public HTTPS hosts: macOS.
    Proxied,
}

/// Operator-selected permission boundary for this task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// The agent reads and plans: a read-only kernel, no card to run code, and
    /// its engine told to plan by its own rules. Nothing of the task can change.
    Plan,
    /// Code, clean web calls and lockfile writes run without a card, still in a
    /// sandboxed kernel. Other protected paths keep their card; MCP tools follow
    /// [`apply_mcp`].
    #[default]
    Auto,
    /// No card, and a kernel outside the sandbox, with the user's rights.
    Full,
}

impl PermissionMode {
    /// Parses the mode spelling accepted by the task interface.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "plan" => Some(Self::Plan),
            "auto" => Some(Self::Auto),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// Interpret a mode already recorded in a session or admission journal.
    pub fn recorded(text: &str) -> Option<Self> {
        if text == "ask" {
            Some(Self::Auto)
        } else {
            Self::parse(text)
        }
    }

    /// Keeps the narrower of the requested mode and its ceiling.
    pub fn narrowest(self, ceiling: Self) -> Self {
        use PermissionMode::{Auto, Full, Plan};
        match (self, ceiling) {
            (Plan, _) | (_, Plan) => Plan,
            (Auto, _) | (_, Auto) => Auto,
            (Full, Full) => Full,
        }
    }

    /// Whether the mode requests sandbox confinement for the task kernel.
    pub fn sandboxed(self) -> bool {
        self != Self::Full
    }

    /// The kernel cannot write the worktree.
    pub fn read_only(self) -> bool {
        self == Self::Plan
    }

    /// What the engine is told of the mode: who approves what and how to plan in Plan mode. What holds the kernel is
    /// [`Self::kernel_note`], said apart because the backend decides it as much as the mode.
    pub fn engine_note(self) -> &'static str {
        match self {
            Self::Plan => "Permission mode: Plan. `run_code` runs without asking, and writing a file with `orcharness.write_file` is refused. \
                If you are in an engine-native Plan mode, follow its own workflow and template. Otherwise, follow these instructions. \
                Read the relevant code with `run_code` before planning or asking questions. Ask only about intent or tradeoffs that change the plan and that the repository cannot answer. \
                If a question tool is available, ask those questions before presenting the plan, in one call with up to 4 questions and 2 to 4 options each, the recommended option first. \
                Record the answers as decisions and any unanswered choices as assumptions. Omit an open-questions section and never ask the questions in prose. \
                If no question tool is available, give a complete plan using your recommended choices as assumptions. End with assumptions and open questions, with options and a recommendation for each question. \
                Make all decisions needed to carry it out. State the request and what you found, with file paths. Give one recommended approach and list the changes by file or interface, \
                naming existing functions to reuse and their paths. Explain how to verify the result end to end, with commands and tests. \
                Match the length to the task, with a short plan for a small change. The user accepts by switching modes or answers to refine the plan. Never ask whether to proceed. \
                When refining a plan, replace it in full. Follow the user's or repository's format rules over this guidance.",
            Self::Auto => "Permission mode: Auto. The harness runs routine `run_code` calls, clean web searches and fetches when available and permitted, and writes to `Cargo.lock` and `bun.lock` without asking. Any other host call made from a cell still follows the harness permission policy.",
            Self::Full => "Permission mode: Full access. Nobody approves your commands: stay within what the request calls for.",
        }
    }

    /// What the engine is told of its kernel (DEV-ESC-101), from what really holds it: the
    /// mode, the machine's [`Confinement`], and whether the task's kernel reads the home
    /// (`home`: Linux only, issue #179, and not when a hidden file has another name), and
    /// what it reaches of the network in Auto (`reach`). It promises nothing the kernel does
    /// not have, and says what is closed rather than what works.
    pub fn kernel_note(
        self,
        confinement: Confinement,
        home: bool,
        reach: KernelReach,
    ) -> &'static str {
        let linux = cfg!(target_os = "linux") && home;
        match (self, confinement) {
            (Self::Plan, Confinement::Sandbox) if linux => "The kernel is isolated and read-only. The sandbox blocks direct network connections from `run_code`, including SSH and Docker, remote or through the local daemon's socket. The kernel can read the user's home directory (`~`), except secret stores such as `~/.ssh` and credential files, and can write only to `$TMPDIR`, never to the working directory.",
            (Self::Plan, Confinement::Sandbox) => "The kernel is isolated and read-only. The sandbox blocks direct network connections from `run_code`, including SSH and Docker, remote or through the local daemon's socket, hides the user's home directory, and prevents writes to the working directory.",
            (Self::Auto, Confinement::Sandbox) if linux => "The kernel is isolated. The sandbox blocks direct network connections from `run_code`, including SSH and Docker, remote or through the local daemon's socket. The kernel can read the user's home directory (`~`), except secret stores such as `~/.ssh` and credential files, and can write only to the working directory and `$TMPDIR`.",
            (Self::Auto, Confinement::Sandbox) if reach == KernelReach::Proxied => "The kernel is isolated and cannot read the user's home directory. It reaches package registries, and any other public HTTPS host, which may need the user's approval. SSH, the Docker socket and the local ports other programs already use are closed to it. A server you start, or a port that a container you start publishes, answers on 127.0.0.1 in your cells.",
            (Self::Auto, Confinement::Sandbox) if reach == KernelReach::Local => "The kernel is isolated and cannot read the user's home directory. No connection leaves this machine. SSH, the Docker socket and the local ports other programs already use are closed to it. A server you start, or a port that a container you start publishes, answers on 127.0.0.1 in your cells.",
            (Self::Auto, Confinement::Sandbox) => "The kernel is isolated. The sandbox blocks direct network connections from `run_code`, including SSH and Docker, remote or through the local daemon's socket, and hides the user's home directory.",
            (Self::Full, Confinement::Sandbox) => "The kernel runs outside the sandbox with the user's account. The harness imposes no direct network restriction on `run_code`. Command availability, reachability and authentication depend on this machine and account.",
            (Self::Plan, Confinement::Host) => "The kernel uses the `host` backend and runs with the user's account. The harness imposes no direct network restriction on `run_code` and cannot enforce a read-only working directory. Change no file.",
            (Self::Auto | Self::Full, Confinement::Host) => "The kernel uses the `host` backend and runs with the user's account. The harness imposes no direct network restriction on `run_code`. Command availability, reachability and authentication depend on this machine and account.",
        }
    }

    /// What the engine is told when the mode changes between two turns: the mode, then its
    /// kernel, which replaces what it read of the kernel before. `None`: a container made
    /// for the run, whose instructions say all of the kernel.
    pub fn change_note(
        self,
        confinement: Option<Confinement>,
        home: bool,
        reach: KernelReach,
    ) -> String {
        match confinement {
            Some(confinement) => format!(
                "{} {} This replaces what you were told of the kernel before.",
                self.engine_note(),
                self.kernel_note(confinement, home, reach)
            ),
            None => self.engine_note().to_owned(),
        }
    }

    /// What the mode makes of the policy's answer: it lifts a card, never a
    /// refusal. Plan alone adds one, as it writes nothing.
    pub fn apply(self, request: &PermissionRequest, evaluation: Evaluation) -> Evaluation {
        if is_host_command(&request.name)
            && request.kind == RequestKind::HostCall
            && self != Self::Auto
        {
            return Evaluation::deny("host commands require Auto mode".into());
        }
        if self == Self::Plan && request.key() == "host:fs.write" {
            return Evaluation::deny("plan mode is read-only: nothing is written".into());
        }
        if self == Self::Plan
            && evaluation.rule != Rule::Deny
            && request.kind == RequestKind::HostCall
            && request.name == crate::harness::CONNECTION
        {
            return Evaluation::deny("the kernel makes no connection in plan mode".into());
        }
        // A worker writes: none starts in a mode that writes nothing, nor any plan of them.
        let worker = matches!(
            request.key().as_str(),
            "tool:spawn_task" | "tool:plan_tasks"
        );
        if self == Self::Plan && worker {
            return Evaluation::deny("plan mode is read-only: no worker starts".into());
        }
        // A call carrying a credential keeps its own card in every mode.
        if ALWAYS_ASKED.contains(&request.key().as_str()) {
            return evaluation;
        }
        // Both stay inside a sandbox: a sub-agent is read-only in every mode.
        let confined = matches!(
            request.key().as_str(),
            "tool:run_code" | "tool:delegate" | "host:rlm.job_start" | "host:rlm.job_cancel"
        );
        // Auto's routine besides code, as Claude Code's auto mode: a clean web call, and a
        // lockfile's protected-path card. A tainted web call comes from `taint::guard` as a
        // card no grant covers (not groupable): it keeps that card. A rule asking every
        // write gives a groupable card: Auto keeps it, as for any other path.
        let routine = match request.key().as_str() {
            "host:fs.write" => {
                !evaluation.groupable
                    && request
                        .input
                        .get("path")
                        .and_then(Value::as_str)
                        .is_some_and(auto_written)
            }
            _ => {
                request.kind == RequestKind::HostCall
                    && crate::harness::is_web_method(&request.name)
                    && evaluation.groupable
            }
        };
        // A worker runs in this same mode, with its own cards: Auto starts it as it runs code.
        // A plan's card covers its tasks: they start without one, as their dependencies end.
        let lifted = evaluation.rule == Rule::Ask
            && match self {
                // Reading the web changes nothing: Claude Code (2.1.356), Codex (0.179.0) and
                // OpenCode (2.6.4) keep it in their Plan modes (owner decision of 23/12/2026).
                Self::Plan => confined || routine,
                Self::Auto => confined || worker || routine,
                Self::Full => true,
            };
        if lifted {
            Evaluation::rule(Rule::Allow)
        } else {
            evaluation
        }
    }
}

/// A policy refusal takes precedence. Otherwise an MCP rule applies in every mode,
/// and, as in OpenCode, a tool with no matching rule is allowed.
pub fn apply_mcp(
    policy: Evaluation,
    matched: Option<&crate::mcp_permissions::McpRule>,
) -> Evaluation {
    if policy.rule == Rule::Deny {
        return policy;
    }
    let rule = match matched {
        Some(rule) if rule.effect == Rule::Deny => {
            return Evaluation::deny(format!(
                "refused by the MCP permission rule `deny` on `{}`",
                rule.action
            ))
        }
        Some(rule) => rule.effect,
        None => Rule::Allow,
    };
    Evaluation::rule(rule)
}

/// A human answer to a card. The scope only counts for an `Allow` on a
/// groupable card; anything else reaches this card only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Concrete approval or refusal chosen for the card.
    pub decision: Decision,
    /// Requested reuse scope for an eligible decision.
    pub scope: Scope,
}

/// Why a card got no answer of a person: the harness refuses it all the same, but neither
/// journals nor remembers that as someone's refusal (`by: "timeout"`, `by: "client"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unanswered {
    /// Nobody answered in time: what the model reads.
    Expired(String),
    /// The client says nobody is there to answer (`orcli -p`): what the model reads.
    Unattended(String),
}

impl Unanswered {
    /// What the model reads of it.
    pub fn reason(&self) -> &str {
        match self {
            Self::Expired(reason) | Self::Unattended(reason) => reason,
        }
    }

    /// Who the journal says decided (`permission.decided.by`).
    pub fn by(&self) -> &'static str {
        match self {
            Self::Expired(_) => "timeout",
            Self::Unattended(_) => "client",
        }
    }
}

impl From<Decision> for Answer {
    fn from(decision: Decision) -> Self {
        Self {
            decision,
            scope: Scope::Once,
        }
    }
}

/// A bounded JSON view, kept only while an interactive card is pending.
#[derive(Debug, Clone)]
pub struct CardPayload {
    /// Serialized redacted action inputs shown to the user.
    pub payload: String,
    /// Whether the payload exceeded the display bound.
    pub truncated: bool,
    /// Optional preview of a proposed file write.
    pub write_diff: Option<CardWriteDiff>,
    /// Exact project rule that can be saved for this action, when eligible.
    pub project_rule: Option<ProjectRuleMatch>,
}

/// Preview available for a pending file write.
#[derive(Debug, Clone)]
pub enum CardWriteDiff {
    /// A textual change can be shown as a diff.
    Text {
        /// Bounded unified diff for the proposed write.
        diff: String,
        /// Whether part of the diff was omitted.
        truncated: bool,
    },
    /// The proposed change affects a binary file.
    Binary,
    /// The textual change could not be rendered.
    Unavailable {
        /// Whether a size bound prevented generating the preview.
        truncated: bool,
    },
}

/// Exact, argument-free invocation of an unauthenticated HTTPS MCP endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuleMatch {
    /// Configured MCP server name for the persistent rule.
    pub server: String,
    /// Exact tool name the rule accepts.
    pub tool: String,
    /// Digest of the endpoint identity the rule permits.
    pub endpoint_sha256: String,
}

impl CardPayload {
    /// Builds a display-bounded view of a payload that the caller has already redacted.
    pub fn from_redacted(input: &Value) -> Self {
        let mut payload = input.to_string();
        let limit = 64 * 1024;
        let truncated = payload.len() > limit;
        if truncated {
            payload.truncate(payload.floor_char_boundary(limit));
        }
        Self {
            payload,
            truncated,
            write_diff: None,
            project_rule: None,
        }
    }
}

/// Resolves cards. Implementations must fail closed (deny) on timeout or error.
pub trait Approver: Send + Sync {
    /// Returns the user's decision for the pending card or denies on failure.
    fn decide(&self, card: &Card) -> Answer;

    /// A human can inspect and answer a fresh card for an individual host command.
    fn interactive_commands(&self) -> bool {
        false
    }

    /// Interactive approvers can make the full redacted payload available on demand.
    fn decide_with_payload(&self, card: &Card, _payload: CardPayload) -> Answer {
        self.decide(card)
    }

    /// As [`Self::decide_with_payload`], for a request whose asker may end first: once
    /// `gone` says so the card is withdrawn, and the answer, a refusal, serves no one. An
    /// approver that cannot withdraw a card answers it as any other.
    fn decide_while(&self, card: &Card, payload: CardPayload, _gone: &dyn Fn() -> bool) -> Answer {
        self.decide_with_payload(card, payload)
    }

    /// What the harness asks: [`Self::decide_while`] when the asker may end first (`gone`),
    /// else [`Self::decide_with_payload`], telling a card nobody answered from a person's
    /// answer. An approver without timeouts nor unattended clients answers as before.
    fn decide_answered(
        &self,
        card: &Card,
        payload: CardPayload,
        gone: Option<&dyn Fn() -> bool>,
    ) -> Result<Answer, Unanswered> {
        Ok(match gone {
            Some(gone) => self.decide_while(card, payload, gone),
            None => self.decide_with_payload(card, payload),
        })
    }

    /// Without an interactive client, dismiss the engine's question.
    fn ask(
        &self,
        _request: &crate::questions::QuestionRequest,
        _cancelled: &dyn Fn() -> bool,
    ) -> crate::questions::QuestionAnswers {
        Default::default()
    }
}

/// Fixed answer for this card only, for tests and scripted demos.
pub struct StaticApprover(pub Decision);

impl Approver for StaticApprover {
    fn decide(&self, _card: &Card) -> Answer {
        self.0.clone().into()
    }
}

/// What the policy says about a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    /// Permission rule effective for this request.
    pub rule: Rule,
    /// Diagnostic attached to a specific refusal or card requirement.
    pub reason: Option<String>,
    /// For `Ask`: whether an answer may cover later identical requests.
    pub groupable: bool,
}

impl Evaluation {
    fn rule(rule: Rule) -> Self {
        Self {
            rule,
            reason: None,
            groupable: rule == Rule::Ask,
        }
    }

    fn deny(reason: String) -> Self {
        Self {
            rule: Rule::Deny,
            reason: Some(reason),
            groupable: false,
        }
    }
}

/// Rules and protected paths used to evaluate a task's requests.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// Keys `tool:<name>` or `host:<method>`.
    pub rules: BTreeMap<String, Rule>,
    /// Fallback rule for operations with no explicit or built-in rule.
    pub default: Rule,
    /// Worktree prefixes the kernel may never write through the harness.
    pub denied_paths: Vec<String>,
    /// Worktree prefixes that always require a card, even if fs.write is allowed.
    /// The sandboxed kernel reads them but cannot write them itself (see
    /// [`Policy::write_protected`]): only `orcharness.write_file`, after its card, can.
    pub protected_paths: Vec<String>,
}

/// Host methods that change nothing: allowed without a card. `image.show` only
/// adds an image to the result of the cell, which goes to the model like its text.
pub const READ_ONLY_HOST_METHODS: &[&str] = &[
    "env.info",
    "search.grep",
    "mcp.tools",
    "mcp.resources",
    "guide.read",
    "skill.load",
    "image.show",
    "chat.say",
    "rlm.job_status",
    "rlm.job_wait",
    "rlm.job_tail",
    "goal.get",
    "goal.complete",
    "goal.block",
    "problem.report",
    // Kept apart until the user decides: no model reads it, in Plan as elsewhere.
    "memory.propose",
];
/// Allowlist: any other method is refused before reaching the policy.
/// `mcp.call` and `mcp.read` act on a server outside the kernel: decided by
/// [`PermissionMode::apply_mcp`].
/// `net.connect` is a connection of the kernel through the host's proxy, never a call.
/// `mcp.start` is the start of an MCP server that can run the project's code, outside the
/// sandbox: asked by the host before a call that needs it, never a call.
/// `secret.call` (the secret broker) sends a credential out: a card of its own, always.
pub const HOST_METHODS: &[&str] = &[
    "env.info",
    "fs.write",
    "search.grep",
    "mcp.tools",
    "mcp.resources",
    "mcp.call",
    "mcp.read",
    "mcp.start",
    "web.fetch",
    "web.search",
    "net.connect",
    "command.once",
    DOCKER_COMMAND,
    "guide.read",
    "skill.load",
    "image.show",
    "chat.say",
    "secret.call",
    "rlm.job_start",
    "rlm.job_status",
    "rlm.job_wait",
    "rlm.job_tail",
    "rlm.job_cancel",
    "goal.get",
    "goal.complete",
    "goal.block",
    "problem.report",
    "memory.propose",
];

/// A command of the user's own `docker`, on the host: `command.once` for this one
/// program, whose card alone can cover the turn ([`Policy::evaluate`]).
pub const DOCKER_COMMAND: &str = "command.docker";

/// Whether the host method `name` runs a command outside the sandbox after its card.
pub fn is_host_command(name: &str) -> bool {
    name == "command.once" || name == DOCKER_COMMAND
}

/// Requests a rule cannot allow, only refuse, in every mode: what goes out with a
/// credential the model never saw, and what runs with the account's rights. Asked card
/// by card, but for [`DOCKER_COMMAND`], whose answer may cover its turn, never more.
pub const ALWAYS_ASKED: &[&str] = &[
    "host:secret.call",
    "host:command.once",
    "host:command.docker",
];

/// Protected paths Auto writes without a card, from the host and from its kernel: the
/// lockfiles a package manager rewrites as routine.
pub const AUTO_WRITTEN: &[&str] = &["Cargo.lock", "bun.lock"];

/// Whether `path` (`a/b` style, relative to the task's folder) is one of [`AUTO_WRITTEN`],
/// compared as a protected path is.
fn auto_written(path: &str) -> bool {
    !path.contains('/')
        && AUTO_WRITTEN
            .iter()
            .any(|name| protected_component_eq(path, name))
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            rules: BTreeMap::from([
                ("tool:run_code".into(), Rule::Ask),
                ("host:fs.write".into(), Rule::Allow),
            ]),
            default: Rule::Ask,
            denied_paths: vec![".git".into()],
            protected_paths: vec![
                ".env".into(),
                ".github".into(),
                "Cargo.lock".into(),
                "bun.lock".into(),
            ],
        }
    }
}

impl Policy {
    /// The rule the user set for `key`, if any: an explicit `Ask` is theirs to keep, even
    /// where the default asks too (Docker judged by the engine, `Harness::authorize_command`).
    pub fn explicit(&self, key: &str) -> Option<Rule> {
        self.rules.get(key).copied()
    }

    /// Evaluates category-specific safeguards before applying the configured operation rule.
    pub fn evaluate(&self, request: &PermissionRequest) -> Evaluation {
        if request.kind == RequestKind::HostCall {
            if !HOST_METHODS.contains(&request.name.as_str()) {
                return Evaluation::deny(format!("unknown host method: {}", request.name));
            }
            if READ_ONLY_HOST_METHODS.contains(&request.name.as_str()) {
                return Evaluation::rule(Rule::Allow);
            }
            if ALWAYS_ASKED.contains(&request.key().as_str()) {
                if self.rules.get(&request.key()) == Some(&Rule::Deny) {
                    return Evaluation::deny(format!("refused by policy ({})", request.key()));
                }
                return Evaluation {
                    rule: Rule::Ask,
                    reason: None,
                    groupable: request.name == DOCKER_COMMAND,
                };
            }
            if request.name == "fs.write" {
                let path = request
                    .input
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Err(reason) = validate_relative_path(path) {
                    return Evaluation::deny(reason);
                }
                if starts_with_any(path, &self.denied_paths) {
                    return Evaluation::deny(format!("forbidden path: {path}"));
                }
                if starts_with_any(path, &self.protected_paths) {
                    // Each write to a protected path is its own decision.
                    return Evaluation {
                        rule: Rule::Ask,
                        reason: Some(format!("protected path: {path}")),
                        groupable: false,
                    };
                }
                // A skill's folder too: the kernel never writes it itself.
                if crate::harness::is_skill_path(path) {
                    return Evaluation {
                        rule: Rule::Ask,
                        reason: Some(format!("skill folder: {path}")),
                        groupable: false,
                    };
                }
            }
        }
        // Reading a worker or declaring its outcome grants no action. The
        // mission still checks the assignment and all explicit rules apply.
        let worker_status = request.kind == RequestKind::Tool
            && (matches!(
                request.name.as_str(),
                crate::engine::WAIT_TOOL | crate::engine::RESULT_TOOL
            ) || (cfg!(feature = "orchestration") && request.name == "report"));
        Evaluation::rule(
            self.rules
                .get(&request.key())
                .copied()
                .unwrap_or(if worker_status {
                    Rule::Allow
                } else {
                    self.default
                }),
        )
    }

    /// The protected path `path` (`a/b` style, relative to the task's folder) lies
    /// under, as [`Policy::evaluate`] matches a write.
    pub fn protected_prefix(&self, path: &str) -> Option<&str> {
        self.protected_paths
            .iter()
            .find(|prefix| starts_with_any(path, std::slice::from_ref(prefix)))
            .map(String::as_str)
    }

    /// The protected paths absent from `folder`, as absolute paths: what a task opened there
    /// may create itself. A name in another case or Unicode spelling, or a folder that
    /// cannot be listed, counts as present.
    pub fn absent(&self, folder: &Path) -> Vec<PathBuf> {
        self.protected_paths
            .iter()
            .filter(|path| validate_relative_path(path).is_ok() && !present(folder, path))
            .map(|path| folder.join(path))
            .collect()
    }

    /// This policy for a write to `path` in `folder`, whose protected paths among `created`
    /// ([`Self::absent`] when the task opened) are the task's own to write.
    pub fn for_write(&self, folder: &Path, path: &str, created: &[PathBuf]) -> Self {
        let mut policy = self.clone();
        let own = policy
            .protected_paths
            .iter()
            .filter(|prefix| starts_with_any(path, std::slice::from_ref(prefix)))
            .all(|prefix| created.contains(&folder.join(prefix)));
        if own {
            policy.protected_paths.clear();
        }
        policy
    }

    /// The protected paths inside `worktree`, for the profile of its sandboxed
    /// kernel: without it, `open()` or a subprocess would write them with no card.
    /// A path that is not `a/b` style matches no request in [`Policy::evaluate`]
    /// either: it protects nothing, and is left out rather than joined to `worktree`.
    /// In Auto, the lockfiles stay writable: `cargo` or `bun` in a cell updates them, as
    /// `orcharness.write_file` does without a card ([`AUTO_WRITTEN`]).
    pub fn write_protected(&self, worktree: &Path, mode: PermissionMode) -> Vec<PathBuf> {
        self.protected_paths
            .iter()
            .filter(|path| validate_relative_path(path).is_ok())
            .filter(|path| mode != PermissionMode::Auto || !auto_written(path))
            .map(|path| worktree.join(path))
            .collect()
    }

    /// Whether the kernel's profile guards the worktree's `.git` (`git_protected` of
    /// `SandboxProfile`): exactly when the harness's own check refuses the path
    /// `.git` (the default), with the same comparison by component.
    pub fn protects_git(&self) -> bool {
        starts_with_any(orcharness_kernel_sandbox::GIT_ENTRY, &self.denied_paths)
    }
}

/// Whether an entry of `folder` answers to `path` (`a/b` style), compared as a protected path.
fn present(folder: &Path, path: &str) -> bool {
    let (name, rest) = path.split_once('/').unwrap_or((path, ""));
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) => {
            return !matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        }
    };
    entries.into_iter().any(|entry| match entry {
        Err(_) => true,
        Ok(entry) => {
            entry
                .file_name()
                .to_str()
                .is_some_and(|found| protected_component_eq(found, name))
                && (rest.is_empty() || present(&entry.path(), rest))
        }
    })
}

pub(crate) fn starts_with_any(path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        let mut requested = Path::new(path).components();
        Path::new(prefix).components().all(|protected| {
            requested.next().is_some_and(|part| {
                match (part.as_os_str().to_str(), protected.as_os_str().to_str()) {
                    (Some(part), Some(protected)) => protected_component_eq(part, protected),
                    _ => false,
                }
            })
        })
    })
}

/// Linux can mix case-sensitive and case-insensitive directories on the same
/// volume. A policy has no trusted worktree at evaluation time, so matching is
/// deliberately conservative on every platform, including for absent names.
#[cfg(not(target_os = "macos"))]
pub(crate) fn protected_component_eq(a: &str, b: &str) -> bool {
    let nfd = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
    let mapper = icu_casemap::CaseMapper::new();
    let a_nfd = nfd.normalize(a);
    let b_nfd = nfd.normalize(b);
    let a_folded = mapper.fold_string(&a_nfd);
    let b_folded = mapper.fold_string(&b_nfd);
    if nfd.normalize(&a_folded) == nfd.normalize(&b_folded) {
        return true;
    }
    // Some case-insensitive filesystems use a different mapping for dotted and
    // dotless I. Treat either mapping as an alias, never as a policy bypass.
    let a_turkic = mapper.fold_turkic_string(a);
    let b_turkic = mapper.fold_turkic_string(b);
    nfd.normalize(&a_turkic) == nfd.normalize(&b_turkic)
}

/// APFS treats canonically equivalent Unicode names as aliases even on a
/// case-sensitive volume. Compare component by component before any file exists.
#[cfg(target_os = "macos")]
pub(crate) fn protected_component_eq(a: &str, b: &str) -> bool {
    use core_foundation_sys::base::{kCFAllocatorDefault, CFComparisonResult, CFRelease};
    use core_foundation_sys::string::{
        kCFCompareCaseInsensitive, kCFCompareNonliteral, kCFStringEncodingUTF8, CFStringCompare,
        CFStringCreateWithBytes,
    };
    // SAFETY: the input slices live throughout creation; Core Foundation copies
    // them. Each non-null owned string is released exactly once.
    unsafe {
        let make = |s: &str| {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                s.as_ptr(),
                s.len() as isize,
                kCFStringEncodingUTF8,
                0,
            )
        };
        let left = make(a);
        let right = make(b);
        let equal = if left.is_null() || right.is_null() {
            // Allocation failure must not turn a protected alias into an allow.
            true
        } else {
            CFStringCompare(
                left,
                right,
                kCFCompareCaseInsensitive | kCFCompareNonliteral,
            ) == CFComparisonResult::EqualTo
        };
        if !left.is_null() {
            CFRelease(left.cast());
        }
        if !right.is_null() {
            CFRelease(right.cast());
        }
        equal
    }
}

/// Accepts only `a/b/c` style paths: no absolute path, `..`, `.` or empty part.
pub fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 1024 || path.contains('\0') {
        return Err("empty, too long or invalid path".into());
    }
    let ok = Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    if !ok || path.ends_with('/') {
        return Err(format!(
            "path outside the worktree or not normalized: {path}"
        ));
    }
    #[cfg(windows)]
    windows_path(path)?;
    Ok(())
}

/// The policy compares paths as text: on Windows the same file also answers to
/// `a\b`, to its short name (`GIT~1`) and to names with a stream or a trailing
/// dot, which would get past a protected path.
#[cfg(windows)]
fn windows_path(path: &str) -> Result<(), String> {
    let short = |name: &str| {
        name.split_once('~')
            .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let ok = !path.contains('\\')
        && path
            .split('/')
            .all(|name| orcharness_kernel_platform::beneath::valid_name(name) && !short(name));
    if ok {
        Ok(())
    } else {
        Err(format!("path refused on Windows: {path}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn host(name: &str, input: Value) -> PermissionRequest {
        PermissionRequest {
            kind: RequestKind::HostCall,
            name: name.into(),
            input,
        }
    }

    #[test]
    fn a_mode_lifts_cards_but_never_a_refusal() {
        let policy = Policy::default();
        let run_code = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input: json!({}),
        };
        let lockfile = host("fs.write", json!({ "path": "bun.lock" }));
        let git = host("fs.write", json!({ "path": ".git/config" }));
        let rule = |mode: PermissionMode, request: &PermissionRequest| {
            mode.apply(request, policy.evaluate(request)).rule
        };

        assert_eq!(rule(PermissionMode::Auto, &run_code), Rule::Allow);
        assert_eq!(rule(PermissionMode::Auto, &lockfile), Rule::Allow);

        assert_eq!(rule(PermissionMode::Full, &run_code), Rule::Allow);
        assert_eq!(rule(PermissionMode::Full, &lockfile), Rule::Allow);

        for mode in [
            PermissionMode::Plan,
            PermissionMode::Auto,
            PermissionMode::Full,
        ] {
            assert_eq!(rule(mode, &git), Rule::Deny);
        }
    }

    #[test]
    fn an_mcp_tool_follows_its_rule_and_cannot_override_a_policy_refusal() {
        use crate::mcp_permissions::McpRule;

        let rule = |effect| McpRule {
            action: "gh_*".into(),
            resource: "*".into(),
            effect,
            source: "opencode.json".into(),
        };
        let open = || Evaluation::rule(Rule::Ask);
        assert_eq!(apply_mcp(open(), None).rule, Rule::Allow);
        for effect in [Rule::Allow, Rule::Ask, Rule::Deny] {
            assert_eq!(apply_mcp(open(), Some(&rule(effect))).rule, effect);
        }
        let denied = apply_mcp(open(), Some(&rule(Rule::Deny)));
        assert!(denied.reason.unwrap().contains("`gh_*`"));
        let refused = Evaluation::rule(Rule::Deny);
        assert_eq!(
            apply_mcp(refused, Some(&rule(Rule::Allow))).rule,
            Rule::Deny
        );
    }

    #[test]
    fn auto_runs_a_clean_web_call_without_a_card_but_keeps_a_refusal() {
        let policy = Policy::default();
        let rule = |policy: &Policy, mode: PermissionMode, request: &PermissionRequest| {
            mode.apply(request, policy.evaluate(request)).rule
        };
        for request in [
            host("web.search", json!({ "query": "news" })),
            host("web.fetch", json!({ "url": "https://example.test/" })),
        ] {
            assert_eq!(rule(&policy, PermissionMode::Auto, &request), Rule::Allow);
            // Reading the web changes nothing: Plan keeps it, and a refusal of the user's too.
            assert_eq!(rule(&policy, PermissionMode::Plan, &request), Rule::Allow);
            assert_eq!(rule(&policy, PermissionMode::Full, &request), Rule::Allow);
            let mut closed = Policy::default();
            closed.rules.insert(request.key(), Rule::Deny);
            assert_eq!(rule(&closed, PermissionMode::Auto, &request), Rule::Deny);
        }
    }

    #[test]
    fn auto_writes_lockfiles_without_lifting_other_approvals() {
        let policy = Policy::default();
        let rule = |mode: PermissionMode, path: &str| {
            let request = host("fs.write", json!({ "path": path }));
            mode.apply(&request, policy.evaluate(&request)).rule
        };
        for lockfile in ["Cargo.lock", "bun.lock", "CARGO.LOCK"] {
            assert_eq!(
                rule(PermissionMode::Auto, lockfile),
                Rule::Allow,
                "{lockfile}"
            );
            assert_eq!(
                rule(PermissionMode::Plan, lockfile),
                Rule::Deny,
                "{lockfile}"
            );
        }
        // The other protected paths, the skill folder and `.git` keep their decision.
        for (path, expected) in [
            (".env", Rule::Ask),
            (".github/workflows/ci.yml", Rule::Ask),
            (".claude/skills/x/SKILL.md", Rule::Ask),
            (".git/config", Rule::Deny),
        ] {
            assert_eq!(rule(PermissionMode::Auto, path), expected, "{path}");
        }
        // Lockfiles out of the protected paths: a rule asking every write is not lifted.
        let mut asking = Policy {
            protected_paths: vec![".env".into()],
            ..Policy::default()
        };
        asking.rules.insert("host:fs.write".into(), Rule::Ask);
        let request = host("fs.write", json!({ "path": "Cargo.lock" }));
        assert_eq!(
            PermissionMode::Auto
                .apply(&request, asking.evaluate(&request))
                .rule,
            Rule::Ask
        );
    }

    /// Protected is what the folder had: an alias of a name counts, and what cannot be listed.
    #[test]
    fn a_task_may_write_the_protected_paths_its_folder_did_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy {
            protected_paths: [".env", ".github", "deploy/prod.yml", "../x"]
                .map(str::to_owned)
                .into(),
            ..Policy::default()
        };
        let root = dir.path();
        let all: Vec<_> = [".env", ".github", "deploy/prod.yml"]
            .map(|path| root.join(path))
            .into();
        assert_eq!(policy.absent(root), all);
        std::fs::create_dir_all(root.join("deploy")).unwrap();
        std::fs::create_dir(root.join(".GITHUB")).unwrap();
        let created = policy.absent(root);
        assert_eq!(created, [root.join(".env"), root.join("deploy/prod.yml")]);

        let rule = |path: &str, created: &[PathBuf]| {
            let request = host("fs.write", json!({ "path": path }));
            let policy = policy.for_write(root, path, created);
            PermissionMode::Auto
                .apply(&request, policy.evaluate(&request))
                .rule
        };
        assert_eq!(rule(".env", &created), Rule::Allow);
        assert_eq!(rule(".ENV", &created), Rule::Allow);
        assert_eq!(rule(".github/ci.yml", &created), Rule::Ask);
        assert_eq!(rule(".env", &[]), Rule::Ask);
        // What was never the task's: `.git`, and the skill folders.
        assert_eq!(rule(".git/config", &created), Rule::Deny);
        assert_eq!(rule(".claude/skills/x/SKILL.md", &created), Rule::Ask);
        std::fs::write(root.join("deploy/prod.yml"), "").unwrap();
        assert_eq!(policy.absent(root), [root.join(".env")]);
    }

    #[test]
    fn the_kernel_writes_the_lockfiles_only_in_auto() {
        let policy = Policy::default();
        let worktree = Path::new("wt");
        let all = [".env", ".github", "Cargo.lock", "bun.lock"].map(|p| worktree.join(p));
        for mode in [PermissionMode::Plan, PermissionMode::Full] {
            assert_eq!(policy.write_protected(worktree, mode), all, "{mode:?}");
        }
        assert_eq!(
            policy.write_protected(worktree, PermissionMode::Auto),
            [".env", ".github"].map(|p| worktree.join(p))
        );
    }

    #[test]
    fn the_plan_note_is_one_line_and_explains_what_the_plan_must_cover() {
        let note = PermissionMode::Plan.engine_note();
        assert!(note.contains("writing a file with `orcharness.write_file` is refused"));
        assert!(note.contains("verify the result end to end, with commands and tests"));
        assert!(note.contains("If no question tool is available, give a complete plan using your recommended choices as assumptions. End with assumptions and open questions"));
        assert!(!note.contains(['\n', '\r']));
    }

    #[test]
    fn plan_runs_code_without_a_card_and_refuses_every_write() {
        let policy = Policy::default();
        let tool = |name: &str| PermissionRequest {
            kind: RequestKind::Tool,
            name: name.into(),
            input: json!({}),
        };
        let rule = |mode: PermissionMode, request: &PermissionRequest| {
            mode.apply(request, policy.evaluate(request)).rule
        };
        let write = host("fs.write", json!({ "path": "src/a.py" }));

        assert_eq!(rule(PermissionMode::Plan, &tool("run_code")), Rule::Allow);
        assert_eq!(rule(PermissionMode::Plan, &tool("delegate")), Rule::Allow);
        assert_eq!(rule(PermissionMode::Plan, &write), Rule::Deny);
        assert_eq!(rule(PermissionMode::Auto, &tool("delegate")), Rule::Allow);
        assert_eq!(rule(PermissionMode::Auto, &tool("Bash")), Rule::Ask);
        // A worker writes: refused in Plan, no card in Auto; reading them never asks.
        assert_eq!(rule(PermissionMode::Plan, &tool("spawn_task")), Rule::Deny);
        assert_eq!(rule(PermissionMode::Auto, &tool("spawn_task")), Rule::Allow);
        assert_eq!(rule(PermissionMode::Plan, &tool("plan_tasks")), Rule::Deny);
        assert_eq!(rule(PermissionMode::Auto, &tool("plan_tasks")), Rule::Allow);
        for mode in [PermissionMode::Plan, PermissionMode::Auto] {
            assert_eq!(rule(mode, &tool("wait")), Rule::Allow);
            assert_eq!(rule(mode, &tool("result")), Rule::Allow);
        }
        assert!(PermissionMode::Plan.sandboxed() && PermissionMode::Plan.read_only());
        assert!(!PermissionMode::Auto.read_only());
        assert_eq!(PermissionMode::parse("plan"), Some(PermissionMode::Plan));
    }

    #[test]
    fn the_protected_paths_reach_the_kernel_profile_and_nothing_else() {
        let mut policy = Policy::default();
        policy.protected_paths.push("../out".into());
        policy.protected_paths.push("/etc".into());
        let worktree = Path::new("wt");
        assert_eq!(
            policy.write_protected(worktree, PermissionMode::Plan),
            [".env", ".github", "Cargo.lock", "bun.lock"].map(|p| worktree.join(p))
        );
        // `.git` has its own rule of fixed names in the profile, not a protected path.
        assert!(!policy
            .write_protected(worktree, PermissionMode::Plan)
            .iter()
            .any(|p| p.ends_with(".git")));
        assert!(policy.protects_git());
        policy.denied_paths.clear();
        assert!(!policy.protects_git());
    }

    /// The kernel guards `.git` for exactly the entries for which the harness itself
    /// refuses the path `.git`: one component, compared as the harness compares it.
    #[test]
    fn git_is_guarded_whenever_the_harness_refuses_it() {
        for (entry, guarded) in [
            (".git", true),
            (".git/", true),
            (".GIT", true),
            // Not read as `.git` by the harness's matcher either.
            ("./.git", false),
            (".github", false),
            (".git/hooks", false),
            ("src/.git", false),
        ] {
            let policy = Policy {
                denied_paths: vec![entry.to_owned()],
                ..Policy::default()
            };
            assert_eq!(policy.protects_git(), guarded, "{entry}");
            assert_eq!(
                starts_with_any(".git", &policy.denied_paths),
                guarded,
                "{entry}"
            );
        }
    }

    #[test]
    fn only_full_access_leaves_the_sandbox() {
        assert!(PermissionMode::default().sandboxed());
        assert!(PermissionMode::Auto.sandboxed());
        assert!(!PermissionMode::Full.sandboxed());
        assert_eq!(PermissionMode::parse("full"), Some(PermissionMode::Full));
        assert_eq!(PermissionMode::parse("root"), None);
        assert_eq!(PermissionMode::parse("ask"), None);
        assert_eq!(PermissionMode::recorded("ask"), Some(PermissionMode::Auto));
    }

    #[test]
    fn default_policy_asks_before_running_code() {
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input: json!({}),
        };
        assert_eq!(Policy::default().evaluate(&request).rule, Rule::Ask);
        let unknown = PermissionRequest {
            kind: RequestKind::Tool,
            name: "Bash".into(),
            input: json!({}),
        };
        assert_eq!(Policy::default().evaluate(&unknown).rule, Rule::Ask);
    }

    #[test]
    fn an_ask_from_the_rules_can_be_grouped_and_only_a_known_scope_parses() {
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input: json!({}),
        };
        assert!(Policy::default().evaluate(&request).groupable);
        assert_eq!(Scope::parse("turn"), Some(Scope::Turn));
        assert_eq!(Scope::parse("task"), Some(Scope::Task));
        assert_eq!(Scope::parse("always"), None);
        assert_eq!(Answer::from(Decision::Allow).scope, Scope::Once);
    }

    #[test]
    fn host_calls_are_allowlisted_and_paths_confined() {
        let policy = Policy::default();
        assert_eq!(
            policy.evaluate(&host("env.info", json!({}))).rule,
            Rule::Allow
        );
        assert_eq!(
            policy
                .evaluate(&host("search.grep", json!({"pattern": "fn main"})))
                .rule,
            Rule::Allow
        );
        assert_eq!(
            policy
                .evaluate(&host("image.show", json!({"label": "figure 1"})))
                .rule,
            Rule::Allow
        );
        assert_eq!(
            policy.evaluate(&host("net.fetch", json!({}))).rule,
            Rule::Deny
        );
        assert_eq!(
            policy
                .evaluate(&host("fs.write", json!({"path": "src/a.py"})))
                .rule,
            Rule::Allow
        );
        for orcharness in ["../x", "/etc/passwd", "a/../../b", "./a", "", "a/"] {
            assert_eq!(
                policy
                    .evaluate(&host("fs.write", json!({"path": orcharness})))
                    .rule,
                Rule::Deny,
                "{orcharness}"
            );
        }
        assert_eq!(
            policy
                .evaluate(&host("fs.write", json!({"path": ".git/hooks/pre-commit"})))
                .rule,
            Rule::Deny
        );
        assert_eq!(
            policy
                .evaluate(&host("fs.write", json!({"path": ".env"})))
                .rule,
            Rule::Ask
        );
        assert!(
            !policy
                .evaluate(&host("fs.write", json!({"path": ".env"})))
                .groupable,
            "a protected path is decided card by card"
        );
        // Prefix match is per path component, not per character.
        assert_eq!(
            policy
                .evaluate(&host("fs.write", json!({"path": ".gitignore"})))
                .rule,
            Rule::Allow
        );
        // A skill's folder, at any depth: a card each time, kept in Auto, lifted in Full.
        let skill = host("fs.write", json!({"path": "app/.claude/skills/x/SKILL.md"}));
        let asked = policy.evaluate(&skill);
        assert_eq!(asked.rule, Rule::Ask);
        assert!(!asked.groupable);
        assert_eq!(
            asked.reason.as_deref(),
            Some("skill folder: app/.claude/skills/x/SKILL.md")
        );
        let auto = PermissionMode::Auto.apply(&skill, policy.evaluate(&skill));
        assert_eq!(auto.rule, Rule::Ask);
        let full = PermissionMode::Full.apply(&skill, policy.evaluate(&skill));
        assert_eq!(full.rule, Rule::Allow);
        // Loading a skill reads, in every mode.
        let load = host("skill.load", json!({"name": "x"}));
        let plan = PermissionMode::Plan.apply(&load, policy.evaluate(&load));
        assert_eq!(plan.rule, Rule::Allow);
    }

    #[test]
    fn case_aliases_keep_the_protected_path_decision() {
        let policy = Policy::default();
        for (path, expected) in [
            (".GIT/config", Rule::Deny),
            (".ENV", Rule::Ask),
            (".GITHUB/workflows/check.yml", Rule::Ask),
            ("CARGO.LOCK", Rule::Ask),
            (".CLAUDE/SKILLS/review/SKILL.md", Rule::Ask),
            ("nested/.AGENTS/SKILLS/review/SKILL.md", Rule::Ask),
        ] {
            assert_eq!(
                policy
                    .evaluate(&host("fs.write", json!({"path": path})))
                    .rule,
                expected
            );
        }
    }

    #[test]
    fn unicode_aliases_of_protected_components_are_not_allowed() {
        let mut policy = Policy::default();
        policy.protected_paths.push("RÉPERTOIRE/résumé".into());
        for path in [
            "re\u{301}pertoire/re\u{301}sume\u{301}",
            "re\u{301}pertoire/re\u{301}sume\u{301}/absent",
        ] {
            assert_eq!(
                policy
                    .evaluate(&host("fs.write", json!({"path": path})))
                    .rule,
                Rule::Ask
            );
        }
        policy.protected_paths.push("Straße/RÉSUMÉ".into());
        assert_eq!(
            policy
                .evaluate(&host(
                    "fs.write",
                    json!({"path":"STRASSE/re\u{301}sume\u{301}"})
                ))
                .rule,
            Rule::Ask
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn dotted_and_dotless_case_aliases_do_not_bypass_policy() {
        let mut policy = Policy::default();
        policy.protected_paths.push("Istanbul/secret".into());
        assert_eq!(
            policy
                .evaluate(&host("fs.write", json!({"path":"ıSTANBUL/secret"})))
                .rule,
            Rule::Ask
        );
        policy.protected_paths.push("İzmir/secret".into());
        assert_eq!(
            policy
                .evaluate(&host("fs.write", json!({"path":"izmir/secret"})))
                .rule,
            Rule::Ask
        );
    }
}
