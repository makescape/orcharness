//! An independent Claude conversation, in the same verified project. Only quoted
//! visible messages cross the boundary. Neither the source nor the project is written.
use super::*;
use orcharness_rpc::conversation_fork::{
    ConversationFork as Call, ConversationForkLookup, ConversationForkReceipt as ReceiptOfFork,
    ConversationForkResult as ReplyOfFork, SharedFiles,
};
use orcharness_rpc::methods::CONVERSATION_FORK_RECEIPT;
use sha2::{Digest, Sha256};

pub(super) const EVENT: &str = "conversation.forked";
const WRONG: &str = "Cannot verify the original Bash conversation or its shared project.";

pub(super) fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The small private reservation outlives deletion. It contains only digests, no
/// prompt, account, path or native identifier. Never replace a reservation on retry.
fn reservation(data: &Path, key: &str) -> PathBuf {
    data.join(format!(".conversation-fork-{key}"))
}

fn read(data: &Path, key: &str) -> Result<Option<Value>, String> {
    let path = reservation(data, key);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(meta) if meta.is_file() && meta.len() < 1024 => {
            let bytes = fs::read(path).map_err(|_| WRONG)?;
            serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| WRONG.into())
        }
        _ => Err(WRONG.into()),
    }
}

fn reserve(data: &Path, key: &str, value: &Value) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(data)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(reservation(data, key))?;
    os::sync_dir(data)
}

fn scope(source: &str, child: &str) -> String {
    digest(json!([source, child]).to_string())
}

#[derive(Clone)]
pub(super) struct Origin {
    source: String,
    created: u64,
    created_ms: u64,
    revision: u32,
    top: u32,
    pub(super) anchor: u32,
    key: String,
    request: String,
    pub(super) quoted: String,
}

impl Origin {
    pub(super) fn record(&self) -> Value {
        json!({
            "source":self.source, "created":self.created, "createdMs":self.created_ms,
            "revision":self.revision, "top":self.top, "anchor":self.anchor,
            "key":self.key, "request":self.request, "quoted":self.quoted
        })
    }

    fn proof(&self, child: &Session, id: &str) -> Value {
        let binding = json!([
            self.record(),
            id,
            child.created,
            child.created_ms,
            child.runs.file_name().and_then(|name| name.to_str()),
            child.engine,
            child.login.id(),
            child.login.home,
            child.folder,
            child.folder_identity
        ]);
        json!({"scope":scope(&self.source,id),"request":self.request,"binding":digest(binding.to_string())})
    }

    pub(super) fn open(child: &Session, id: &str, value: &Value) -> Option<Self> {
        let origin = Self {
            source: value["source"].as_str()?.into(),
            created: value["created"].as_u64()?,
            created_ms: value["createdMs"].as_u64()?,
            revision: number(&value["revision"])?,
            top: number(&value["top"])?,
            anchor: number(&value["anchor"])?,
            key: value["key"].as_str()?.into(),
            request: value["request"].as_str()?.into(),
            quoted: value["quoted"].as_str()?.into(),
        };
        if origin.key.len() != 32
            || !origin.key.bytes().all(|b| b.is_ascii_hexdigit())
            || origin.quoted.len() > 48_000
            || child.base.is_some()
            || child.folder != child.origin
            || read(child.runs.parent()?, &origin.key).ok()?? != origin.proof(child, id)
        {
            return None;
        }
        Some(origin)
    }

    fn receipt(&self, child: &Session, id: &str) -> Result<ReceiptOfFork, String> {
        child.sync_edit()?;
        Ok(ReceiptOfFork {
            task_id: id.into(),
            source: self.source.clone(),
            anchor_turn: self.anchor,
            source_revision: self.revision,
            source_top: self.top,
            source_created: self.created,
            source_created_ms: self.created_ms,
            created: child.created,
            created_ms: child.created_ms,
            repo: child.origin.to_str().ok_or(WRONG)?.into(),
            engine: child.engine.clone(),
            account: child.login.id().into(),
            conversation_history_revision: 0,
            files: SharedFiles::Shared,
            conversation: TurnConversation::Recap,
        })
    }
}

impl Session {
    pub(super) fn original_shared_folder(&self) -> bool {
        self.base.is_none()
            && self.folder == self.origin
            && self.origin.is_absolute()
            && self
                .folder_identity
                .as_ref()
                .is_some_and(|id| files::fingerprint(&self.folder).as_ref() == Some(id))
    }

    /// The banner belongs to the view, not to the append-only physical turns.
    pub(in crate::daemon) fn with_origin(&self) -> Value {
        let mut rows = self.transcript();
        if let Some(origin) = &self.history.origin
            && let Some(entries) = rows.as_array_mut()
        {
            let mut line = notice(EVENT, 0, &json!(origin.anchor.to_string()));
            line["tsMs"] = json!(self.created_ms);
            // Older clients still see the number alone. Never put the origin
            // record, idempotency key or quoted context into a transcript.
            if let Some(event) = self.turn_events.first().filter(|e| e["kind"] == EVENT) {
                line["forkSource"] = json!({
                    "taskId":event["taskId"], "source":origin.source, "anchorTurn":origin.anchor,
                    "created":self.created, "createdMs":self.created_ms,
                    "sourceCreated":origin.created, "sourceCreatedMs":origin.created_ms,
                });
            }
            entries.insert(0, line);
        }
        rows
    }

