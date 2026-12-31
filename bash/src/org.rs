//! What the organization of this machine imposes on this harness (`shared/org_policy.rs`), and the
//! audit log it may ask for (`shared/audit.rs`).
//!
//! Two processes hold the rules. The daemon checks a message before it keeps anything of it, so
//! that a refusal leaves its key free. The process of the turn checks what it was really started
//! with, `orcharness-bash run` by hand included, and then every way out of the sandbox: nothing a
//! flag, a card or Claude Code's own judgement says widens a rule. It refuses to run under other
//! rules than its daemon's.
//!
//! An authorization is in the log before its effect, or the effect does not happen.
use crate::agent::{BackendKind, Config};
use crate::audit::{Audit, DIR, Entry};
use crate::org_policy::{Connection, Guard, Refusal, Rules, Source, Start};
use crate::proxy::{self, Decision};
use crate::sandbox::Backend;
use orcharness_rpc::policy::{
    AUDIT_PAGE, AUDIT_PROTOCOL, AuditActor, AuditNote, AuditPage, AuditQuery, POLICY_PROTOCOL,
    PolicyMode, PolicyNetwork,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Where the tests of the built program say the rules are. It exists in no other build.
#[cfg(feature = "policy-fixture")]
const FIXTURE: &str = "ORCHARNESS_POLICY_FIXTURE";
/// What the daemon says of its rules to a turn's process when it has none.
const NONE: &str = "none";

/// The administrator's file, and nothing a variable, a flag or an option can move.
fn machine_rules() -> Option<Source> {
    #[cfg(feature = "policy-fixture")]
    if let Some(path) = std::env::var_os(FIXTURE) {
        let path = PathBuf::from(path);
        let top = path.parent().unwrap_or(&path).to_path_buf();
        // SAFETY: a call without argument that cannot fail.
        return Some(Source::at(path, top, unsafe { libc::geteuid() }));
    }
    Source::system()
}

/// Whose turn a process runs, as its daemon says it.
#[derive(Clone, Debug, PartialEq)]
pub struct Whose {
    pub task: String,
    pub turn: u64,
    pub actor: AuditActor,
}

impl Whose {
    /// `<turn>:<actor>:<task>`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, ':');
        Some(Self {
            turn: parts.next()?.parse().ok()?,
            actor: serde_json::from_value(json!(parts.next()?)).ok()?,
            task: parts.next().filter(|task| !task.is_empty())?.to_owned(),
        })
    }

    fn said(&self) -> String {
        format!("{}:{}:{}", self.turn, self.actor.name(), self.task)
    }
}

pub struct Org {
    guard: Guard,
    audit: Option<Audit>,
    /// The digest of the daemon's rules, or [`NONE`]; absent for a run by hand.
    known: Option<String>,
    whose: Option<Whose>,
    /// Who asked for the running turn of each session, in the daemon of an audited machine.
    actors: Mutex<HashMap<String, AuditActor>>,
}

impl Default for Org {
    /// No rule at all.
    fn default() -> Self {
        Self::open(None, None, None, None)
    }
}

impl Org {
    fn open(
        source: Option<Source>,
        audit: Option<PathBuf>,
        known: Option<String>,
        whose: Option<Whose>,
    ) -> Self {
        let guard = Guard::open(source);
        let days = guard.rules().and_then(|rules| rules.audit);
        let audit = days.zip(audit).map(|(days, folder)| {
            let policy = guard.digest().unwrap_or_default();
            Audit::new(folder, policy, days)
        });
        Self {
            guard,
            audit,
            known,
            whose,
            actors: Mutex::default(),
        }
    }

