//! Permission manager: every tool request from the engine and every HostCall
//! from the kernel is evaluated against the policy; `Ask` becomes a card that
//! only a human (through an `Approver`) can resolve. A human may let an
//! answer cover the same request for the rest of the turn or of the task
//! ([`Scope`]); a card about a protected path is never covered that way.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Deny { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    /// Tool requested by the engine (Claude Code `canUseTool`, Codex approval…).
    Tool,
    /// `escape.*` call made from kernel code.
    HostCall,
    /// The user's trust in what a project declares (skills, MCP servers), asked by the
    /// harness before an engine starts; never a request of the engine or the kernel.
    Trust,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub kind: RequestKind,
    pub name: String,
    pub input: Value,
}

impl PermissionRequest {
    pub fn key(&self) -> String {
        match self.kind {
            RequestKind::Tool => format!("tool:{}", self.name),
            RequestKind::HostCall => format!("host:{}", self.name),
            RequestKind::Trust => format!("trust:{}", self.name),
        }
    }
}

/// Approval card shown to the human. Input is already redacted.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub id: String,
    pub task_id: String,
    pub turn: u32,
    pub kind: RequestKind,
    pub name: String,
    pub summary: String,
    pub input: Value,
    /// Whether an answer may cover the same request beyond this card.
    pub groupable: bool,
    /// For a request that leaves the machine from a tainted task: why this card
    /// is asked on its own (`contexte contaminé par `.env``, [`crate::taint`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taint: Option<String>,
    /// On a card of `secret.call` whose identity has no value yet: the card also asks
    /// the human for it ([`SecretRequest`]). Absent on every other card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_request: Option<SecretRequest>,
}

/// A service call under an identity whose value the machine's vault does not hold. The
/// human may give it on the card: their window keeps it in the vault
/// (`harness_secret_value_set`), then allows. The value never passes through the card,
/// its answer or the journal; allowed without one, the call is refused to the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequest {
    pub identity: String,
    /// The hosts the identity may reach, as declared: what the value will be sent to.
    pub hosts: Vec<String>,
}

/// How far an answer reaches: this card only, or the same request (same
/// key) for the rest of the turn, or of the task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Once,
    Turn,
    Task,
}

impl Scope {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "once" => Some(Self::Once),
            "turn" => Some(Self::Turn),
            "task" => Some(Self::Task),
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
    /// Seatbelt, AppContainer or Landlock: in Plan, Ask and Auto the kernel has no
    /// network and does not read the home directory; Full access takes it out.
    Sandbox,
    /// `host` (`escape-server` without Landlock): every kernel runs with the rights of
    /// the account, whatever the mode.
    Host,
}

impl Confinement {
    /// This process's, from its sandbox backend. `None` in a container made for the run
    /// (bench), whose instructions say all of the kernel.
    pub fn current() -> Option<Self> {
        match escape_sandbox::backend() {
            Some(escape_sandbox::CONTAINER) => None,
            Some(escape_sandbox::HOST) => Some(Self::Host),
            _ => Some(Self::Sandbox),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// The agent reads and plans: a read-only kernel, no card to run code, and
    /// its engine told to plan by its own rules. Nothing of the task can change.
    Plan,
    /// The policy as it stands, in a sandboxed kernel.
    #[default]
    Ask,
    /// Code runs without a card, still in a sandboxed kernel. Protected paths
    /// and anything acting outside the kernel keep their card.
    Auto,
    /// No card, and a kernel outside the sandbox, with the user's rights.
    Full,
}

impl PermissionMode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "plan" => Some(Self::Plan),
            "ask" => Some(Self::Ask),
            "auto" => Some(Self::Auto),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn sandboxed(self) -> bool {
        self != Self::Full
    }

    /// The kernel cannot write the worktree.
    pub fn read_only(self) -> bool {
        self == Self::Plan
    }

    /// What the engine is told of the mode: who approves what. What holds the kernel is
    /// [`Self::kernel_note`], said apart because the backend decides it as much as the mode.
    pub fn engine_note(self) -> &'static str {
        match self {
            Self::Plan => "Permission mode: Plan. `run_code` runs without asking, and writing a file with `escape.write_file` is refused. Investigate, then answer with a plan of what you would do. A human reads it and switches to another mode to have it carried out.",
            Self::Ask => "Permission mode: Ask. `run_code` needs a human's approval.",
            Self::Auto => "Permission mode: Auto. `run_code` runs without asking.",
            Self::Full => "Permission mode: Full access. Nobody approves your commands: stay within what the request calls for.",
        }
    }