    /// A failed or interrupted answer is not a final reply. Take only the prefix
    /// that is still visible, replacing attachment paths by the original editor text.
    fn quoted_through(&self, call: &Call) -> Option<String> {
        let entries = self.context_entries();
        let end = entries
            .iter()
            .rposition(|row| row["turn"] == call.anchor_turn)?;
        let last = &entries[end];
        let reply = last["content"][0]["text"].as_str()?;
        if last["role"] != "assistant"
            || last["content"][0]["type"] != "text"
            || reply.trim().is_empty()
            || digest(reply) != call.response_digest
            || self
                .turn_events
                .iter()
                .any(|e| e["turn"] == call.anchor_turn && e["kind"] == "turn.failed")
        {
            return None;
        }
        let mut messages = Vec::new();
        for group in entries[..=end].chunk_by(|a, b| a["turn"] == b["turn"]) {
            let turn = number(&group[0]["turn"])?;
            messages.push(("user", self.original_prompt(turn)?));
            for row in &group[1..] {
                let content = &row["content"][0];
                if content["type"] == "text"
                    && let Some(text) = content["text"].as_str()
                {
                    match row["role"].as_str() {
                        Some("assistant") => messages.push(("assistant", text)),
                        Some("user") if self.confirmed_guide(turn, text) => {
                            messages.push(("user", text))
                        }
                        _ => {}
                    }
                }
            }
        }
        let quoted =
            projection::bounded(messages.into_iter().map(|(r, t)| projection::quote(r, t)));
        quoted
            .ends_with(&projection::quote("assistant", reply))
            .then_some(quoted)
    }

    fn confirmed_guide(&self, turn: u32, text: &str) -> bool {
        self.turn_events.iter().any(|guide| {
            guide["kind"] == "turn.steered"
                && guide["turn"] == turn
                && guide["payload"]["text"] == text
                && self.turn_events.iter().any(|event| {
                    event["turn"] == turn
                        && event["kind"] == "turn.steer_confirmed"
                        && event["payload"]["messageSeq"] == guide["seq"]
                })
        })
    }
}