    /// The rules of the daemon that keeps `data`.
    pub fn of_daemon(data: &Path) -> Self {
        let org = Self::open(machine_rules(), Some(data.join(DIR)), None, None);
        if let Some(audit) = &org.audit {
            let rules = Entry::new("rules").by(AuditActor::Schedule);
            // A failure is kept: it refuses the first turn, not the reading.
            let _ = audit.write(rules.word("state", "applied"));
            for (session, turn) in audit.unfinished().unwrap_or_default() {
                // One daemon at a time keeps this folder: none of its turns runs yet.
                let entry = Entry::new("recovery").by(AuditActor::Schedule);
                let entry = entry.session(&session).turn(turn);
                let _ = audit.write(entry.word("reason", "turn_interrupted"));
            }
        }
        org
    }

    /// Those of one `run`: `audit`, `known` and `whose` are what its command line says.
    pub fn of_run(audit: Option<PathBuf>, known: Option<String>, whose: Option<Whose>) -> Self {
        Self::open(machine_rules(), audit, known, whose)
    }

    #[cfg(test)]
    pub fn under(text: &str) -> Self {
        Self {
            guard: Guard::holding(text),
            audit: None,
            known: None,
            whose: None,
            actors: Mutex::default(),
        }
    }

    /// What the process of a turn is told of them. Without rules, a daemon says so: a file added
    /// meanwhile is one it does not apply yet.
    pub fn arguments(&self, data: &Path, whose: Whose) -> Vec<String> {
        let mut said = vec!["--policy".into(), self.digest().unwrap_or(NONE).into()];
        if self.audited() {
            let mut actors = self.actors.lock().unwrap();
            actors.insert(whose.task.clone(), whose.actor);
            said.push("--audit".into());
            said.push(data.join(DIR).display().to_string());
            said.push("--audited".into());
            said.push(whose.said());
        }
        said
    }

    /// Who asked for the last turn of the session `task`.
    pub fn actor(&self, task: &str) -> AuditActor {
        let actors = self.actors.lock().unwrap();
        actors.get(task).copied().unwrap_or_default()
    }

    pub fn rules(&self) -> Option<&Rules> {
        self.guard.rules()
    }

    pub fn digest(&self) -> Option<&str> {
        self.guard.digest()
    }

    pub fn ready(&self) -> Result<(), Refusal> {
        self.guard.ready()
    }

    /// Whether the rules ask for a log.
    fn audited(&self) -> bool {
        self.rules().is_some_and(|rules| rules.audit.is_some())
    }

    /// Whether the session of a turn, its start and its end are the daemon's to tell.
    fn told_by_daemon(&self) -> bool {
        self.whose.is_some()
    }

    /// The fields of `harness_status`.
    pub fn announce(&self, status: &mut Value) {
        status["policyProtocol"] = json!(POLICY_PROTOCOL);
        status["policyState"] = json!(self.guard.state());
        if let Some(digest) = self.digest() {
            status["policyDigest"] = json!(digest);
        }
        status["auditProtocol"] = json!(AUDIT_PROTOCOL);
    }

    /// `harness_policy`.
    pub fn view(&self) -> Value {
        let mut view = self.guard.view();
        view.audit = self.audit.as_ref().map(Audit::status);
        json!(view)
    }

    /// `harness_audit`.
    pub fn page(&self, query: &Value) -> Result<Value, String> {
        let query: AuditQuery =
            serde_json::from_value(query.clone()).map_err(|error| error.to_string())?;
        let limit = query.limit.unwrap_or(AUDIT_PAGE);
        if !(1..=AUDIT_PAGE).contains(&limit) {
            return Err(format!("`limit` is an integer between 1 and {AUDIT_PAGE}"));
        }
        let page = match &self.audit {
            Some(audit) => {
                let page = audit.page(query.before_seq, limit);
                let page = page.map_err(|error| error.to_string())?;
                AuditPage {
                    lines: page.lines,
                    has_more: page.more,
                }
            }
            None => AuditPage::default(),
        };
        Ok(json!(page))
    }

