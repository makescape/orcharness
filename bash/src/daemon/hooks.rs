//! The hooks of the extensions (`docs/agents/extensions.md`). The Kernel beside this harness has
//! what the user allowed and starts them; this daemon says what happens, through the client that
//! holds the MCP servers: before a message, then around each command, which the process of the turn
//! asks about on a socket of its own.
//!
//! A hook that cannot be asked stops nothing: a guard that fails lets its command go on, here as
//! with the Kernel, and the thread says so.

use super::*;
use std::sync::OnceLock;

/// The file of what the hooks add to the message of a turn, for its runner: as `MEMORY_FILE`.
pub(crate) const HOOKS_FILE: &str = "ORCHARNESS_BASH_HOOKS_FILE";
/// How long a turn waits to know which hooks there are.
const THERE: Duration = Duration::from_secs(5);
/// What the Kernel gives all the hooks of a message, then those of a command, and a margin.
const MESSAGE: Duration = Duration::from_secs(32);
const COMMAND: Duration = Duration::from_secs(7);
/// How long it has to say what it stopped.
const STOPPING: Duration = Duration::from_secs(1);
/// What became of a hook, as the Kernel journals its own.
const RAN: &str = "task.hook_context";
/// How many the user allowed for this session, when that changes: once the Kernel cannot be asked,
/// it says whether something is missing.
const ALLOWED: &str = "extension.hooks_allowed";
const NO_CLIENT: &str = "no client of this session reaches the Kernel";
const NO_ANSWER: &str = "the Kernel did not answer";
const OLDER: &str = "this Kernel does not run them for Bash";
/// The turn was stopped while they were asked: nobody is told.
const STOPPED: &str = "stopped";

/// Where the daemon hears about the commands of one turn, beside its socket for the servers.
pub(super) fn socket(mcp: &Path) -> PathBuf {
    mcp.with_extension("hks")
}

/// Why the Kernel did not run them, from what its client answered.
fn why(error: &str) -> String {
    match error.split_once(':') {
        Some((code, _)) if code.starts_with("extension_") => code.to_owned(),
        _ if error.starts_with("policy:changed:") => crate::org_policy::Refusal::changed().into(),
        _ if error.contains("unknown variant") || error.contains("map, expected a string") => {
            OLDER.to_owned()
        }
        _ if error.starts_with("No client") || error == NO_CLIENT => NO_CLIENT.to_owned(),
        _ if error == STOPPED => STOPPED.to_owned(),
        _ => NO_ANSWER.to_owned(),
    }
}

impl State {
    /// Whether a hook was allowed for the session `id` when the Kernel last said so; for one that
    /// was never told, for the latest session of the same project.
    fn expects_hooks(&self, id: &str) -> bool {
        let session = &self.sessions[id];
        let last = |session: &Session| {
            let mut events = session.turn_events.iter();
            let event = events.rfind(|event| event["kind"] == ALLOWED)?;
            Some((event["seq"].as_u64(), event["payload"]["count"] != 0))
        };
        let same = |other: &&Session| other.origin == session.origin;
        // Told that there is none, a session has no event of it.
        let none = || self.hooks_heard.contains_key(id).then_some((None, false));
        last(session)
            .or_else(none)
            .or_else(|| self.sessions.values().filter(same).filter_map(last).max())
            .is_some_and(|(_, some)| some)
    }
}

impl Daemon {
    pub(super) fn delete_and_forget_hooks(&self, params: &Value) -> Answer {
        let id = task_id(params)?;
        let answer = self.delete(params);
        let mut state = self.state.lock().unwrap();
        if !state.sessions.contains_key(id) {
            state.hooks_heard.remove(id);
        }
        answer
    }

