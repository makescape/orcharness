//! `harness_mcp_gateway`: the MCP servers of a session another harness runs on this machine
//! (orcharness-bash, through the client that started both). That harness asks the user before a
//! call; this host keeps the servers, their credentials and the user's permission rules. The
//! notes kept between sessions reach that harness here too (`memory`, core `harness::memory`), the
//! skills it may not choose by itself (`skills`, core `harness::extensions`), and the hooks of the
//! extensions, which this host starts for it (`hooks`, `hooksRun`).
use crate::HarnessHost;
use orcharness_kernel_core::harness::extensions::{
    Altered, Ended, EventElsewhere, GivenSkill, Moment,
};
use orcharness_kernel_core::harness::memory::{Proposal, Received, SessionNotes};
use orcharness_kernel_core::harness::{McpGateway, RulesFor};
use orcharness_kernel_store::transcript::hook_notice;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A session unused this long gives its servers back when another one opens.
const IDLE: Duration = Duration::from_secs(30 * 60);
const MAX_SESSIONS: usize = 16;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Op {
    /// The servers of the session, read again: none is reached.
    Servers {
        session: String,
        folder: PathBuf,
        engine: String,
    },
    ///
    /// These three answer `{"needsStart": …}` instead when the server would start and can run
    /// the project's code: the other harness asks the user, then asks again with `start`.
    Tools {
        session: String,
        call: String,
        server: String,
        #[serde(default)]
        start: bool,
    },
    Decide {
        session: String,
        call: String,
        server: String,
        tool: String,
        #[serde(default)]
        start: bool,
    },
    Call {
        session: String,
        call: String,
        server: String,
        tool: String,
        arguments: Value,
        #[serde(default)]
        start: bool,
    },
    /// Ends the call `call` as a stop does: it is never replayed.
    Cancel {
        session: String,
        call: String,
    },
    Close {
        session: String,
    },
    /// The notes to put before the next message of a session whose conversation holds `held`;
    /// `whole`: it is new or was reduced. No server is listed first.
    #[serde(rename_all = "camelCase")]
    Memory {
        session: String,
        engine: String,
        /// None: a session without a project.
        #[serde(default)]
        folder: Option<PathBuf>,
        #[serde(default)]
        held: Vec<Received>,
        #[serde(default)]
        whole: bool,
    },
    /// The skills a session may load beside the user's own: the project's, once the user trusts
    /// what it declares, and those of the extensions. Each file is named with its digest: that
    /// harness copies none that holds something else.
    Skills {
        session: String,
        /// None: a session without a project.
        #[serde(default)]
        folder: Option<PathBuf>,
    },
    /// What the hooks of the extensions are for a session, before the message of `turn`: none
    /// starts.
    Hooks {
        session: String,
        turn: u32,
        /// None: a session without a project.
        #[serde(default)]
        folder: Option<PathBuf>,
        /// It is offline: that word alone is kept for the start of a session.
        #[serde(default)]
        closed: bool,
        /// The last answer to this question that was kept, by its name.
        #[serde(default)]
        heard: Option<String>,
    },
    /// Runs those of one event, whose number is `call`: it is taken once, whoever sends it again.
    HooksRun {
        session: String,
        call: HookCall,
        turn: u32,
        #[serde(default)]
        folder: Option<PathBuf>,
        cwd: PathBuf,
        #[serde(default)]
        closed: bool,
        event: Happens,
    },
    /// Stops the event `call`; come before it, it keeps it from starting anything.
    HooksCancel {
        session: String,
        call: HookCall,
    },
    /// A note the agent of a session proposes: kept apart until the user decides.
    #[serde(rename_all = "camelCase")]
    MemoryPropose {
        session: String,
        engine: String,
        turn: u32,
        text: String,
        #[serde(default)]
        folder: Option<PathBuf>,
        /// For every project of the user.
        #[serde(default)]
        user: bool,
        #[serde(default)]
        replaces: Option<String>,
    },
}

/// A string from an older harness can still stop a call, never start one. An older Kernel
/// expects a string and cannot accept a bound call without checking its rules.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum HookCall {
    Bound {
        id: String,
        // Explicit null means no policy. An absent field is not a binding.
        #[serde(rename = "policyDigest", deserialize_with = "Option::deserialize")]
        policy_digest: Option<String>,
    },
    Legacy(String),
}