    /// `harness_audit_note`: an action the client is about to do by itself. Rules that cannot be
    /// used may well ask for the log: nothing is noted, and the client is told.
    pub fn note(&self, note: &Value) -> Result<Value, String> {
        let note: AuditNote =
            serde_json::from_value(note.clone()).map_err(|error| error.to_string())?;
        self.ready()?;
        self.write(Entry::noted(&note))?;
        Ok(Value::Null)
    }

    /// Whether a turn may start on `engine` in `mode`, in this machine's own sandbox. The file is
    /// read again.
    pub fn check(&self, engine: &str, mode: &str) -> Result<(), Refusal> {
        self.ready()?;
        let Some(rules) = self.rules() else {
            return Ok(());
        };
        rules.check(&Start {
            engine,
            connection: login(engine),
            mode: PolicyMode::parse(mode).unwrap_or(PolicyMode::Full),
            unconfined: None,
        })
    }

    /// Whether `engine` may be asked anything on `connection`. The file is not read again.
    pub fn check_engine(&self, engine: &str, connection: Connection) -> Result<(), Refusal> {
        let rules = self.rules();
        rules.map_or(Ok(()), |rules| rules.check_engine(engine, connection))
    }

    /// Whether anything but the public registries may be reached.
    pub fn web(&self) -> bool {
        self.network() == PolicyNetwork::Cards
    }

    fn network(&self) -> PolicyNetwork {
        let rules = self.rules();
        rules.map_or(PolicyNetwork::Cards, |rules| rules.network)
    }

    /// Whether npm's registry may be opened in advance (`--npm-registry`).
    pub fn npm(&self) -> bool {
        self.network() != PolicyNetwork::None
    }

    /// Whether Docker, which leaves the sandbox, may be offered.
    pub fn host_commands(&self) -> bool {
        self.rules().is_none_or(|rules| rules.host_commands)
    }

    /// Whether the proxy may even ask for `host`.
    pub fn check_host(&self, host: &str, registry: bool) -> Result<(), Refusal> {
        let rules = self.rules();
        rules.map_or(Ok(()), |rules| rules.check_host(host, registry))
    }

    /// The first line of a run: what it was started with, whoever wrote its command line.
    pub fn check_run(&self, cfg: &Config) -> Result<(), Refusal> {
        self.ready()?;
        if let Some(known) = &self.known
            && known != self.digest().unwrap_or(NONE)
        {
            return Err(Refusal::changed());
        }
        let Some(rules) = self.rules() else {
            return Ok(());
        };
        let mode = match (cfg.read_only, &cfg.approval_socket) {
            (true, _) => PolicyMode::Plan,
            (_, Some(_)) => PolicyMode::Auto,
            // No card and the right to write: what the daemon starts for full access.
            _ => PolicyMode::Full,
        };
        let checked = rules
            .check(&Start {
                engine: engine_of(cfg),
                connection: cfg.connection,
                mode,
                unconfined: match &cfg.sandbox {
                    Backend::None => Some("sandbox=none"),
                    Backend::Docker(_) => Some("sandbox=docker"),
                    _ => None,
                },
            })
            .and_then(|()| {
                let flags = [
                    ("--web-search", cfg.web_search),
                    ("--allow-host", !cfg.policy.allow_hosts.is_empty()),
                    ("--secret", !cfg.policy.secrets.is_empty()),
                ];
                let flag = flags.iter().find(|(_, given)| *given);
                flag.map_or(Ok(()), |(flag, _)| rules.check_web(flag))
            })
            .and_then(|()| match cfg.policy.npm_registry {
                true => rules.check_host(proxy::NPM_REGISTRY, true),
                false => Ok(()),
            });
        if self.audited() && self.audit.is_none() {
            return Err(Refusal::audit("this run has no --audit folder"));
        }
        if self.told_by_daemon() {
            return checked;
        }
        let entry = |event| {
            Entry::new(event)
                .word("engine", engine_of(cfg))
                .word("connection", cfg.connection.name())
                .word("mode", mode.name())
        };
        match &checked {
            Err(refusal) => {
                let _ = self.write(entry("turn.refused").word("key", refusal.key));
            }
            Ok(()) => self.write(entry("turn.started").project(&cfg.workdir))?,
        }
        checked
    }

