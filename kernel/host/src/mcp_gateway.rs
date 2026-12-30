//! `harness_mcp_gateway`: the MCP servers of a session another harness runs on this machine
//! (orcharness-bash, through the client that started both). That harness asks the user before a
//! call; this host keeps the servers, their credentials and the user's permission rules. The
//! notes kept between sessions reach that harness here too (`memory`, core `harness::memory`), and
//! the skills it may not choose by itself (`skills`, core `harness::extensions`).
use crate::HarnessHost;
use orcharness_kernel_core::harness::extensions::{Altered, GivenSkill};
use orcharness_kernel_core::harness::memory::{Proposal, Received, SessionNotes};
use orcharness_kernel_core::harness::{McpGateway, RulesFor};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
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