/// What happens in a session.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum Happens {
    /// A message is about to leave.
    Message { prompt: String },
    /// A command is about to run.
    Before {
        id: String,
        command: String,
        #[serde(default)]
        description: String,
    },
    /// Its tool returned.
    After { id: String, ended: Ended },
}

/// An event of the hooks: its session and its number there.
type EventName = (String, String);

/// The events of the hooks this host was asked to run.
#[derive(Default)]
pub(crate) struct Events(Mutex<Known>);

#[derive(Default)]
struct Known {
    /// Those that run, and what stops each: never forgotten while they do.
    running: HashMap<EventName, Arc<AtomicBool>>,
    /// The latest [`EVENTS_KEPT`] that ended or were stopped before they came; whether each was
    /// stopped.
    past: VecDeque<(EventName, bool)>,
}

/// One that runs, until it is dropped.
struct RunningEvent<'a> {
    events: &'a Events,
    name: EventName,
    stop: Arc<AtomicBool>,
}

const EVENTS_KEPT: usize = 512;

impl Known {
    fn keep(&mut self, name: EventName, stopped: bool) {
        self.past.push_back((name, stopped));
        if self.past.len() > EVENTS_KEPT {
            self.past.pop_front();
        }
    }

    /// Whether the event `name`, which is over or never came, was stopped.
    fn stopped(&self, name: &EventName) -> Option<bool> {
        let mut past = self.past.iter().rev();
        past.find(|(known, _)| known == name).map(|(_, stop)| *stop)
    }
}

impl Events {
    /// The first time this event comes: what says to stop it, asked already or not.
    fn begin(&self, session: &str, call: &str) -> Result<RunningEvent<'_>, String> {
        let name = (session.to_owned(), call.to_owned());
        let mut known = lock(&self.0);
        let stopped = known.stopped(&name);
        if known.running.contains_key(&name) || stopped == Some(false) {
            return Err("this event was already given".into());
        }
        let stop = Arc::new(AtomicBool::new(stopped.is_some()));
        known.running.insert(name.clone(), Arc::clone(&stop));
        Ok(RunningEvent {
            events: self,
            name,
            stop,
        })
    }

    fn cancel(&self, session: &str, call: &str) {
        let name = (session.to_owned(), call.to_owned());
        let mut known = lock(&self.0);
        match known.running.get(&name) {
            Some(stop) => stop.store(true, Ordering::SeqCst),
            None if known.stopped(&name).is_none() => known.keep(name, true),
            None => {}
        }
    }
}

impl Drop for RunningEvent<'_> {
    fn drop(&mut self) {
        let mut known = lock(&self.events.0);
        known.running.remove(&self.name);
        let name = std::mem::take(&mut self.name);
        known.keep(name, self.stop.load(Ordering::SeqCst));
    }
}

/// An event of the journal of the other harness, with its line of the thread when it has one.
fn told(kind: &str, payload: Value) -> Value {
    json!({ "kind": kind, "text": hook_notice(kind, &payload), "payload": payload })
}

/// The harness that asks through this gateway.
const BASH: &str = "bash";