    /// The end of a run by hand; the daemon tells the end of its turns.
    pub fn run_ended(&self, ended: bool) {
        if !self.told_by_daemon() {
            let outcome = if ended { "finished" } else { "failed" };
            let _ = self.write(Entry::new("turn.finished").word("outcome", outcome));
        }
    }

    /// Writes `entry` when the rules ask for a log, for the turn this process runs if it runs one.
    pub fn write(&self, entry: Entry) -> Result<(), Refusal> {
        let Some(audit) = &self.audit else {
            return Ok(());
        };
        audit.write(match &self.whose {
            Some(whose) => (entry.by(whose.actor))
                .session(&whose.task)
                .turn(whose.turn),
            None => entry,
        })
    }

    /// What the proxy decided of one request (its row in the journal), before it leaves. An
    /// `Err` closes it. `judged`: Claude Code's auto mode lets this run's commands out by itself.
    pub fn proxied(&self, row: &Value, judged: bool) -> Result<(), Refusal> {
        if self.audit.is_none() {
            return Ok(());
        }
        let host = row["host"].as_str().unwrap_or("none");
        // They reach the daemon, not the network: it decides, and tells what it decided.
        if [crate::mcp::HOST, crate::folders::HOST, crate::memory::HOST].contains(&host) {
            return Ok(());
        }
        let allowed = row["decision"] == "allowed";
        let entry = Entry::new("exit");
        let entry = match host == crate::docker::HOST {
            true => entry
                .word("kind", "command.docker")
                .word("program", "docker"),
            false => entry.word("kind", "net.connect").host(host),
        };
        let entry = entry.word("decision", if allowed { "allow" } else { "deny" });
        let by = match by(row["reason"].as_str().unwrap_or_default()) {
            // Its reason is the command itself, which only a card or that judgement lets out.
            _ if allowed && host == crate::docker::HOST && judged => "engine",
            _ if allowed && host == crate::docker::HOST => "human",
            by => by,
        };
        match self.write(entry.word("by", by)) {
            Err(refusal) if allowed => Err(refusal),
            _ => Ok(()),
        }
    }

    /// The answer to a card, before it reaches the command that waits. `who`: nobody when its
    /// time ended.
    pub fn answered(
        &self,
        card: &Value,
        decision: Decision,
        who: Option<AuditActor>,
    ) -> Result<(), Refusal> {
        let input = &card["input"];
        let text = |field: &str| input[field].as_str().unwrap_or("none");
        let entry = Entry::new("card.decided")
            .by(who.unwrap_or(AuditActor::Schedule))
            .session(card["taskId"].as_str().unwrap_or("none"))
            .turn(card["turn"].as_u64().unwrap_or_default());
        let entry = match card["name"].as_str().unwrap_or("none") {
            "bash.https" => entry.word("kind", "net.connect").host(text("host")),
            "bash.docker" => entry
                .word("kind", "command.docker")
                .word("program", "docker"),
            "bash.mcp" => entry
                .word("kind", "mcp.call")
                .word("server", text("server"))
                .word("tool", text("tool")),
            name if name == crate::daemon::MCP_START => entry
                .word("kind", "mcp.start")
                .word("server", text("server")),
            name => entry.word("kind", name.strip_prefix("bash.").unwrap_or(name)),
        };
        let allowed = matches!(decision, Decision::Allow | Decision::AllowTurn);
        let entry = entry
            .word("decision", if allowed { "allow" } else { "deny" })
            .word("by", if who.is_some() { "human" } else { "nobody" });
        match self.write(entry) {
            Err(refusal) if allowed => Err(refusal),
            _ => Ok(()),
        }
    }

