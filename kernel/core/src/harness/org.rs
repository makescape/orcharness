//! What the organization of this machine imposes on every task ([`crate::org_policy`]), and the
//! audit log it may ask for ([`crate::audit`]).
//!
//! - A turn is checked on what it would really run with, just before anything of it is written
//!   ([`Harness::org_turn`]), whoever started it: a client, the command line, a goal, a wake. The
//!   host asks the same question before it takes a message's key ([`Harness::admit_org_start`]),
//!   so that a refusal leaves that key free.
//! - A model asked for anything else (a sub-agent, a review, a compaction, a side question, a text
//!   to rewrite, a search on a borrowed login) is checked on its own engine.
//! - Inside a turn, the rules are those the harness opened with: a file that changes meanwhile
//!   closes the next turn, never this one.
//! - An authorization is in the audit log before its effect, or the effect does not happen. What
//!   already happened (an end, a refusal) is told as well as it can be.
use super::{Harness, HarnessConfig, HarnessError};
use crate::engine::Engine;
use crate::flags::{Flag, Flags};
use crate::org_policy::{Connection, Guard, Refusal, Source, Start};
use crate::permissions::{Decision, PermissionMode, PermissionRequest};
use orcharness_kernel_sandbox as sandbox;
use orcharness_rpc::policy::{
    AuditActor, AuditNote, AuditPage, AuditQuery, PolicyMode, PolicyNetwork, PolicyView,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

#[cfg(unix)]
use crate::audit::{Audit, Entry, DIR};

/// Where the tests of the built programs say the rules are. It exists in no other build.
#[cfg(feature = "policy-fixture")]
pub const FIXTURE: &str = "ORCHARNESS_POLICY_FIXTURE";

/// Where this machine's rules are read: the administrator's file, and nothing a variable, a flag
/// or an option can move. A build for the tests of the built programs reads [`FIXTURE`].
pub fn machine_rules() -> Option<Source> {
    #[cfg(all(feature = "policy-fixture", unix))]
    if let Some(path) = std::env::var_os(FIXTURE) {
        let path = std::path::PathBuf::from(path);
        let top = path.parent().unwrap_or(&path).to_path_buf();
        // SAFETY: a call without argument that cannot fail.
        return Some(Source::at(path, top, unsafe { libc::geteuid() }));
    }
    Source::system()
}

/// The rules of the harness, and the log of what it does under them.
pub(super) struct Org {
    guard: Guard,
    #[cfg(unix)]
    audit: Option<Audit>,
    /// Who asked for the next turn of a task, as its client said, then who runs the current one.
    actors: Mutex<HashMap<String, (Option<AuditActor>, AuditActor)>>,
    /// Who answers a card, by its id, until the answer is told.
    answers: Mutex<HashMap<String, AuditActor>>,
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Org {
    pub(super) fn open(config: &HarnessConfig) -> Self {
        let guard = Guard::open(config.org_policy.clone());
        #[cfg(unix)]
        let audit = guard.rules().and_then(|rules| rules.audit).map(|days| {
            let policy = guard.digest().unwrap_or_default();
            Audit::new(config.data_dir.join(DIR), policy, days)
        });
        Self {
            guard,
            #[cfg(unix)]
            audit,
            actors: Mutex::default(),
            answers: Mutex::default(),
        }
    }

    fn actor(&self, task_id: &str) -> AuditActor {
        held(&self.actors)
            .get(task_id)
            .map_or(AuditActor::User, |(_, current)| *current)
    }

    /// Who is behind what a session goes through before its next turn: whoever asked for that
    /// turn, else who ran the last one.
    fn requester(&self, task_id: &str) -> AuditActor {
        held(&self.actors)
            .get(task_id)
            .map_or(AuditActor::User, |(asked, current)| {
                asked.unwrap_or(*current)
            })
    }
}

fn policy_mode(mode: PermissionMode) -> PolicyMode {
    match mode {
        PermissionMode::Plan => PolicyMode::Plan,
        PermissionMode::Auto => PolicyMode::Auto,
        PermissionMode::Full => PolicyMode::Full,
    }
}

/// What is missing of the sandbox that Plan and Auto promise: this process's own, or the profile
/// of the engines. An engine starts under it or not at all, so what is said here is what runs.
fn unconfined(flags: &Flags) -> Option<&'static str> {
    match sandbox::backend() {
        None => Some("sandbox=none"),
        Some(sandbox::HOST) => Some("sandbox=host"),
        Some(sandbox::CONTAINER) => Some("sandbox=container"),
        Some(_) if !flags.on(Flag::EngineSandbox) => Some("engine.sandbox=off"),
        Some(_) => None,
    }
}

impl From<Refusal> for HarnessError {
    fn from(refusal: Refusal) -> Self {
        Self::Policy(refusal)
    }
}

impl Harness {
    /// The rules this harness opened with, held against the file.
    pub fn org_policy(&self) -> &Guard {
        &self.org.guard
    }

    /// `harness_policy`.
    pub fn org_view(&self) -> PolicyView {
        #[allow(unused_mut)]
        let mut view = self.org.guard.view();
        #[cfg(unix)]
        {
            view.audit = self.org.audit.as_ref().map(Audit::status);
        }
        view
    }

    /// Whether the rules ask for an audit log: it then outlives a reset of the data.
    pub fn audit_imposed(&self) -> bool {
        let rules = self.org.guard.rules();
        rules.is_some_and(|rules| rules.audit.is_some())
    }

    /// `harness_audit`: a page of the log, empty where there is none.
    pub fn audit_page(&self, query: &AuditQuery) -> Result<AuditPage, HarnessError> {
        let most = orcharness_rpc::policy::AUDIT_PAGE;
        let limit = query.limit.unwrap_or(most);
        if !(1..=most).contains(&limit) {
            let error = format!("`limit` is an integer between 1 and {most}");
            return Err(HarnessError::Io(std::io::Error::other(error)));
        }
        #[cfg(unix)]
        if let Some(audit) = &self.org.audit {
            let page = audit.page(query.before_seq, limit)?;
            return Ok(AuditPage {
                lines: page.lines,
                has_more: page.more,
            });
        }
        Ok(AuditPage::default())
    }

    /// `harness_audit_note`: an action the client is about to do by itself. Rules that cannot be
    /// used may well ask for the log: nothing is noted, and the client is told.
    pub fn audit_note(&self, note: &AuditNote) -> Result<(), HarnessError> {
        self.org.guard.ready()?;
        #[cfg(unix)]
        self.audit(Entry::noted(note))?;
        #[cfg(not(unix))]
        let _ = note;
        Ok(())
    }

    /// Whether a turn may start on this engine, its connection and this mode, with the sandbox of
    /// this process. Nothing is written.
    pub fn check_org_start(
        &self,
        engine: &str,
        connection: Connection,
        mode: PermissionMode,
    ) -> Result<(), HarnessError> {
        // Read for the rules alone: without a file, what a turn runs with is asked by nobody.
        self.org.guard.ready()?;
        let Some(rules) = self.org.guard.rules() else {
            return Ok(());
        };
        rules.check(&Start {
            engine,
            connection,
            mode: policy_mode(mode),
            unconfined: unconfined(&self.config.flags),
        })?;
        Ok(())
    }

    /// Who asks for the next turn of `task_id`, as its client says with the request.
    pub fn asked_by(&self, task_id: &str, actor: AuditActor) {
        if self.audit_imposed() {
            let mut actors = held(&self.org.actors);
            actors.entry(task_id.to_owned()).or_default().0 = Some(actor);
        }
    }

    /// [`Self::check_org_start`] for `task_id`, before anything of it exists. A refusal is told to
    /// the audit log, as well as it can be.
    pub fn vet_org_start(
        &self,
        task_id: &str,
        engine: &str,
        connection: Connection,
        mode: PermissionMode,
    ) -> Result<(), HarnessError> {
        self.vet(task_id, (engine, connection, mode), self.asking(task_id))
    }

    /// [`Self::vet_org_start`] for a message of `task_id`, before anything of it is kept: its key,
    /// its text or its turn. The audit log must take it: one that cannot be written refuses here,
    /// with the key still free.
    pub fn admit_org_start(
        &self,
        task_id: &str,
        engine: &str,
        connection: Connection,
        mode: PermissionMode,
    ) -> Result<(), HarnessError> {
        self.vet_org_start(task_id, engine, connection, mode)?;
        #[cfg(unix)]
        self.audit(asked_start(
            "turn.requested",
            task_id,
            (engine, connection, mode),
            self.asking(task_id),
        ))?;
        Ok(())
    }

    /// The same check on the engine itself, at the head of a turn: the last word before the
    /// message goes, whatever led there.
    pub(super) fn org_turn(
        &self,
        task_id: &str,
        engine: &dyn Engine,
        mode: PermissionMode,
    ) -> Result<(), HarnessError> {
        let start = (engine.id(), engine.connection(), mode);
        self.vet(task_id, start, self.org.actor(task_id))
    }

    /// Who asks for the next turn of `task_id`; the user when its client said nothing.
    fn asking(&self, task_id: &str) -> AuditActor {
        let actors = held(&self.org.actors);
        let asked = actors.get(task_id).and_then(|(asked, _)| *asked);
        asked.unwrap_or_default()
    }

    fn vet(
        &self,
        task_id: &str,
        start: (&str, Connection, PermissionMode),
        actor: AuditActor,
    ) -> Result<(), HarnessError> {
        let checked = self.check_org_start(start.0, start.1, start.2);
        #[cfg(unix)]
        if let Err(HarnessError::Policy(refusal)) = &checked {
            let entry = asked_start("turn.refused", task_id, start, actor);
            let _ = self.audit(entry.word("key", refusal.key));
        }
        #[cfg(not(unix))]
        let _ = (task_id, actor);
        checked
    }

    /// Whether `engine` may be asked something inside a turn that runs: a sub-agent, a review, a
    /// search. The file is not read again: the turn goes on with the rules it started under.
    pub(super) fn org_engine(&self, engine: &dyn Engine) -> Result<(), Refusal> {
        self.org_connection(engine.id(), engine.connection())
    }

    pub(super) fn org_connection(
        &self,
        engine: &str,
        connection: Connection,
    ) -> Result<(), Refusal> {
        let rules = self.org.guard.rules();
        rules.map_or(Ok(()), |rules| rules.check_engine(engine, connection))
    }

    /// Before an engine is started for a sub-agent: on its connection when `known`, else on
    /// whether any of its connections is allowed; what it says itself is checked once connected.
    pub(super) fn org_agent(&self, engine: &str, known: Option<Connection>) -> Result<(), Refusal> {
        match (known, self.org.guard.rules()) {
            (Some(connection), Some(rules)) => rules.check_engine(engine, connection),
            (None, Some(rules)) if !rules.may_run(engine) => {
                rules.check_engine(engine, Connection::Account)
            }
            _ => Ok(()),
        }
    }

    /// Before the program of `engine` is started to read its account or its models: refused when
    /// none of its connections is allowed, since no turn could use what it would answer, and while
    /// the rules changed or cannot be used, since no turn starts then.
    pub fn org_may_ask(&self, engine: &str) -> Result<(), Refusal> {
        self.org.guard.ready()?;
        self.org_agent(engine, None)
    }

    /// Outside a turn, on an engine by its name: what [`Self::org_agent`] says, once the rules
    /// are known to be the file's and the sandbox whole.
    pub(super) fn org_apart(&self, engine: &str) -> Result<(), HarnessError> {
        self.org.guard.ready()?;
        self.org_agent(engine, None)?;
        if let Some(rules) = self.org.guard.rules() {
            rules.check_confined(unconfined(&self.config.flags))?;
        }
        Ok(())
    }

    /// Whether the task may be in `mode` at all. A mode is set before its turn starts: accepted,
    /// it would stay when the turn is refused.
    pub(super) fn org_mode(&self, mode: PermissionMode) -> Result<(), HarnessError> {
        if let Some(rules) = self.org.guard.rules() {
            rules.check_mode(policy_mode(mode))?;
        }
        Ok(())
    }

    /// Whether a kernel's connection to `host` may even be asked for.
    pub(super) fn org_host(&self, host: &str, registry: bool) -> Result<(), Refusal> {
        let rules = self.org.guard.rules();
        rules.map_or(Ok(()), |rules| rules.check_host(host, registry))
    }

    /// Whether a call of a kernel, or of a sub-agent's, may even be asked for: what goes to the
    /// web, what runs outside the sandbox, and what names an MCP server. A task has none the rules
    /// leave out: let through here, a call to one would be told as an exit, and reach nothing.
    pub(super) fn org_call(&self, method: &str, params: &Value) -> Result<(), Refusal> {
        let Some(rules) = self.org.guard.rules() else {
            return Ok(());
        };
        if method.starts_with("mcp.") {
            let named = params["server"].as_str().map(super::shown::identifier);
            return named.map_or(Ok(()), |server| rules.server(&server).map(drop));
        }
        if super::is_web_method(method) || method == super::secret_broker::METHOD {
            return rules.check_web(method);
        }
        match crate::permissions::is_host_command(method) {
            true => rules.check_host_command(method),
            false => Ok(()),
        }
    }

    /// Whether the kernels of this harness may have a proxy at all.
    pub(super) fn org_network(&self) -> bool {
        let rules = self.org.guard.rules();
        rules.is_none_or(|rules| rules.network != PolicyNetwork::None)
    }

    /// Why the user's hooks do not run, when they do not.
    pub(super) fn org_hooks(&self) -> Result<(), Refusal> {
        let rules = self.org.guard.rules();
        rules.map_or(Ok(()), |rules| rules.check_host_command("hooks.json"))
    }

    /// Why no hook of an extension runs, allowed by the user or not.
    pub(super) fn org_extension_hooks(&self) -> Result<(), Refusal> {
        let rules = self.org.guard.rules();
        rules.map_or(Ok(()), |rules| {
            rules.check_host_command("the hooks of an extension")
        })
    }

    /// Who answers the card `card_id`, told just before the answer itself.
    pub fn answered_by(&self, card_id: &str, actor: AuditActor) {
        if self.audit_imposed() {
            let mut answers = held(&self.org.answers);
            // Answers to cards already gone leave their names: few, and forgotten together.
            if answers.len() >= 256 {
                answers.clear();
            }
            answers.insert(card_id.to_owned(), actor);
        }
    }

    /// The next turn of `task_id` starts: by its client, or `automatic`ally.
    pub(super) fn turn_actor(&self, task_id: &str, automatic: bool) {
        if !self.audit_imposed() {
            return;
        }
        let mut actors = held(&self.org.actors);
        let (asked, current) = actors.entry(task_id.to_owned()).or_default();
        *current = match automatic {
            true => AuditActor::Schedule,
            false => asked.take().unwrap_or_default(),
        };
    }

    pub(super) fn forget_actor(&self, task_id: &str) {
        held(&self.org.actors).remove(task_id);
    }

    /// `permission.decided`, in the audit log first when it is about a card, an exit or what runs
    /// outside the sandbox: an authorization the log did not take is no authorization.
    pub(super) fn decided(
        &self,
        task_id: &str,
        turn: u32,
        request: &PermissionRequest,
        receipt: Value,
    ) -> Result<(), HarnessError> {
        #[cfg(unix)]
        self.audit_decision(task_id, turn, request, &receipt)?;
        #[cfg(not(unix))]
        let _ = request;
        self.record(task_id, Some(turn), "permission.decided", receipt)
            .map(drop)
    }
}

/// What a check of an exit says to the journal of a decision that never reached a person.
pub(super) fn refused(refusal: &Refusal) -> Decision {
    Decision::Deny {
        reason: refusal.to_string(),
    }
}

/// A call refused by the rules, as `host.result` keeps it.
pub(super) fn refused_call(method: &str, refusal: &Refusal) -> Value {
    json!({ "method": method, "ok": false, "error": refusal.to_string(), "by": "organization" })
}

/// `event` about a start asked for on an engine, a connection and a mode.
#[cfg(unix)]
fn asked_start(
    event: &'static str,
    task_id: &str,
    (engine, connection, mode): (&str, Connection, PermissionMode),
    actor: AuditActor,
) -> Entry {
    let entry = Entry::new(event).by(actor).session(task_id);
    let entry = entry.word("engine", engine);
    let entry = entry.word("connection", connection.name());
    entry.word("mode", policy_mode(mode).name())
}

#[cfg(unix)]
mod audited {
    use super::*;
    use crate::permissions::{RequestKind, DOCKER_COMMAND};
    use std::path::Path;

    impl Harness {
        /// Writes `entry` when the rules ask for a log.
        pub(in crate::harness) fn audit(&self, entry: Entry) -> Result<(), HarnessError> {
            match &self.org.audit {
                Some(audit) => Ok(audit.write(entry)?),
                None => Ok(()),
            }
        }

        /// What the log says once, when the harness opens: the rules in force, and the turns the
        /// last stop cut. A failure is kept: it refuses the first turn, not the reading.
        pub(in crate::harness) fn open_audit(&self) {
            let Some(audit) = &self.org.audit else {
                return;
            };
            let _ = self.audit(
                Entry::new("rules")
                    .by(AuditActor::Schedule)
                    .word("state", "applied"),
            );
            for (session, turn) in audit.unfinished().unwrap_or_default() {
                let scratch = self.config.data_dir.join("scratch").join(&session);
                // Another process may well be running it.
                let running = scratch.is_dir()
                    && !matches!(
                        super::super::turn::running::none_runs(&scratch),
                        Ok(Some(_))
                    );
                if !running {
                    let entry = Entry::new("recovery").by(AuditActor::Schedule);
                    let entry = entry.session(&session).turn(turn);
                    let _ = self.audit(entry.word("reason", "turn_interrupted"));
                }
            }
        }

        /// One request to a model outside the turns' own: its kind and its engine, no more.
        pub(in crate::harness) fn audit_request(
            &self,
            task_id: Option<&str>,
            kind: &'static str,
            engine: &str,
        ) -> Result<(), HarnessError> {
            let mut entry = Entry::new("request")
                .word("kind", kind)
                .word("engine", engine);
            if let Some(task_id) = task_id {
                entry = entry.by(self.org.actor(task_id)).session(task_id);
            }
            self.audit(entry)
        }

        /// The start of turn `turn`, just before the journal says it.
        pub(in crate::harness) fn audit_turn(
            &self,
            task: &crate::harness::Task,
            turn: u32,
            engine: &dyn Engine,
        ) -> Result<(), HarnessError> {
            let entry = Entry::new("turn.started")
                .by(self.org.actor(&task.id))
                .session(&task.id)
                .turn(u64::from(turn))
                .project(&task.worktree.repo)
                .word("engine", engine.id())
                .word("connection", engine.connection().name())
                .word("mode", policy_mode(task.mode()).name());
            self.audit(entry)
        }

        /// A call the rules refuse, before anyone was asked.
        pub(in crate::harness) fn audit_refused(
            &self,
            task_id: &str,
            turn: u32,
            kind: &str,
            params: &Value,
        ) {
            let mut entry = self.about(task_id, Some(turn), "exit").word("kind", kind);
            for field in ["server", "tool"] {
                if let (true, Some(name)) = (kind.starts_with("mcp."), params[field].as_str()) {
                    entry = entry.word(field, name);
                }
            }
            let entry = entry.word("decision", "deny");
            let _ = self.audit(entry.word("by", "organization"));
        }

        fn about(&self, task_id: &str, turn: Option<u32>, event: &'static str) -> Entry {
            let entry = Entry::new(event)
                .by(self.org.actor(task_id))
                .session(task_id);
            let entry = match turn {
                Some(turn) => entry.turn(u64::from(turn)),
                None => entry,
            };
            match self.projects().get(task_id) {
                Some(project) => entry.project(Path::new(project)),
                None => entry,
            }
        }

        /// The events of the journal that are actions too, in words of the log's own: the journal
        /// keeps texts, masked or not, and this keeps none. An error comes back only when the
        /// action has not happened yet.
        pub(in crate::harness) fn audit_event(
            &self,
            task_id: &str,
            turn: Option<u32>,
            kind: &str,
            payload: &Value,
        ) -> Result<(), HarnessError> {
            if self.org.audit.is_none() {
                return Ok(());
            }
            let word = |field: &str| payload[field].as_str().unwrap_or("none");
            let about = |event| self.about(task_id, turn, event);
            // Done for a request whose turn has not started yet.
            let asked = |event| about(event).by(self.org.requester(task_id));
            let allowed = payload["decision"] == "allow";
            let (entry, before) = match kind {
                "task.created" => {
                    let entry = asked("session.created");
                    let entry = match payload["repo"].as_str() {
                        Some(repo) => entry.project(Path::new(repo)),
                        None => entry,
                    };
                    (entry.word("mode", word("permissionMode")), true)
                }
                "task.reopened" => (asked("session.reopened"), true),
                "task.closed" => (about("session.closed"), false),
                "task.mode_changed" => {
                    let entry = asked("mode.changed");
                    (
                        entry.word("from", word("from")).word("to", word("to")),
                        true,
                    )
                }
                "task.engine_changed" => (asked("engine.changed").word("engine", word("to")), true),
                "turn.finished" => (about("turn.finished").word("outcome", "finished"), false),
                "turn.failed" => {
                    let entry = about("turn.finished").word("outcome", "failed");
                    (entry.word("reason", word("reason")), false)
                }
                "agent.started" => (about("agent.started").word("engine", word("engine")), true),
                "agent.web_search" => {
                    let entry = about("exit").word("kind", "web.search");
                    (entry.word("decision", "allow").word("by", "engine"), false)
                }
                "agent.host_call" => {
                    let method = word("method");
                    let entry = about("exit").word("kind", method);
                    let entry = match (method, host_of(&payload["params"]["url"])) {
                        ("web.fetch", Some(host)) => entry.host(&host),
                        _ => entry,
                    };
                    let allowed = payload["decision"] == json!(Decision::Allow);
                    let decision = if allowed { "allow" } else { "deny" };
                    (
                        entry.word("decision", decision).word("by", word("by")),
                        allowed,
                    )
                }
                "runtime.auxiliary_started" => {
                    let engine = payload["engine"].as_str();
                    let reviewer = payload["reviewer"]["engine"].as_str();
                    let engine = engine.or(reviewer).unwrap_or("none");
                    let entry = about("request").word("kind", word("role"));
                    (entry.word("engine", engine), true)
                }
                // Let out, then lost on its way: what was decided of it is told already.
                "kernel.connection" if payload["error"].is_string() => return Ok(()),
                "kernel.connection" => {
                    let by = payload["answeredBy"].as_str().unwrap_or(word("by"));
                    let entry = about("exit")
                        .word("kind", super::super::CONNECTION)
                        .host(word("host"));
                    let entry = entry.word("decision", word("decision"));
                    (entry.word("by", by), allowed)
                }
                _ => return Ok(()),
            };
            match self.audit(entry) {
                Err(error) if before => Err(error),
                _ => Ok(()),
            }
        }

        pub(super) fn audit_decision(
            &self,
            task_id: &str,
            turn: u32,
            request: &PermissionRequest,
            receipt: &Value,
        ) -> Result<(), HarnessError> {
            if self.org.audit.is_none() {
                return Ok(());
            }
            let name = request.name.as_str();
            let hosted = request.kind == RequestKind::HostCall;
            let card = receipt["cardId"].as_str();
            // Each connection is told as it leaves or is refused (`kernel.connection`), with who
            // decided: only the answer to its card is told here. That answer may serve others, or
            // come once the command that asked has ended. What stays in the sandbox is no exit.
            let exit = hosted
                && (super::super::is_web_method(name)
                    || crate::permissions::is_host_command(name)
                    || name.starts_with("mcp.")
                    || name == super::super::secret_broker::METHOD);
            if card.is_none() && !exit {
                return Ok(());
            }
            let event = if card.is_some() {
                "card.decided"
            } else {
                "exit"
            };
            let input = &request.input;
            let text = |field: &str| input[field].as_str().unwrap_or("none");
            // The name of the way out, as every other line of the two harnesses says it.
            let kind = if hosted {
                name.to_owned()
            } else {
                request.key()
            };
            let named = |entry: Entry| match name {
                super::super::CONNECTION if hosted => entry.host(text("host")),
                "web.fetch" if hosted => match host_of(&input["url"]) {
                    Some(host) => entry.host(&host),
                    None => entry,
                },
                "mcp.call" if hosted => entry
                    .word("server", text("server"))
                    .word("tool", text("tool")),
                "mcp.read" | "mcp.start" if hosted => entry.word("server", text("server")),
                "command.once" | DOCKER_COMMAND if hosted => {
                    let program = input["argv"][0].as_str().unwrap_or("none");
                    let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
                    entry.word("program", program)
                }
                _ => entry,
            };
            let line = |event| {
                let entry = self.about(task_id, Some(turn), event);
                named(entry.word("kind", &kind))
            };
            let by = receipt["by"].as_str().unwrap_or("none");
            // Answered once what had asked was over: the answer is told as it was given, then that
            // nothing left on it, which `kernel.connection` tells of a connection.
            if let Some(said) = receipt["late"].as_str() {
                let entry = line("card.decided").word("decision", said);
                let entry = entry.word("by", "human").word("scope", "once");
                let who = card.and_then(|card| held(&self.org.answers).remove(card));
                let _ = self.audit(match who {
                    Some(who) => entry.by(who),
                    None => entry,
                });
                if exit && name != super::super::CONNECTION {
                    let _ = self.audit(line("exit").word("decision", "deny").word("by", by));
                }
                return Ok(());
            }
            let allowed = receipt["decision"] == json!(Decision::Allow);
            let decision = if allowed { "allow" } else { "deny" };
            let mut entry = line(event).word("decision", decision).word("by", by);
            if let Some(scope) = receipt["scope"].as_str() {
                entry = entry.word("scope", scope);
            }
            if let Some(answered) = card.and_then(|card| held(&self.org.answers).remove(card)) {
                if by == "human" {
                    entry = entry.by(answered);
                }
            }
            match self.audit(entry) {
                Err(error) if allowed => Err(error),
                _ => Ok(()),
            }
        }
    }

    /// The host of an address, which says where a request went and nothing it carried.
    fn host_of(url: &Value) -> Option<String> {
        let url = url::Url::parse(url.as_str()?).ok()?;
        url.host_str().map(str::to_owned)
    }
}