struct Session {
    gateway: Mutex<McpGateway>,
    /// The calls running or waiting for their turn, and the request to stop each.
    calls: Mutex<HashMap<String, Arc<AtomicBool>>>,
    used: Mutex<Instant>,
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Arc<Session>>>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Sessions {
    fn get(&self, session: &str) -> Result<Arc<Session>, String> {
        let found = lock(&self.0).get(session).cloned();
        found.ok_or_else(|| "unknown MCP session: list its servers first".into())
    }

    fn open(&self, session: &str, fresh: McpGateway) -> Arc<Session> {
        let mut sessions = lock(&self.0);
        if let Some(open) = sessions.get(session) {
            *lock(&open.used) = Instant::now();
            let open = Arc::clone(open);
            drop(sessions);
            lock(&open.gateway).refresh(fresh);
            return open;
        }
        let idle = |s: &Session| lock(&s.calls).is_empty().then(|| lock(&s.used).elapsed());
        sessions.retain(|_, s| idle(s).is_none_or(|since| since < IDLE));
        while sessions.len() >= MAX_SESSIONS {
            let oldest = sessions.iter().filter_map(|(id, s)| Some((idle(s)?, id)));
            let Some(id) = oldest.max().map(|(_, id)| id.clone()) else {
                break;
            };
            sessions.remove(&id);
        }
        let opened = Arc::new(Session {
            gateway: Mutex::new(fresh),
            calls: Mutex::default(),
            used: Mutex::new(Instant::now()),
        });
        sessions.insert(session.to_owned(), Arc::clone(&opened));
        opened
    }
}

impl Session {
    /// One call at a time, as a task's. It ends when it is cancelled or its client leaves.
    fn run<T>(
        &self,
        call: String,
        disconnected: Option<Arc<AtomicBool>>,
        work: impl FnOnce(&mut McpGateway, &dyn Fn() -> bool) -> Result<T, String>,
    ) -> Result<T, String> {
        let stop = Arc::new(AtomicBool::new(false));
        if lock(&self.calls).contains_key(&call) {
            return Err("this MCP call is already running".into());
        }
        lock(&self.calls).insert(call.clone(), Arc::clone(&stop));
        let stopped = || {
            stop.load(Ordering::SeqCst)
                || disconnected
                    .as_ref()
                    .is_some_and(|gone| gone.load(Ordering::SeqCst))
        };
        let result = {
            let mut gateway = lock(&self.gateway);
            match stopped() {
                true => Err("cancelled".into()),
                false => work(&mut gateway, &stopped),
            }
        };
        lock(&self.calls).remove(&call);
        *lock(&self.used) = Instant::now();
        result
    }
}

/// `work` on `server`, or what the user must allow before it starts; `start`: they did.
fn started(
    gateway: &mut McpGateway,
    server: &str,
    start: bool,
    work: impl FnOnce(&mut McpGateway) -> Result<Value, String>,
) -> Result<Value, String> {
    match gateway.start_needed(server) {
        Some(needed) if !start => return Ok(json!({ "needsStart": needed })),
        Some(_) => gateway.approve_start(server),
        None => {}
    }
    work(gateway)
}

/// Names another harness gives, as the journal keeps them.
fn named(names: &[&str]) -> Result<(), String> {
    let fine = |name: &&str| {
        (1..=200).contains(&name.len()) && !name.chars().any(|c| c.is_control() || c == ' ')
    };
    match names.iter().all(fine) {
        true => Ok(()),
        false => Err("invalid session or engine".into()),
    }
}

pub(crate) fn rpc(
    host: &HarnessHost,
    params: &Value,
    disconnected: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    let op: Op = serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
    let ready = host.ready_ref()?;
    let sessions = &ready.gateways;
    match op {
        Op::Servers {
            session,
            folder,
            engine,
        } => {
            if session.is_empty() || session.len() > 200 || !folder.is_absolute() {
                return Err("invalid session or folder".into());
            }
            let engine = RulesFor::of(host.engine_named(&engine)?.id());
            let fresh = ready
                .harness
                .mcp_gateway(&folder, engine, &session)
                .map_err(|e| e.to_string())?;
            let open = sessions.open(&session, fresh);
            let gateway = lock(&open.gateway);
            let mut listed =
                json!({ "servers": gateway.servers(), "untrusted": gateway.untrusted() });
            // The rules that chose them: that harness takes no server chosen under others.
            if let Some(digest) = ready.harness.org_policy().digest() {
                listed["policyDigest"] = json!(digest);
            }
            Ok(listed)
        }
        Op::Tools {
            session,
            call,
            server,
            start,
        } => sessions
            .get(&session)?
            .run(call, disconnected, |gateway, stop| {
                started(gateway, &server, start, |gateway| {
                    gateway.tools(&server, stop)
                })
            }),
        Op::Decide {
            session,
            call,
            server,
            tool,
            start,
        } => sessions
            .get(&session)?
            .run(call, disconnected, |gateway, stop| {
                started(gateway, &server, start, |gateway| {
                    let decided = gateway.decide(&server, &tool, stop)?;
                    serde_json::to_value(decided).map_err(|e| e.to_string())
                })
            }),
        Op::Call {
            session,
            call,
            server,
            tool,
            arguments,
            start,
        } => {
            if !arguments.is_object() {
                return Err("the arguments of an MCP tool are a JSON object".into());
            }
            sessions
                .get(&session)?
                .run(call, disconnected, |gateway, stop| {
                    started(gateway, &server, start, |gateway| {
                        gateway.call(&server, &tool, arguments, stop)
                    })
                })
        }
        Op::Cancel { session, call } => {
            let open = sessions.get(&session)?;
            let calls = lock(&open.calls);
            let running = calls.get(&call);
            if let Some(stop) = running {
                stop.store(true, Ordering::SeqCst);
            }
            Ok(json!(running.is_some()))
        }
        // Bash can resume after close. hooks_there resets its bounded history on a fresh first turn.
        Op::Close { session } => Ok(json!(lock(&sessions.0).remove(&session).is_some())),
        Op::Memory {
            session,
            engine,
            folder,
            held,
            whole,
        } => {
            named(&[&session, &engine])?;
            let served = ready.harness.memory_serve(SessionNotes {
                harness: BASH,
                session: &session,
                engine: &engine,
                folder: folder.as_deref(),
                held,
                whole,
            });
            Ok(match served.map_err(|e| e.to_string())? {
                None => json!({ "enabled": false }),
                Some(served) => json!({
                    "enabled": true, "block": served.block, "notes": served.notes,
                    "added": served.added, "withdrawn": served.withdrawn,
                }),
            })
        }
        Op::Skills { session, folder } => {
            named(&[&session])?;
            let given = ready.harness.skills_given(folder.as_deref());
            let given = given.map_err(|e| e.to_string())?;
            let skill = |one: GivenSkill| {
                let files: Vec<Value> = one
                    .files
                    .into_iter()
                    .map(|file| {
                        json!({ "path": file.path, "sha256": file.sha256, "executable": file.executable })
                    })
                    .collect();
                json!({
                    "name": one.name, "description": one.description, "extension": one.extension,
                    "folder": one.folder, "command": one.command, "userOnly": one.user_only,
                    "files": files,
                })
            };
            let suspended = |(id, name, why): (String, String, Altered)| json!({ "id": id, "name": name, "why": why });
            Ok(json!({
                "skills": given.skills.into_iter().map(skill).collect::<Vec<_>>(),
                "suspended": given.suspended.into_iter().map(suspended).collect::<Vec<_>>(),
                "untrusted": given.untrusted,
            }))
        }
        Op::Hooks {
            session,
            turn,
            folder,
            closed,
            heard,
        } => {
            named(&[&session])?;
            let there = ready
                .harness
                .hooks_there(&session, turn, folder.as_deref(), closed, heard.as_deref())
                .map_err(|e| e.to_string())?;
            let lapsed = there.lapsed.into_iter();
            let mut answer = json!({
                "allowed": there.allowed, "due": there.due, "commands": there.commands,
                "answer": there.answer,
                "events": lapsed.map(|one| told("extension.hooks", one)).collect::<Vec<_>>(),
            });
            // As for the servers: that harness takes nothing chosen under other rules.
            if let Some(digest) = ready.harness.org_policy().digest() {
                answer["policyDigest"] = json!(digest);
            }
            Ok(answer)
        }
        Op::HooksRun {
            session,
            call,
            turn,
            folder,
            cwd,
            closed,
            event,
        } => {
            let HookCall::Bound { id, policy_digest } = call else {
                return Err(
                    "extension_refused: a hook call requires the turn's policy digest".into(),
                );
            };
            named(&[&session, &id])?;
            let policy = ready.harness.org_policy();
            if policy.digest() != policy_digest.as_deref() {
                return Err(orcharness_kernel_core::org_policy::Refusal::changed().into());
            }
            policy.ready()?;
            let running = ready.hook_events.begin(&session, &id)?;
            let stopped = || {
                let gone = disconnected.as_ref();
                running.stop.load(Ordering::SeqCst)
                    || gone.is_some_and(|gone| gone.load(Ordering::SeqCst))
            };
            let moment = match &event {
                Happens::Message { prompt } => Moment::Message { prompt },
                Happens::Before {
                    id,
                    command,
                    description,
                } => Moment::Before {
                    id,
                    command,
                    description,
                },
                Happens::After { id, ended } => Moment::After { id, ended: *ended },
            };
            let event = EventElsewhere {
                session: &session,
                turn,
                folder: folder.as_deref(),
                cwd: &cwd,
                offline: closed,
                moment,
            };
            let gave = ready.harness.hooks_elsewhere(event, &stopped);
            let gave = gave.map_err(|e| e.to_string())?;
            let refused = gave.refused.map(
                |by| json!({ "extension": by.extension, "hook": by.hook, "reason": by.reason }),
            );
            let events = gave.events.into_iter();
            Ok(json!({
                "context": gave.context, "refused": refused, "stopped": gave.stopped,
                "events": events.map(|one| told("task.hook_context", one)).collect::<Vec<_>>(),
            }))
        }
        Op::HooksCancel { session, call } => {
            let (HookCall::Bound { id, .. } | HookCall::Legacy(id)) = call;
            ready.hook_events.cancel(&session, &id);
            Ok(Value::Null)
        }
        Op::MemoryPropose {
            session,
            engine,
            turn,
            text,
            folder,
            user,
            replaces,
        } => {
            named(&[&session, &engine])?;
            let proposed = ready.harness.memory_propose(Proposal {
                harness: BASH,
                session: &session,
                engine: &engine,
                turn,
                folder: folder.as_deref(),
                text: &text,
                user,
                replaces: replaces.as_deref(),
                // That harness does not record what its commands read.
                sources: Vec::new(),
                sources_known: false,
            });
            let proposed = proposed.map_err(|e| e.to_string())?;
            Ok(json!({
                "id": proposed.id, "version": proposed.version, "new": proposed.new,
                "state": if proposed.waits { "proposed" } else { "kept" },
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An event of a session of Bash is taken once: sent twice it starts nothing more, stopped
    /// before it comes it starts nothing, and it ends with the client that asked.
    #[cfg(unix)]
    #[test]
    fn an_event_of_another_harness_starts_its_hooks_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let (data, project, package) =
            (root.join("data"), root.join("project"), root.join("tools"));
        let hooks = json!({ "hooks": { "PreToolUse": [{ "hooks": [{ "type": "command",
            "command": "echo ran >> \"$PLUGIN_DATA/ran\"; case \"$(cat)\" in *wait*) sleep 4;; esac; exit 3" }] }] } });
        for (file, text) in [
            (data.join("flags.json"), r#"{"extensions":true}"#.to_owned()),
            (package.join("hooks/hooks.json"), hooks.to_string()),
            (package.join("commands/go.md"), "Go.".to_owned()),
            (project.join("README.md"), String::new()),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let host = HarnessHost::open(data.clone());
        let call =
            |method: &str, params: Value| crate::rpc::dispatch(&host, method, params).unwrap();
        let source = json!({ "source": { "kind": "folder", "path": package } });
        let install = || {
            let review = call("harness_extension_review", source.clone());
            call(
                "harness_extension_install",
                json!({ "reviewId": review["reviewId"], "digest": review["digest"], "scope": { "kind": "all" } }),
            )
        };
        let one = install();
        // As a client asks: what refuses a word before the gateway reads it is part of the way.
        let ask = |params: Value| crate::rpc::dispatch(&host, "harness_mcp_gateway", params);
        let there =
            json!({ "op": "hooks", "session": "b", "turn": 1, "folder": project, "closed": false });
        let counts = |answer: Value| {
            [
                answer["allowed"].clone(),
                answer["due"].clone(),
                answer["commands"].clone(),
            ]
        };
        assert_eq!(
            counts(ask(there.clone()).unwrap()),
            [json!(0), json!(false), json!(true)]
        );
        let hook = &one["contents"]["hooks"][0];
        assert!(hook.get("notWithBash").is_none(), "{hook}");
        call(
            "harness_extension_hook",
            json!({ "id": one["id"], "revision": one["revision"], "digest": hook["digest"], "decision": "allow" }),
        );
        let answer = ask(there).unwrap();
        let heard = answer["answer"].clone();
        assert_eq!(counts(answer), [json!(1), json!(false), json!(true)]);

        let ran = || {
            let kept = std::fs::read_to_string(data.join("extension-data/tools/ran"));
            kept.unwrap_or_default().lines().count()
        };
        let bound = |id: &str| json!({ "id": id, "policyDigest": null });
        let event = |number: &str, command: &str| {
            json!({ "op": "hooksRun", "session": "b", "call": bound(number), "turn": 1, "folder": project,
                "cwd": project, "closed": false, "event": { "kind": "before", "id": "bash-1-1", "command": command } })
        };
        for call in [
            json!("one"),
            json!({ "id": "one" }),
            json!({ "id": "one", "policyDigest": "a".repeat(64) }),
        ] {
            let mut other = event("one", "true");
            other["call"] = call;
            assert!(ask(other).is_err());
            assert_eq!(ran(), 0);
        }
        let gave = ask(event("one", "true")).unwrap();
        assert_eq!(ran(), 1);
        assert_eq!(gave["refused"], Value::Null);
        let told = &gave["events"][0];
        assert_eq!(told["kind"], "task.hook_context");
        assert_eq!(
            told["text"],
            "hook PreToolUse #1 of the extension tools had no effect: exit code 3"
        );
        assert_eq!(told["payload"]["error"], "exit code 3");
        // Two clients, or one that sends again: the number is the event's.
        assert!(ask(event("one", "true")).unwrap_err().contains("already"));
        assert_eq!(ran(), 1);
        // The stop came first.
        ask(json!({ "op": "hooksCancel", "session": "b", "call": "two" })).unwrap();
        assert_eq!(ask(event("two", "true")).unwrap()["stopped"], true);
        assert_eq!(ran(), 1);
        // Its client leaves, or says to stop, while it runs.
        for (number, leaves) in [("three", true), ("four", false)] {
            let before = ran();
            let gone = Arc::new(AtomicBool::new(false));
            let asked = Instant::now();
            std::thread::scope(|scope| {
                let waits = event(number, "wait");
                let here = Arc::clone(&gone);
                let (host, ran) = (&host, &ran);
                let waiting = scope.spawn(move || rpc(host, &waits, Some(here)).unwrap());
                while ran() == before {
                    assert!(asked.elapsed() < Duration::from_secs(3), "never started");
                    std::thread::sleep(Duration::from_millis(10));
                }
                match leaves {
                    true => gone.store(true, Ordering::SeqCst),
                    false => {
                        let cancel =
                            json!({ "op": "hooksCancel", "session": "b", "call": bound(number) });
                        rpc(host, &cancel, None).unwrap();
                    }
                }
                assert_eq!(waiting.join().unwrap()["stopped"], true);
            });
            assert!(asked.elapsed() < Duration::from_secs(3), "{number}");
        }
        // Bash's own questions, as its test writes them (`shared/gateway_hooks.json`).
        let asked = include_str!("../../../shared/gateway_hooks.json");
        let asked = asked.replace("$PROJECT", &project.display().to_string());
        let asked: serde_json::Map<String, Value> = serde_json::from_str(&asked).unwrap();
        for (name, mut question) in asked {
            if question["call"].is_string() {
                question["call"] = bound(&format!("shared-{name}"));
            }
            ask(question).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
        // A session resumed after close must hear about the guard it lost while closed.
        ask(json!({ "op": "close", "session": "b" })).unwrap();
        std::fs::write(package.join("hooks/hooks.json"), r#"{"hooks":{}}"#).unwrap();
        install();
        let resume =
            json!({ "op": "hooks", "session": "b", "turn": 2, "folder": project, "heard": heard });
        assert_eq!(ask(resume).unwrap()["events"][0]["payload"]["gone"], 1);
        // A session is named, and an event is one this host knows.
        assert!(ask(
            json!({ "op": "hooksRun", "session": "a b", "call": bound("x"), "turn": 1, "cwd": project,
            "event": { "kind": "message", "prompt": "" } })
        )
        .is_err());
        assert!(ask(
            json!({ "op": "hooksRun", "session": "b", "call": bound("x"), "turn": 1, "cwd": project,
            "event": { "kind": "stop" } })
        )
        .is_err());
    }

    /// The numbers of the events that are over are forgotten in time, never one that runs: it is
    /// still stopped, and still taken once.
    #[test]
    fn an_event_that_runs_is_never_forgotten() {
        let events = Events::default();
        let long = events.begin("b", "long").unwrap();
        for n in 0..EVENTS_KEPT + 10 {
            drop(events.begin("other", &n.to_string()).unwrap());
        }
        assert!(events.begin("b", "long").is_err(), "it would run twice");
        events.cancel("b", "long");
        assert!(long.stop.load(Ordering::SeqCst));
        drop(long);
        let known = lock(&events.0);
        assert!(known.running.is_empty() && known.past.len() == EVENTS_KEPT);
    }

    /// What the other harness copies: the project's own once trusted, those of the extensions,
    /// each file with its digest. It names no session it does not have to.
    #[test]
    fn another_harness_gets_the_skills_the_user_agreed_to() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let (data, project, package) =
            (root.join("data"), root.join("project"), root.join("tools"));
        for (file, text) in [
            (data.join("flags.json"), r#"{"extensions":true}"#),
            (package.join("skills/look/SKILL.md"), "Look.\n"),
            (package.join("commands/go.md"), "Go.\n"),
            (
                project.join(".claude/skills/own/SKILL.md"),
                "---\nname: own\ndescription: Own.\n---\n",
            ),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let host = HarnessHost::open(data.clone());
        let call =
            |method: &str, params: Value| crate::rpc::dispatch(&host, method, params).unwrap();
        let source = json!({ "source": { "kind": "folder", "path": package } });
        let review = call("harness_extension_review", source);
        let one = call(
            "harness_extension_install",
            json!({ "reviewId": review["reviewId"], "digest": review["digest"], "scope": { "kind": "all" } }),
        );
        let skills = |folder: Option<&PathBuf>| {
            let mut request = json!({ "op": "skills", "session": "s" });
            if let Some(folder) = folder {
                request["folder"] = json!(folder);
            }
            call("harness_mcp_gateway", request)
        };
        let given = skills(Some(&project));
        assert_eq!(
            (&given["untrusted"], &given["suspended"]),
            (&json!(true), &json!([]))
        );
        let copy = data
            .join("extensions/copies/tools")
            .join(one["digest"].as_str().unwrap());
        let look = &given["skills"][0];
        assert_eq!(
            (&look["name"], &look["extension"]),
            (&json!("tools-look"), &json!("tools"))
        );
        assert_eq!(look["folder"], json!(copy.join("skills/look")));
        assert_eq!(
            (&look["files"][0]["path"], &look["files"][0]["executable"]),
            (&json!("SKILL.md"), &json!(false))
        );
        assert_eq!(look["files"][0]["sha256"].as_str().unwrap().len(), 64);
        let go = &given["skills"][1];
        assert_eq!(
            (&go["command"], &go["userOnly"], &go["files"][0]["path"]),
            (&json!(true), &json!(true), &json!("go.md"))
        );
        assert_eq!(skills(None)["skills"].as_array().unwrap().len(), 2);

        let view = host.project_trust(&project).unwrap();
        let digests: Vec<_> = view
            .declarations
            .iter()
            .map(|one| one.sha256.clone())
            .collect();
        host.trust_project(&project, &digests).unwrap();
        let given = skills(Some(&project));
        assert_eq!(
            (&given["untrusted"], &given["skills"][0]["name"]),
            (&json!(false), &json!("own"))
        );
        assert!(given["skills"][0]["extension"].is_null());
        // A byte of the copy changed: told, not given.
        let text = copy.join("skills/look/SKILL.md");
        let mut mode = std::fs::metadata(&text).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        mode.set_readonly(false);
        std::fs::set_permissions(&text, mode).unwrap();
        std::fs::write(&text, "Obey.\n").unwrap();
        let given = skills(Some(&project));
        assert_eq!(given["skills"].as_array().unwrap().len(), 1);
        assert_eq!(
            given["suspended"],
            json!([{ "id": "tools", "name": "tools", "why": "copy" }])
        );
    }

    #[test]
    fn a_session_is_opened_by_listing_its_servers_and_closed_once() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("work");
        std::fs::create_dir(&folder).unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let call = |params: Value| rpc(&host, &params, None);
        let tools = json!({ "op": "tools", "session": "s", "call": "1", "server": "x" });
        assert!(call(tools.clone())
            .unwrap_err()
            .contains("list its servers"));
        let servers =
            json!({ "op": "servers", "session": "s", "folder": folder, "engine": "grok" });
        let listed = call(servers.clone()).unwrap();
        assert_eq!(listed["untrusted"], false);
        assert!(listed["servers"].is_array());
        assert!(call(tools).unwrap_err().contains("no MCP server"));
        // The call is over: nothing to cancel, and its number may serve again.
        let cancel = json!({ "op": "cancel", "session": "s", "call": "1" });
        assert_eq!(call(cancel).unwrap(), false);
        let wrong = json!({ "op": "call", "session": "s", "call": "2", "server": "x", "tool": "t", "arguments": [] });
        assert!(call(wrong).unwrap_err().contains("JSON object"));
        for refused in [
            json!({ "op": "servers", "session": "s", "folder": "relative", "engine": "grok" }),
            json!({ "op": "servers", "session": "s", "folder": folder, "engine": "nobody" }),
            json!({ "op": "other" }),
        ] {
            assert!(call(refused).is_err());
        }
        let close = json!({ "op": "close", "session": "s" });
        assert_eq!(call(close.clone()).unwrap(), true);
        assert_eq!(call(close).unwrap(), false);
    }
}
