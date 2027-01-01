//! A session that goes on in a conversation of the machine's own Claude Code or Codex
//! (`nativeImport` of `harness_start`), as on the Kernel (`docs/agents/native-import.md`): found by
//! its id in the CLI's history, checked here on the bytes read once, kept with the session, and
//! taken by one session at a time. The runs then use that copy (`crate::import`).

use super::*;
use crate::conversation::{self, Belongs, Unread};
use orcharness_rpc::native_import::{
    ImportProvider, MAX_SOURCE_BYTES, NativeImport, NativeImportAnswer, NativeImportCapabilities,
    NativeImportCheck, NativeImportProvider, NativeImportReady, NativeImportRefusal as Code,
    NativeImportRefused, NativeImportStartRefused,
};

/// The copy, in the session's folder.
const FILE: &str = "import.jsonl";
const BOUND: &str = "This session goes on in an imported conversation, which only its own engine \
    and account can read: start a new session for another one";
const LOST: &str =
    "Another session goes on in the conversation imported here since: nothing was sent";

/// A conversation that passed every check.
pub(super) struct Import {
    /// Kept in the session's record: ids and digests, never its text nor an address.
    pub(super) record: Value,
    bytes: Vec<u8>,
}

/// What tells a conversation: its CLI and its id there.
pub(super) type Key = (String, String);

fn key(record: &Value) -> Key {
    let text = |name: &str| record[name].as_str().unwrap_or_default().to_owned();
    (text("provider"), text("externalId"))
}

