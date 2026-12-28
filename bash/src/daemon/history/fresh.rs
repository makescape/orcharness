//! A new provider conversation at message admission. Earlier turns remain visible,
//! but only the suffix starting at the latest boundary can cross into an engine.
use super::*;
use orcharness_rpc::session::FreshContextGuard;

const UNSUPPORTED: &str = "This Bash session cannot safely start a fresh Claude conversation.";
const INVALID_REQUEST: &str = "A fresh Bash conversation needs an explicit text message, the same engine and account, and a verified session.";

pub(in crate::daemon) fn fresh_request(params: &Value) -> Result<FreshContextGuard, String> {
    // Unlike ordinary send, never silently ignore a new kind of input, e.g. a
    // provider-specific continuation, tool origin or an automatic message.
    let fields = params.as_object().ok_or(INVALID_REQUEST)?;
    if fields.keys().any(|name| {
        !matches!(
            name.as_str(),
            "taskId"
                | "expectedTurn"
                | "expectedCreated"
                | "expectedCreatedMs"
                | "expectedConversationRevision"
                | "idempotencyKey"
                | "engine"
                | "account"
                | "accountHome"
                | "permissionMode"
                | "model"
                | "effort"
                | "fast"
                | "consigne"
                | "attachments"
                | "attended"
                | "npmRegistry"
                | "measureTurnChanges"
                | "codeMode"
        )
    }) || params["engine"] != ENGINE
        || params["attended"] != true
        || params["idempotencyKey"].is_null()
        || !params["consigne"].as_str().is_some_and(|text| {
            !text.trim().is_empty()
                && !text.trim_start().starts_with(['/', '!'])
                && !text.contains('\0')
        })
        || fields
            .get("attachments")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
        || number(&params["expectedConversationRevision"]).is_none()
    {
        return Err(INVALID_REQUEST.into());
    }
    serde_json::from_value(json!({
        "expectedTurn":params["expectedTurn"], "expectedCreated":params["expectedCreated"],
        "expectedCreatedMs":params["expectedCreatedMs"]
    }))
    .map_err(|_| INVALID_REQUEST.to_owned())
}

#[test]
fn fresh_only_takes_plain_text() {
    let mut call = json!({
        "attended":true, "engine":ENGINE, "idempotencyKey":"fresh-only",
        "expectedTurn":2, "expectedConversationRevision":0,
        "expectedCreated":1, "expectedCreatedMs":42,
        "consigne":"Describe /clear and ! in a single sentence."
    });
    assert!(fresh_request(&call).is_ok());
    for rejected in ["  /clear", "\n !example", "  ", "\u{0000}"] {
        call["consigne"] = json!(rejected);
        assert!(fresh_request(&call).is_err());
    }
}

impl Daemon {
    /// Called under the same lock as admission, before staging files or preparing
    /// a process. A replay was already acknowledged using the original request.
    pub(in crate::daemon) fn fresh_identity(
        &self,
        state: &State,
        id: &str,
        params: &Value,
        guard: &FreshContextGuard,
    ) -> Result<String, String> {
        let session = state.sessions.get(id).ok_or("Unknown Bash session")?;
        if state.shutdown
            || self.ending.load(Ordering::Acquire)
            || !matches!(session.state, "closed" | "idle")
            || state.is_making(id)
            || state.titles.get(id).is_some_and(title::Job::pending)
            || state
                .cards
                .values()
                .any(|pending| pending.card["taskId"] == id)
        {
            return Err("The Bash session is busy. Try again shortly.".into());
        }
        let history = &session.history;
        if guard.expected_turn == 0
            || session.turns != guard.expected_turn as usize
            || guard.expected_created <= 0
            || guard.expected_created_ms <= 0
            || session.created != guard.expected_created as u64
            || session.created_ms != guard.expected_created_ms as u64
            || number(&params["expectedConversationRevision"]) != Some(history.revision)
            || !session
                .entries
                .last()
                .is_some_and(|row| row["turn"] == guard.expected_turn)
        {
            return Err(CHANGED.into());
        }
        if !history.enabled
            || history.blocked
            || history.pending
            || !history.redo.is_empty()
            || !session.resumable
            || !history.matches(session, id)
            || !session
                .original_start(guard.expected_turn)
                .is_some_and(|row| {
                    row["taskId"] == id
                        && row["payload"]["repo"].as_str() == session.folder.to_str()
                })
            || !session.copies_clear()
            || !files::verified_root(session, &self.data)
        {
            return Err(UNSUPPORTED.into());
        }
        let account = &params["account"];
        if (account.is_null() && session.login.account.is_some())
            || (!account.is_null() && account != session.login.id())
            || (!params["accountHome"].is_null()
                && params["accountHome"] != json!(session.login.home))
            || session
                .login
                .home
                .as_deref()
                .is_some_and(|home| !home.is_dir())
            || (session.state != "closed" && params.get("codeMode").is_some())
        {
            return Err(INVALID_REQUEST.into());
        }
        fresh_native_id(state)
    }
}

impl Session {
    /// Once the user switches engine or account the editable projection ends.
    /// Keep a check on its replacement so a damaged record cannot substitute an
    /// older native session or text on the next resume.
    pub(in crate::daemon) fn fresh_handoff(&self, task: &str, first: u32) -> String {
        fork::digest(
            json!([
                task,
                self.created,
                self.created_ms,
                first,
                self.engine,
                self.login.id(),
                self.login.home,
                self.native_id,
                self.active_handoff
            ])
            .to_string(),
        )
    }

    /// All transcript readers still see the complete timeline. Only inputs to
    /// later turns (including a fork or a change of engine) use this slice.
    pub(in crate::daemon) fn context_entries(&self) -> &[Value] {
        match self.history.fresh_turn {
            None => &self.entries,
            Some(first) => {
                let at = self
                    .entries
                    .iter()
                    .position(|row| number(&row["turn"]).is_some_and(|n| n >= first));
                at.map_or(&[], |at| &self.entries[at..])
            }
        }
    }
}

impl History {
    pub(in crate::daemon) fn start_fresh(&mut self, turn: usize) -> Result<(), String> {
        self.revision = self.revision.checked_add(1).ok_or(INVALID)?;
        self.fresh_turn = Some(u32::try_from(turn).map_err(|_| INVALID)?);
        Ok(())
    }
}
