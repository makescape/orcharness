//! A session that goes on in a conversation held in the machine's own Claude Code or Codex
//! (`nativeImportProtocol`): what the host checks by itself before it starts one, and once
//! per conversation.
//!
//! The client says which conversation it read, and nothing of where it is. The host finds
//! it by its id in the CLI's history, reads its file once, and checks on these bytes the
//! digest, the folder it was held in and the account it names, against the account the
//! session's engine is signed in with now. The same bytes are then kept for the engine
//! (`Harness::keep_adopted`): the original is never opened for writing, nor given to it.
//!
//! See `docs/agents/native-import.md`.
use crate::attachments::RequestIdentity;
use crate::engines::{self, AccountId, EngineChoice};
use crate::hub::TaskState;
use crate::providers::{Bound, InstanceId};
use crate::session::Session;
use crate::HarnessHost;
use orcharness_kernel_core::conversation::{self, Belongs, Conversation, Owner, Unread};
use orcharness_kernel_core::flags::{Flag, Flags};
use orcharness_kernel_core::Harness;
use orcharness_kernel_engine_claude::accounts::{account_dir, AccountId as ClaudeAccount};
use orcharness_kernel_engine_claude::engine::conversation_account as claude_owner;
use orcharness_kernel_engine_codex::auth::cli_home as codex_home;
use orcharness_kernel_engine_codex::engine::conversation_account as codex_owner;
use orcharness_kernel_store::journal::Adoption;
use orcharness_rpc::native_import::{
    ImportProvider, NativeImport, NativeImportAnswer, NativeImportCapabilities, NativeImportCheck,
    NativeImportProvider, NativeImportReady, NativeImportRefusal as Code, NativeImportRefused,
    NativeImportStartRefused, MAX_SOURCE_BYTES,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

const RUNTIME: &str = "the experimental loop (runtime.context) keeps the conversation itself: \
    turn it off to go on in an imported one";

/// What `harness_status` says of each provider.
pub(crate) fn capabilities(flags: &Flags) -> NativeImportCapabilities {
    let runtime = flags.on(Flag::RuntimeContext);
    let offer = |provider| match runtime {
        true => NativeImportProvider::unsupported(provider, RUNTIME),
        false => NativeImportProvider::resumable(provider),
    };
    NativeImportCapabilities {
        native_import_protocol: Some(1),
        native_import_providers: vec![offer(ImportProvider::Claude), offer(ImportProvider::Codex)],
    }
}

/// The CLI a conversation was held in, and whose engine alone reads it.
fn cli(provider: ImportProvider) -> &'static str {
    match provider {
        ImportProvider::Claude => "Claude Code",
        ImportProvider::Codex => "Codex",
    }
}

/// The conversation in its CLI's own history, whole enough for its engine to go on in it.
fn find(data_dir: &Path, import: &NativeImport) -> Result<Conversation, Unread> {
    let (id, revision) = (&import.external_id, &import.revision);
    match import.provider {
        ImportProvider::Claude => {
            let history = account_dir(data_dir, &ClaudeAccount::cli()).join("projects");
            conversation::claude(&history, id, revision, MAX_SOURCE_BYTES)
        }
        ImportProvider::Codex => {
            let home = codex_home().ok_or(Unread::NotFound)?;
            let read = conversation::codex(&home, id, revision, MAX_SOURCE_BYTES)?;
            conversation::codex_items(&read.bytes).map(|_| read)
        }
    }
}

/// The account the session's engine is signed in with, as a conversation names its own.
fn signed_in(
    data_dir: &Path,
    provider: ImportProvider,
    engine: EngineChoice,
    bound: &Bound,
) -> Result<Option<Owner>, String> {
    let (identity, _) = bound.identity(data_dir)?;
    let program = engine.program(data_dir);
    match provider {
        ImportProvider::Claude => {
            let mut config = engines::claude_identity_config(data_dir, &identity)?;
            if let Some(chosen) = program.and_then(|program| program.chosen) {
                config.program = vec![chosen.path.into_os_string()];
            }
            claude_owner(config).map_err(|error| error.0)
        }
        ImportProvider::Codex => {
            let config = engines::codex_identity_config(data_dir, &identity, program.as_ref())?;
            codex_owner(&config).map_err(|error| error.0)
        }
    }
}

/// What a start in an imported conversation cannot be.
pub(crate) const PLAIN: &str = "nativeImport goes with a first message under an idempotencyKey, \
    in a session without goal, workers nor orchestration system";
const UNCHECKED: &str = "nativeImport.accountBinding is missing: harness_native_import_check \
    gives it";

fn refused<T>(code: Code, reason: impl Into<String>) -> Result<T, NativeImportRefused> {
    Err(NativeImportRefused::new(code, reason))
}

/// A conversation every check passed on, and its bytes.
pub(crate) struct Import {
    provider: ImportProvider,
    external_id: String,
    origin: String,
    revision: String,
    account: String,
    cost_usd: Option<f64>,
    bytes: Vec<u8>,
}