    /// Runs the hooks the Kernel has for the message of the turn about to run, and opens the socket
    /// its commands ask on. None when no command has to, or when the turn will not start.
    pub(super) fn offer_hooks(
        &self,
        id: &str,
        turn: usize,
        run: &mut super::Turn,
        stopping: &AtomicBool,
    ) -> Option<UnixListener> {
        // A new session can take the name while deletion of the old one is still finishing.
        if turn == 1 {
            self.state.lock().unwrap().hooks_heard.remove(id);
        }
        // Sent again, that message would have what they do done twice.
        if run.admission_error.is_some() {
            return None;
        }
        let (request, expected, offline) = {
            let state = self.state.lock().unwrap();
            let heard = state.hooks_heard.get(id);
            let session = &state.sessions[id];
            let mut request = json!({"op": "hooks", "session": id, "turn": turn, "closed": session.offline,
                    "heard": heard});
            if !session.origin.as_os_str().is_empty() {
                request["folder"] = json!(session.origin);
            }
            (request, state.expects_hooks(id), session.offline)
        };
        let over = || stopping.load(Ordering::Acquire);
        let deadline = Instant::now() + THERE;
        let there = self.ask_mcp(request, &mut || over() || Instant::now() > deadline);
        if over() {
            return None;
        }
        let there = match there {
            Ok(there) => there,
            Err(error) => {
                let why = why(&error);
                // A Kernel that is there and fails may have a guard nobody here heard of yet: said
                // once for the session, and each time once one is known.
                let first = || why == NO_ANSWER && !self.heard_nothing(id);
                if expected || why.starts_with("extension_") || first() {
                    self.say_unheard(id, turn, json!({}), &why, true);
                }
                // It may be back before the turn ends: a guard is asked as soon as it is.
                let back = expected && !offline && why != OLDER;
                return back.then(|| self.listen_to_commands(run)).flatten();
            }
        };
        let allowed = there["allowed"].as_u64().unwrap_or(0);
        if let Err(refusal) = self.same_rules(&there) {
            if allowed > 0 {
                self.say_unheard(id, turn, json!({}), &refusal, true);
            }
            return None;
        }
        self.expect_hooks(id, turn, allowed);
        self.keep_told(id, turn, &there);
        // Named by the next question: what another answer said is given again.
        let heard = there["answer"].clone();
        let mut state = self.state.lock().unwrap();
        state.hooks_heard.insert(id.to_owned(), heard);
        drop(state);
        // Before a hook of the message runs: without it the turn does not start.
        let asks = there["commands"] == true && !offline;
        let listener = asks.then(|| self.listen_to_commands(run)).flatten();
        if there["due"] == true && run.admission_error.is_none() {
            let folder = self.state.lock().unwrap().sessions[id].folder.clone();
            let event = json!({"kind": "message", "prompt": run.written});
            match self.run_hooks(id, turn, &folder, event, MESSAGE, &over) {
                Ok(gave) => {
                    self.keep_told(id, turn, &gave);
                    if let Some(context) = gave["context"].as_str()
                        && let Err(error) = self.give_context(id, turn, run, context)
                    {
                        eprintln!("the context of the hooks was not given: {error}");
                        self.say_unheard(
                            id,
                            turn,
                            json!({}),
                            "their context was not written",
                            true,
                        );
                    }
                }
                Err(why) if why == STOPPED => return None,
                Err(why) => self.say_unheard(id, turn, json!({}), &why, true),
            }
        }
        listener.filter(|_| !over())
    }

    fn listen_to_commands(&self, run: &mut super::Turn) -> Option<UnixListener> {
        let path = socket(&run.mcp_path);
        let bound = proxy::at_approval_socket(&path, |path| UnixListener::bind(path));
        let listener = bound.and_then(|listener| {
            listener.set_nonblocking(true)?;
            Ok(listener)
        });
        match listener {
            Ok(listener) => {
                run.command.arg("--hook-socket").arg(&path);
                Some(listener)
            }
            // Its commands would go on unheard: the turn does not start.
            Err(error) => {
                run.admission_error = Some(format!(
                    "Bash could not listen to the hooks of this turn: {error}"
                ));
                None
            }
        }
    }