impl Daemon {
    pub(in crate::daemon) fn conversation_fork(&self, method: &str, params: &Value) -> Answer {
        let source = task_id(params)?;
        let key = admission::Asked::read(method, params)?.ok_or("Missing conversation fork key")?;
        let (id, call) = if method == CONVERSATION_FORK_RECEIPT {
            let lookup: ConversationForkLookup =
                serde_json::from_value(params.clone()).map_err(|_| INVALID)?;
            (lookup.fork_id, None)
        } else {
            let call: Call = serde_json::from_value(params.clone()).map_err(|_| INVALID)?;
            (call.fork_id.clone(), Some(call))
        };
        if id == source || id.is_empty() || id.len() > 128 || id.trim() != id {
            return Err(INVALID.into());
        }
        let mut state = self.state.lock().unwrap();
        if let Some(known) = read(&self.data, &key.key)? {
            if known["scope"] != scope(source, &id)
                || (call.is_some() && known["request"] != key.request)
            {
                return Err(admission::USED.into());
            }
            if let Some(child) = state.sessions.get(&id)
                && let Some(origin) = &child.history.origin
                && origin.key == key.key
                && origin.proof(child, &id) == known
            {
                return Ok(json!(ReplyOfFork::Done(origin.receipt(child, &id)?)));
            }
            return Ok(json!(ReplyOfFork::Retired));
        }
        let Some(call) = call else {
            return Ok(json!(ReplyOfFork::None));
        };
        let session = state.sessions.get(source).ok_or("Unknown Bash session")?;
        if state.shutdown
            || self.ending.load(Ordering::Acquire)
            || state.is_making(source)
            || state.is_making(&id)
            || state.sessions.contains_key(&id)
            || state.held_task(&id)
            || session.state == "running"
            || state.titles.get(source).is_some_and(title::Job::pending)
            || state
                .cards
                .values()
                .any(|pending| pending.card["taskId"] == source)
        {
            return refused(
                Code::Busy,
                "A session is busy or the destination is already used.",
                None,
            );
        }
        let history = &session.history;
        session.sync_edit()?;
        if !history.enabled
            || history.blocked
            || history.origin.is_some()
            || !history.matches(session, source)
            || !session.copies_clear()
            || !session.original_shared_folder()
            // Its copy would have a way out.
            || session.offline
            || session.runs.parent() != Some(&self.data)
            || validate_project(&session.folder, &self.data).is_err()
            || session
                .login
                .home
                .as_deref()
                .is_some_and(|home| !home.is_dir())
        {
            return refused(Code::Unsupported, WRONG, None);
        }
        let turns = projection::turns(&session.entries);
        let selected = session.created > 0
            && session.created_ms > 0
            && session.created == call.expected_created
            && session.created_ms == call.expected_created_ms
            && session.folder_identity.as_ref() == Some(&call.expected_folder_identity)
            && history.revision == call.expected_revision
            && call.anchor_turn > 0
            && turns.last() == Some(&call.expected_turn)
            && turns.contains(&call.anchor_turn);
        let Some(quoted) = selected.then(|| session.quoted_through(&call)).flatten() else {
            return refused(Code::TopChanged, CHANGED, turns.last().copied());
        };
        let native_id = fresh_native_id(&state)?;
        let created = state.sequence.checked_add(1).ok_or(INVALID)?;
        let seq = created.checked_add(1).ok_or(INVALID)?;
        let created_ms = now_millis();
        let origin = Origin {
            source: source.into(),
            created: session.created,
            created_ms: session.created_ms,
            revision: history.revision,
            top: call.expected_turn,
            anchor: call.anchor_turn,
            key: key.key,
            request: key.request,
            quoted,
        };
        let child = Session {
            retention: Default::default(),
            code_mode: false,
            folder: session.folder.clone(),
            folder_identity: session.folder_identity.clone(),
            managed: None,
            origin: session.origin.clone(),
            base: None,
            start: None,
            engine: session.engine.clone(),
            runs: self.data.join(&native_id),
            native_id,
            active_handoff: None,
            history: projection::forked(origin.clone()),
            model: session.model.clone(),
            effort: session.effort.clone(),
            fast: None,
            // A restart before the first message must not select an inherited
            // or profile-wide write mode. Each resume still needs an explicit mode.
            mode: Some("plan".into()),
            login: session.login.clone(),
            title: None,
            entries: Vec::new(),
            usage: Vec::new(),
            turns: 0,
            created,
            created_ms,
            turn_events: vec![
                json!({"taskId":id, "kind":EVENT, "seq":seq, "tsMs":created_ms,
                "payload":{"anchorTurn":origin.anchor, "files":"shared"}}),
            ],
            resumable: false,
            state: "closed",
            mcp_grants: Vec::new(),
            stopping: Default::default(),
            taken_ports: None,
            import: None,
            // A right given to one session, never inherited (the Kernel's forks too).
            roots: Vec::new(),
            leaving: None,
            offline: false,
        };
        let proof = origin.proof(&child, &id);
        reserve(&self.data, &origin.key, &proof).map_err(|_| WRONG)?;
        os::private_dir(&mut DirBuilder::new())
            .create(&child.runs)
            .map_err(|_| WRONG)?;
        let save = || {
            os::sync_dir(&self.data)?;
            if !child.original_shared_folder() {
                return Err(std::io::Error::other(WRONG));
            }
            child.save(&id)
        };
        let created = crate::audit::Entry::new("session.created").session(&id);
        if let Err(refusal) = self.org.write(created.project(&child.folder)) {
            let _ = fs::remove_dir(&child.runs);
            return Err(refusal.into());
        }
        if save().is_err() {
            let _ = fs::remove_dir(&child.runs);
            return Err(WRONG.into());
        }
        state.sequence = seq;
        let child = state.sessions.entry(id.clone()).or_insert(child);
        Ok(json!(ReplyOfFork::Done(origin.receipt(child, &id)?)))
    }
}

#[test]
fn quarantine_checks_the_fork_reservation_before_the_destination() {
    use orcharness_rpc::methods::FORK_CONVERSATION;

    let (source, _guard) = fixture_session("fork-reservation");
    let data = source.runs.parent().unwrap();
    source.save("source").unwrap();
    let child = data.join("child");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("session.json"), r#"{"taskId":"child"}"#).unwrap();
    let mut call = json!({"taskId":"source","forkId":"child","idempotencyKey":"used",
        "anchorTurn":1,"expectedTurn":1,"expectedRevision":0,"expectedCreated":1,
        "expectedCreatedMs":1,"expectedFolderIdentity":"folder",
        "responseDigest":"reply","files":"shared"});
    let key = admission::Asked::read(FORK_CONVERSATION, &call)
        .unwrap()
        .unwrap();
    let proof = json!({"scope":scope("source","child"),"request":key.request});
    reserve(data, &key.key, &proof).unwrap();
    let daemon = Arc::new(Daemon {
        org: Default::default(),
        data: data.into(),
        state: Mutex::new(read_sessions(data).unwrap()),
        settled: Condvar::new(),
        ending: AtomicBool::new(false),
    });
    let writer = Arc::new(Writer::new(Output::Stdio(tempfile::tempfile().unwrap())));
    let fork = |params: &Value| daemon.request(FORK_CONVERSATION, params, &writer);
    let lookup = json!({"taskId":"source","forkId":"child","idempotencyKey":"used"});
    let receipt = daemon
        .request(CONVERSATION_FORK_RECEIPT, &lookup, &writer)
        .unwrap();
    assert_eq!(receipt["status"], "retired");
    assert_eq!(fork(&call).unwrap(), receipt);
    call["anchorTurn"] = json!(2);
    assert_eq!(fork(&call).unwrap_err(), admission::USED);
    call["idempotencyKey"] = json!("fresh");
    assert_eq!(fork(&call).unwrap()["code"], "busy");
}