    /// What the engine is told of its kernel (DEV-ESC-101), from what really holds it: the
    /// mode and the machine's [`Confinement`]. It promises nothing the kernel does not have.
    pub fn kernel_note(self, confinement: Confinement) -> &'static str {
        match (self, confinement) {
            (Self::Plan, Confinement::Sandbox) => "The kernel is isolated and read-only: the network is off, the home directory is unreadable and no file of the working directory can change.",
            (Self::Ask | Self::Auto, Confinement::Sandbox) => "The kernel is isolated: the network is off and the home directory is unreadable.",
            (Self::Full, Confinement::Sandbox) => "The kernel runs outside the sandbox with the user's rights: the network is on, files outside the working directory are reachable, and the commands of the user's PATH work.",
            (Self::Plan, Confinement::Host) => "The kernel is not isolated on this machine and nothing holds it read-only: it runs with the rights of the user's account, the network is on and files outside the working directory are reachable. Change no file.",
            (Self::Ask | Self::Auto | Self::Full, Confinement::Host) => "The kernel is not isolated on this machine: it runs with the rights of the user's account, the network is on and files outside the working directory are reachable.",
        }
    }

    /// What the engine is told when the mode changes between two turns: the mode, then its
    /// kernel, which replaces what it read of the kernel before. `None`: a container made
    /// for the run, whose instructions say all of the kernel.
    pub fn change_note(self, confinement: Option<Confinement>) -> String {
        match confinement {
            Some(confinement) => format!(
                "{} {} This replaces what you were told of the kernel before.",
                self.engine_note(),
                self.kernel_note(confinement)
            ),
            None => self.engine_note().to_owned(),
        }
    }

    /// What the mode makes of the policy's answer: it lifts a card, never a
    /// refusal. Plan alone adds one, as it writes nothing.
    pub fn apply(self, request: &PermissionRequest, evaluation: Evaluation) -> Evaluation {
        if self == Self::Plan && request.key() == "host:fs.write" {
            return Evaluation::deny("plan mode is read-only: nothing is written".into());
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
        let confined = matches!(request.key().as_str(), "tool:run_code" | "tool:delegate");
        // A worker runs in this same mode, with its own cards: Auto starts it as it runs code.
        // A plan's card covers its tasks: they start without one, as their dependencies end.
        let lifted = evaluation.rule == Rule::Ask
            && match self {
                Self::Ask => false,
                Self::Plan => confined,
                Self::Auto => confined || worker,
                Self::Full => true,
            };
        if lifted {
            Evaluation::rule(Rule::Allow)
        } else {
            evaluation
        }
    }
}

/// A human answer to a card. The scope only counts for an `Allow` on a
/// groupable card; anything else reaches this card only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub decision: Decision,
    pub scope: Scope,
}

impl From<Decision> for Answer {
    fn from(decision: Decision) -> Self {
        Self {
            decision,
            scope: Scope::Once,
        }
    }
}

/// Resolves cards. Implementations must fail closed (deny) on timeout or error.
pub trait Approver: Send + Sync {
    fn decide(&self, card: &Card) -> Answer;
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
    pub rule: Rule,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// Keys `tool:<name>` or `host:<method>`.
    pub rules: BTreeMap<String, Rule>,
    pub default: Rule,
    /// Worktree prefixes the kernel may never write through the harness.
    pub denied_paths: Vec<String>,
    /// Worktree prefixes that always require a card, even if fs.write is allowed.
    /// The sandboxed kernel reads them but cannot write them itself (see
    /// [`Policy::write_protected`]): only `escape.write_file`, after its card, can.
    pub protected_paths: Vec<String>,
}

/// Host methods that change nothing: allowed without a card. `image.show` only
/// adds an image to the result of the cell, which goes to the model like its text.
pub const READ_ONLY_HOST_METHODS: &[&str] = &[
    "env.info",
    "search.grep",
    "mcp.tools",
    "skill.load",
    "image.show",
];
/// Allowlist: any other method is refused before reaching the policy.
/// `mcp.call` acts on a server outside the kernel: it goes through the policy (a card by default).
/// `secret.call` (the secret broker) sends a credential out: a card of its own, always.
pub const HOST_METHODS: &[&str] = &[
    "env.info",
    "fs.write",
    "search.grep",
    "mcp.tools",
    "mcp.call",
    "skill.load",
    "image.show",
    "secret.call",
];