    /// Hears about the commands of the turn until it is over, a line each on the connection of
    /// their runner: the engine's, or that of a sub-agent.
    pub(super) fn listen_for_hooks(
        &self,
        task: &str,
        turn: usize,
        listener: &UnixListener,
        done: &AtomicBool,
    ) {
        let said = AtomicBool::new(false);
        self.each_connection(task, listener, done, |stream, over| {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let stream: &UnixStream = stream;
            let (mut lines, mut line) = (BufReader::new(stream), Vec::new());
            loop {
                match lines.read_until(b'\n', &mut line) {
                    Ok(0) => return,
                    Ok(_) if line.ends_with(b"\n") => {
                        let asked = serde_json::from_slice(&line).unwrap_or_default();
                        line.clear();
                        let answer = self.about_command(task, turn, asked, &said, over);
                        if { stream }
                            .write_all(format!("{answer}\n").as_bytes())
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) if crate::mcp::waiting(&error) && !over() => {}
                    _ => return,
                }
            }
        });
    }

    /// The hooks of one command: what its runner does with it. `said`: the thread knows already
    /// that the Kernel cannot be asked in this turn.
    fn about_command(
        &self,
        task: &str,
        turn: usize,
        mut asked: Value,
        said: &AtomicBool,
        over: &dyn Fn() -> bool,
    ) -> Value {
        let folder = PathBuf::from(asked["cwd"].as_str().unwrap_or_default());
        let mut event = asked["event"].take();
        let name = match event["kind"].as_str() {
            Some("before") => "PreToolUse",
            Some("after") => "PostToolUse",
            _ => return json!({}),
        };
        // As the thread names the call.
        let call = format!("bash-{turn}-{}", event["id"].as_str().unwrap_or_default());
        event["id"] = json!(call);
        match self.run_hooks(task, turn, &folder, event, COMMAND, over) {
            Ok(gave) => {
                self.keep_told(task, turn, &gave);
                // One the user allowed since the message: it is missed too if the Kernel goes.
                let mut events = gave["events"].as_array().into_iter().flatten();
                let ran = events.any(|one| one["payload"]["hook"].is_string());
                if ran && !self.state.lock().unwrap().expects_hooks(task) {
                    self.expect_hooks(task, turn, 1);
                }
                let refused = &gave["refused"];
                if let Some(reason) = refused["reason"].as_str() {
                    let decided = json!({"key": "bash", "toolId": call, "by": "hook",
                        "extension": refused["extension"], "hook": refused["hook"],
                        "decision": {"decision": "deny", "reason": reason}});
                    self.keep(task, turn, "permission.decided", decided, None);
                }
                // The runner looks for the Stop by itself, where it may not have been written.
                json!({"refused": refused["reason"], "stopped": gave["stopped"] == true || over()})
            }
            Err(why) if why == STOPPED => json!({"stopped": true}),
            Err(why) => {
                if self.state.lock().unwrap().expects_hooks(task) {
                    let first = !said.swap(true, Ordering::AcqRel);
                    let which = json!({"event": name, "tool": "Bash", "toolId": call});
                    self.say_unheard(task, turn, which, &why, first);
                }
                json!({"stopped": over()})
            }
        }
    }