impl Import {
    fn detail(&self) -> Value {
        json!({
            "origin": self.origin, "revision": self.revision,
            "account": self.account, "costUsd": self.cost_usd,
        })
    }

    /// Keeps it for the task just created for it, before its engine starts.
    pub(crate) fn keep(&self, harness: &Harness, task_id: &str) -> Result<(), String> {
        harness
            .keep_adopted(task_id, &self.bytes)
            .map_err(|error| error.to_string())
    }
}

/// Finds the conversation and checks it for a session in `repo` on `engine` as `bound`.
fn verify(
    data_dir: &Path,
    flags: &Flags,
    import: &NativeImport,
    repo: &Path,
    engine: EngineChoice,
    bound: &Bound,
) -> Result<Import, NativeImportRefused> {
    let known = capabilities(flags).native_import_providers;
    let provider = known.into_iter().find(|p| p.provider == import.provider);
    if let Some(refused) = provider.and_then(|provider| provider.refused) {
        return Err(refused);
    }
    let cli = cli(import.provider);
    if engine.id() != import.provider.as_str() {
        return refused(
            Code::EngineUnsupported,
            format!("only {cli} goes on in a {cli} conversation: choose that engine"),
        );
    }
    let read = find(data_dir, import).map_err(|unread| {
        let (code, reason) = match unread {
            Unread::NotFound => (
                Code::NotFound,
                format!("{cli}'s history on this machine no longer has this conversation"),
            ),
            Unread::Changed => (
                Code::SourceChanged,
                "this conversation changed since it was imported: import it again".to_owned(),
            ),
            Unread::Unreadable(why) => (
                Code::SourceUnreadable,
                format!("this conversation cannot be taken in: {why}"),
            ),
        };
        NativeImportRefused::new(code, reason)
    })?;
    if !conversation::held_within(&read.origin, repo) {
        return refused(
            Code::OtherProject,
            "this conversation was held in another folder than this project",
        );
    }
    let account = match signed_in(data_dir, import.provider, engine, bound) {
        Ok(account) => account,
        Err(why) => return refused(Code::AccountUnverified, why),
    };
    match read.belongs_to(account.as_ref()) {
        Belongs::Yes => {}
        Belongs::No => {
            return refused(
                Code::OtherAccount,
                format!(
                    "this conversation belongs to another {cli} account than the one signed in"
                ),
            )
        }
        Belongs::Unknown => {
            return refused(
                Code::AccountUnverified,
                format!(
                    "nothing proves that this conversation belongs to the {cli} account signed in"
                ),
            )
        }
    }
    let binding = account.map(|account| account.binding(import.provider.as_str()));
    let binding = binding.unwrap_or_default();
    if import
        .account_binding
        .as_ref()
        .is_some_and(|b| *b != binding)
    {
        return refused(
            Code::OtherAccount,
            format!("the {cli} account signed in is not the expected one any more"),
        );
    }
    Ok(Import {
        provider: import.provider,
        external_id: import.external_id.clone(),
        origin: read.origin,
        revision: import.revision.clone(),
        account: binding,
        cost_usd: read.cost_usd,
        bytes: read.bytes,
    })
}

impl HarnessHost {
    /// `harness_native_import_check`: reads, and starts nothing.
    pub(crate) fn native_import_check(
        &self,
        call: &NativeImportCheck,
        repo: &Path,
        account: &AccountId,
        instance: Option<&InstanceId>,
    ) -> Result<NativeImportAnswer, String> {
        call.native_import.validate()?;
        let engine = self.engine_named(&call.engine)?;
        let asked = &call.native_import;
        let holder = self.holder(&*self.sessions()?, asked.provider, &asked.external_id)?;
        if let Some(task) = holder.and_then(Holder::going) {
            return Ok(NativeImportAnswer::Refused(already(task)));
        }
        let found = self.verify_import(asked, repo, engine, account, instance)?;
        Ok(match found {
            Ok(import) => NativeImportAnswer::Ready(NativeImportReady {
                source_bytes: import.bytes.len() as u64,
                origin: import.origin,
                account_binding: import.account,
            }),
            Err(refused) => NativeImportAnswer::Refused(refused),
        })
    }

    /// The checks of a start, before the sessions are locked: they run the CLI. `Ok(Err)`: a
    /// refusal for the client.
    fn verify_import(
        &self,
        import: &NativeImport,
        repo: &Path,
        engine: EngineChoice,
        account: &AccountId,
        instance: Option<&InstanceId>,
    ) -> Result<Result<Import, NativeImportRefused>, String> {
        let ready = self.ready_ref()?;
        let bound = self.bind_instance_read_only(engine, instance, account)?;
        Ok(verify(
            &ready.data_dir,
            &ready.flags,
            import,
            repo,
            engine,
            &bound,
        ))
    }