    /// An entry about the turn `turn` of the session `task`.
    pub fn entry(event: &'static str, task: &str, turn: usize, actor: AuditActor) -> Entry {
        Entry::new(event).by(actor).session(task).turn(turn as u64)
    }
}

/// Who let a request through, or closed it, by the reason the proxy wrote beside it.
fn by(reason: &str) -> &'static str {
    let starts = |head: &str| reason.starts_with(head);
    if starts("policy:") {
        "organization"
    } else if starts("public npm registry") || starts("public package registry") {
        "registry"
    } else if starts("allow-host") {
        "option"
    } else if starts("user approved") || starts("refused by the user") || starts("refused for") {
        "human"
    } else if reason == proxy::UNANSWERED {
        "nobody"
    } else if reason.contains("auto mode") {
        "engine"
    } else {
        "sandbox"
    }
}

/// How the engine `id` is paid when this harness starts it on a login: its own account for those
/// it knows, nothing it can tell for an agent the user declares.
pub fn login(id: &str) -> Connection {
    match id {
        "claude" | "codex" | "grok" | "opencode" => Connection::Account,
        _ => Connection::Other,
    }
}

/// [`login`], of a run: an ACP agent bears the name its user gave it, one of ours included, and
/// the direct API is what its address says.
pub fn connection(backend: BackendKind, base_url: Option<&str>) -> Connection {
    match backend {
        BackendKind::Acp => Connection::Other,
        BackendKind::Api => {
            let url = base_url.unwrap_or_default();
            let host = url.strip_prefix("https://").unwrap_or_default();
            match host.split(['/', ':', '?']).next().unwrap_or_default() {
                "api.anthropic.com" => Connection::Api,
                "openrouter.ai" => Connection::Openrouter,
                _ => Connection::Other,
            }
        }
        _ => Connection::Account,
    }
}

/// The engine of a run, as the rules name it.
pub fn engine_of(cfg: &Config) -> &str {
    match (cfg.backend, &cfg.agent) {
        (BackendKind::Claude | BackendKind::Api, _) => "claude",
        (BackendKind::Codex, _) => "codex",
        (BackendKind::Grok, _) => "grok",
        (BackendKind::OpenCode, _) => "opencode",
        (BackendKind::Acp, Some(found)) => &found.agent.id,
        (BackendKind::Acp, None) => "none",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whose_turn_it_is_survives_the_command_line() {
        let whose = Whose {
            task: "desk:1".into(),
            turn: 7,
            actor: AuditActor::Device,
        };
        assert_eq!(Whose::parse(&whose.said()), Some(whose));
        for wrong in ["", "7", "7:device", "7:device:", "x:user:t", "7:me:t"] {
            assert_eq!(Whose::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn the_direct_api_is_what_its_address_says() {
        for (url, expected) in [
            ("https://api.anthropic.com", Connection::Api),
            ("https://api.anthropic.com/v1", Connection::Api),
            ("https://openrouter.ai/api/v1", Connection::Openrouter),
            ("http://api.anthropic.com", Connection::Other),
            ("https://api.anthropic.com.example", Connection::Other),
            ("https://user@api.anthropic.com", Connection::Other),
        ] {
            assert_eq!(connection(BackendKind::Api, Some(url)), expected, "{url}");
        }
    }

    #[test]
    fn every_reason_of_the_proxy_has_its_author() {
        for (reason, expected) in [
            ("policy:network: Example does not allow x.", "organization"),
            ("public package registry tunnel", "registry"),
            ("user approved HTTPS tunnel", "human"),
            ("refused for this turn: no", "human"),
            (proxy::REFUSED, "human"),
            (proxy::UNANSWERED, "nobody"),
            (
                "HTTPS tunnel of a command Claude Code's auto mode let through",
                "engine",
            ),
            ("host not allowed", "sandbox"),
        ] {
            assert_eq!(by(reason), expected, "{reason}");
        }
    }
}