    /// Has the Kernel run the hooks of one event, once: it is never asked again, whatever became
    /// of the answer. `over` stops them there.
    fn run_hooks(
        &self,
        id: &str,
        turn: usize,
        cwd: &Path,
        event: Value,
        limit: Duration,
        over: &dyn Fn() -> bool,
    ) -> Answer {
        // Numbers start again with each daemon, and that Kernel may have heard another one.
        static DAEMON: OnceLock<String> = OnceLock::new();
        let daemon = DAEMON.get_or_init(|| os::random_hex(8).unwrap_or_default());
        // The time to send it counts.
        let deadline = Instant::now() + limit;
        let (number, answer, call, client) = {
            let mut state = self.state.lock().unwrap();
            if over() {
                return Err(STOPPED.into());
            }
            let session = &state.sessions[id];
            // A new client can reach another Kernel after the probe. An older Kernel accepts
            // only a string here, so it cannot silently ignore the binding, even with no rules.
            let call = json!({"id": format!("{daemon}-{}", state.mcp.asked + 1),
                "policyDigest": self.org.digest()});
            let mut request = json!({"op": "hooksRun", "session": id, "call": call, "turn": turn,
                "cwd": cwd, "closed": session.offline, "event": event});
            if !session.origin.as_os_str().is_empty() {
                request["folder"] = json!(session.origin);
            }
            let client = state.mcp.writer.clone();
            let (number, answer) = state.mcp.ask(request).map_err(|error| why(&error))?;
            (number, answer, call, client)
        };
        let read = |answer: Answer| {
            let gave = answer.map_err(|error| match over() {
                true => STOPPED.to_owned(),
                false => why(&error),
            })?;
            // Stopped for its time, by nobody: as one that did not answer.
            if gave["stopped"] == true && !over() {
                self.keep_told(id, turn, &gave);
                return Err(NO_ANSWER.into());
            }
            Ok(gave)
        };
        // Once told to stop, it has a moment to say what it stopped.
        let mut last: Option<Instant> = None;
        let gone = loop {
            match answer.recv_timeout(Duration::from_millis(50)) {
                Ok(answer) => return read(answer),
                Err(RecvTimeoutError::Disconnected) => break NO_ANSWER,
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Its connection to the Kernel ends with it, and stops the hook there.
            if client
                .as_ref()
                .is_none_or(|client| client.strong_count() == 0)
            {
                break NO_CLIENT;
            }
            let now = Instant::now();
            match last {
                None if over() || now > deadline => {
                    let cancel = json!({"op": "hooksCancel", "session": id, "call": call});
                    self.state.lock().unwrap().mcp.cancel(number, cancel);
                    last = Some(now + STOPPING);
                }
                Some(last) if now > last => break NO_ANSWER,
                _ => {}
            }
        };
        // Taken already, its answer is on its way: what its client gave before it left, or before the
        // time was over, may be a refusal.
        let taken = (self.state.lock().unwrap().mcp.waiting)
            .remove(&number)
            .is_none();
        if taken && let Ok(answer) = answer.recv_timeout(STOPPING) {
            return read(answer);
        }
        Err(if over() { STOPPED } else { gone }.into())
    }

    /// What the Kernel says of the hooks, in its own words: in the journal, and in the thread when
    /// it has a line for it.
    fn keep_told(&self, id: &str, turn: usize, answer: &Value) {
        for one in answer["events"].as_array().into_iter().flatten() {
            if let Some(kind) = one["kind"].as_str() {
                self.keep(id, turn, kind, one["payload"].clone(), one["text"].as_str());
            }
        }
    }

    /// The Kernel could not run them: the journal has each time, the thread the first (`aloud`).
    fn say_unheard(&self, id: &str, turn: usize, which: Value, why: &str, aloud: bool) {
        let mut said = which;
        said["extension"] = Value::Null;
        said["error"] = json!(why);
        let text = format!("hooks of the extensions not run: {why}");
        self.keep(id, turn, RAN, said, aloud.then_some(&text));
    }

    /// Whether the thread of `id` was told that they did not run.
    fn heard_nothing(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        let mut events = state.sessions[id].turn_events.iter();
        events.any(|event| event["kind"] == RAN && event["payload"]["error"] == NO_ANSWER)
    }

    fn expect_hooks(&self, id: &str, turn: usize, count: u64) {
        let news = {
            let state = self.state.lock().unwrap();
            let mut events = state.sessions[id].turn_events.iter();
            let last = events.rfind(|event| event["kind"] == ALLOWED);
            match last.and_then(|event| event["payload"]["count"].as_u64()) {
                Some(known) => known != count,
                // The first word of this session: that there is none is worth keeping only against
                // what another one of the project last heard.
                None => count > 0 || state.expects_hooks(id),
            }
        };
        if news {
            self.keep(id, turn, ALLOWED, json!({"count": count}), None);
        }
    }

    /// Writes what the hooks add to the message where its runner reads it.
    fn give_context(
        &self,
        id: &str,
        turn: usize,
        run: &mut super::Turn,
        context: &str,
    ) -> std::io::Result<()> {
        let runs = self.state.lock().unwrap().sessions[id].runs.clone();
        let path = runs.join(format!("{turn}.hooks"));
        run.hooks_file = Some(path.clone());
        os::private(OpenOptions::new().write(true).create_new(true))
            .open(&path)
            .and_then(|mut file| file.write_all(context.as_bytes()))?;
        run.command.env(HOOKS_FILE, path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deleted_session_leaves_no_hook_answer_for_its_name() {
        let (mut session, _cleanup) = fixture_session("hook-delete");
        session.native_id.clear();
        let mut state = State::default();
        state.hooks_heard.insert("t".into(), json!("old"));
        state.sessions.insert("t".into(), session);
        let data = tempfile::tempdir().unwrap();
        let daemon = Arc::new(Daemon {
            org: Org::default(),
            data: data.path().canonicalize().unwrap(),
            state: Mutex::new(state),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        });
        let null = File::options().write(true).open("/dev/null").unwrap();
        let client = Arc::new(Writer::new(Output::Stdio(null)));
        daemon
            .request("harness_delete", &json!({"taskId": "t"}), &client)
            .unwrap();
        assert!(daemon.state.lock().unwrap().hooks_heard.is_empty());
    }

    /// Whatever ends the wait, its client gone or its time over, an answer that client already gave
    /// is read: a refusal that was received is never lost.
    #[test]
    fn an_answer_already_given_outlives_its_client_and_its_time() {
        for leaves in [true, false] {
            let (session, _cleanup) = fixture_session(&format!("hook-answer-{leaves}"));
            let sent = session.runs.join("requests");
            let output = Output::Stdio(File::create(&sent).unwrap());
            let mut client = Some(Arc::new(Writer::new(output)));
            let mut state = State::default();
            state.mcp.writer = client.as_ref().map(Arc::downgrade);
            let data = session.runs.clone();
            state.sessions.insert("t".into(), session);
            let daemon = Daemon {
                org: if leaves {
                    Org::under(r#"{"schema":1,"organization":"Example"}"#)
                } else {
                    Org::default()
                },
                data,
                state: Mutex::new(state),
                settled: Condvar::new(),
                ending: AtomicBool::new(false),
            };
            let limit = match leaves {
                true => COMMAND,
                false => Duration::ZERO,
            };
            thread::scope(|scope| {
                let event = json!({"kind": "before"});
                let asked = scope
                    .spawn(|| daemon.run_hooks("t", 1, Path::new("/"), event, limit, &|| false));
                // Its answer is on its way: `harness_mcp_reply` took the request.
                let taken = loop {
                    let first = daemon.state.lock().unwrap().mcp.waiting.drain().next();
                    match first {
                        Some((_, (answer, _))) => break answer,
                        None => thread::sleep(Duration::from_millis(5)),
                    }
                };
                client.as_ref().unwrap().settle(Duration::from_secs(1));
                let frames = fs::read_to_string(&sent).unwrap();
                let first: Value = serde_json::from_str(frames.lines().next().unwrap()).unwrap();
                let call = &first["event"]["request"]["call"];
                assert!(call["id"].is_string());
                assert_eq!(daemon.org.digest().is_some(), leaves);
                assert_eq!(call.get("policyDigest"), Some(&json!(daemon.org.digest())));
                if leaves {
                    drop(client.take());
                }
                thread::sleep(match leaves {
                    true => Duration::from_millis(300),
                    false => STOPPING + Duration::from_millis(300),
                });
                let _ = taken.send(Ok(json!({"refused": {"reason": "no push today"}})));
                let gave = asked.join().unwrap();
                assert_eq!(
                    gave.map(|gave| gave["refused"]["reason"].clone()),
                    Ok(json!("no push today")),
                    "the client leaves: {leaves}"
                );
            });
        }
    }
}