/// Requests asked card by card in every mode, whatever a rule or grant says, unless
/// a rule refuses them: what goes out with a credential the model never saw.
pub const ALWAYS_ASKED: &[&str] = &["host:secret.call"];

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
                    groupable: false,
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
        // They read what workers did and change nothing: no card, unless a rule refuses them.
        let reads = request.kind == RequestKind::Tool
            && [crate::engine::WAIT_TOOL, crate::engine::RESULT_TOOL]
                .contains(&request.name.as_str());
        Evaluation::rule(self.rules.get(&request.key()).copied().unwrap_or(if reads {
            Rule::Allow
        } else {
            self.default
        }))
    }

    /// The protected path `path` (`a/b` style, relative to the task's folder) lies
    /// under, as [`Policy::evaluate`] matches a write.
    pub fn protected_prefix(&self, path: &str) -> Option<&str> {
        self.protected_paths
            .iter()
            .find(|prefix| starts_with_any(path, std::slice::from_ref(prefix)))
            .map(String::as_str)
    }

    /// The protected paths inside `worktree`, for the profile of its sandboxed
    /// kernel: without it, `open()` or a subprocess would write them with no card.
    /// A path that is not `a/b` style matches no request in [`Policy::evaluate`]
    /// either: it protects nothing, and is left out rather than joined to `worktree`.
    pub fn write_protected(&self, worktree: &Path) -> Vec<PathBuf> {
        self.protected_paths
            .iter()
            .filter(|path| validate_relative_path(path).is_ok())
            .map(|path| worktree.join(path))
            .collect()
    }
}

fn starts_with_any(path: &str, prefixes: &[String]) -> bool {
    // The file system of Windows ignores case: `.GIT` is `.git`.
    let fold = |text: &str| {
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text.to_owned()
        }
    };
    let path = fold(path);
    let path = Path::new(&path);
    prefixes.iter().any(|prefix| path.starts_with(fold(prefix)))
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
            .all(|name| escape_platform::beneath::valid_name(name) && !short(name));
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
        let mcp = host("mcp.call", json!({}));
        let git = host("fs.write", json!({ "path": ".git/config" }));
        let rule = |mode: PermissionMode, request: &PermissionRequest| {
            mode.apply(request, policy.evaluate(request)).rule
        };

        assert_eq!(rule(PermissionMode::Ask, &run_code), Rule::Ask);
        assert_eq!(rule(PermissionMode::Ask, &lockfile), Rule::Ask);

        assert_eq!(rule(PermissionMode::Auto, &run_code), Rule::Allow);
        assert_eq!(rule(PermissionMode::Auto, &lockfile), Rule::Ask);
        assert_eq!(rule(PermissionMode::Auto, &mcp), Rule::Ask);

        assert_eq!(rule(PermissionMode::Full, &run_code), Rule::Allow);
        assert_eq!(rule(PermissionMode::Full, &lockfile), Rule::Allow);
        assert_eq!(rule(PermissionMode::Full, &mcp), Rule::Allow);

        for mode in [
            PermissionMode::Plan,
            PermissionMode::Ask,
            PermissionMode::Auto,
            PermissionMode::Full,
        ] {
            assert_eq!(rule(mode, &git), Rule::Deny);
        }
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
        assert_eq!(
            rule(PermissionMode::Plan, &host("mcp.call", json!({}))),
            Rule::Ask
        );
        assert_eq!(rule(PermissionMode::Ask, &tool("delegate")), Rule::Ask);
        assert_eq!(rule(PermissionMode::Auto, &tool("delegate")), Rule::Allow);
        assert_eq!(rule(PermissionMode::Auto, &tool("Bash")), Rule::Ask);
        // A worker writes: refused in Plan, a card in Ask, none in Auto; reading them never asks.
        assert_eq!(rule(PermissionMode::Plan, &tool("spawn_task")), Rule::Deny);
        assert_eq!(rule(PermissionMode::Ask, &tool("spawn_task")), Rule::Ask);
        assert_eq!(rule(PermissionMode::Auto, &tool("spawn_task")), Rule::Allow);
        assert_eq!(rule(PermissionMode::Plan, &tool("plan_tasks")), Rule::Deny);
        assert_eq!(rule(PermissionMode::Ask, &tool("plan_tasks")), Rule::Ask);
        assert_eq!(rule(PermissionMode::Auto, &tool("plan_tasks")), Rule::Allow);
        for mode in [PermissionMode::Plan, PermissionMode::Ask] {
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
            policy.write_protected(worktree),
            [".env", ".github", "Cargo.lock", "bun.lock"].map(|p| worktree.join(p))
        );
        assert!(!policy
            .write_protected(worktree)
            .iter()
            .any(|p| p.ends_with(".git")));
    }

    #[test]
    fn only_full_access_leaves_the_sandbox() {
        assert!(PermissionMode::default().sandboxed());
        assert!(PermissionMode::Auto.sandboxed());
        assert!(!PermissionMode::Full.sandboxed());
        assert_eq!(PermissionMode::parse("full"), Some(PermissionMode::Full));
        assert_eq!(PermissionMode::parse("root"), None);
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
        for escape in ["../x", "/etc/passwd", "a/../../b", "./a", "", "a/"] {
            assert_eq!(
                policy
                    .evaluate(&host("fs.write", json!({"path": escape})))
                    .rule,
                Rule::Deny,
                "{escape}"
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
}