/// A damaged session can have lost its import fields while the saved copy remains.
pub(super) fn verifiable(runs: &Path, record: &Value) -> bool {
    if record.is_null() {
        return matches!(fs::symlink_metadata(runs.join(FILE)), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    }
    let (provider, id) = key(record);
    matches!(provider.as_str(), "claude" | "codex") && !id.is_empty()
}

fn refused<T>(code: Code, reason: impl Into<String>) -> Result<T, NativeImportRefused> {
    Err(NativeImportRefused::new(code, reason))
}

fn taken(task: String) -> NativeImportRefused {
    NativeImportRefused {
        task_id: Some(task),
        ..NativeImportRefused::new(
            Code::AlreadyAdopted,
            "a session goes on in this conversation already",
        )
    }
}

pub(super) fn capabilities() -> NativeImportCapabilities {
    NativeImportCapabilities {
        native_import_protocol: Some(1),
        native_import_providers: [ImportProvider::Claude, ImportProvider::Codex]
            .map(NativeImportProvider::resumable)
            .into(),
    }
}

/// Finds the conversation and checks it for a session in `project`, on `engine` and its `login`.
fn verify(
    asked: &NativeImport,
    project: &Path,
    engine: &str,
    login: &Login,
) -> Result<Import, NativeImportRefused> {
    let provider = asked.provider.as_str();
    if engine != engine_name(Some(provider)).unwrap_or_default() {
        return refused(
            Code::EngineUnsupported,
            format!("only {provider} goes on in a {provider} conversation: choose that engine"),
        );
    }
    let home = crate::import::user_home().unwrap_or_default();
    let (id, revision) = (&asked.external_id, &asked.revision);
    let read = match asked.provider {
        ImportProvider::Claude => conversation::claude(
            &home.join(".claude/projects"),
            id,
            revision,
            MAX_SOURCE_BYTES,
        ),
        ImportProvider::Codex => {
            conversation::codex(&home.join(".codex"), id, revision, MAX_SOURCE_BYTES)
                .and_then(|read| conversation::codex_items(&read.bytes).map(|_| read))
        }
    };
    let read = read.map_err(|unread| match unread {
        Unread::NotFound => NativeImportRefused::new(
            Code::NotFound,
            "the CLI's history on this machine no longer has this conversation",
        ),
        Unread::Changed => NativeImportRefused::new(
            Code::SourceChanged,
            "this conversation changed since it was imported: import it again",
        ),
        Unread::Unreadable(why) => NativeImportRefused::new(
            Code::SourceUnreadable,
            format!("this conversation cannot be taken in: {why}"),
        ),
    })?;
    if !conversation::held_within(&read.origin, project) {
        return refused(
            Code::OtherProject,
            "this conversation was held in another folder than this project",
        );
    }
    let account = match asked.provider {
        ImportProvider::Claude => crate::import::claude_owner(login.home.as_deref()),
        ImportProvider::Codex => crate::native::codex_owner(login.home.as_deref()),
    };
    match read.belongs_to(account.as_ref()) {
        Belongs::Yes => {}
        Belongs::No => {
            return refused(
                Code::OtherAccount,
                "this conversation belongs to another account than the one signed in",
            );
        }
        Belongs::Unknown => {
            return refused(
                Code::AccountUnverified,
                "nothing proves that this conversation belongs to the account signed in",
            );
        }
    }
    let binding = account
        .map(|account| account.binding(provider))
        .unwrap_or_default();
    if asked
        .account_binding
        .as_ref()
        .is_some_and(|expected| *expected != binding)
    {
        return refused(
            Code::OtherAccount,
            "the account signed in is not the expected one any more",
        );
    }
    Ok(Import {
        record: json!({"provider": provider, "externalId": id, "revision": revision,
            "origin": read.origin, "account": binding, "costUsd": read.cost_usd}),
        bytes: read.bytes,
    })
}

fn project(params: &Value) -> Result<PathBuf, String> {
    let path = params["repo"]
        .as_str()
        .filter(|path| !path.trim().is_empty());
    let path = path.ok_or("an imported conversation goes on in its project: repo is missing")?;
    fs::canonicalize(path).map_err(|error| error.to_string())
}

#[test]
fn quarantine_keeps_the_import_until_its_record_says_it_was_lost() {
    let (mut session, _guard) = fixture_session("import-held");
    let data = session.runs.parent().unwrap();
    session.state = "running";
    session.turns = 1;
    let receipt = json!({"provider":"codex","externalId":"thread"});
    let key = key(&receipt);
    session.import = Some(receipt);
    session.save("owner").unwrap();
    fs::write(session.runs.join(FILE), "{}\n").unwrap();
    fs::write(session.runs.join("1.jsonl"), "broken\n").unwrap();
    let state = read_sessions(data).unwrap();
    assert!(state.sessions.is_empty());
    assert_eq!(
        state.import_holder(&key).unwrap(),
        Some(("owner".into(), true))
    );
    assert_eq!(
        state
            .import_holder(&("codex".into(), "other".into()))
            .unwrap(),
        None
    );
    session.import.as_mut().unwrap()["lost"] = json!(true);
    session.save("owner").unwrap();
    assert_eq!(
        read_sessions(data).unwrap().import_holder(&key).unwrap(),
        None
    );
    fs::write(session.runs.join("session.json"), "{").unwrap();
    assert!(read_sessions(data).unwrap().import_holder(&key).is_err());
    write_test_journal(&session.runs.join("1.jsonl"), &[json!({"role":"sent"})]);
    for damaged in ["{}", r#"{"nativeImport":{}}"#] {
        fs::write(session.runs.join("session.json"), damaged).unwrap();
        assert!(read_sessions(data).unwrap().import_holder(&key).is_err());
    }
    fs::remove_file(session.runs.join(FILE)).unwrap();
    fs::write(session.runs.join("session.json"), "{}").unwrap();
    assert_eq!(
        read_sessions(data).unwrap().import_holder(&key).unwrap(),
        None
    );
}

impl State {
    /// The session that has this conversation, and whether it goes on in it: its first message may
    /// have left, or may still. Otherwise another one may take it.
    fn import_holder(&self, key: &Key) -> Result<Option<(String, bool)>, String> {
        for session in &self.aside {
            let unknown = "Cannot verify imported conversations while a Bash session is unreadable";
            let record = session.import.as_ref().ok_or(unknown)?;
            if !record.is_null() && record["lost"] != true && self::key(record) == *key {
                return Ok(Some((session.task.clone().ok_or(unknown)?, true)));
            }
        }
        let making = self
            .making
            .iter()
            .find(|(_, making)| making.import.as_ref() == Some(key));
        if let Some((task, _)) = making {
            return Ok(Some((task.clone(), true)));
        }
        let mut sessions = self.sessions.iter();
        let Some((task, session)) = sessions.find(|(_, session)| {
            let record = session.import.as_ref();
            record.is_some_and(|record| record["lost"] != true && self::key(record) == *key)
        }) else {
            return Ok(None);
        };
        if session.state == "running" {
            return Ok(Some((task.clone(), true)));
        }
        for turn in 1..=session.turns {
            if sent_evidence(&session.runs.join(format!("{turn}.jsonl")))? {
                return Ok(Some((task.clone(), true)));
            }
        }
        Ok(Some((task.clone(), false)))
    }

    /// The start of `task`, under way, takes the conversation: the others are refused from then on.
    fn take_import(
        &mut self,
        task: &str,
        import: &Import,
    ) -> Result<Option<NativeImportRefused>, String> {
        let key = key(&import.record);
        match self.import_holder(&key)? {
            Some((holder, true)) if holder != task => return Ok(Some(taken(holder))),
            Some((holder, false)) => {
                // It never sent anything: it loses it for good, on the disk first.
                let session = self.sessions.get_mut(&holder).expect("the holder found");
                if let Some(record) = &mut session.import {
                    record["lost"] = json!(true);
                }
                session.save(&holder).map_err(|error| error.to_string())?;
            }
            _ => {}
        }
        let making = self.making.get_mut(task).ok_or("Unknown Bash start")?;
        making.import = Some(key);
        Ok(None)
    }
}

impl Daemon {
    /// `harness_native_import_check`: reads, and starts nothing.
    pub(super) fn import_check(&self, params: &Value) -> Answer {
        let call: NativeImportCheck =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        call.native_import.validate()?;
        let asked = &call.native_import;
        let key = (
            asked.provider.as_str().to_owned(),
            asked.external_id.clone(),
        );
        if let Some((task, true)) = self.state.lock().unwrap().import_holder(&key)? {
            return Ok(json!(NativeImportAnswer::Refused(taken(task))));
        }
        let engine = engine_name(Some(&call.engine))?;
        let login = Login::asked(params, &engine)?.unwrap_or_default();
        let answer = match verify(asked, &project(params)?, &engine, &login) {
            Ok(import) => NativeImportAnswer::Ready(NativeImportReady {
                origin: import.record["origin"].as_str().unwrap_or_default().into(),
                account_binding: import.record["account"].as_str().unwrap_or_default().into(),
                source_bytes: import.bytes.len() as u64,
            }),
            Err(refused) => NativeImportAnswer::Refused(refused),
        };
        Ok(json!(answer))
    }

    /// The conversation the start of `task` asks for, checked and its own until its answer left.
    /// `Err(Ok)`: what the client reads instead of a session.
    pub(super) fn import_asked(
        &self,
        task: &str,
        params: &Value,
        engine: Option<&str>,
        keyed: bool,
    ) -> Result<Option<Import>, Answer> {
        if params["nativeImport"].is_null() {
            return Ok(None);
        }
        let refuse = |native_import_refused| {
            Err(Ok(json!(NativeImportStartRefused {
                native_import_refused
            })))
        };
        let checked = (|| {
            let asked: NativeImport = serde_json::from_value(params["nativeImport"].clone())
                .map_err(|error| error.to_string())?;
            asked.validate()?;
            if !keyed || asked.account_binding.is_none() {
                return Err(
                    "nativeImport needs an idempotencyKey, and the accountBinding that \
                     harness_native_import_check gives"
                        .to_owned(),
                );
            }
            let engine = engine.unwrap_or(ENGINE);
            let login = Login::asked(params, engine)?.unwrap_or_default();
            let key = (
                asked.provider.as_str().to_owned(),
                asked.external_id.clone(),
            );
            // Its session to open instead, whatever became of the conversation or the account.
            if let Some((holder, true)) = self.state.lock().unwrap().import_holder(&key)? {
                return Ok(Err(taken(holder)));
            }
            let import = match verify(&asked, &project(params)?, engine, &login) {
                Ok(import) => import,
                Err(refused) => return Ok(Err(refused)),
            };
            let refused = self.state.lock().unwrap().take_import(task, &import)?;
            Ok(refused.map_or(Ok(import), Err))
        })();
        match checked {
            Ok(Ok(import)) => Ok(Some(import)),
            Ok(Err(refused)) => refuse(refused),
            Err(error) => Err(Err(error)),
        }
    }
}

impl Import {
    /// Kept in the session's folder, just made, before anything of it runs.
    pub(super) fn keep(&self, runs: &Path) -> Result<(), String> {
        let write = || {
            let mut file = os::private(OpenOptions::new().write(true).create_new(true))
                .open(runs.join(FILE))?;
            file.write_all(&self.bytes)?;
            file.sync_all()
        };
        write().map_err(|error| format!("imported conversation not kept: {error}"))
    }
}

impl Session {
    /// Whether a message may go in the conversation it was started for.
    pub(super) fn import_holds(&self, switching: bool) -> Result<(), String> {
        match &self.import {
            Some(record) if record["lost"] == true => Err(LOST.into()),
            Some(_) if switching && self.history.fresh_turn.is_none() => Err(BOUND.into()),
            _ => Ok(()),
        }
    }

    /// The copy a new conversation of its engine starts from; none once the user asked for a fresh
    /// one. An engine that has its own already goes on in that.
    pub(super) fn import_file(&self) -> Option<PathBuf> {
        let kept = self.import.is_some() && !self.resumable && self.history.fresh_turn.is_none();
        kept.then(|| self.runs.join(FILE))
    }

    /// What the conversation had cost when it was imported: Claude Code counts from there.
    pub(super) fn import_cost(&self) -> Option<f64> {
        let record = self
            .import
            .as_ref()
            .filter(|_| self.history.fresh_turn.is_none())?;
        record["costUsd"].as_f64()
    }
}