    /// [`Self::verify_import`] for a start, which must name the account it expects.
    pub(crate) fn import_for_start(
        &self,
        import: &NativeImport,
        repo: &Path,
        engine: EngineChoice,
        account: &AccountId,
        instance: Option<&InstanceId>,
    ) -> Result<Result<Import, NativeImportRefused>, String> {
        import.validate()?;
        if import.account_binding.is_none() {
            return Err(UNCHECKED.into());
        }
        // Its session to open instead, whatever became of the conversation or the account.
        let holder = self.holder(&*self.sessions()?, import.provider, &import.external_id)?;
        if let Some(task) = holder.and_then(Holder::going) {
            return Ok(Err(already(task)));
        }
        self.verify_import(import, repo, engine, account, instance)
    }

    /// The task that has this conversation, the sessions locked.
    fn holder(
        &self,
        sessions: &HashMap<String, Session>,
        provider: ImportProvider,
        external_id: &str,
    ) -> Result<Option<Holder>, String> {
        let journal = self.ready_ref()?.harness.journal();
        let holder = journal
            .import_holder(provider.as_str(), external_id)
            .map_err(|error| error.to_string())?;
        let Some(holder) = holder else {
            return Ok(None);
        };
        let task = holder.task_id;
        let open = sessions
            .get(&task)
            .is_some_and(|session| session.view().state != TaskState::Failed);
        let first = journal.first_run(&task).map_err(|e| e.to_string())?;
        // Its first message may have left, or may still: the conversation is its own.
        Ok(Some(match open || first.turn_started || first.reopened {
            true => Holder::Going(task),
            false => Holder::Stopped(task),
        }))
    }

    /// The refusal of a conversation another session goes on in.
    pub(crate) fn import_taken(
        &self,
        sessions: &HashMap<String, Session>,
        import: &Import,
    ) -> Result<Option<NativeImportRefused>, String> {
        let holder = self.holder(sessions, import.provider, &import.external_id)?;
        Ok(holder.and_then(Holder::going).map(already))
    }

    /// The conversation goes to `task_id`, its start just admitted under `identity` and
    /// nothing of it made: durable when it returns. Taken meanwhile by another host on the
    /// same journal: the refusal, with the key free again.
    pub(crate) fn take_import(
        &self,
        sessions: &HashMap<String, Session>,
        task_id: &str,
        import: &Import,
        identity: &RequestIdentity,
    ) -> Result<Option<NativeImportRefused>, String> {
        let journal = self.ready_ref()?.harness.journal();
        let stopped = match self.holder(sessions, import.provider, &import.external_id)? {
            Some(Holder::Stopped(task)) => Some(task),
            _ => None,
        };
        let provider = import.provider.as_str();
        let (id, detail) = (&import.external_id, import.detail());
        let refused = match journal.adopt_import(task_id, provider, id, &detail, stopped.as_deref())
        {
            Ok(Adoption::Done) => return Ok(None),
            Ok(Adoption::Held(task)) => Ok(Some(already(task))),
            Err(error) => Err(format!(
                "conversation not taken in, nothing started: {error}"
            )),
        };
        self.withdraw_start(identity, task_id)?;
        refused
    }

    /// Gives back the conversation of a start refused before anything of it existed.
    pub(crate) fn withdraw_import(&self, task_id: &str) -> Result<(), String> {
        let journal = self.ready_ref()?.harness.journal();
        journal.withdraw_import(task_id).map_err(|e| e.to_string())
    }
}

/// What `harness_start` answers then.
pub(crate) fn start_refused(
    native_import_refused: NativeImportRefused,
) -> NativeImportStartRefused {
    NativeImportStartRefused {
        native_import_refused,
    }
}

/// The task a conversation went to.
enum Holder {
    /// It goes on in it, or may.
    Going(String),
    /// It stopped before its first turn, and never sent anything: another one may have it.
    Stopped(String),
}

impl Holder {
    fn going(self) -> Option<String> {
        match self {
            Self::Going(task) => Some(task),
            Self::Stopped(_) => None,
        }
    }
}

/// The refusal that names the session to open instead.
fn already(task: String) -> NativeImportRefused {
    NativeImportRefused {
        task_id: Some(task),
        ..NativeImportRefused::new(
            Code::AlreadyAdopted,
            "a session goes on in this conversation already",
        )
    }
}

/// Whether the task may run on `engine` as `instance`: one that goes on in a conversation of
/// its CLI stays on the engine and the account that can read it.
pub(crate) fn stays(
    harness: &Harness,
    task_id: &str,
    engine: &str,
    instance: Option<&str>,
) -> Result<(), String> {
    let text = |error: orcharness_kernel_core::HarnessError| error.to_string();
    let Some(adopted) = harness.adopted_conversation(task_id).map_err(text)? else {
        return Ok(());
    };
    let known = harness.task_instance(task_id).map_err(text)?;
    let same = instance.is_none() || known.is_none() || known.as_deref() == instance;
    if adopted.engine == engine && same {
        return Ok(());
    }
    Err(
        "this session goes on in an imported conversation, which only its own engine and account \
         can read: start a new session for another one"
            .into(),
    )
}
