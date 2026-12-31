//! The harness surface, one call by its method name (`orcharness_rpc::METHODS`): for
//! `orcharness-kernel-server` and `orcharness-kerneld` as one line of JSON, and for a client that
//! embeds the harness through its one call `harness_call`. A client sends the same names
//! and fields wherever the harness runs. `subscribe` belongs to the connection, not here.
use crate::api::{
    answer, checkpoint, digests, dir_path, file_path, folder, project_path, task_id, turn,
    JournalEventView,
};
use crate::attachments::{AttachmentInput, ImageInput, RequestIdentity, Turn};
use crate::engines::EngineChoice;
use crate::logins::{account_id, email};
use crate::workspace::Placement;
use crate::HarnessHost;
use orcharness_kernel_core::harness::mail::consumed_admission;
use orcharness_kernel_core::permissions::PermissionMode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use orcharness_rpc::envelope::{Request, Response};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskCall {
    task_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckpointCall {
    task_id: String,
    checkpoint: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnFields {
    #[serde(default)]
    runtime: Option<orcharness_kernel_core::harness::RuntimeOptions>,
    #[serde(default)]
    review: Option<orcharness_kernel_core::harness::ReviewConfig>,
    #[serde(default)]
    request_review: bool,
    #[serde(flatten)]
    structured_reply: orcharness_rpc::session::OutputSchemaFields,
    #[serde(flatten)]
    limits: orcharness_rpc::session::TurnLimitFields,
    consigne: String,
    #[serde(deserialize_with = "attachment_list")]
    attachments: Vec<AttachmentInput>,
    /// Optional: an older client sends none.
    #[serde(default, deserialize_with = "image_list")]
    images: Vec<ImageInput>,
    model: Option<String>,
    effort: Option<String>,
    fast: Option<String>,
    model_context: Option<Value>,
    permission_mode: Option<PermissionMode>,
    /// `orcli -p`: nobody answers this turn's cards. An older client sends none.
    #[serde(default)]
    unattended: bool,
    /// Someone answers this turn's cards. Absent (`orcli -p`, older clients): nobody.
    #[serde(default)]
    attended: bool,
}

fn with_context(
    mut choice: Option<orcharness_kernel_core::engine::ModelChoice>,
    value: Option<Value>,
) -> Result<Option<orcharness_kernel_core::engine::ModelChoice>, String> {
    if let Some(value) = value {
        let context: orcharness_kernel_core::engine::ModelContext =
            serde_json::from_value(value).map_err(invalid_params)?;
        context.validate().map_err(|error| error.to_string())?;
        choice.get_or_insert_with(Default::default).model_context = context;
    }
    Ok(choice)
}

impl TurnFields {
    fn into_turn(self) -> Result<Turn, String> {
        refuse_plan(self.permission_mode)?;
        let limits = self.limits.checked()?;
        let output_schema = self
            .structured_reply
            .output_schema
            .map(orcharness_kernel_core::output_schema::OutputSchema::parse)
            .transpose()?;
        let mut turn = turn(
            self.consigne,
            self.attachments,
            self.images,
            self.model,
            self.effort,
            self.fast,
            self.permission_mode,
        )
        .map(|turn| turn.with_runtime(self.runtime))
        .and_then(|turn| turn.with_review(self.review, self.request_review))?;
        turn.model = with_context(turn.model, self.model_context)?;
        turn.output_schema = output_schema.map(Box::new);
        turn.limits = limits;
        turn.unattended = self.unattended;
        turn.attended = self.attended && !self.unattended;
        Ok(turn)
    }
}

/// Plan mode promises a read-only kernel, which nothing enforces on an SSH host left
/// without sandbox (`host`); with Landlock there, it holds as in the Linux app.
fn refuse_plan(mode: Option<PermissionMode>) -> Result<(), String> {
    match (mode, orcharness_kernel_sandbox::host_reason()) {
        (Some(PermissionMode::Plan), Some(reason)) => Err(format!(
            "Plan mode does not exist on this machine: nothing isolates the agent's code there ({reason})"
        )),
        _ => Ok(()),
    }
}

/// `orcharness-kernel-server`: this machine is reached over SSH, whatever its sandbox. Its
/// localhost and its terminals are not the window's.
const REMOTE: bool = orcharness_kernel_sandbox::HOST_BUILD;

fn args<'de, T: DeserializeOwned>(
    params: impl serde::Deserializer<'de, Error = serde_json::Error>,
) -> Result<T, String> {
    T::deserialize(params).map_err(invalid_params)
}

/// What a client is told of parameters that do not parse: the kind of error and what was
/// expected, never what it sent. Serde quotes the value it could not read (a string, an
/// unknown variant or field between backticks, a number); none of it is kept.
pub(crate) fn invalid_params(error: serde_json::Error) -> String {
    let text = error.to_string();
    // What Serde expected comes last and names our types; the client's value comes before.
    let expected = || {
        text.rsplit_once(", expected ")
            .map(|(_, expected)| expected.replace('`', ""))
            .unwrap_or_default()
    };
    let detail = if let Some(rest) = text.strip_prefix("invalid type: ") {
        // Serde's own word for what it got (`string`, `map`…), never the value.
        let got = rest.split([' ', ',']).next().unwrap_or_default();
        format!("invalid type ({got} instead of: {})", expected())
    } else if text.starts_with("invalid value: ") {
        format!("invalid value (expected: {})", expected())
    } else if text.starts_with("unknown variant ") {
        format!("unknown variant (expected: {})", expected())
    } else if text.starts_with("unknown field ") {
        format!("unknown field (expected: {})", expected())
    } else if text.starts_with("invalid length ") {
        format!("invalid length (expected: {})", expected())
    } else if let Some(field) = text.strip_prefix("missing field `") {
        // A field of ours, by its name.
        format!("missing field: {}", field.trim_end_matches('`'))
    } else if text.contains(['`', '"']) {
        "unreadable".to_owned()
    } else {
        // Our own messages (`image_list`, `attachment_list`), which quote nothing.
        text
    };
    format!("invalid parameters: {detail}")
}

/// The elements of a list of objects (`images`, `attachments`), each checked by itself so that
/// an error names the element and the property, and never what the client sent.
fn objects<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    field: &str,
) -> Result<Vec<serde_json::Map<String, Value>>, D::Error> {
    use serde::de::Error;
    let Value::Array(items) = Value::deserialize(deserializer)? else {
        return Err(D::Error::custom(format!("{field}: a list is expected")));
    };
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::Object(object) => Ok(object),
            _ => Err(D::Error::custom(format!(
                "{field}[{index}]: an object {{ name, content }} is expected"
            ))),
        })
        .collect()
}

/// A string property of an element of [`objects`]; `None` when absent or null.
fn text<E: serde::de::Error>(
    object: &mut serde_json::Map<String, Value>,
    at: &str,
    property: &str,
) -> Result<Option<String>, E> {
    match object.remove(property) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(E::custom(format!("{at}.{property}: a string is expected"))),
    }
}

/// `attachments` as a list of `{ name, content }`, both strings.
fn attachment_list<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<AttachmentInput>, D::Error> {
    use serde::de::Error;
    objects(deserializer, "attachments")?
        .into_iter()
        .enumerate()
        .map(|(index, mut object)| {
            let at = format!("attachments[{index}]");
            let missing =
                |property: &str| D::Error::custom(format!("{at}.{property}: a string is expected"));
            Ok(AttachmentInput {
                name: text(&mut object, &at, "name")?.ok_or_else(|| missing("name"))?,
                content: text(&mut object, &at, "content")?.ok_or_else(|| missing("content"))?,
            })
        })
        .collect()
}

/// `images` as a list of `{ name?, content }`, strings.
fn image_list<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ImageInput>, D::Error> {
    use serde::de::Error;
    objects(deserializer, "images")?
        .into_iter()
        .enumerate()
        .map(|(index, mut object)| {
            let at = format!("images[{index}]");
            Ok(ImageInput {
                name: text(&mut object, &at, "name")?,
                content: text(&mut object, &at, "content")?.ok_or_else(|| {
                    D::Error::custom(format!("{at}.content: a string is expected"))
                })?,
            })
        })
        .collect()
}

fn json(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

// Keep provider-specific resolution local. Only expose the public Claude model
// behind a selectable alias, so a client can match the model confirmed in the journal.
fn public_claude_id<'a>(alias: &str, resolved: &'a str) -> Option<&'a str> {
    let family = alias.strip_suffix("[1m]").unwrap_or(alias);
    if !matches!(family, "haiku" | "sonnet" | "opus" | "fable") {
        return None;
    }
    let mut parts = resolved
        .strip_suffix("[1m]")
        .unwrap_or(resolved)
        .strip_prefix("claude-")?
        .strip_prefix(family)?
        .strip_prefix('-')?
        .split('-');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let major = parts.next()?;
    let minor = parts.next()?;
    if !digits(major) || major.len() > 2 || !digits(minor) || minor.len() > 2 {
        return None;
    }
    if let Some(date) = parts.next() {
        if date.len() != 8 || !digits(date) || parts.next().is_some() {
            return None;
        }
    }
    Some(resolved)
}

fn model_catalog_response(
    engine: &str,
    models: &[orcharness_kernel_core::engine::ModelInfo],
) -> Result<Value, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct CatalogEntry<'a> {
        #[serde(flatten)]
        model: &'a orcharness_kernel_core::engine::ModelInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        resolved_id: Option<&'a str>,
    }
    if engine != "claude" {
        return json(models);
    }
    json(
        models
            .iter()
            .map(|model| CatalogEntry {
                model,
                resolved_id: model
                    .resolved_id
                    .as_deref()
                    .and_then(|id| public_claude_id(&model.id, id)),
            })
            .collect::<Vec<_>>(),
    )
}

pub(crate) fn request_identity(
    method: &str,
    params: &Value,
) -> Result<Option<RequestIdentity>, String> {
    let Some(value) = params.get("idempotencyKey") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let key = value
        .as_str()
        .filter(|key| !key.is_empty() && key.len() <= 256)
        .ok_or("invalid idempotency key: 1 to 256 bytes expected")?;
    let request = params.as_object().ok_or("invalid parameters")?;
    let mut request_hash = Hashing(Sha256::new());
    request_hash.0.update(method.as_bytes());
    request_hash.0.update([0]);
    // The request without its key, serialized straight into the hash: the same bytes as
    // `to_vec` of a copy without it, so earlier digests still match, and no copy of a
    // message's files or images is made.
    serde_json::to_writer(&mut request_hash, &WithoutKey(request))
        .map_err(|error| error.to_string())?;
    Ok(Some(RequestIdentity {
        key_digest: format!("{:x}", Sha256::digest(key.as_bytes())),
        request_digest: format!("{:x}", request_hash.0.finalize()),
        expected_turn: None,
        decision: None,
    }))
}

/// [`request_identity`] of a message, with the last turn its client saw
/// (`sendAdmissionProtocol`).
fn message_identity(method: &str, params: &Value) -> Result<Option<RequestIdentity>, String> {
    let expected_turn = orcharness_rpc::admission::ExpectedTurn::of(params)?;
    Ok(
        request_identity(method, params)?.map(|identity| RequestIdentity {
            expected_turn,
            ..identity
        }),
    )
}

/// Kernel alone accepts the optional time limit. Do not let a malformed
/// extension fall through as the user's stop or bypass StopTurn's strict fields.
fn targeted_stop(
    params: &Value,
) -> Result<(orcharness_rpc::session::StopTurn, Option<String>), String> {
    let Some(fields) = params.as_object() else {
        return Err("targeted stop requires named task and turn identifiers".into());
    };
    let Some(limit) = fields.get("scheduledTimeLimit") else {
        return Ok((args(params)?, None));
    };
    let invalid = "a scheduled time limit requires the scheduled start's idempotency key";
    if limit.as_object().is_none_or(|fields| fields.len() != 1)
        || limit["idempotencyKey"]
            .as_str()
            .and_then(|key| key.strip_prefix("inser-rule:"))
            .is_none_or(|slot| slot.trim().is_empty() || slot.contains(char::is_control))
    {
        return Err(invalid.into());
    }
    let start = request_identity("harness_start_admission", limit)?.ok_or(invalid)?;
    let guard = fields
        .iter()
        .filter(|(key, _)| *key != "scheduledTimeLimit")
        .map(|(key, value)| (key.as_str(), value));
    let call = args(serde::de::value::MapDeserializer::new(guard))?;
    Ok((call, Some(start.key_digest)))
}

/// A request's fields but `idempotencyKey`, in their order ([`request_identity`]).
struct WithoutKey<'a>(&'a serde_json::Map<String, Value>);

impl Serialize for WithoutKey<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let fields = self.0.iter().filter(|(name, _)| *name != "idempotencyKey");
        let mut map = serializer.serialize_map(Some(fields.clone().count()))?;
        for (name, value) in fields {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

/// Bytes written straight into a SHA-256.
struct Hashing(Sha256);

impl std::io::Write for Hashing {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn previous_resume(
    host: &HarnessHost,
    task: &str,
    identity: &RequestIdentity,
) -> Result<Option<(Value, bool)>, String> {
    let ready = host.ready_ref()?;
    let queue = crate::session::queue::Queue {
        harness: std::sync::Arc::clone(&ready.harness),
        dir: ready.data_dir.clone(),
    };
    let Some(event) = queue.lookup_event(task, identity)? else {
        return Ok(None);
    };
    let response = event
        .payload
        .get("idempotentResponse")
        .filter(|value| value.is_object())
        .ok_or("stored resume response unreadable")?
        .clone();
    let id = event.payload["admissionId"]
        .as_str()
        .ok_or("admission without an identifier")?;
    let events = ready
        .harness
        .journal()
        .task_events(task)
        .map_err(|error| error.to_string())?;
    let consumed = events
        .iter()
        .any(|event| consumed_admission(event) == Some(id));
    let active = host
        .sessions()?
        .get(task)
        .is_some_and(|session| session.view().state != crate::hub::TaskState::Closed);
    Ok(Some((response, consumed || active)))
}

/// The engine a `harness_send` names, checked: a known engine, and an account or instance
/// only beside it. `None`: the message names none, an ordinary send.
fn send_engine(
    host: &HarnessHost,
    named: orcharness_rpc::session::SendEngine,
) -> Result<Option<crate::sessions::EngineTarget>, String> {
    let Some(engine) = named.engine else {
        if named.account.is_some() || named.instance.is_some() {
            return Err("`account` and `instance` go with `engine`: name the engine".into());
        }
        return Ok(None);
    };
    Ok(Some(crate::sessions::EngineTarget {
        engine: host.engine_named(&engine)?,
        account: named
            .account
            .as_deref()
            .map(|a| account_id(Some(a)))
            .transpose()?,
        instance: instance_id(named.instance.as_deref())?,
    }))
}

/// The life of a task: start, resume, send, interrupt, close, delete, answer a card.
fn turn_edit(
    host: &HarnessHost,
    method: &str,
    params: &Value,
    redo: bool,
) -> Result<Value, String> {
    use orcharness_rpc::session::{TurnEdit, TurnTask};
    // The client names the turn it saw (`turnHistoryProtocol`); without it, the last one.
    if params.get("expectedTurn").is_some() {
        let identity = request_identity(method, params)?;
        let call: orcharness_rpc::turn_history::TurnHistoryEdit = args(params)?;
        return json(host.change_turn(&task_id(&call.task_id)?, &call, redo, identity)?);
    }
    let call: TurnTask = args(params)?;
    let edited = host.edit_turn(&task_id(&call.task_id)?, redo)?;
    json(TurnEdit {
        turn: edited.turn,
        prompt: edited.prompt,
    })
}

fn sessions(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "harness_start" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                repo: String,
                engine: String,
                /// Absent (orcli omits it): the default account.
                #[serde(default)]
                account: Option<String>,
                /// The provider instance, which wins over `account`; orcli omits it.
                #[serde(default)]
                instance: Option<String>,
                placement: Placement,
                permission_mode: PermissionMode,
                /// Workers on (mode dev `workers`); orcli omits it.
                #[serde(default)]
                workers: bool,
                system: Option<String>,
                system_digest: Option<String>,
                goal: Option<orcharness_rpc::session::StartGoal>,
                /// MCP servers of the task to turn off before its first turn (issue #159);
                /// a name the task does not have is ignored.
                #[serde(default)]
                mcp_disabled: Vec<String>,
                #[serde(flatten)]
                retention: orcharness_rpc::session::StartRetention,
                #[serde(flatten)]
                options: orcharness_rpc::session::CodeModeFields,
                #[serde(flatten)]
                offline: orcharness_rpc::session::OfflineFields,
                #[serde(flatten)]
                directories: orcharness_rpc::session::StartDirectories,
                #[serde(flatten)]
                import: orcharness_rpc::native_import::StartNativeImport,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let identity = request_identity(method, params)?;
            // Before any check: the project may be gone since, or the engine signed out.
            if let Some(identity) = &identity {
                if let Some(answer) = host.admitted_start(identity)? {
                    return Ok(answer);
                }
            }
            let call: Call = args(params)?;
            let goal = call.goal.map(crate::sessions::goal_spec);
            if let Some(spec) = &goal {
                if !call.turn.consigne.is_empty()
                    || !call.turn.attachments.is_empty()
                    || !call.turn.images.is_empty()
                {
                    return Err(
                        "starting a goal requires an empty consigne and no attachments".into(),
                    );
                }
                if identity.is_none() {
                    return Err("starting a goal requires an idempotency key".into());
                }
                if call.permission_mode == PermissionMode::Plan {
                    return Err("a goal cannot start in Plan mode".into());
                }
                host.ready_ref()?
                    .harness
                    .check_goal(spec)
                    .map_err(|error| error.to_string())?;
            }
            refuse_plan(Some(call.permission_mode))?;
            let paths = call.directories.extra_directories.unwrap_or_default();
            if paths.len() > 16 {
                return Err(
                    "At most 16 additional directories can be requested per session".into(),
                );
            }
            let directories = paths
                .iter()
                .map(|path| folder(path))
                .collect::<Result<Vec<_>, _>>()?;
            let asked = crate::roots::asked(call.directories.root_attribution, &directories)?;
            let offline = call.offline.offline.unwrap_or_default();
            let repo = folder(&call.repo)?;
            let mcp_disabled = call
                .mcp_disabled
                .iter()
                .map(|name| crate::mcp::server_reference(name))
                .collect::<Result<Vec<_>, _>>()?;
            let mut turn = TurnFields {
                permission_mode: None,
                ..call.turn
            };
            if let Some(spec) = &goal {
                // Apply the same size and output-schema checks as the textual command.
                turn.consigne = format!("/goal {}", spec.objective);
            }
            let engine = host.engine_named(&call.engine)?;
            let account = account_id(call.account.as_deref())?;
            let instance = instance_id(call.instance.as_deref())?;
            let import = match &call.import.native_import {
                Some(import) => {
                    let instance = instance.as_ref();
                    match host.import_for_start(import, &repo, engine, &account, instance)? {
                        Ok(import) => Some(import),
                        Err(refused) => return json(crate::native_import::start_refused(refused)),
                    }
                }
                None => None,
            };
            let started = host.start_importing(
                task_id(&call.task_id)?,
                &repo,
                engine,
                account,
                instance,
                call.placement,
                call.permission_mode,
                turn.into_turn()?,
                goal,
                call.workers,
                call.system.as_deref(),
                call.system_digest.as_deref(),
                &mcp_disabled,
                call.retention.ephemeral.unwrap_or_default(),
                (&directories, asked),
                call.directories.worktree_reader.map(|reader| {
                    orcharness_kernel_core::harness::WorktreeReader {
                        task_id: reader.task_id,
                        created: reader.created,
                        generation: reader.generation,
                        identity: reader.identity,
                    }
                }),
                call.options.code_mode.unwrap_or_default(),
                offline,
                identity.as_ref(),
                import,
            )?;
            let mut answer = match started {
                crate::start_admission::Started::Fresh(view) => {
                    let mut answer = json(view)?;
                    // A host that does not know the field ignores it: the client goes on only
                    // with this echo.
                    if offline {
                        answer["offline"] = Value::Bool(true);
                    }
                    answer
                }
                // The echo is kept with the key: what this request asks for proves nothing of a
                // session that an older host may have started.
                crate::start_admission::Started::Admitted(answer) => answer,
                crate::start_admission::Started::Refused(refused) => {
                    return json(crate::native_import::start_refused(refused))
                }
            };
            // Said at once: the session is not in the journal yet.
            if asked {
                answer["roots"] = json(crate::roots::kept(&repo, &directories)?)?;
            }
            Ok(answer)
        }
        "harness_start_admission" => {
            let _: orcharness_rpc::admission::StartAdmissionCall = args(params)?;
            let identity =
                request_identity(method, params)?.ok_or("missing field: idempotencyKey")?;
            json(host.start_admission(&identity.key_digest)?)
        }
        "harness_native_import_check" => {
            let call: orcharness_rpc::native_import::NativeImportCheck = args(params)?;
            let account = account_id(call.account.as_deref())?;
            let instance = instance_id(call.instance.as_deref())?;
            json(host.native_import_check(
                &call,
                &folder(&call.repo)?,
                &account,
                instance.as_ref(),
            )?)
        }
        // A session about to start: set up now, so that `harness_start` on the same task
        // only runs its first turn. The fields of `harness_start` without a message.
        "harness_prepare" => {
            let call: orcharness_rpc::session::Prepare = args(params)?;
            let mode: PermissionMode = serde_json::from_value(Value::String(call.permission_mode))
                .map_err(invalid_params)?;
            let placement: Placement =
                serde_json::from_value(Value::String(call.placement)).map_err(invalid_params)?;
            let runtime = call
                .runtime
                .map(serde_json::from_value)
                .transpose()
                .map_err(invalid_params)?;
            refuse_plan(Some(mode))?;
            json(host.prepare_with_code_mode(
                task_id(&call.task_id)?,
                &folder(&call.repo)?,
                host.engine_named(&call.engine)?,
                account_id(call.account.as_deref())?,
                instance_id(call.instance.as_deref())?,
                placement,
                mode,
                call.workers.unwrap_or(false),
                call.system.as_deref(),
                call.system_digest.as_deref(),
                runtime,
                with_context(
                    crate::api::model_choice(call.model, call.effort, call.fast)?,
                    call.model_context,
                )?,
                call.options.code_mode.unwrap_or_default(),
            )?)
        }
        "harness_apply_changes" => {
            let call: TaskCall = args(params)?;
            json(host.apply_changes(&task_id(&call.task_id)?)?)
        }
        "harness_root_restore" => {
            let call: orcharness_rpc::roots::RootRestoreCall = args(params)?;
            json(host.restore_root(&task_id(&call.task_id)?, &call)?)
        }
        "harness_worktree_release_preview" => {
            let call: TaskCall = args(params)?;
            host.preview_worktree_release(&task_id(&call.task_id)?)
        }
        "harness_worktree_release" => {
            let call: orcharness_rpc::worktree_release::WorktreeReleaseCall = args(params)?;
            let task = task_id(&call.task_id)?;
            let discard = call.discard_ignored.unwrap_or_default();
            match call.preview_token {
                Some(token) => json(host.release_previewed_worktree(&task, &token, discard)?),
                // Nobody was shown what would go.
                None if discard => Err("discardIgnored goes with previewToken".into()),
                None => json(host.release_worktree(&task, false)?),
            }
        }
        "harness_session_title_set" => {
            let call: orcharness_rpc::session::SessionTitleSet = args(params)?;
            json(host.set_session_title(&task_id(&call.task_id)?, &call.title)?)
        }
        "harness_session_archive_set" => {
            let call: orcharness_rpc::session::SessionArchiveSet = args(params)?;
            json(host.set_session_archived(&task_id(&call.task_id)?, call.archived)?)
        }
        "harness_compact" => {
            let call: orcharness_rpc::session::TurnTask = args(params)?;
            json(host.compact(&task_id(&call.task_id)?)?)
        }
        "harness_undo_turn" => turn_edit(host, method, params, false),
        "harness_redo_turn" => turn_edit(host, method, params, true),
        "harness_restore_checkpoint" => {
            let call: CheckpointCall = args(params)?;
            json(host.restore_checkpoint(&task_id(&call.task_id)?, &checkpoint(&call.checkpoint)?)?)
        }
        // The client names the variant (`variantForkProtocol`): the call can be repeated.
        "harness_fork_task" if params.get("variantId").is_some() => {
            let call: orcharness_rpc::variant_fork::VariantFork = args(params)?;
            task_id(&call.task_id)?;
            task_id(&call.fork_id)?;
            json(host.fork_variant(&call)?)
        }
        "harness_fork_task" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                checkpoint: String,
                fork_id: String,
            }
            let call: Call = args(params)?;
            json(host.fork_task(
                &task_id(&call.task_id)?,
                &checkpoint(&call.checkpoint)?,
                &task_id(&call.fork_id)?,
            )?)
        }
        orcharness_rpc::methods::RESUME_AFTER_TURN => {
            if !params.is_object() || params.get("expectedConversationRevision").is_some() {
                return Err(
                    "expected a Kernel resume request without a conversation revision".into(),
                );
            }
            let call: orcharness_rpc::session::ResumeAfterTurn = args(params)?;
            call.validate()?;
            task_id(&call.task_id)?;
            let identity =
                request_identity(method, params)?.ok_or("expected an idempotency key")?;
            json(host.resume_after_turn(&call, &identity)?)
        }
        "harness_resume" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                /// Absent: the engine the journal says the task ran on last.
                #[serde(default)]
                engine: Option<String>,
                /// Absent: the account of the journal.
                #[serde(default)]
                account: Option<String>,
                /// Wins over `account`; absent: the instance of the journal on this engine.
                #[serde(default)]
                instance: Option<String>,
                #[serde(default)]
                workers: Option<bool>,
                #[serde(flatten)]
                options: orcharness_rpc::session::CodeModeFields,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let identity = message_identity(method, params)?;
            let call: Call = args(params)?;
            let task = task_id(&call.task_id)?;
            // Before a replay: a stored success of an engine absent from this build is stale.
            host.ready_ref()?
                .harness
                .refuse_standby(&task)
                .map_err(|e| e.to_string())?;
            if let Some(identity) = &identity {
                if let Some((response, true)) = previous_resume(host, &task, identity)? {
                    return Ok(response);
                }
            }
            let account = call
                .account
                .as_deref()
                .map(|a| account_id(Some(a)))
                .transpose()?;
            let engine = match call.engine {
                Some(engine) => engine,
                None => host
                    .ready_ref()?
                    .harness
                    .task_engine(&task)
                    .map_err(|e| e.to_string())?
                    .ok_or("no engine has run for this task yet: name `engine`")?,
            };
            let engine = host.engine_named(&engine)?;
            let instance = instance_id(call.instance.as_deref())?;
            let turn = call.turn.into_turn()?;
            let workers = match call.workers {
                Some(workers) => workers,
                None => host
                    .ready_ref()?
                    .harness
                    .workers_enabled(&task)
                    .map_err(|error| error.to_string())?,
            };
            if let Some(identity) = identity {
                host.resume_keyed(
                    task.clone(),
                    engine,
                    account,
                    instance,
                    turn,
                    workers,
                    Some(&identity),
                    call.options.code_mode.unwrap_or_default(),
                )?;
                let (response, _) = previous_resume(host, &task, &identity)?
                    .ok_or("resume admission missing from the journal")?;
                Ok(response)
            } else {
                json(host.resume_keyed(
                    task,
                    engine,
                    account,
                    instance,
                    turn,
                    workers,
                    None,
                    call.options.code_mode.unwrap_or_default(),
                )?)
            }
        }
        "harness_send_fresh" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                #[serde(flatten)]
                target: orcharness_rpc::session::SendEngine,
                #[serde(flatten)]
                guard: orcharness_rpc::session::FreshContextGuard,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let identity = request_identity(orcharness_rpc::methods::SEND_FRESH, params)?
                .ok_or("fresh context requires idempotencyKey")?;
            if params.as_object().is_none_or(|o| {
                o.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "taskId"
                            | "idempotencyKey"
                            | "expectedTurn"
                            | "expectedCreated"
                            | "expectedCreatedMs"
                            | "engine"
                            | "account"
                            | "instance"
                            | "consigne"
                            | "model"
                            | "effort"
                            | "fast"
                            | "permissionMode"
                            | "attachments"
                            | "images"
                            | "attended"
                            | "actor"
                    )
                })
            }) || params["engine"] != "claude"
                || params["attended"] != true
                || params["consigne"]
                    .as_str()
                    .is_none_or(|s| s.trim().is_empty() || s.trim_start().starts_with(['/', '!']))
                || !params["attachments"].as_array().is_some_and(Vec::is_empty)
                || params
                    .get("images")
                    .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
            {
                return Err(
                    "fresh context needs the current Claude engine and one attended plain message"
                        .into(),
                );
            }
            let call: Call = args(params)?;
            let task = task_id(&call.task_id)?;
            let target = send_engine(host, call.target)?.ok_or("fresh context requires engine")?;
            if call.turn.permission_mode == Some(PermissionMode::Plan) {
                return Err("fresh context cannot start in Plan mode".into());
            }
            let request = crate::session::fresh::Request {
                guard: call.guard,
                identity,
                turn: call.turn.into_turn()?,
            };
            json(host.send_fresh(&task, target, request)?)
        }
        "harness_send" => {
            if params.get("codeMode").is_some() {
                return Err("Choose Code Mode at session start or resume".into());
            }
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                #[serde(flatten)]
                engine: orcharness_rpc::session::SendEngine,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let identity = message_identity(method, params)?;
            let call: Call = args(params)?;
            let task = task_id(&call.task_id)?;
            let target = send_engine(host, call.engine)?;
            if let Some(identity) = &identity {
                let ready = host.ready_ref()?;
                let queue = crate::session::queue::Queue {
                    harness: std::sync::Arc::clone(&ready.harness),
                    dir: ready.data_dir.clone(),
                };
                if queue.lookup(&task, identity)?.is_some() {
                    return Ok(Value::Null);
                }
            }
            let turn = call.turn.into_turn()?;
            match (target, identity) {
                (Some(target), identity) => {
                    json(host.send_on(&task, turn, target, identity.as_ref())?)
                }
                (None, Some(identity)) => json(host.send_keyed(&task, turn, &identity)?),
                (None, None) => json(host.send(&task, turn)?),
            }
        }
        "harness_send_admission" => {
            let call: orcharness_rpc::admission::SendAdmissionCall = args(params)?;
            let identity =
                request_identity(method, params)?.ok_or("missing field: idempotencyKey")?;
            json(host.send_admission(&task_id(&call.task_id)?, &identity.key_digest)?)
        }
        "harness_interrupt" => {
            let call: TaskCall = args(params)?;
            json(host.interrupt(&task_id(&call.task_id)?)?)
        }
        // The user's Stop: the interruption and the end of the running turn, the session
        // kept. An older harness answers "unknown method" and the window interrupts.
        "harness_stop" => {
            let call: TaskCall = args(params)?;
            json(host.stop(&task_id(&call.task_id)?)?)
        }
        "harness_stop_turn" => {
            let (call, scheduled) = targeted_stop(params)?;
            call.validate()?;
            task_id(&call.task_id)?;
            json(host.stop_turn(&call, scheduled.as_deref())?)
        }
        "harness_wake_set" => {
            let call: orcharness_rpc::session::WakeSet = args(params)?;
            host.wake_set(&task_id(&call.task_id)?, call.on)?;
            Ok(Value::Null)
        }
        "harness_goal_set" => {
            let identity = request_identity(method, params)?;
            let mut call: orcharness_rpc::session::GoalSet = args(params)?;
            call.task_id = task_id(&call.task_id)?;
            json(host.goal_set(call, identity.as_ref())?)
        }
        "harness_goal_control" => {
            // Only omission opts out. Serde would also read an explicit null as None.
            if params.get("expectedGoalId").is_some_and(|value| {
                value
                    .as_str()
                    .is_none_or(|id| id.trim().is_empty() || id.len() > 256)
            }) {
                return Err("invalid expectedGoalId: 1 to 256 nonblank bytes expected".into());
            }
            let identity = request_identity(method, params)?;
            let mut call: orcharness_rpc::session::GoalControl = args(params)?;
            call.task_id = task_id(&call.task_id)?;
            json(host.goal_control(&call, identity.as_ref())?)
        }
        "harness_goal_get" => {
            let call: TaskCall = args(params)?;
            json(host.goal_get(&task_id(&call.task_id)?)?)
        }
        "harness_plan_control" => {
            let call: orcharness_rpc::session::PlanControl = args(params)?;
            json(host.plan_control(&task_id(&call.task_id)?, call.action)?)
        }
        "harness_plan_state" => {
            let call: TaskCall = args(params)?;
            json(host.plan_state(&task_id(&call.task_id)?)?)
        }
        "harness_mission_state" | "harness_mission_decide" => {
            #[cfg(feature = "orchestration")]
            return mission_call(&host.ready_ref()?.harness, method, params);
            #[cfg(not(feature = "orchestration"))]
            return Err("missions are unavailable without orchestration".into());
        }
        "harness_close" => {
            let call: TaskCall = args(params)?;
            json(host.close(&task_id(&call.task_id)?)?)
        }
        "harness_delete" => {
            let call: TaskCall = args(params)?;
            json(host.delete(&task_id(&call.task_id)?)?)
        }
        "harness_interrupt_agent" => {
            let call: orcharness_rpc::session::InterruptAgent = args(params)?;
            let id = task_id(&call.task_id)?;
            if call.agent_id.is_empty()
                || call.agent_id.len() > 1024
                || call.agent_id.contains('\0')
                || call.expected_turn == 0
            {
                return Err("invalid subagent identifier or turn number".into());
            }
            json(host.interrupt_agent(&id, call.expected_turn, &call.agent_id)?)
        }
        "harness_user_shell" => {
            use orcharness_rpc::session::{UserShellCall, UserShellView};
            let call: UserShellCall = args(params)?;
            let id = task_id(&call.task_id)?;
            if call.command.trim().is_empty()
                || call.command.len() > 16 * 1024
                || call.command.contains('\0')
            {
                return Err("command empty or over 16 KiB, or a null character".into());
            }
            let result = host.user_shell(&id, call.command)?;
            json(UserShellView {
                status: result.status,
                output: result.output,
                error: result.error,
                exit_code: result.exit_code,
            })
        }
        "harness_rewrite_text" => {
            let call: orcharness_rpc::session::RewriteTextCall = args(params)?;
            json(host.rewrite_text(&call)?)
        }
        "harness_side_question" => {
            use orcharness_rpc::session::{SideQuestionAnswer, SideQuestionCall};
            let call: SideQuestionCall = args(params)?;
            json(SideQuestionAnswer {
                answer: host.side_question(&task_id(&call.task_id)?, &call.question)?,
            })
        }
        "harness_plan_decide" => {
            use orcharness_rpc::session::{ProposedPlanDecision, ProposedPlanDecisionCall};
            let mut call: ProposedPlanDecisionCall = args(params)?;
            call.task_id = task_id(&call.task_id)?;
            if !call
                .plan_id
                .strip_prefix("plan-")
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            {
                return Err("invalid plan proposal identifier".into());
            }
            if call
                .note
                .as_ref()
                .is_some_and(|note| note.len() > 4096 || note.contains('\0'))
            {
                return Err("plan note is over 4096 bytes or contains a null character".into());
            }
            let mode = match (&call.decision, call.mode.as_deref(), call.note.as_deref()) {
                (ProposedPlanDecision::Approve, Some("auto"), None) => PermissionMode::Auto,
                (ProposedPlanDecision::KeepPlanning, None, _) => PermissionMode::Plan,
                _ => return Err("approval requires explicit Auto mode; staying in Plan only accepts an optional note".into()),
            };
            refuse_plan(Some(mode))?;
            host.decide_plan(&call, mode)?;
            json(())
        }
        "harness_steer" => {
            use orcharness_kernel_core::engine::SteeringResult;
            use orcharness_rpc::session::{SteerResult, SteerStatus, SteerTurn};
            let call: SteerTurn = args(params)?;
            let id = task_id(&call.task_id)?;
            if call.text.trim().is_empty()
                || call.text.len() > 16 * 1024
                || call.text.contains('\0')
            {
                return Err("steering message empty or over 16 KiB, or a null character".into());
            }
            let status = match host.steer(&id, call.expected_turn, call.text)? {
                SteeringResult::Steered => SteerStatus::Steered,
                SteeringResult::Unsupported => SteerStatus::Unsupported,
                SteeringResult::Unavailable => SteerStatus::Unavailable,
                SteeringResult::Busy => SteerStatus::Busy,
                SteeringResult::Rejected => SteerStatus::Rejected,
                SteeringResult::Uncertain => SteerStatus::Uncertain,
            };
            json(SteerResult { status })
        }
        "harness_project_rule_revoke" => {
            let call: orcharness_rpc::session::ProjectRuleRevoke = args(params)?;
            let project = project_path(&call.project)?;
            json(
                host.ready_ref()?
                    .harness
                    .revoke_project_grant(&project, &call.rule_id)
                    .map_err(|error| error.to_string())?,
            )
        }
        "harness_answer_question" => {
            let mut call: orcharness_rpc::session::AnswerQuestion = args(params)?;
            call.task_id = call.task_id.as_deref().map(task_id).transpose()?;
            json(host.answer_question(call)?)
        }
        "harness_question_left" => {
            let call: TaskCall = args(params)?;
            json(host.question_left(&task_id(&call.task_id)?)?)
        }
        "harness_answer" => {
            let call: orcharness_rpc::session::AnswerCard = args(params)?;
            // Checked whoever answers: an invalid answer leaves the card pending.
            let parsed = answer(&call.decision, &call.scope, call.note.as_deref())?;
            // A client with nobody there (`orcli -p`) refuses for no one: never said to be
            // the user's refusal, to the model or in the journal. It can only refuse.
            if call.unattended {
                if call.decision != "deny" {
                    return Err("an unattended answer can only refuse".into());
                }
                // A rule for the project takes an approval, nobody's least of all.
                if parsed.scope == orcharness_kernel_core::permissions::Scope::Project {
                    return Err("an unattended refusal cannot hold for the project".into());
                }
                return json(host.answer_unattended(&call.card_id, call.note.as_deref())?);
            }
            json(host.answer_in_root(&call.card_id, call.root_id.as_deref(), parsed)?)
        }
        _ => Err("unknown method".into()),
    }
}

fn project_rule_view(
    rule: orcharness_kernel_core::permissions::ProjectRuleMatch,
) -> orcharness_rpc::session::ProjectRuleMatchView {
    orcharness_rpc::session::ProjectRuleMatchView {
        server: rule.server,
        tool: rule.tool,
        endpoint_sha256: rule.endpoint_sha256,
    }
}

/// What a window reads: status, folders, journal, transcript, changes, models.
fn reads(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "harness_status" => json(host.status()),
        "harness_project_rules" => {
            use orcharness_rpc::session::{ProjectRuleView, ProjectRulesCall};
            let call: ProjectRulesCall = args(params)?;
            let project = project_path(&call.project)?;
            let rules = host
                .ready_ref()?
                .harness
                .project_grants(&project)
                .map_err(|error| error.to_string())?;
            json(
                rules
                    .into_iter()
                    .map(|rule| ProjectRuleView {
                        id: rule.id,
                        rule: project_rule_view(rule.rule),
                    })
                    .collect::<Vec<_>>(),
            )
        }
        "harness_card_payload" => {
            use orcharness_kernel_core::permissions::CardWriteDiff;
            use orcharness_rpc::session::{CardPayloadCall, CardPayloadView, CardWriteDiffView};
            let call: CardPayloadCall = args(params)?;
            let payload = host.ready_ref()?.approver.card_payload(&call.card_id)?;
            json(CardPayloadView {
                payload: payload.payload,
                truncated: payload.truncated,
                project_rule: payload.project_rule.map(project_rule_view),
                write_diff: payload.write_diff.map(|diff| match diff {
                    CardWriteDiff::Text { diff, truncated } => {
                        CardWriteDiffView::Text { diff, truncated }
                    }
                    CardWriteDiff::Binary => CardWriteDiffView::Binary,
                    CardWriteDiff::Unavailable { truncated } => {
                        CardWriteDiffView::Unavailable { truncated }
                    }
                }),
            })
        }
        "harness_sessions" => {
            let call: orcharness_rpc::session::SessionList = if params.is_null() {
                Default::default()
            } else {
                args(params)?
            };
            json(host.list_sessions(call.include_archived.unwrap_or_default())?)
        }

        "harness_kernels" => json(host.kernels()?),
        "harness_activity" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                since_ms: i64,
                utc_offset_minutes: i32,
            }
            let call: Call = args(params)?;
            json(host.activity(call.since_ms, call.utc_offset_minutes)?)
        }
        "harness_usage_summary" => {
            let call: orcharness_rpc::usage::UsageSummaryCall = args(params)?;
            json(host.usage_summary(call.since_ms, call.until_ms)?)
        }
        // The registry of this machine: the engines its sessions can run on.
        "harness_engines" => host.engine_descriptors(),
        "harness_driver_enable" => {
            #[derive(Deserialize)]
            struct Call {
                driver: String,
                enabled: bool,
            }
            let call: Call = args(params)?;
            host.driver_enable(&call.driver, call.enabled)
        }
        "harness_model_catalog" => {
            #[derive(Deserialize)]
            struct Call {
                engine: String,
                provider: String,
            }
            let call: Call = args(params)?;
            json(host.model_catalog(host.engine_named(&call.engine)?, &call.provider)?)
        }
        // Its provider instances (`providers`): read, the import of old accounts aside.
        "harness_provider_instances" => json(host.provider_instances()?),
        "harness_provider_instance_add" => json(host.add_provider_instance(args(params)?)?),
        "harness_provider_instance_update" => json(host.update_provider_instance(args(params)?)?),
        "harness_provider_instance_remove" => {
            #[derive(Deserialize)]
            struct Call {
                instance: String,
            }
            let call: Call = args(params)?;
            json(host.remove_provider_instance(&call.instance)?)
        }
        "harness_models" => {
            #[derive(Deserialize)]
            struct Call {
                engine: String,
                #[serde(default)]
                account: Option<String>,
                /// Wins over `account`: the catalog on that instance (its key, for one
                /// billed to the API).
                #[serde(default)]
                instance: Option<String>,
            }
            let call: Call = args(params)?;
            let engine = host.engine_named(&call.engine)?;
            // Both checked, as the window names both: a bad account is refused even
            // beside an instance.
            let account = account_id(call.account.as_deref())?;
            let mut models = match instance_id(call.instance.as_deref())? {
                Some(instance) => host.instance_models(engine, &instance)?,
                None => host.models(engine, &account)?,
            };
            if engine.id() == "claude"
                && host
                    .ready_ref()?
                    .flags
                    .on(orcharness_kernel_core::flags::Flag::ClaudeSdk)
            {
                for model in &mut models {
                    model.context_options.auto_compact =
                        Some(orcharness_kernel_core::engine::CompactionControl::Sdk);
                }
            }
            crate::model_catalog::release_dates(
                &host.ready_ref()?.data_dir,
                engine.id(),
                &mut models,
            );
            model_catalog_response(engine.id(), &models)
        }
        "harness_session_folder" => {
            let call: TaskCall = args(params)?;
            json(host.session_folder(&task_id(&call.task_id)?)?)
        }
        "harness_browse" => {
            #[derive(Deserialize)]
            struct Call {
                partial: String,
            }
            let call: Call = args(params)?;
            json(crate::browse::browse(
                &call.partial,
                orcharness_kernel_platform::home_dir().as_deref(),
            )?)
        }
        "harness_folder_kind" => {
            #[derive(Deserialize)]
            struct Call {
                folder: String,
            }
            let call: Call = args(params)?;
            json(host.folder_kind(&folder(&call.folder)?)?)
        }
        "harness_catalog" => {
            #[derive(Deserialize)]
            struct Call {
                folder: String,
                #[serde(default)]
                engine: Option<String>,
            }
            let call: Call = args(params)?;
            let engine = call
                .engine
                .map(|engine| host.engine_named(&engine))
                .transpose()?;
            json(host.catalog(&folder(&call.folder)?, engine)?)
        }
        "harness_transcript" => {
            let call: TaskCall = args(params)?;
            json(host.transcript(&task_id(&call.task_id)?)?)
        }
        "harness_turn_history" => {
            let call: orcharness_rpc::turn_history::TurnHistoryCall = args(params)?;
            json(host.turn_history(
                &task_id(&call.task_id)?,
                call.idempotency_key.as_deref(),
                call.preview,
            )?)
        }
        "harness_turn_attachments" => {
            let call: orcharness_rpc::turn_history::TurnAttachmentsCall = args(params)?;
            let task = task_id(&call.task_id)?;
            let ready = host.ready_ref()?;
            let _work = ready.reset.enter()?;
            json(crate::attachments::returned::read(
                ready.harness.journal(),
                &task,
                call.turn,
            )?)
        }
        "harness_fork_receipt" => {
            let call: orcharness_rpc::variant_fork::VariantReceiptCall = args(params)?;
            json(host.fork_receipt(&task_id(&call.task_id)?, &call.variant_id)?)
        }
        "harness_workers" => {
            let call: TaskCall = args(params)?;
            json(host.worker_sessions(&task_id(&call.task_id)?)?)
        }
        "harness_changes" => {
            let call: TaskCall = args(params)?;
            json(host.changes(&task_id(&call.task_id)?)?)
        }
        "harness_session_roots" => {
            let call: orcharness_rpc::roots::SessionRootsCall = args(params)?;
            json(host.session_roots(&task_id(&call.task_id)?)?)
        }
        "harness_worktree_proof" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Call {
                task_id: String,
            }
            let call: Call = args(params)?;
            json(host.worktree_proof(&task_id(&call.task_id)?)?)
        }
        "harness_read_file" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                path: String,
            }
            let call: Call = args(params)?;
            json(host.read_file(&task_id(&call.task_id)?, &file_path(&call.path)?)?)
        }
        "harness_list_dir" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                path: String,
                #[serde(default)]
                for_index: bool,
            }
            let call: Call = args(params)?;
            let id = task_id(&call.task_id)?;
            let path = dir_path(&call.path)?;
            if call.for_index {
                json(host.list_dir_for_index(&id, &path)?)
            } else {
                json(host.list_dir(&id, &path)?)
            }
        }
        "harness_journal" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                limit: u32,
                before_seq: Option<i64>,
                task_id: Option<String>,
                kind: Option<String>,
                #[serde(default)]
                kinds: Option<Vec<String>>,
            }
            let call: Call = args(params)?;
            if let Some(kind) = &call.kind {
                if kind.is_empty() || kind.len() > 64 {
                    return Err("invalid event type".into());
                }
            }
            // Any task of the journal may be read here (CLI, bench), not only desktop ones.
            if let Some(task) = &call.task_id {
                if task.is_empty() || task.len() > 200 {
                    return Err("invalid task id".into());
                }
            }
            let events = match (&call.task_id, &call.kinds) {
                (Some(task), Some(kinds)) => {
                    host.journal_of_kinds(task, kinds, call.limit.clamp(1, 2000))?
                }
                _ => host.journal(
                    call.limit.clamp(1, 500),
                    call.before_seq,
                    call.task_id.as_deref(),
                    call.kind.as_deref(),
                )?,
            };
            let mut rows: Vec<_> = events.into_iter().map(JournalEventView::from).collect();
            if call.task_id.is_some() && call.kinds.is_some() {
                let data_dir = &host.ready_ref()?.data_dir;
                grok_context_for_display(&mut rows, || {
                    crate::accounts::grok::model_windows(data_dir)
                });
            }
            json(rows)
        }
        _ => Err("unknown method".into()),
    }
}

/// A past task's latest Grok request may predate context reporting. The model
/// picker requires sign-in, but a display estimate needs only local metadata.
/// Join the two adjacent records in this task view, never edit the journal.
fn grok_context_for_display(
    rows: &mut [JournalEventView],
    windows: impl FnOnce() -> std::collections::BTreeMap<String, u64>,
) {
    let Some(at) = rows.iter().position(|row| row.kind == "engine.grok.usage") else {
        return;
    };
    let [report, budget, ..] = &mut rows[at..] else {
        return;
    };
    let usage = &report.payload["usage"];
    if !usage["contextWindow"].is_null()
        || budget.kind != "budget.usage"
        || budget.task_id != report.task_id
        || budget.turn.is_none()
        || budget.turn != report.turn
        || budget.seq >= report.seq
        || budget.payload["engine"] != "orcharness-grok"
        || !usage["totalTokens"].is_u64()
        || usage["totalTokens"] != budget.payload["added"]["tokens"]
    {
        return;
    }
    let Some([one]) = budget.payload["models"].as_array().map(Vec::as_slice) else {
        return;
    };
    let Some(model) = one["model"].as_str() else {
        return;
    };
    if !usage["model"].is_null() && usage["model"] != model {
        return;
    }
    if let Some(window) = windows().get(model) {
        report.payload["usage"]["contextWindow"] = Value::from(*window);
    }
}

/// Project trust: what a project declares and the user's decision, kept per project.
fn trust(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Folder {
        folder: String,
    }
    match method {
        "harness_project_trust" => {
            let call: Folder = args(params)?;
            json(host.project_trust(&folder(&call.folder)?)?)
        }
        "harness_trust_project" => {
            #[derive(Deserialize)]
            struct Call {
                folder: String,
                digests: Vec<String>,
            }
            let call: Call = args(params)?;
            json(host.trust_project(&folder(&call.folder)?, &digests(call.digests)?)?)
        }
        "harness_distrust_project" => {
            #[derive(Deserialize)]
            struct Call {
                project: String,
            }
            let call: Call = args(params)?;
            json(host.distrust_project(&project_path(&call.project)?)?)
        }
        "harness_trusted_projects" => json(host.trusted_projects()?),
        _ => Err("unknown method".into()),
    }
}

/// « Réglages → MCP »: the user's servers of this machine and its projects', read-only.
fn mcp(
    host: &HarnessHost,
    method: &str,
    params: &Value,
    disconnected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Name {
        name: String,
    }
    match method {
        "harness_mcp_servers" => {
            #[derive(Deserialize)]
            struct Call {
                /// Absent or `null`: none besides the trusted projects.
                #[serde(default)]
                folders: Option<Vec<String>>,
            }
            let call: Call = args(params)?;
            let folders = crate::mcp::folders(call.folders.unwrap_or_default());
            json(host.mcp_settings(&folders)?)
        }
        "harness_mcp_add" => {
            #[derive(Deserialize)]
            struct Call {
                name: String,
                config: Value,
            }
            let call: Call = args(params)?;
            let name = crate::mcp::server_name(&call.name)?;
            json(host.add_mcp_server(&name, &crate::mcp::server_config(call.config)?)?)
        }
        "harness_mcp_remove" => {
            let call: Name = args(params)?;
            json(host.remove_mcp_server(&crate::mcp::server_reference(&call.name)?)?)
        }
        "harness_mcp_enable" => {
            #[derive(Deserialize)]
            struct Call {
                name: String,
                enabled: bool,
            }
            let call: Call = args(params)?;
            let name = crate::mcp::server_reference(&call.name)?;
            json(host.enable_mcp_server(&name, call.enabled)?)
        }
        "harness_mcp_probe" => {
            #[derive(Deserialize)]
            struct Call {
                name: String,
                /// Absent or `null`: the one row of the name, as before.
                #[serde(default)]
                source: Option<String>,
                /// The probe is never a task's: a `taskId` is refused, never ignored.
                #[serde(default, rename = "taskId")]
                task_id: Option<Value>,
            }
            let call: Call = args(params)?;
            if call.task_id.is_some() {
                return Err(
                    "harness_mcp_probe takes no taskId: the probe runs outside any task".into(),
                );
            }
            let name = crate::mcp::server_reference(&call.name)?;
            let source = crate::mcp::server_source(call.source)?;
            json(host.probe_mcp_server(&name, source.as_deref())?)
        }
        // The servers of a session another harness runs on this machine (orcharness-bash).
        "harness_mcp_gateway" => crate::mcp_gateway::rpc(host, params, disconnected),
        _ => mcp_task(host, method, params, disconnected),
    }
}

/// A task's MCP servers and the OAuth login of a remote one (issue #136).
fn mcp_task(
    host: &HarnessHost,
    method: &str,
    params: &Value,
    disconnected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Value, String> {
    use orcharness_rpc::mcp::{
        McpLoginPaste, McpLoginRef, McpServerRef, McpTaskServer, McpTaskServers,
    };
    let server = |call: McpTaskServer| -> Result<(String, String), String> {
        Ok((
            task_id(&call.task_id)?,
            crate::mcp::server_reference(&call.name)?,
        ))
    };
    type Named = (String, Option<String>, Option<String>);
    let named = |call: McpServerRef| -> Result<Named, String> {
        let task = call.task_id.as_deref().map(task_id).transpose()?;
        let source = crate::mcp::server_source(call.source)?;
        Ok((crate::mcp::server_reference(&call.name)?, task, source))
    };
    match method {
        "harness_mcp_statuses" => {
            let call: McpTaskServers = args(params)?;
            json(host.mcp_statuses(&task_id(&call.task_id)?)?)
        }
        "harness_mcp_connect" => {
            let (task, name) = server(args(params)?)?;
            json(host.mcp_connect(&task, &name)?)
        }
        "harness_mcp_disconnect" => {
            let (task, name) = server(args(params)?)?;
            json(host.mcp_disconnect(&task, &name)?)
        }
        "harness_mcp_login" => {
            let (name, task, source) = named(args(params)?)?;
            json(host.mcp_login_for_connection(
                &name,
                task.as_deref(),
                source.as_deref(),
                disconnected,
            )?)
        }
        "harness_mcp_logout" => {
            let (name, task, source) = named(args(params)?)?;
            json(host.mcp_logout(&name, task.as_deref(), source.as_deref())?)
        }
        "harness_mcp_login_status" => {
            let call: McpLoginRef = args(params)?;
            json(host.mcp_login_status(call.login)?)
        }
        "harness_mcp_login_paste" => {
            let call: McpLoginPaste = args(params)?;
            json(host.mcp_login_paste(call.login, &call.url)?)
        }
        "harness_mcp_login_cancel" => {
            let call: McpLoginRef = args(params)?;
            json(host.mcp_login_cancel(call.login)?)
        }
        "harness_mcp_prompts" => {
            let call: McpTaskServers = args(params)?;
            json(host.mcp_prompts(&task_id(&call.task_id)?)?)
        }
        "harness_mcp_prompt" => {
            let call: orcharness_rpc::mcp::McpPromptCall = args(params)?;
            let arguments = call.arguments.unwrap_or_default();
            let bounded = |text: &str| text.len() <= 64 * 1024 && !text.contains('\0');
            if !bounded(&call.name) || !arguments.iter().all(|(k, v)| bounded(k) && bounded(v)) {
                return Err(
                    "invalid prompt name or argument (64 KiB at most, no null character)".into(),
                );
            }
            let ask = crate::session::McpPromptAsk {
                server: crate::mcp::server_name(&call.server)?,
                name: call.name,
                arguments,
            };
            let text = host.mcp_prompt(&task_id(&call.task_id)?, ask)?;
            json(orcharness_rpc::mcp::McpPromptText { text })
        }
        _ => Err("unknown method".into()),
    }
}

/// A provider and, for Claude, one of its accounts: absent, the default one.
#[derive(Deserialize)]
struct Provider {
    provider: String,
    #[serde(default)]
    account: Option<String>,
}

/// An instance id named by the window, checked; absent stays absent.
fn instance_id(value: Option<&str>) -> Result<Option<crate::providers::InstanceId>, String> {
    value.map(crate::providers::InstanceId::parse).transpose()
}

impl Provider {
    fn account(&self) -> Result<crate::engines::AccountId, String> {
        account_id(self.account.as_deref())
    }
}

/// Engine accounts, and the pinned Codex a machine may lack.
fn accounts(
    host: &HarnessHost,
    method: &str,
    params: &Value,
    disconnected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Value, String> {
    match method {
        "harness_account" => {
            #[derive(Deserialize)]
            struct Call {
                #[serde(flatten)]
                provider: Provider,
                /// Wins over `account`; an instance billed to the API has no quotas.
                #[serde(default)]
                instance: Option<String>,
            }
            let call: Call = args(params)?;
            let account = call.provider.account()?;
            match instance_id(call.instance.as_deref())? {
                Some(instance) => json(host.instance_account(&call.provider.provider, &instance)?),
                None => json(host.account(&call.provider.provider, &account)?),
            }
        }
        "harness_install_codex" => json(host.install_codex(|_, _| {})?),
        "harness_install_cancel" => json(host.cancel_install()?),
        // The login stays on the machine: the window relays its link and its code.
        // On a remote machine, ChatGPT and Grok need an explicit device code.
        "harness_login" => {
            #[derive(Deserialize)]
            struct Call {
                #[serde(flatten)]
                provider: Provider,
                #[serde(default)]
                email: Option<String>,
                #[serde(rename = "loginMethod")]
                login_method: Option<orcharness_rpc::accounts::LoginMethod>,
            }
            let call: Call = args(params)?;
            if REMOTE
                && call.provider.provider != "claude"
                && call.login_method != Some(orcharness_rpc::accounts::LoginMethod::Device)
            {
                return Err(
                    "remote sign-in requires Claude or a device code for ChatGPT or Grok".into(),
                );
            }
            let email = email(call.email.as_deref())?;
            let account = call.provider.account()?;
            json(host.login_with_method(
                &call.provider.provider,
                &account,
                email.as_deref(),
                call.login_method,
                disconnected,
                |_| {},
            )?)
        }
        "harness_login_url" => {
            let call: Provider = args(params)?;
            json(host.login_url(&call.provider, &call.account()?)?)
        }
        "harness_login_device_code" => {
            let call: Provider = args(params)?;
            json(host.login_device_code(&call.provider, &call.account()?)?)
        }
        "harness_login_cancel" => {
            let call: Provider = args(params)?;
            json(host.cancel_login(&call.provider, &call.account()?)?)
        }
        "harness_logout" => {
            let call: Provider = args(params)?;
            json(host.logout(&call.provider, &call.account()?)?)
        }
        _ => Err("unknown method".into()),
    }
}

/// The accounts of an engine that has several (`has_accounts`), named by its id.
fn engine_accounts(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Engine {
        engine: String,
    }
    let Engine { engine } = args(params)?;
    let engine = EngineChoice::parse(&engine)?;
    match method {
        "harness_engine_accounts" => json(host.engine_accounts(engine)?),
        "harness_engine_account_home" => {
            #[derive(Deserialize)]
            struct Call {
                account: String,
            }
            let call: Call = args(params)?;
            let home = host.engine_account_home(engine, &account_id(Some(&call.account))?)?;
            Ok(serde_json::json!({ "home": home }))
        }
        "harness_engine_account_add" => {
            #[derive(Deserialize)]
            struct Call {
                name: String,
            }
            let call: Call = args(params)?;
            json(host.create_engine_account(engine, &call.name)?)
        }
        "harness_engine_account_rename" => {
            #[derive(Deserialize)]
            struct Call {
                account: String,
                name: String,
            }
            let call: Call = args(params)?;
            let account = account_id(Some(&call.account))?;
            json(host.rename_engine_account(engine, &account, &call.name)?)
        }
        "harness_engine_account_remove" => {
            #[derive(Deserialize)]
            struct Call {
                account: String,
            }
            let call: Call = args(params)?;
            json(host.remove_engine_account(engine, &account_id(Some(&call.account))?)?)
        }
        _ => Err("unknown method".into()),
    }
}

/// Installing an engine, and the providers of an ACP agent (`engine_setup`). On an SSH
/// machine too, but its login opens no terminal there: the machine only writes its
/// script, which the window runs through the user's `ssh -t` in a terminal of the PC.
fn engine_setup(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Engine {
        engine: String,
    }
    let Engine { engine } = args(params)?;
    let engine = EngineChoice::parse(&engine)?;
    match method {
        // The program this machine runs for the engine, its compatibility and orcharness's
        // copy (DEV-ESC-82): read here, on the machine of the session.
        "harness_engine_maintenance" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "snake_case")]
            enum Refresh {
                Focus,
                Manual,
            }
            #[derive(Deserialize)]
            struct Call {
                refresh: Option<Refresh>,
            }
            match args::<Call>(params)?.refresh {
                Some(refresh) => {
                    json(host.refresh_engine_program(engine, matches!(refresh, Refresh::Manual))?)
                }
                None => json(host.engine_maintenance(engine)?),
            }
        }
        "harness_engine_runtime_remove" => json(host.remove_engine_runtime(engine)?),
        "harness_engine_install" => json(host.install_engine(engine, |_, _| {})?),
        "harness_engine_login_terminal" => {
            // `orcharness-kerneld` runs on the PC: its terminal is the user's, as in the window.
            json(if REMOTE {
                host.engine_login_script(engine)?
            } else {
                host.engine_login_terminal(engine)?
            })
        }
        "harness_engine_sign_out" => {
            #[derive(Deserialize)]
            struct Call {
                provider: String,
                credential: String,
            }
            let call: Call = args(params)?;
            json(host.engine_sign_out(engine, &call.provider, &call.credential)?)
        }
        _ => Err("unknown method".into()),
    }
}

fn factory_reset(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "harness_factory_reset" => json(host.factory_reset(args(params)?)?),
        _ => Err("unknown method".into()),
    }
}

pub(crate) fn dispatch_client(
    host: &HarnessHost,
    method: &str,
    params: Value,
    client: &crate::reset::gate::Client,
) -> Result<Value, String> {
    if method == "harness_factory_reset" {
        json(host.reset_from_client(args(params)?, Some(client))?)
    } else {
        dispatch(host, method, params)
    }
}

fn systems(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "harness_system_import" => {
            let call: orcharness_rpc::systems::SystemImport = args(params)?;
            json(host.import_system(std::path::Path::new(&dir_path(&call.path)?))?)
        }
        "harness_systems" => json(host.systems()?),
        "harness_system_inspect" => {
            let call: orcharness_rpc::systems::SystemRef = args(params)?;
            json(host.inspect_system(&call.id)?)
        }
        "harness_system_revoke" => {
            let call: orcharness_rpc::systems::SystemRef = args(params)?;
            json(host.revoke_system(&call.id)?)
        }
        _ => unreachable!("dispatch only passes catalog methods"),
    }
}

/// Validates method parameters and dispatches a host RPC request.
pub fn dispatch(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    dispatch_on_connection(host, method, params, None)
}

pub(crate) fn dispatch_on_connection(
    host: &HarnessHost,
    method: &str,
    params: Value,
    disconnected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Value, String> {
    route(host, method, &params, disconnected).map_err(|error| {
        let mut allowed = session_folder(method, &params);
        allowed.extend(named_task(&params));
        allowed.extend(named_server(method, &params));
        allowed.extend(crate::extensions::echoed(method, &params));
        let told = public_error(&params, error.clone(), &allowed);
        crate::extensions::with_code(&error, told)
    })
}

/// The session a request names, by its id: the harness made it or agreed to its form
/// ([`task_id`]), a refusal says which session it is about. Any other value of the field
/// stays hidden, as does the id anywhere it is not `taskId`.
fn named_task(params: &Value) -> Option<String> {
    task_id(params["taskId"].as_str()?).ok()
}

/// The MCP server the harness beside this one asks for, by its name: a refusal says which server
/// it is about, and the names of an extension's are long. Only a text with the form of such a
/// name, in that field: a tool's arguments stay hidden, as does anything else sent as a server.
fn named_server(method: &str, params: &Value) -> Option<String> {
    let name = params["server"].as_str()?;
    let named =
        method == "harness_mcp_gateway" && orcharness_kernel_core::mcp::valid_server_name(name);
    named.then(|| name.to_owned())
}

/// The folder a request names as its session's, as the client sent it and as resolved:
/// the one echo [`public_error`] lets through, so that a refusal of that folder (too big,
/// gone, changed) reaches the user who chose it. Only an absolute path to an existing
/// folder: any other value of the field stays hidden as before.
fn session_folder(method: &str, params: &Value) -> Vec<String> {
    let field = match method {
        "harness_start" | "harness_prepare" => "repo",
        "harness_folder_kind" => "folder",
        _ => return Vec::new(),
    };
    let Some(sent) = params[field].as_str() else {
        return Vec::new();
    };
    match folder(sent) {
        Ok(resolved) => vec![sent.to_owned(), resolved.display().to_string()],
        Err(_) => Vec::new(),
    }
}

/// Bound the index by the error, never a multi-megabyte attachment. Only errors
/// pay for this comparison. A 31-byte overlap contains at least one aligned
/// 16-byte block of the input, even when a validator truncated it on both ends.
///
/// `allowed`: what the error may repeat of the request ([`session_folder`], [`named_task`],
/// [`named_server`]).
fn public_error(params: &Value, error: String, allowed: &[String]) -> String {
    use std::collections::HashSet;
    const BLOCK: usize = 16;
    const HIDDEN: &str = "request refused: the diagnostic contained client data";
    fn echoes(value: &Value, blocks: &HashSet<&[u8]>) -> bool {
        let matches = |s: &str| {
            s.as_bytes()
                .as_chunks::<BLOCK>()
                .0
                .iter()
                .any(|b| blocks.contains(b.as_slice()))
        };
        match value {
            Value::String(value) => matches(value),
            Value::Array(values) => values.iter().any(|v| echoes(v, blocks)),
            Value::Object(fields) => fields.iter().any(|(k, v)| matches(k) || echoes(v, blocks)),
            _ => false,
        }
    }
    if error.len() > 4096 {
        return "request refused: diagnostic too long".into();
    }
    // Checked without the allowed echoes, each cut out so that no block spans its place.
    let mut checked = error.clone();
    let mut allowed: Vec<&String> = allowed.iter().filter(|a| !a.is_empty()).collect();
    allowed.sort_by_key(|a| std::cmp::Reverse(a.len()));
    for echo in allowed {
        checked = checked.replace(echo.as_str(), "\0");
    }
    let blocks = checked
        .split('\0')
        .flat_map(|part| part.as_bytes().windows(BLOCK))
        .collect();
    if checked.len() >= BLOCK && echoes(params, &blocks) {
        return HIDDEN.into();
    }
    error
}

#[cfg(feature = "orchestration")]
fn mission_call(
    harness: &orcharness_kernel_core::harness::Harness,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    match method {
        "harness_mission_state" => {
            let call: TaskCall = args(params)?;
            harness
                .mission_state(&task_id(&call.task_id)?)
                .map_err(|error| error.to_string())
        }
        "harness_mission_decide" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Call {
                task_id: String,
                decision: orcharness_kernel_core::harness::MissionOperatorDecision,
            }
            let call: Call = args(params)?;
            harness
                .decide_mission(&task_id(&call.task_id)?, call.decision)
                .map_err(|error| error.to_string())
        }
        _ => Err("unknown mission method".into()),
    }
}

#[cfg(feature = "orchestration")]
fn block_locked_mission_worktree(
    harness: &orcharness_kernel_core::harness::Harness,
    method: &str,
    task: &str,
) -> Result<(), String> {
    if matches!(
        method,
        "harness_start"
            | "harness_prepare"
            | "harness_resume"
            | orcharness_rpc::methods::RESUME_AFTER_TURN
            | "harness_send"
            | "harness_send_fresh"
            | "harness_steer"
            | "harness_user_shell"
            | "harness_side_question"
            | "harness_wake_set"
            | "harness_goal_set"
            | "harness_goal_control"
            | "harness_plan_control"
            | "harness_apply_changes"
            | "harness_delete"
            | "harness_publish_changes"
            | "harness_rebase_task"
            | "harness_worktree_release"
            | "harness_restore_checkpoint"
            | "harness_undo_turn"
            | "harness_redo_turn"
            | "harness_root_restore"
            | "harness_compact"
            | "harness_fork_task"
    ) {
        harness
            .guard_mission_worker_mutation(
                task,
                matches!(method, "harness_start" | "harness_prepare"),
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn route(
    host: &HarnessHost,
    method: &str,
    params: &Value,
    disconnected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Value, String> {
    // Reads may own SQLite statements or start account helpers too: drain them
    // before closing the journal. Reset alone reserves admission exclusively.
    let _work = if method != "harness_factory_reset" {
        host.ready_ref()
            .ok()
            .map(|ready| ready.reset.enter())
            .transpose()?
    } else {
        None
    };
    if matches!(
        method,
        "harness_resume"
            | orcharness_rpc::methods::RESUME_AFTER_TURN
            | "harness_prepare"
            | "harness_send"
    ) && (params.get("extraDirectories").is_some()
        || params.get("worktreeReader").is_some()
        || params.get("rootAttribution").is_some())
    {
        return Err("Additional directories can only be granted at session start".into());
    }
    crate::org::note_actor(host, method, params)?;
    if params.get("offline").is_some() && method != "harness_start" {
        return Err("A session is offline from its start: harness_start alone takes it".into());
    }
    if matches!(
        method,
        "harness_resume"
            | orcharness_rpc::methods::RESUME_AFTER_TURN
            | "harness_prepare"
            | "harness_send"
    ) && params["ephemeral"].as_bool() == Some(true)
    {
        return Err("ephemeral is only available when starting a new task".into());
    }
    if let Some(task) = params["taskId"].as_str() {
        #[cfg(feature = "orchestration")]
        if let Ok(ready) = host.ready_ref() {
            block_locked_mission_worktree(&ready.harness, method, task)?;
        }
        if !matches!(
            method,
            "harness_start"
                | "harness_close"
                | "harness_delete"
                | "harness_stop"
                | "harness_interrupt"
                | "harness_interrupt_agent"
                | "harness_journal"
                | "harness_transcript"
                | "harness_session_folder"
        ) && host
            .ready_ref()
            .is_ok_and(|ready| ready.harness.journal().is_ephemeral(task))
        {
            return Err("this operation is unavailable on an ephemeral session".into());
        }
    }
    match method {
        "harness_factory_reset" => factory_reset(host, method, params),
        "harness_system_import"
        | "harness_systems"
        | "harness_system_inspect"
        | "harness_system_revoke" => systems(host, method, params),
        "harness_status"
        | "harness_kernels"
        | "harness_activity"
        | "harness_usage_summary"
        | "harness_engines"
        | "harness_driver_enable"
        | "harness_provider_instances"
        | "harness_provider_instance_add"
        | "harness_provider_instance_update"
        | "harness_provider_instance_remove"
        | "harness_models"
        | "harness_model_catalog"
        | "harness_session_folder"
        | "harness_browse"
        | "harness_folder_kind"
        | "harness_catalog"
        | "harness_transcript"
        | "harness_turn_history"
        | "harness_turn_attachments"
        | "harness_fork_receipt"
        | "harness_workers"
        | "harness_sessions"
        | "harness_changes"
        | "harness_session_roots"
        | "harness_worktree_proof"
        | "harness_read_file"
        | "harness_list_dir"
        | "harness_project_rules"
        | "harness_card_payload"
        | "harness_journal" => reads(host, method, params),
        "harness_start"
        | "harness_start_admission"
        | "harness_native_import_check"
        | "harness_prepare"
        | "harness_resume"
        | orcharness_rpc::methods::RESUME_AFTER_TURN
        | "harness_send"
        | "harness_send_admission"
        | "harness_send_fresh"
        | "harness_steer"
        | "harness_side_question"
        | "harness_rewrite_text"
        | "harness_plan_decide"
        | "harness_user_shell"
        | "harness_wake_set"
        | "harness_goal_set"
        | "harness_goal_control"
        | "harness_goal_get"
        | "harness_plan_control"
        | "harness_plan_state"
        | "harness_mission_state"
        | "harness_mission_decide"
        | "harness_interrupt"
        | "harness_interrupt_agent"
        | "harness_stop"
        | "harness_stop_turn"
        | "harness_close"
        | "harness_delete"
        | "harness_project_rule_revoke"
        | "harness_answer"
        | "harness_answer_question"
        | "harness_question_left"
        | "harness_apply_changes"
        | "harness_root_restore"
        | "harness_worktree_release_preview"
        | "harness_worktree_release"
        | "harness_restore_checkpoint"
        | "harness_undo_turn"
        | "harness_redo_turn"
        | "harness_compact"
        | "harness_session_title_set"
        | "harness_session_archive_set"
        | "harness_fork_task" => sessions(host, method, params),
        "harness_account"
        | "harness_install_codex"
        | "harness_install_cancel"
        | "harness_login"
        | "harness_login_url"
        | "harness_login_device_code"
        | "harness_login_cancel"
        | "harness_logout" => accounts(host, method, params, disconnected),
        "harness_engine_accounts"
        | "harness_engine_account_home"
        | "harness_engine_account_add"
        | "harness_engine_account_rename"
        | "harness_engine_account_remove" => engine_accounts(host, method, params),
        "harness_engine_install"
        | "harness_engine_login_terminal"
        | "harness_engine_sign_out"
        | "harness_engine_maintenance"
        | "harness_engine_runtime_remove" => engine_setup(host, method, params),
        "harness_project_trust"
        | "harness_trust_project"
        | "harness_distrust_project"
        | "harness_trusted_projects" => trust(host, method, params),
        "harness_memory"
        | "harness_memory_add"
        | "harness_memory_decide"
        | "harness_memory_forget"
        | "harness_memory_resume" => crate::memory::rpc(host, method, params),
        "harness_extensions"
        | "harness_extension_review"
        | "harness_extension_install"
        | "harness_extension_set"
        | "harness_extension_hook"
        | "harness_extension_remove" => crate::extensions::rpc(host, method, params),
        "harness_policy" | "harness_audit" | "harness_audit_note" => {
            crate::org::rpc(host, method, params)
        }
        "harness_mcp_servers"
        | "harness_mcp_add"
        | "harness_mcp_remove"
        | "harness_mcp_enable"
        | "harness_mcp_probe"
        | "harness_mcp_statuses"
        | "harness_mcp_connect"
        | "harness_mcp_disconnect"
        | "harness_mcp_login"
        | "harness_mcp_login_status"
        | "harness_mcp_login_paste"
        | "harness_mcp_login_cancel"
        | "harness_mcp_logout"
        | "harness_mcp_prompts"
        | "harness_mcp_prompt"
        | "harness_mcp_gateway" => mcp(host, method, params, disconnected),
        // Updates an engine's program with the tool that installed it (DEV-ESC-82): on an
        // SSH machine and in `orcharness-kerneld` too, so that a window or a phone triggers it remotely.
        "harness_engine_update" => crate::maintenance::rpc(host, method, params.clone()),
        // Places of the machine's engines, for « Exécution et file » (DEV-ESC-45).
        "harness_engine_places" | "harness_set_engine_limit" => {
            crate::places::rpc(host, method, params.clone())
        }
        // The experimental modules: their flags, their settings files, and a task's
        // change published or replayed on its project (`modules`).
        "harness_flags"
        | "harness_flag_set"
        | "harness_secret_identities"
        | "harness_secret_identities_save"
        | "harness_secret_value_set"
        | "harness_secret_value_remove"
        | "harness_provider_endpoint_add"
        | "harness_publish_changes"
        | "harness_rebase_task" => crate::modules::rpc(host, method, params.clone()),
        _ => Err("unknown method".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn goal_identity_binds_controls_to_the_goal_read_even_after_a_replacement() {
        use orcharness_kernel_core::flags::{write_file, Flag};
        use orcharness_kernel_core::harness::{GoalAction, GoalKey, GoalRequest};

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let folder = dir.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        write_file(&data, Flag::RuntimeGoal, Some(true)).unwrap();
        let host = HarnessHost::open(data);
        let harness = &host.ready_ref().unwrap().harness;
        let task = "desk-goal-identity";
        harness.create_task_in_folder(&folder, task).unwrap();
        let set = || {
            let spec = serde_json::from_value(json!({"objective": "COING"})).unwrap();
            harness
                .set_goal(task, crate::sessions::goal_spec(spec))
                .unwrap()
        };
        let get = || dispatch(&host, "harness_goal_get", json!({"taskId": task})).unwrap();
        let control = |action: &str, id: &str, key: &str| {
            let params = json!({
                "taskId": task, "action": action, "idempotencyKey": key, "expectedGoalId": id
            });
            dispatch(&host, "harness_goal_control", params)
        };
        let first = set();
        assert_eq!(get()["id"], first.id);
        let cleared = control("clear", &first.id, "first").unwrap();
        assert_eq!(cleared["status"], "cleared");
        let second = set();
        assert_ne!(first.id, second.id);
        let current = get();
        assert_eq!(current["id"], second.id);
        // A lost reply can be recovered, but its key cannot change targets.
        assert_eq!(control("clear", &first.id, "first").unwrap(), current);
        let error = control("clear", &second.id, "first").unwrap_err();
        assert!(error.contains("already used"), "{error}");
        for action in ["pause", "clear", "resume"] {
            let error = control(action, &first.id, action).unwrap_err();
            assert!(error.contains("goal changed"), "{action}: {error}");
            assert_eq!(get(), current);
        }
        let events = harness.journal().task_events(task).unwrap();
        assert_eq!(events.iter().filter(|e| e.kind == "goal.status").count(), 1);
        assert!(!events
            .iter()
            .any(|e| matches!(e.kind.as_str(), "task.reopened" | "turn.started")));
        let paused = control("pause", &second.id, "pause").unwrap();
        assert_eq!(paused["status"], "paused");
        assert_eq!(control("pause", &second.id, "pause").unwrap(), paused);
        // A resume made it to the journal but no turn started before the host stopped.
        let resume = json!({
            "taskId": task, "action": "resume", "idempotencyKey": "again", "expectedGoalId": second.id
        });
        let method = "harness_goal_control";
        let identity = request_identity(method, &resume).unwrap().unwrap();
        let key = GoalKey {
            key_digest: &identity.key_digest,
            request_digest: &identity.request_digest,
        };
        harness
            .control_goal_if_current(task, GoalAction::Resume, Some(key), false, Some(&second.id))
            .unwrap();
        let request = || harness.goal_request(task, key).unwrap().unwrap();
        assert_eq!(request(), GoalRequest::Waiting);
        // Existing clients still omit the optional field.
        let clear = json!({"taskId": task, "action": "clear"});
        let cleared = dispatch(&host, "harness_goal_control", clear).unwrap();
        assert_eq!(cleared["status"], "cleared");
        let third = set();
        assert_eq!(request(), GoalRequest::Settled);
        let before = harness.journal().task_events(task).unwrap().len();
        assert_eq!(dispatch(&host, method, resume).unwrap()["id"], third.id);
        assert_eq!(harness.journal().task_events(task).unwrap().len(), before);
    }

    #[test]
    fn goal_identity_is_announced_only_when_enabled_and_never_ignored_when_invalid() {
        use orcharness_kernel_core::flags::{write_file, Flag};

        let dir = tempfile::tempdir().unwrap();
        for enabled in [false, true] {
            let data = dir.path().join(enabled.to_string());
            write_file(&data, Flag::RuntimeGoal, Some(enabled)).unwrap();
            let host = HarnessHost::open(data);
            let status = dispatch(&host, "harness_status", Value::Null).unwrap();
            assert_eq!(
                status["goalIdentityProtocol"].as_u64(),
                enabled.then_some(1)
            );
            if !enabled {
                continue;
            }
            for id in [
                json!(null),
                json!(""),
                json!(" "),
                json!(3),
                json!("g".repeat(257)),
            ] {
                let params = json!({"taskId":"desk-goal", "action":"pause", "expectedGoalId":id});
                let error = dispatch(&host, "harness_goal_control", params).unwrap_err();
                assert!(error.contains("expectedGoalId"), "{id}: {error}");
            }
            let other = json!({"taskId":"desk-goal", "action":"pause", "expectedGoal":"a"});
            assert!(dispatch(&host, "harness_goal_control", other).is_err());
        }
    }

    #[test]
    fn scheduled_time_limit_is_announced_only_on_a_ready_host() {
        let data = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(data.path().to_path_buf());
        let status = dispatch(&host, "harness_status", Value::Null).unwrap();
        if status["available"] == true {
            assert_eq!(status["scheduledTimeLimitProtocol"], 1);
            assert_eq!(status["stopTurnProtocol"], 1);
            assert_eq!(status["scheduledTurnProtocol"], 1);
        } else {
            assert!(status.get("scheduledTimeLimitProtocol").is_none());
        }
    }

    #[test]
    fn scheduled_time_limit_is_a_closed_extension_to_a_targeted_stop() {
        let data = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(data.path().to_path_buf());
        if host.ready_ref().is_err() {
            return;
        }
        let stop = |params| dispatch(&host, "harness_stop_turn", params);
        let mut call = json!({
            "taskId":"desk-scheduled", "expectedCreated":1, "expectedCreatedMs":2,
            "expectedTurn":1, "expectedStartedSeq":3,
        });
        assert_eq!(stop(call.clone()), Ok(json!(false)));
        let key = "inser-rule:private-marker";
        call["scheduledTimeLimit"] = json!({"idempotencyKey":key});
        let start = request_identity("harness_start", &json!({"idempotencyKey":key}))
            .unwrap()
            .unwrap();
        assert_eq!(targeted_stop(&call).unwrap().1, Some(start.key_digest));
        assert_eq!(stop(call.clone()), Ok(json!(false)));
        for invalid in [
            Value::Null,
            json!(true),
            json!([]),
            json!({}),
            json!({"idempotencyKey":7}),
            json!({"idempotencyKey":""}),
            json!({"idempotencyKey":"private-marker"}),
            json!({"idempotencyKey":"inser-rule:"}),
            json!({"idempotencyKey":"inser-rule: "}),
            json!({"idempotencyKey":format!("inser-rule:{}", "x".repeat(246))}),
            json!({"idempotencyKey":key, "reason":"private-marker"}),
        ] {
            let mut bad = call.clone();
            bad["scheduledTimeLimit"] = invalid;
            let error = stop(bad).unwrap_err();
            assert!(!error.contains("private-marker"));
        }
        let mut bad = call.clone();
        bad["reason"] = json!("private-marker");
        assert!(!stop(bad).unwrap_err().contains("private-marker"));
        call["expectedStartedSeq"] = json!(0);
        assert!(stop(call).is_err());
    }

    #[test]
    fn model_catalog_only_exposes_public_claude_aliases() {
        let model = |alias: &str, resolved: &str| orcharness_kernel_core::engine::ModelInfo {
            input_modalities: Vec::new(),
            id: alias.into(),
            resolved_id: Some(resolved.into()),
            name: alias.into(),
            description: String::new(),
            release_date: None,
            context_window: None,
            context_options: Default::default(),
            efforts: Vec::new(),
            default_effort: None,
            fast: None,
            modes: Vec::new(),
        };
        let models = [
            model("haiku", "claude-haiku-5-5"),
            model("opus", "claude-opus-5-6[1m]"),
            model("sonnet", "claude-sonnet-5-5-20261127"),
            model("default", "claude-opus-5-6"),
            model("haiku", "claude-haiku-5-5-private"),
            model("opus", "claude-haiku-5-5"),
            model("private", "claude-private-5-5"),
            model("sonnet", "https://gateway.invalid/private"),
        ];
        let raw = json(&models).unwrap();
        assert!(raw[0].get("resolvedId").is_none());
        assert_eq!(model_catalog_response("codex", &models).unwrap(), raw);
        let catalog = model_catalog_response("claude", &models).unwrap();
        assert_eq!(catalog[0]["id"], "haiku");
        assert_eq!(catalog[0]["resolvedId"], "claude-haiku-5-5");
        assert_eq!(catalog[1]["resolvedId"], "claude-opus-5-6[1m]");
        assert_eq!(catalog[2]["resolvedId"], "claude-sonnet-5-5-20261127");
        for i in 3..models.len() {
            assert_eq!(catalog[i], raw[i]);
        }
    }

    #[test]
    fn grok_history_can_show_its_catalog_estimate_without_a_connected_model_picker() {
        let rows = || {
            let row = |seq, kind: &str, payload| JournalEventView {
                seq,
                ts_ms: 0,
                task_id: "desk-grok".into(),
                turn: Some(2),
                kind: kind.into(),
                payload,
            };
            [
                row(
                    316,
                    "engine.grok.usage",
                    json!({"usage":{"totalTokens":7038,"inputTokens":7003}}),
                ),
                row(
                    315,
                    "budget.usage",
                    json!({"engine":"orcharness-grok","tokens":99123,
                    "added":{"tokens":7038},"models":[{"model":"grok-4.7-build-fast"}]}),
                ),
            ]
        };
        let catalog = || {
            std::collections::BTreeMap::from([
                ("grok-4.7".to_owned(), 500000),
                ("grok-4.7-build-fast".to_owned(), 256000),
            ])
        };
        let mut history = rows();
        grok_context_for_display(&mut history, catalog);
        assert_eq!(history[0].payload["usage"]["contextWindow"], 256000);
        assert_eq!(history[0].payload["usage"]["totalTokens"], 7038);
        assert_eq!(history[1].payload, rows()[1].payload);
        grok_context_for_display(&mut history, || panic!("never replace a recorded window"));
        let mut missing = rows();
        grok_context_for_display(&mut missing, Default::default);
        assert!(missing[0].payload["usage"]["contextWindow"].is_null());
        for case in 0..8 {
            let mut pair = rows();
            match case {
                0 => pair[1].turn = Some(1),
                1 => pair[1].task_id = "another".into(),
                2 => pair[1].payload["engine"] = json!("orcharness-openrouter"),
                3 => pair[1].payload["added"]["tokens"] = json!(42),
                4 => pair[1].payload["models"] = json!([{"model":"grok-4.7"},{"model":"other"}]),
                5 => pair[1].kind = "turn.started".into(),
                6 => pair[0].kind = "engine.openrouter.usage".into(),
                _ => pair[0].payload["usage"]["model"] = json!("another"),
            }
            grok_context_for_display(&mut pair, catalog);
            assert!(
                pair[0].payload["usage"]["contextWindow"].is_null(),
                "case {case}"
            );
        }
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn mission_rpc_shows_unavailable_execution_and_replays_the_operator_receipt() {
        use orcharness_kernel_core::harness::{Harness, HarnessConfig, NullSink};
        use orcharness_kernel_core::permissions::{Decision, StaticApprover};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let mut config = HarnessConfig::new(dir.path());
        config.flags =
            orcharness_kernel_core::flags::Flags::load(dir.path(), Some("missions"), &[]).unwrap();
        // Exercise the same RPC handlers against SQLite without opening a service.
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Deny {
                reason: "fixture denies tools".into(),
            })),
            Arc::new(NullSink),
        )
        .unwrap();
        let journal = harness.journal();
        journal.append("desk-mission", None, "mission.revision_proposed", json!({
            "number":1,"revision":"fixture","plan":{"permissionMode":"auto"},"planDigest":"fixture"
        })).unwrap();
        let state = |task: &str| {
            mission_call(&harness, "harness_mission_state", &json!({"taskId":task})).unwrap()
        };
        let decide = |revision: &str, action: &str| {
            mission_call(
                &harness,
                "harness_mission_decide",
                &json!({
                    "taskId":"desk-mission","decision":{
                        "operator":"fixture","idempotencyKey":"same-request","revision":revision,"action":action
                    }
                }),
            )
        };
        assert_eq!(state("desk-mission")["state"], "awaiting_approval");
        assert_eq!(state("desk-mission")["executionAvailable"], false);
        assert!(decide("former", "approve").unwrap_err().contains("stale"));
        let held = decide("fixture", "approve").unwrap();
        assert_eq!(held["approved"], false);
        assert_eq!(held["state"], "held");
        assert_eq!(state("desk-mission")["executionAvailable"], false);
        assert!(state("desk-mission")["reason"]
            .as_str()
            .unwrap()
            .contains("stops"));
        assert_eq!(decide("fixture", "approve").unwrap(), held);
        assert!(decide("fixture", "cancel")
            .unwrap_err()
            .contains("idempotency"));

        let worker = format!("mission-{}", "a".repeat(48));
        assert!(block_locked_mission_worktree(&harness, "harness_start", &worker).is_err());
        journal
            .append(
                &worker,
                None,
                "mission.worker_assigned",
                json!({"coordinator":"desk-mission"}),
            )
            .unwrap();
        for method in [
            "harness_resume",
            "harness_apply_changes",
            "harness_publish_changes",
            "harness_restore_checkpoint",
            "harness_delete",
        ] {
            assert!(
                block_locked_mission_worktree(&harness, method, &worker).is_err(),
                "{method}"
            );
        }
        assert!(block_locked_mission_worktree(&harness, "harness_transcript", &worker).is_ok());
        assert!(block_locked_mission_worktree(&harness, "harness_delete", "ordinary-task").is_ok());
    }

    #[test]
    fn idempotency_fingerprints_include_the_complete_request_and_method() {
        let params = json!({"taskId":"c", "consigne":"hello", "attachments":[], "idempotencyKey":"client-key"});
        let a = request_identity("harness_send", &params).unwrap().unwrap();
        let b = request_identity("harness_send", &params).unwrap().unwrap();
        assert_eq!(a.key_digest, b.key_digest);
        assert_eq!(a.request_digest, b.request_digest);
        assert!(!a.key_digest.contains("client-key"));
        let mut changed = params.clone();
        changed["consigne"] = json!("different");
        assert_ne!(
            a.request_digest,
            request_identity("harness_send", &changed)
                .unwrap()
                .unwrap()
                .request_digest
        );
        assert_ne!(
            a.request_digest,
            request_identity("harness_resume", &params)
                .unwrap()
                .unwrap()
                .request_digest
        );
        changed["idempotencyKey"] = json!("");
        assert!(request_identity("harness_send", &changed).is_err());
    }

    #[test]
    fn fresh_context_checks_the_shape_before_opening_anything() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().join("data"));
        let status = dispatch(&host, "harness_status", json!({})).unwrap();
        let flags = &host.ready_ref().unwrap().flags;
        if status["available"] == true && crate::session::fresh::supported(flags) {
            assert_eq!(status["freshContextProtocol"], 1);
        } else {
            assert!(status.get("freshContextProtocol").is_none());
        }
        let off =
            orcharness_kernel_core::flags::Flags::load(dir.path(), Some("claude.sdk=off"), &[])
                .unwrap();
        assert!(!crate::session::fresh::supported(&off));
        let method = "harness_send_fresh";
        let params = json!({
            "taskId":"desk-fresh-1", "engine":"claude", "consigne":"Next", "attachments":[],
            "expectedTurn":1, "expectedCreated":1, "expectedCreatedMs":123, "attended":true,
            "idempotencyKey":"same-request"
        });
        for key in [
            "idempotencyKey",
            "expectedTurn",
            "expectedCreated",
            "expectedCreatedMs",
            "engine",
        ] {
            let mut missing = params.clone();
            missing.as_object_mut().unwrap().remove(key);
            let refused = dispatch(&host, method, missing).unwrap_err();
            assert!(refused.contains(key), "{key}: {refused}");
        }
        for (key, value) in [
            ("consigne", json!("  /goal OLD")),
            ("consigne", json!(" ")),
            ("attended", json!(false)),
            ("unattended", json!(true)),
            ("engine", json!("codex")),
            ("origin", json!({"client":"tool","request":"123"})),
            ("attachments", json!([{}])),
            ("images", json!([{}])),
            ("codeMode", json!(true)),
            ("workers", json!(true)),
        ] {
            let mut bad = params.clone();
            bad[key] = value;
            let refused = dispatch(&host, method, bad).unwrap_err();
            assert!(refused.contains("fresh context"), "{key}: {refused}");
        }
        let fresh = request_identity(method, &params).unwrap().unwrap();
        let ordinary = request_identity("harness_send", &params).unwrap().unwrap();
        assert_eq!(fresh.key_digest, ordinary.key_digest);
        assert_ne!(fresh.request_digest, ordinary.request_digest);
    }

    /// `harness_send` names an engine it knows, with an account or instance only beside it,
    /// before anything about the task; a key binds the engine too, so a replay that names
    /// another engine is another request. The host announces the switch.
    #[test]
    fn a_send_that_names_an_engine_is_checked_and_announced() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().join("data"));
        let send = |extra: Value| {
            let mut params = json!({
                "taskId": "desk-switch-1", "consigne": "suite", "attachments": [],
                "model": null, "effort": null, "fast": null,
            });
            for (key, value) in extra.as_object().unwrap() {
                params[key] = value.clone();
            }
            dispatch(&host, "harness_send", params).unwrap_err()
        };
        let unknown = send(json!({ "engine": "unknown" }));
        assert!(
            unknown.contains("engine unknown is not plugged"),
            "{unknown}"
        );
        let orphan = send(json!({ "account": "work" }));
        assert!(orphan.contains("name the engine"), "{orphan}");
        // A known engine on a task this host does not run: refused as any send is.
        let closed = send(json!({ "engine": "codex" }));
        assert!(closed.contains("unknown in this app window"), "{closed}");
        let closed = send(json!({ "engine": null }));
        assert!(closed.contains("unknown in this app window"), "{closed}");

        let params = json!({ "taskId": "c", "consigne": "suite", "attachments": [],
            "engine": "codex", "idempotencyKey": "k" });
        let mut other = params.clone();
        other["engine"] = json!("claude");
        assert_ne!(
            request_identity("harness_send", &params)
                .unwrap()
                .unwrap()
                .request_digest,
            request_identity("harness_send", &other)
                .unwrap()
                .unwrap()
                .request_digest
        );
        if host.ready_ref().is_ok() && orcharness_kernel_sandbox::require().is_ok() {
            let status = serde_json::to_value(host.status()).unwrap();
            assert_eq!(status["engineSwitchProtocol"], 1);
        }
    }

    /// A resume of an agy task replayed by its key in a build without agy is refused, never
    /// answered with the success stored before the engine left this build.
    #[cfg(not(feature = "agy"))]
    #[test]
    fn a_replayed_resume_of_an_agy_task_is_refused_without_the_feature() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().join("data"));
        let params = json!({
            "taskId": "desk-agy-1", "engine": "agy", "consigne": "suite", "attachments": [],
            "idempotencyKey": "client-key",
        });
        let identity = request_identity("harness_resume", &params)
            .unwrap()
            .unwrap();
        let journal = host.ready_ref().unwrap().harness.journal();
        let task = "desk-agy-1";
        let events = [
            ("task.created", json!({ "repo": dir.path() })),
            ("engine.agy.usage", json!({})),
            (
                "turn.queued_by_user",
                json!({
                    "idempotencyKeyDigest": identity.key_digest,
                    "requestDigest": identity.request_digest,
                    "admissionId": "a1",
                    "idempotentResponse": { "taskId": task, "state": "starting" },
                }),
            ),
            ("turn.started", json!({ "admissionId": "a1" })),
        ];
        for (kind, payload) in events {
            journal.append(task, Some(1), kind, payload).unwrap();
        }
        let refused = dispatch(&host, "harness_resume", params).unwrap_err();
        assert!(
            refused.contains("Antigravity (agy), on standby"),
            "{refused}"
        );
    }

    /// The digest of a keyed request is the one earlier hosts journaled (the request without
    /// its key, serialized as a whole): a retry across an update is still recognized.
    #[test]
    fn a_keyed_request_digest_is_unchanged_by_hashing_it_in_one_pass() {
        let params = json!({
            "taskId": "c", "consigne": "Look", "attachments": [{"name":"a","content":"data:"}],
            "images": [{"content":"data:image/png;base64,AAAA"}], "model": null,
            "idempotencyKey": "client-key", "runtime": {"z": 1, "a": [1, 2]},
        });
        let mut request = params.clone();
        request.as_object_mut().unwrap().remove("idempotencyKey");
        let mut earlier = Sha256::new();
        earlier.update(b"harness_send");
        earlier.update([0]);
        earlier.update(serde_json::to_vec(&request).unwrap());
        assert_eq!(
            request_identity("harness_send", &params)
                .unwrap()
                .unwrap()
                .request_digest,
            format!("{:x}", earlier.finalize())
        );
    }

    #[test]
    fn invalid_turn_limits_never_reach_admission() {
        for (field, invalid) in [
            ("maxSteps", json!(0)),
            ("maxSteps", json!(-1)),
            ("maxSteps", json!(1.5)),
            ("maxCostUsd", json!(-0.2)),
            ("maxCostUsd", json!(0)),
            ("maxCostUsd", json!("1")),
        ] {
            let mut input = json!({"consigne":"do the work","attachments":[]});
            input[field] = invalid;
            assert!(
                args::<TurnFields>(input)
                    .and_then(TurnFields::into_turn)
                    .is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn worktree_reader_is_only_accepted_for_a_new_plan_in_a_private_folder() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let mut input = json!({
            "taskId":"desk-reader", "repo":dir.path(), "engine":"claude",
            "placement":"folder","permissionMode":"plan", "consigne":"Check","attachments":[],
            "worktreeReader":{"taskId":"desk-absent","created":1,"generation":1,"identity":"obsolete"}
        });
        for method in ["harness_prepare", "harness_send", "harness_resume"] {
            let error = dispatch(&host, method, input.clone()).unwrap_err();
            assert!(
                error.contains("only be granted at session start"),
                "{error}"
            );
        }
        for (field, value) in [
            ("permissionMode", json!("auto")),
            ("workers", json!(true)),
            ("placement", json!("worktree")),
            ("extraDirectories", json!([dir.path()])),
            ("ephemeral", json!(true)),
        ] {
            let mut denied = input.clone();
            denied[field] = value;
            let error = dispatch(&host, "harness_start", denied).unwrap_err();
            assert!(error.contains("Plan kernel alone"), "{field}: {error}");
        }
        let error = dispatch(&host, "harness_start", input.clone()).unwrap_err();
        assert!(error.contains("no longer verified"), "{error}");
        input["worktreeReader"]["path"] = json!(dir.path());
        assert!(dispatch(&host, "harness_start", input).is_err());
        assert!(host
            .ready_ref()
            .unwrap()
            .harness
            .journal()
            .task_events("desk-reader")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn an_offline_session_is_asked_for_at_its_start_in_plan_or_refused() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        if !orcharness_kernel_core::harness::offline::available() {
            return;
        }
        let status = dispatch(&host, "harness_status", json!({})).unwrap();
        assert_eq!(status["offlineSessionProtocol"], 1);
        let input = json!({
            "taskId":"desk-offline", "repo":dir.path(), "engine":"claude",
            "placement":"folder","permissionMode":"plan", "consigne":"Read","attachments":[],
            "offline": true
        });
        for method in [
            "harness_prepare",
            "harness_send",
            "harness_resume",
            "harness_fork_task",
        ] {
            let error = dispatch(&host, method, input.clone()).unwrap_err();
            assert!(
                error.contains("offline from its start"),
                "{method}: {error}"
            );
        }
        for (field, value, why) in [
            ("permissionMode", json!("auto"), "needs Plan mode"),
            ("permissionMode", json!("full"), "needs Plan mode"),
            ("placement", json!("worktree"), "needs Plan mode"),
            ("workers", json!(true), "needs Plan mode"),
            ("engine", json!("opencode"), "Codex or Claude Code only"),
        ] {
            let mut denied = input.clone();
            denied[field] = value;
            let error = dispatch(&host, "harness_start", denied).unwrap_err();
            assert!(error.contains(why), "{field}: {error}");
        }
        let mut unclear = input.clone();
        unclear["offline"] = json!("yes");
        assert!(dispatch(&host, "harness_start", unclear).is_err());
        let journal = host.ready_ref().unwrap().harness.journal();
        assert!(journal.task_events("desk-offline").unwrap().is_empty());

        // Admitted without its echo, as a host that did not know the field did: read again, and
        // nothing is promised of that session.
        let mut earlier = input;
        earlier["idempotencyKey"] = json!("earlier");
        let once = request_identity("harness_start", &earlier)
            .unwrap()
            .unwrap();
        let kept = json!({"taskId": "desk-offline", "state": "starting"});
        journal
            .admit_start(
                &once.key_digest,
                &once.request_digest,
                "desk-offline",
                kept.clone(),
            )
            .unwrap();
        for kind in ["task.created", "turn.started"] {
            let turn = (kind == "turn.started").then_some(1);
            journal
                .append("desk-offline", turn, kind, json!({}))
                .unwrap();
        }
        assert_eq!(dispatch(&host, "harness_start", earlier).unwrap(), kept);
    }

    #[test]
    fn extra_directories_are_never_silently_ignored_or_added_after_start() {
        let host = HarnessHost::unavailable("should not reach admission");
        let mut input = json!({
            "taskId":"desk-directory-grant", "repo":std::env::temp_dir(),
            "engine":"codex","placement":"folder","permissionMode":"auto",
            "consigne":"Check", "attachments":[], "extraDirectories":["relative"]
        });
        let error = dispatch(&host, "harness_start", input.clone()).unwrap_err();
        assert!(error.contains("absolute"), "{error}");
        input["extraDirectories"] = json!([std::env::temp_dir()]);
        for method in ["harness_prepare", "harness_send", "harness_resume"] {
            let error = dispatch(&host, method, input.clone()).unwrap_err();
            assert_eq!(
                error, "Additional directories can only be granted at session start",
                "{method}"
            );
        }
    }

    #[test]
    fn model_context_survives_turn_selection_and_rejects_invalid_overrides() {
        let read = |context: Value| {
            args::<TurnFields>(json!({"consigne":"Hello", "attachments":[],
                "modelContext":context
            }))
            .and_then(TurnFields::into_turn)
        };
        assert!(read(Value::Null).unwrap().model.is_none());
        let settings = json!({"window":500000,"autoCompact":{"percent":80}});
        let choice = read(settings.clone()).unwrap().model.unwrap();
        let selected = choice.selection("grok");
        assert_eq!(selected["modelContext"], settings);
        assert_eq!(
            serde_json::from_value::<orcharness_kernel_core::engine::ModelChoice>(selected)
                .unwrap(),
            choice
        );
        for invalid in [
            json!({"window":0}),
            json!({"autoCompact":{"percent":101}}),
            json!({"autoCompact":{"percent":0}}),
            json!({"autoCompact":{"tokens":0}}),
            json!({"window":256000,"autoCompact":{"tokens":500000}}),
            json!({"unknown":1}),
        ] {
            assert!(read(invalid).is_err());
        }
    }

    #[test]
    fn turn_fields_read_the_names_of_the_console() {
        let fields: TurnFields = args(json!({
            "consigne": "Hello", "attachments": [], "model": null, "effort": null,
            "fast": null, "permissionMode": "auto",
        }))
        .unwrap();
        assert_eq!(fields.permission_mode, Some(PermissionMode::Auto));
        // An older client says nothing of who answers: not unattended for the classifier
        // flag, and never attended for Docker (the same rule as Bash's).
        let turn = fields.into_turn().unwrap();
        assert!(!turn.unattended && !turn.attended);
        let fields: TurnFields = args(json!({
            "consigne": "Hello", "attachments": [], "model": null, "effort": null,
            "fast": null, "attended": true,
        }))
        .unwrap();
        assert!(fields.into_turn().unwrap().attended);
        let fields: TurnFields = args(json!({
            "consigne": "Hello", "attachments": [], "model": null, "effort": null,
            "fast": null, "unattended": true,
        }))
        .unwrap();
        assert!(fields.into_turn().unwrap().unattended);
    }

    /// `images` is optional (an older client sends none) and checked once, here: a type that
    /// is not an image, bytes that are not one, an oversized one or too many refuse the
    /// message, in French, before anything is admitted.
    #[test]
    fn images_of_a_message_are_checked_at_the_rpc_boundary() {
        let png = crate::attachments::tests::png_url(64, 48);
        let send = |images: Value| {
            dispatch(
                &HarnessHost::unavailable("harness unavailable"),
                "harness_send",
                json!({"taskId":"desk-img", "consigne":"Look", "attachments":[], "images": images}),
            )
        };
        let refused = |images: Value| send(images).unwrap_err();
        let text = refused(json!([{ "content": "data:text/plain;base64,aGk=" }]));
        assert_eq!(
            text,
            "images[0] refused: unsupported type (PNG, JPEG, GIF or WebP expected)"
        );
        let text =
            refused(json!([{ "name": "faux.png", "content": "data:image/png;base64,aGk=" }]));
        assert!(
            text.starts_with("images[0] refused: not a complete"),
            "{text}"
        );
        let wide = crate::attachments::tests::png_url(4000, 10);
        let text = refused(json!([{ "content": wide }]));
        assert!(text.contains("4000x10 px, over 3000 px"), "{text}");
        let heavy = format!(
            "data:image/png;base64,{}",
            "A".repeat(orcharness_kernel_core::image::MAX_PASTE_BYTES / 3 * 4 + 8)
        );
        let text = refused(json!([{ "content": heavy }]));
        assert!(text.contains("refused: more than"), "{text}");
        let many: Vec<Value> = (0..11).map(|_| json!({ "content": png })).collect();
        assert_eq!(refused(json!(many)), "10 images at most per message");

        // Valid, and without `images` at all: the turn is built and only then the missing
        // harness answers.
        let fields: TurnFields = args(json!({
            "consigne": "", "attachments": [], "images": [{ "name": "capture.png", "content": png }],
        }))
        .unwrap();
        let turn = fields.into_turn().unwrap();
        assert_eq!((turn.consigne.as_str(), turn.images.len()), ("", 1));
        assert_eq!(turn.images[0].label, "capture.png");
        let fields: TurnFields = args(json!({ "consigne": "Hello", "attachments": [] })).unwrap();
        assert!(fields.into_turn().unwrap().images.is_empty());
    }

    /// An RPC error never sends back what the client sent: whatever the field and however
    /// Serde would quote it, the error says what was expected and where, never the value.
    /// `images` and `attachments` name the element and the property; a client's MIME type is
    /// never repeated.
    #[test]
    fn an_rpc_error_never_echoes_client_data() {
        let secret = "SECRETBYTES".repeat(100);
        let payload = format!("data:image/png;base64,{secret}");
        let send = |params: Value| {
            dispatch(
                &HarnessHost::unavailable("harness unavailable"),
                "harness_send",
                params,
            )
            .unwrap_err()
        };
        let base = || json!({"taskId":"desk-img", "consigne":"Look", "attachments":[]});
        let with = |field: &str, value: Value| {
            let mut params = base();
            params[field] = value;
            send(params)
        };
        for (field, value) in [
            ("permissionMode", json!(payload)),
            ("permissionMode", json!("x".repeat(5000))),
            ("model", json!([payload])),
            ("model", json!({ payload.as_str(): 1 })),
            ("runtime", json!({ payload.as_str(): 1 })),
            ("consigne", json!(7)),
            ("images", json!(payload)),
            ("images", json!([payload])),
            ("images", json!([{ "content": 7, "name": payload }])),
            (
                "images",
                json!([{ "content": format!("data:{secret};base64,AAAA") }]),
            ),
            (
                "images",
                json!([{ "content": "data:text/plain;base64,aGk=" }]),
            ),
            ("attachments", json!(payload)),
            (
                "attachments",
                json!([{ "name": "a", "content": [payload] }]),
            ),
            // Swapped: both strings, so only decoding sees it.
            (
                "attachments",
                json!([{ "name": payload, "content": "a.txt" }]),
            ),
            ("model", json!(payload)),
            ("effort", json!(format!("{secret} high"))),
            ("fast", json!(payload)),
            ("taskId", json!(payload)),
        ] {
            let error = with(field, value);
            assert!(!error.contains("SECRET"), "{field}: {error}");
            assert!(!error.contains("xxxxx"), "{field}: {error}");
            assert!(!error.contains("text/plain"), "{field}: {error}");
            assert!(!error.contains('`'), "{field}: {error}");
            assert!(error.len() < 300, "{field}: {error}");
        }
        assert_eq!(
            with("permissionMode", json!(payload)),
            "invalid parameters: unknown variant (expected: one of plan, auto, full)"
        );
        assert_eq!(
            with("consigne", json!(7)),
            "invalid parameters: invalid type (integer instead of: a string)"
        );
        assert_eq!(
            with("images", json!("x")),
            "invalid parameters: images: a list is expected"
        );
        assert_eq!(
            with(
                "images",
                json!([{ "content": "data:image/png;base64,iVBORw0KGgo=" }, { "content": 7 }])
            ),
            "invalid parameters: images[1].content: a string is expected"
        );
        assert_eq!(
            with(
                "attachments",
                json!([{ "name": payload, "content": "a.txt" }])
            ),
            "attachments[0].content: a base64 data: URL is expected"
        );
        assert_eq!(
            with("model", json!(payload)),
            "model: invalid name (letters, digits and ._:-[]/ only, 80 characters at most)"
        );
        assert_eq!(
            with("attachments", json!([{ "content": "data:" }])),
            "invalid parameters: attachments[0].name: a string is expected"
        );
        assert_eq!(
            with(
                "images",
                json!([{ "content": "data:text/plain;base64,aGk=" }])
            ),
            "images[0] refused: unsupported type (PNG, JPEG, GIF or WebP expected)"
        );
    }

    #[test]
    fn review_policy_is_validated_before_a_turn_is_accepted() {
        let fields: TurnFields = args(json!({
            "consigne":"Review", "attachments":[], "review":{"trigger":"manual","reviewer":{"kind":"agent","name":"codex-review"}}, "requestReview":true
        })).unwrap();
        let turn = fields.into_turn().unwrap();
        assert!(turn.request_review);
        assert!(matches!(
            turn.review.unwrap().trigger,
            orcharness_kernel_core::harness::ReviewTrigger::Manual
        ));
        let invalid: TurnFields =
            args(json!({"consigne":"Review","attachments":[],"review":{"maxCorrections":3}}))
                .unwrap();
        assert!(invalid.into_turn().is_err());
        assert!(args::<TurnFields>(
            json!({"consigne":"Review","attachments":[],"review":{"shell":"arbitrary"}})
        )
        .is_err());
    }

    #[test]
    fn an_account_left_out_by_an_older_window_is_the_default_one() {
        let call: Provider = args(json!({ "provider": "claude" })).unwrap();
        assert!(call.account().unwrap().is_default());
        let call: Provider = args(json!({ "provider": "claude", "account": "travail-1" })).unwrap();
        assert_eq!(call.account().unwrap().as_str(), "travail-1");
        let call: Provider = args(json!({ "provider": "claude", "account": "../x" })).unwrap();
        assert!(call.account().is_err());
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        // An account that is not there is refused, never replaced by the default one.
        let models = dispatch(
            &host,
            "harness_models",
            json!({ "engine": "claude", "account": "absent-1" }),
        );
        assert!(models.unwrap_err().contains("absent-1"));
    }

    /// Installing an engine and signing an ACP agent's provider out, by the names of the
    /// console: an id that reads as an option never reaches the agent, and an engine
    /// orcharness does not install says so. (The terminal login is tested without a window,
    /// in `engine_setup`.)
    #[test]
    fn engine_setup_is_reached_by_the_names_of_the_console() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let out = json!({ "engine": "opencode", "provider": "--all", "credential": "x" });
        let refused = dispatch(&host, "harness_engine_sign_out", out).unwrap_err();
        assert_eq!(refused, "unknown sign-in");
        let claude = dispatch(
            &host,
            "harness_engine_install",
            json!({ "engine": "claude" }),
        );
        assert!(claude.unwrap_err().contains("is not installed from"));
        let unknown = dispatch(
            &host,
            "harness_engine_install",
            json!({ "engine": "gemini" }),
        );
        assert!(unknown.unwrap_err().contains("not plugged"));
        for method in [
            "harness_engine_install",
            "harness_engine_login_terminal",
            "harness_engine_sign_out",
            "harness_engine_runtime_remove",
        ] {
            assert!(crate::daemon::STARTS_WORK.contains(&method), "{method}");
        }
        // Reading the program writes nothing that a reserved shutdown must refuse.
        assert!(!crate::daemon::STARTS_WORK.contains(&"harness_engine_maintenance"));
        let claude = json!({ "engine": "claude" });
        let refused = dispatch(&host, "harness_engine_runtime_remove", claude).unwrap_err();
        assert!(refused.contains("does not install"), "{refused}");
        let unknown = dispatch(
            &host,
            "harness_engine_maintenance",
            json!({ "engine": "gemini" }),
        );
        assert!(unknown.unwrap_err().contains("not plugged"));
    }

    /// « Réglages → Fournisseurs »: OpenRouter switched off and on again by the
    /// console's names, the registry answering each time; Codex is refused.
    #[test]
    fn an_api_driver_is_switched_off_and_on_by_the_console_names() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let openrouter = |engines: &Value| {
            engines
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"] == "openrouter")
                .unwrap()["enabled"]
                .clone()
        };
        assert_eq!(
            openrouter(&dispatch(&host, "harness_engines", json!({})).unwrap()),
            true
        );
        let off = json!({ "driver": "openrouter", "enabled": false });
        assert_eq!(
            openrouter(&dispatch(&host, "harness_driver_enable", off).unwrap()),
            false
        );
        assert_eq!(
            openrouter(&dispatch(&host, "harness_engines", json!({})).unwrap()),
            false
        );
        let on = json!({ "driver": "openrouter", "enabled": true });
        assert_eq!(
            openrouter(&dispatch(&host, "harness_driver_enable", on).unwrap()),
            true
        );
        let codex = json!({ "driver": "codex", "enabled": false });
        let refused = dispatch(&host, "harness_driver_enable", codex).unwrap_err();
        assert!(refused.contains("its connections"), "{refused}");
        let unknown = json!({ "driver": "gemini", "enabled": false });
        assert!(dispatch(&host, "harness_driver_enable", unknown).is_err());
        assert!(dispatch(&host, "harness_driver_enable", json!({})).is_err());
    }

    /// A protected MCP server and its authorization server on one loopback port, as far
    /// as a login goes before the browser: a 401 challenge, RFC 9728 and RFC 8414
    /// metadata, dynamic registration.
    fn protected_mcp_server() -> u16 {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { break };
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let base = format!("http://127.0.0.1:{port}");
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (status, extra, body) = match path.as_str() {
                    "/mcp" => (
                        "401 Unauthorized",
                        format!("WWW-Authenticate: Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"\r\n"),
                        String::new(),
                    ),
                    "/.well-known/oauth-protected-resource/mcp" => ("200 OK", String::new(), json!({
                        "resource": format!("{base}/mcp"), "authorization_servers": [base.clone()] }).to_string()),
                    "/.well-known/oauth-authorization-server" => ("200 OK", String::new(), json!({
                        "issuer": base, "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"), "registration_endpoint": format!("{base}/register"),
                        "response_types_supported": ["code"] }).to_string()),
                    "/register" => ("200 OK", String::new(), json!({ "client_id": "dyn-1" }).to_string()),
                    _ => ("404 Not Found", String::new(), String::new()),
                };
                let _ = write!(socket, "HTTP/1.1 {status}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
        });
        port
    }

    /// The MCP methods a terminal client drives (issue #136): a task's statuses and
    /// switches refuse a task without servers; a login of a user's server returns its URL
    /// and waits, refuses a return URL of another login, ends when cancelled; a logout
    /// says whether a credential was stored. Each is classified for a reserved shutdown.
    #[test]
    fn mcp_logins_and_task_switches_by_their_rpc_names() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let port = protected_mcp_server();
        let config = json!({ "type": "remote", "url": format!("http://127.0.0.1:{port}/mcp") });
        dispatch(
            &host,
            "harness_mcp_add",
            json!({ "name": "docs", "config": config }),
        )
        .unwrap();
        let none = json!({ "taskId": "desk-none" });
        let refused = dispatch(&host, "harness_mcp_statuses", none).unwrap_err();
        assert!(refused.contains("has no open MCP server"), "{refused}");
        let one = json!({ "taskId": "desk-none", "name": "docs" });
        assert!(dispatch(&host, "harness_mcp_connect", one.clone()).is_err());
        assert!(dispatch(&host, "harness_mcp_disconnect", one).is_err());

        let login = dispatch(&host, "harness_mcp_login", json!({ "name": "docs" })).unwrap();
        assert_eq!(login["server"], "docs");
        assert_eq!(login["registration"], "registered");
        assert_eq!(login["state"]["status"], "waiting");
        let url = login["url"].as_str().unwrap();
        assert!(
            url.starts_with(&format!("http://127.0.0.1:{port}/authorize?")),
            "{url}"
        );
        assert!(url.contains("code_challenge_method=S256") && url.contains("client_id=dyn-1"));
        let id = login["login"].clone();
        let status = dispatch(&host, "harness_mcp_login_status", json!({ "login": id })).unwrap();
        assert_eq!(status["state"]["status"], "waiting");
        let forged = format!(
            "{}?code=c&state=forged",
            login["redirectUri"].as_str().unwrap()
        );
        let paste = json!({ "login": id, "url": forged });
        let refused = dispatch(&host, "harness_mcp_login_paste", paste).unwrap_err();
        assert!(refused.contains("state"), "{refused}");
        let cancelled =
            dispatch(&host, "harness_mcp_login_cancel", json!({ "login": id })).unwrap();
        assert_eq!(cancelled["state"]["status"], "failed");
        assert!(dispatch(&host, "harness_mcp_login_status", json!({ "login": 999 })).is_err());
        let gone = dispatch(&host, "harness_mcp_logout", json!({ "name": "docs" })).unwrap();
        assert_eq!(gone, json!({ "removed": false }));
        let picked = json!({ "name": "docs", "source": "user" });
        let picked = dispatch(&host, "harness_mcp_logout", picked).unwrap();
        assert_eq!(picked, json!({ "removed": false }));
        let other = json!({ "name": "docs", "source": "elsewhere" });
        let refused = dispatch(&host, "harness_mcp_probe", other).unwrap_err();
        assert!(refused.contains("invalid source"), "{refused}");
        let tied = json!({ "name": "docs", "taskId": "desk-none", "source": "user" });
        let refused = dispatch(&host, "harness_mcp_probe", tied).unwrap_err();
        assert!(refused.contains("takes no taskId"), "{refused}");
        assert!(dispatch(&host, "harness_mcp_login", json!({ "name": "absent" })).is_err());
        for (method, works) in [
            ("harness_mcp_statuses", false),
            ("harness_mcp_connect", true),
            ("harness_mcp_disconnect", false),
            ("harness_mcp_login", true),
            ("harness_mcp_login_status", false),
            ("harness_mcp_login_paste", true),
            ("harness_mcp_login_cancel", false),
            ("harness_mcp_logout", true),
        ] {
            assert_eq!(
                crate::daemon::STARTS_WORK.contains(&method),
                works,
                "{method}"
            );
        }
    }

    /// A streamable HTTP server that announces prompts: `review code` takes a required
    /// `topic` and an optional `style`; its text names the arguments it got. Its one tool,
    /// `echo`, answers `écho`.
    fn prompt_mcp_server() -> u16 {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { break };
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let (mut line, mut length) = (String::new(), 0);
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let message: Value = serde_json::from_slice(&body).unwrap();
                let Some(id) = message.get("id") else {
                    let _ = write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
                    continue;
                };
                let arguments = &message["params"]["arguments"];
                let result = match message["method"].as_str() {
                    Some("prompts/list") => json!({ "prompts": [{
                        "name": "review code", "description": "Review\u{1b}[2J code",
                        "arguments": [
                            { "name": "topic", "description": "What to review", "required": true },
                            { "name": "style" } ] }] }),
                    Some("prompts/get") => json!({ "messages": [
                        { "role": "user", "content": { "type": "text",
                            "text": format!("review {} {}", arguments["topic"], arguments["style"]) } },
                        { "role": "user", "content": { "type": "image", "data": "AA==", "mimeType": "image/png" } }] }),
                    Some("tools/list") => json!({ "tools": [
                        { "name": "echo", "inputSchema": { "type": "object" } }] }),
                    Some("tools/call") => {
                        json!({ "content": [{ "type": "text", "text": "écho" }] })
                    }
                    _ => {
                        json!({ "protocolVersion": "2025-03-26", "capabilities": { "prompts": {} } })
                    }
                };
                let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
                let _ = write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len());
            }
        });
        port
    }

    fn bonjour() -> crate::attachments::Turn {
        crate::attachments::Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: "Hello".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        }
    }

    /// Waits until the session of `task` is idle (its turn over).
    fn idle(host: &HarnessHost, task: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while host.sessions().unwrap()[task].view().state != crate::hub::TaskState::Idle {
            assert!(
                std::time::Instant::now() < deadline,
                "the turn does not end"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[cfg(unix)]
    #[test]
    fn extra_directories_reach_the_new_folder_kernel_and_its_journal() {
        use crate::engines::{self, AccountId};
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = dir.path().join("main");
        let shared = dir.path().join("other");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&shared).unwrap();
        let shared = orcharness_kernel_platform::canonicalize(shared).unwrap();
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data);
        assert_eq!(
            dispatch(&host, "harness_status", json!(null)).unwrap()["extraDirectoriesProtocol"],
            1
        );
        let path = dir.path().join("code.py");
        let target = shared.join("from_session");
        std::fs::write(
            &path,
            format!(
                "open({:?}, 'w').write('from user request')\n",
                target.display().to_string()
            ),
        )
        .unwrap();
        let code = format!("FAKE_CODE={}", path.display());
        let engine = engines::scripted_with("code", &dir.path().join("agent.log"), &[&code]);
        let id = "desk-extra-start";
        host.start_with_system(
            id.into(),
            &repo,
            engine,
            AccountId::default(),
            None,
            crate::workspace::Placement::Folder,
            PermissionMode::Auto,
            bonjour(),
            false,
            None,
            None,
            &[],
            false,
            std::slice::from_ref(&shared),
            false,
        )
        .unwrap();
        idle(&host, id);
        assert_eq!(
            std::fs::read_to_string(target).unwrap(),
            "from user request"
        );
        let events = host
            .ready_ref()
            .unwrap()
            .harness
            .journal()
            .task_events(id)
            .unwrap();
        let created = &events
            .iter()
            .find(|e| e.kind == "task.created")
            .unwrap()
            .payload;
        assert_eq!(created["extraDirectories"], json!([shared]));
    }

    #[cfg(unix)]
    #[test]
    fn ephemeral_one_shots_keep_the_live_result_off_disk() {
        use crate::engines::{self, AccountId};
        use crate::workspace::Placement;
        use orcharness_kernel_store::journal::Journal;
        use std::time::{Duration, Instant};

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip("the scripted engine needs Python 3");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data.clone());
        assert_eq!(
            dispatch(&host, "harness_status", json!(null)).unwrap()["ephemeralSessionProtocol"],
            1
        );
        assert_eq!(
            dispatch(
                &host,
                "harness_start",
                json!({
                    "taskId": "desk-ephemeral-workers",
                    "repo": repo,
                    "engine": "codex",
                    "placement": "folder",
                    "permissionMode": "auto",
                    "workers": true,
                    "ephemeral": true,
                    "consigne": "do not admit this prompt",
                    "attachments": []
                })
            )
            .unwrap_err(),
            "ephemeral sessions cannot start writing workers"
        );
        let on_disk = Journal::open_query_only(data.join("journal.sqlite3")).unwrap();
        let list = || {
            host.list_sessions(true)
                .unwrap()
                .into_iter()
                .map(|session| session.task_id)
                .collect::<std::collections::BTreeSet<_>>()
        };
        let start = |task: &str, behavior, ephemeral| {
            let log = dir.path().join(format!("{task}.log"));
            let mut turn = bonjour();
            turn.consigne = format!("prompt-marker-{task}");
            host.start_with_system(
                task.into(),
                &repo,
                engines::scripted(behavior, &log),
                AccountId::default(),
                None,
                Placement::Folder,
                PermissionMode::Auto,
                turn,
                false,
                None,
                None,
                &[],
                ephemeral,
                &[],
                false,
            )
        };
        let durable = ["desk-durable-one", "desk-durable-two"];
        for task in durable {
            start(task, "text", false).unwrap();
            idle(&host, task);
            dispatch(&host, "harness_close", json!({"taskId": task})).unwrap();
            let mut sessions = host.sessions().unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            while !sessions.get_mut(task).unwrap().join_if_finished().unwrap() {
                assert!(Instant::now() < deadline, "durable task did not close");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let expected = durable.map(str::to_owned).into_iter().collect();
        assert_eq!(list(), expected);
        let durable_before = on_disk.events_after(0, u32::MAX).unwrap();
        for task in durable {
            assert!(durable_before
                .iter()
                .any(|event| { event.task_id == task && event.kind == "turn.started" }));
        }
        assert!(start(durable[0], "text", true).is_err());
        assert_eq!(
            dispatch(
                &host,
                "harness_resume",
                json!({
                    "taskId": durable[0], "ephemeral": true, "consigne": "again", "attachments": []
                })
            )
            .unwrap_err(),
            "ephemeral is only available when starting a new task"
        );

        for (task, behavior, terminal_kind) in [
            ("desk-ephemeral-success", "tool", "turn.finished"),
            ("desk-ephemeral-failure", "crash", "turn.failed"),
            ("desk-ephemeral-cancelled", "wait", "turn.failed"),
        ] {
            start(task, behavior, true).unwrap();
            if behavior == "wait" {
                let log = dir.path().join(format!("{task}.log"));
                let deadline = Instant::now() + Duration::from_secs(60);
                while !std::fs::read_to_string(&log)
                    .is_ok_and(|text| text.contains("session/prompt"))
                {
                    assert!(
                        Instant::now() < deadline,
                        "the engine did not get its prompt"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(on_disk.task_events(task).unwrap().is_empty());
                assert_eq!(
                    dispatch(&host, "harness_stop", json!({"taskId": task})).unwrap(),
                    true
                );
            }
            idle(&host, task);
            let journal = host.ready_ref().unwrap().harness.journal();
            let events = journal.task_events(task).unwrap();
            assert!(events.iter().any(|event| event.kind == terminal_kind));
            if behavior == "wait" {
                assert!(events
                    .iter()
                    .any(|event| event.payload["reason"] == "interrupted"));
            }
            let transcript = dispatch(&host, "harness_transcript", json!({"taskId":task})).unwrap();
            assert!(transcript
                .to_string()
                .contains(&format!("prompt-marker-{task}")));
            if behavior == "tool" {
                let entries = transcript.as_array().unwrap();
                assert!(
                    entries.iter().any(|entry| {
                        entry["role"] == "assistant"
                            && entry["content"][0]["text"]
                                .as_str()
                                .is_some_and(|text| text.starts_with("Result: status: ok ("))
                    }),
                    "{transcript}"
                );
                assert!(
                    entries.iter().any(|entry| {
                        entry["role"] == "tool" && entry["content"][0]["output"] == "42\n"
                    }),
                    "{transcript}"
                );
                assert_eq!(
                    std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
                    "bonjour\n"
                );
            }
            assert_eq!(list(), expected);
            assert!(host
                .subscribe(|_| true)
                .unwrap()
                .tasks
                .iter()
                .all(|row| row.task.task_id != task));
            let resume =
                json!({"taskId": task, "engine": "codex", "consigne": "again", "attachments": []});
            assert!(dispatch(&host, "harness_resume", resume.clone()).is_err());
            assert!(on_disk.task_events(task).unwrap().is_empty());
            assert!(!data
                .join("transcripts")
                .join(format!("{task}.jsonl"))
                .exists());
            dispatch(&host, "harness_close", json!({"taskId": task})).unwrap();
            assert!(journal.task_events(task).unwrap().is_empty());
            assert!(!host.sessions().unwrap().contains_key(task));
            assert!(dispatch(&host, "harness_resume", resume).is_err());
        }
        assert_eq!(list(), expected);
        assert_eq!(on_disk.events_after(0, u32::MAX).unwrap(), durable_before);
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "bonjour\n"
        );
        for name in [
            "journal.sqlite3",
            "journal.sqlite3-wal",
            "journal.sqlite3-shm",
        ] {
            assert!(
                !String::from_utf8_lossy(&std::fs::read(data.join(name)).unwrap())
                    .contains("prompt-marker-desk-ephemeral")
            );
        }
    }

    /// A host whose user's file declares the remote server `docs` at `url`, and `task`
    /// started on the scripted agent, its first turn over (`docs` not reached yet).
    /// `None` when it cannot run here, said by a `SKIPPED` line.
    fn mcp_task(dir: &std::path::Path, url: &str, task: &str) -> Option<HarnessHost> {
        use crate::engines::{self, AccountId};
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return None;
        }
        let data = dir.join("data");
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data);
        let config = json!({ "type": "remote", "url": url });
        dispatch(
            &host,
            "harness_mcp_add",
            json!({ "name": "docs", "config": config }),
        )
        .unwrap();
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        host.start(
            task.into(),
            &repo,
            engines::scripted("text", &dir.join("agent.log")),
            AccountId::default(),
            None,
            crate::workspace::Placement::Folder,
            Default::default(),
            bonjour(),
            false,
        )
        .unwrap();
        idle(&host, task);
        Some(host)
    }

    /// The `mcp.status` events of `task` that say `status`.
    fn mcp_statuses_journaled(host: &HarnessHost, task: &str, status: &str) -> usize {
        let harness = &host.ready_ref().unwrap().harness;
        harness
            .journal()
            .task_events(task)
            .unwrap()
            .iter()
            .filter(|e| e.kind == "mcp.status" && e.payload["status"] == status)
            .count()
    }

    /// `harness_mcp_connect` between turns connects the server at once (issue #156): after
    /// `harness_mcp_disconnect`, it answers `connected`, as `harness_mcp_statuses` then
    /// says, with one `mcp.status` `connected` journaled for that change.
    #[test]
    fn mcp_connect_between_turns_answers_the_server_s_real_status() {
        let dir = tempfile::tempdir().unwrap();
        let task = "desk-mcp-connect-1";
        let url = format!("http://127.0.0.1:{}/mcp", prompt_mcp_server());
        let Some(host) = mcp_task(dir.path(), &url, task) else {
            return;
        };
        let listing = dispatch(&host, "harness_mcp_servers", json!({})).unwrap();
        let id = listing["servers"][0]["id"].as_str().unwrap();
        let one = json!({ "taskId": task, "name": id });
        let first = dispatch(&host, "harness_mcp_connect", one.clone()).unwrap();
        assert_eq!(first, json!({ "status": "connected" }));
        let before = mcp_statuses_journaled(&host, task, "connected");
        let off = dispatch(&host, "harness_mcp_disconnect", one.clone()).unwrap();
        assert_eq!(off, json!({ "status": "disabled" }));
        let on = dispatch(&host, "harness_mcp_connect", one).unwrap();
        assert_eq!(on, json!({ "status": "connected" }));
        let statuses = dispatch(&host, "harness_mcp_statuses", json!({ "taskId": task })).unwrap();
        assert_eq!(
            statuses,
            json!([{ "id": id, "name": "docs", "status": { "status": "connected" } }])
        );
        assert_eq!(mcp_statuses_journaled(&host, task, "connected"), before + 1);
    }

    /// A host whose user's file declares `docs` (`codemode: false` when `native`), and the
    /// scripted agent whose turn runs a cell that calls `tools.docs.echo()`, logging to the
    /// returned file what it gets (the native tools among them). `None` when it cannot run
    /// here, said by a `SKIPPED` line.
    fn off_host(
        dir: &std::path::Path,
        native: bool,
    ) -> Option<(
        HarnessHost,
        crate::engines::EngineChoice,
        std::path::PathBuf,
    )> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return None;
        }
        let data = dir.join("data");
        crate::engines::unsandboxed(&data);
        let host = HarnessHost::open(data);
        let url = format!("http://127.0.0.1:{}/mcp", prompt_mcp_server());
        let mut config = json!({ "type": "remote", "url": url });
        if native {
            config["codemode"] = json!(false);
        }
        let added = json!({ "name": "docs", "config": config });
        dispatch(&host, "harness_mcp_add", added).unwrap();
        let code = dir.join("cell.py");
        std::fs::write(&code, "print(tools.docs.echo())\n").unwrap();
        let log = dir.join("agent.log");
        let setting = format!("FAKE_CODE={}", code.display());
        let engine = crate::engines::scripted_with("code", &log, &[&setting]);
        Some((host, engine, log))
    }

    /// `task` started on `repo` (a new folder under `dir`) with `mcpDisabled`, in Auto
    /// (its cell and its call need no card), its first turn over.
    fn start_off(
        host: &HarnessHost,
        engine: crate::engines::EngineChoice,
        dir: &std::path::Path,
        task: &str,
        off: &[&str],
    ) {
        let repo = dir.join(task);
        std::fs::create_dir_all(&repo).unwrap();
        let off: Vec<String> = off.iter().map(|name| (*name).to_owned()).collect();
        host.start_with_system(
            task.into(),
            &repo,
            engine,
            crate::engines::AccountId::default(),
            None,
            crate::workspace::Placement::Folder,
            PermissionMode::Auto,
            bonjour(),
            false,
            None,
            None,
            &off,
            false,
            &[],
            false,
        )
        .unwrap();
        idle(host, task);
    }

    /// `task` prepared on `repo` (a new folder under `dir`, as [`start_off`] takes it),
    /// set up and waiting for its first message.
    fn prepare_off(
        host: &HarnessHost,
        engine: crate::engines::EngineChoice,
        dir: &std::path::Path,
        task: &str,
        model: Option<orcharness_kernel_core::engine::ModelChoice>,
    ) {
        let repo = dir.join(task);
        std::fs::create_dir_all(&repo).unwrap();
        host.prepare(
            task.into(),
            &repo,
            engine,
            crate::engines::AccountId::default(),
            None,
            crate::workspace::Placement::Folder,
            PermissionMode::Auto,
            false,
            None,
            None,
            None,
            model,
        )
        .unwrap();
        idle(host, task);
    }

    /// Whether `task`'s journal holds `text` in an event of `kind`.
    fn journaled(host: &HarnessHost, task: &str, kind: &str, text: &str) -> bool {
        let harness = &host.ready_ref().unwrap().harness;
        harness
            .journal()
            .task_events(task)
            .unwrap()
            .iter()
            .any(|e| e.kind == kind && e.payload.to_string().contains(text))
    }

    /// `docs` of `task` off before its first turn (issue #159): its cell's call is refused
    /// as for a disconnected server, `harness_mcp_statuses` says `disabled`, one
    /// `mcp.status` journals it, and `harness_mcp_connect` turns it back on.
    fn assert_off_then_back_on(host: &HarnessHost, task: &str) {
        let off = "turned off for this task";
        assert!(
            journaled(host, task, "host.result", off),
            "call not refused"
        );
        assert!(!journaled(host, task, "host.result", "écho"));
        let statuses = dispatch(host, "harness_mcp_statuses", json!({ "taskId": task }));
        let statuses = statuses.unwrap();
        let docs = statuses
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "docs");
        assert_eq!(docs.unwrap()["status"], json!({ "status": "disabled" }));
        assert_eq!(mcp_statuses_journaled(host, task, "disabled"), 1);
        let one = json!({ "taskId": task, "name": "docs" });
        let on = dispatch(host, "harness_mcp_connect", one).unwrap();
        assert_eq!(on, json!({ "status": "connected" }));
    }

    /// `mcpDisabled` on a cold start: the named server is off for the first turn, an
    /// unknown name is ignored, and a start without it reaches the server.
    #[test]
    fn mcp_disabled_turns_a_server_off_before_a_cold_first_turn() {
        let dir = tempfile::tempdir().unwrap();
        let Some((host, engine, _)) = off_host(dir.path(), false) else {
            return;
        };
        start_off(
            &host,
            engine,
            dir.path(),
            "desk-mcp-off-1",
            &["docs", "absent"],
        );
        assert_off_then_back_on(&host, "desk-mcp-off-1");
        start_off(&host, engine, dir.path(), "desk-mcp-off-2", &[]);
        assert!(journaled(&host, "desk-mcp-off-2", "host.result", "écho"));
        assert_eq!(
            mcp_statuses_journaled(&host, "desk-mcp-off-2", "disabled"),
            0
        );
    }

    /// `mcpDisabled` on a prepared task: used as prepared (`session.prepared` kept), and
    /// discarded then started cold when the preparation named a model and the message
    /// names none (`Entry::serves`); the server is off for the first turn either way.
    #[test]
    fn mcp_disabled_holds_on_a_reused_and_on_a_discarded_preparation() {
        let dir = tempfile::tempdir().unwrap();
        let Some((host, engine, _)) = off_host(dir.path(), false) else {
            return;
        };
        prepare_off(&host, engine, dir.path(), "desk-mcp-off-3", None);
        start_off(&host, engine, dir.path(), "desk-mcp-off-3", &["docs"]);
        assert!(journaled(&host, "desk-mcp-off-3", "session.prepared", ""));
        assert_off_then_back_on(&host, "desk-mcp-off-3");
        let model = orcharness_kernel_core::engine::ModelChoice {
            model: Some("m1".into()),
            ..Default::default()
        };
        prepare_off(&host, engine, dir.path(), "desk-mcp-off-4", Some(model));
        start_off(&host, engine, dir.path(), "desk-mcp-off-4", &["docs"]);
        assert!(!journaled(&host, "desk-mcp-off-4", "session.prepared", ""));
        assert_off_then_back_on(&host, "desk-mcp-off-4");
    }

    /// Another server declared: the task's hub is built again at its next turn.
    fn declare_another(host: &HarnessHost) {
        let config = json!({ "type": "remote", "url": "http://127.0.0.1:9/mcp" });
        let added = json!({ "name": "other", "config": config });
        dispatch(host, "harness_mcp_add", added).unwrap();
    }

    /// A server turned off stays off when the task's hub is built again (its servers
    /// changed): `mcpDisabled` on a reused preparation whose first turn sees another
    /// server, and a plain `harness_mcp_disconnect` followed by such a change.
    #[test]
    fn a_server_turned_off_stays_off_when_the_task_s_servers_change() {
        let dir = tempfile::tempdir().unwrap();
        let Some((host, engine, _)) = off_host(dir.path(), false) else {
            return;
        };
        let task = "desk-mcp-off-8";
        prepare_off(&host, engine, dir.path(), task, None);
        declare_another(&host);
        start_off(&host, engine, dir.path(), task, &["docs"]);
        assert!(journaled(&host, task, "session.prepared", ""));
        assert!(journaled(&host, task, "mcp.servers", "other"));
        assert_off_then_back_on(&host, task);

        let task = "desk-mcp-off-9";
        start_off(&host, engine, dir.path(), task, &[]);
        let one = json!({ "taskId": task, "name": "docs" });
        dispatch(&host, "harness_mcp_disconnect", one).unwrap();
        dispatch(&host, "harness_mcp_remove", json!({ "name": "other" })).unwrap();
        let finished = || {
            let harness = &host.ready_ref().unwrap().harness;
            let events = harness.journal().task_events(task).unwrap();
            events.iter().filter(|e| e.kind == "turn.finished").count()
        };
        host.send(task, bonjour()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while finished() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the turn does not end"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let servers = |e: &orcharness_kernel_store::journal::Event| e.kind == "mcp.servers";
        let harness = &host.ready_ref().unwrap().harness;
        let lists = harness.journal().task_events(task).unwrap();
        assert!(
            lists.iter().filter(|e| servers(e)).count() >= 2,
            "hub unchanged"
        );
        assert!(journaled(
            &host,
            task,
            "host.result",
            "turned off for this task"
        ));
        let statuses = dispatch(&host, "harness_mcp_statuses", json!({ "taskId": task }));
        let disabled = json!([{
            "id": "mcp:46b42b4229cd7a39c564e780bb665a8bde4fdf72",
            "name": "docs", "status": { "status": "disabled" }
        }]);
        assert_eq!(statuses.unwrap(), disabled);
        // The disconnect's change, journaled once, though its hub went before its next use.
        assert_eq!(mcp_statuses_journaled(&host, task, "disabled"), 1);
    }

    /// The native tools of the last engine the scripted agent started.
    fn last_tools(log: &std::path::Path) -> String {
        let log = std::fs::read_to_string(log).unwrap();
        let line = log.lines().rev().find(|line| line.contains("tools_list"));
        line.expect("no tool list").to_owned()
    }

    /// A `codemode: false` server named in `mcpDisabled` gives the engine no native tool,
    /// cold or prepared (its engine, which got them, started again); without the field it
    /// gives `docs_echo`.
    #[test]
    fn a_codemode_false_server_named_off_gives_the_engine_no_native_tool() {
        let dir = tempfile::tempdir().unwrap();
        let Some((host, engine, log)) = off_host(dir.path(), true) else {
            return;
        };
        start_off(&host, engine, dir.path(), "desk-mcp-off-5", &[]);
        assert!(last_tools(&log).contains("docs_echo"));
        start_off(&host, engine, dir.path(), "desk-mcp-off-6", &["docs"]);
        assert!(!last_tools(&log).contains("docs_echo"));
        prepare_off(&host, engine, dir.path(), "desk-mcp-off-7", None);
        assert!(last_tools(&log).contains("docs_echo"), "prepared with");
        start_off(&host, engine, dir.path(), "desk-mcp-off-7", &["docs"]);
        assert!(!last_tools(&log).contains("docs_echo"));
        assert!(journaled(&host, "desk-mcp-off-7", "session.prepared", ""));
        assert_off_then_back_on(&host, "desk-mcp-off-7");
    }

    /// A Stop (`harness_stop`) ends a connection that does not answer, at once, its server
    /// left `pending`; the next turn runs.
    #[test]
    fn a_stop_ends_a_slow_mcp_connect_and_the_next_turn_runs() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accepts and never answers.
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for socket in listener.incoming() {
                held.push(socket);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let task = "desk-mcp-connect-2";
        let url = format!("http://127.0.0.1:{port}/mcp");
        let Some(host) = mcp_task(dir.path(), &url, task) else {
            return;
        };
        let (answer, took) = std::thread::scope(|scope| {
            let connect = scope.spawn(|| {
                let begun = std::time::Instant::now();
                let answer = dispatch(
                    &host,
                    "harness_mcp_connect",
                    json!({ "taskId": task, "name": "docs" }),
                );
                (answer, begun.elapsed())
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
            dispatch(&host, "harness_stop", json!({ "taskId": task })).unwrap();
            connect.join().unwrap()
        });
        assert_eq!(answer.unwrap(), json!({ "status": "pending" }));
        // Under way until the Stop (the server never answers), then ended at once.
        assert!(
            took >= std::time::Duration::from_millis(450)
                && took < std::time::Duration::from_secs(5),
            "{took:?}"
        );
        let harness = std::sync::Arc::clone(&host.ready_ref().unwrap().harness);
        let completed = || {
            harness
                .journal()
                .task_events(task)
                .unwrap()
                .iter()
                .filter(|e| e.kind == "turn.finished")
                .count()
        };
        let before = completed();
        host.send(task, bonjour()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while completed() == before {
            assert!(
                std::time::Instant::now() < deadline,
                "the next turn does not end"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// An open task's prompts by their RPC names (issue #146): listed with OpenCode's
    /// command name and their arguments, what the server wrote on one line; one fetched
    /// with its required argument alone (the optional one not sent), then with both; a
    /// missing required argument refused before the server is asked. Both start work.
    #[test]
    fn mcp_prompts_are_listed_and_fetched_by_their_rpc_names() {
        let dir = tempfile::tempdir().unwrap();
        let task = "desk-prompts-1";
        let url = format!("http://127.0.0.1:{}/mcp", prompt_mcp_server());
        let Some(host) = mcp_task(dir.path(), &url, task) else {
            return;
        };
        let listed = dispatch(&host, "harness_mcp_prompts", json!({ "taskId": task })).unwrap();
        assert_eq!(
            listed,
            json!([{ "server": "docs", "name": "review code", "command": "docs:review_code",
                "description": "Review\\u{1b}[2J code",
                "arguments": [
                    { "name": "topic", "description": "What to review", "required": true },
                    { "name": "style", "description": null, "required": false } ] }])
        );
        let get = |arguments: Value| {
            dispatch(
                &host,
                "harness_mcp_prompt",
                json!({ "taskId": task, "server": "docs", "name": "review code", "arguments": arguments }),
            )
        };
        assert_eq!(
            get(json!({ "topic": "rust" })).unwrap(),
            json!({ "text": "review \"rust\" null" })
        );
        assert_eq!(
            get(json!({ "topic": "rust", "style": "short" })).unwrap(),
            json!({ "text": "review \"rust\" \"short\"" })
        );
        let refused = get(json!({ "style": "short" })).unwrap_err();
        assert!(
            refused.contains("/docs:review_code expects topic"),
            "{refused}"
        );
        assert!(refused.contains("<topic> [style]"), "{refused}");
        for method in ["harness_mcp_prompts", "harness_mcp_prompt"] {
            assert!(crate::daemon::STARTS_WORK.contains(&method), "{method}");
        }
    }

    /// « Réglages → MCP » by the console's names: a server added, turned off,
    /// listed and removed; neither a value of a header nor a literal token comes back.
    #[test]
    fn mcp_servers_are_kept_by_the_names_of_the_console_without_a_value() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let config = json!({ "type": "remote", "url": "https://h.example/mcp", "headers": { "Authorization": "Bearer literal-token-0123456789", "X-Key": "{env:ORCHARNESS_KERNEL_TEST_NO_SUCH_VAR}" } });
        let call = json!({ "name": "api", "config": config });
        dispatch(&host, "harness_mcp_add", call.clone()).unwrap();
        assert!(dispatch(&host, "harness_mcp_add", call).is_err());
        let bad = json!({ "name": "a b", "config": {} });
        assert!(dispatch(&host, "harness_mcp_add", bad).is_err());
        let off = json!({ "name": "api", "enabled": false });
        dispatch(&host, "harness_mcp_enable", off).unwrap();
        let listed = dispatch(
            &host,
            "harness_mcp_servers",
            json!({ "folders": ["relative"] }),
        )
        .unwrap();
        let server = &listed["servers"][0];
        assert_eq!(server["name"], "api");
        assert_eq!(server["disabled"], true);
        assert_eq!(server["headers"], json!(["Authorization", "X-Key"]));
        // A missing `{env:…}` reads as empty, as in OpenCode: named, never missing.
        assert_eq!(
            server["variables"],
            json!(["ORCHARNESS_KERNEL_TEST_NO_SUCH_VAR"])
        );
        assert_eq!(server["missing"], json!([]));
        assert_eq!(server["source"], "user");
        assert!(!listed.to_string().contains("literal-token"));
        let probe = dispatch(&host, "harness_mcp_probe", json!({ "name": "api" })).unwrap();
        assert_eq!(probe["error"], "server off");
        dispatch(&host, "harness_mcp_remove", json!({ "name": "api" })).unwrap();
        let listed = dispatch(&host, "harness_mcp_servers", json!({}));
        assert_eq!(listed.unwrap()["servers"], json!([]));
    }

    #[cfg(unix)]
    #[test]
    fn worktree_proof_is_specific_to_the_checkout_and_survives_close() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = dir.path().join("project");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let read = |host: &HarnessHost, task: &str| {
            dispatch(host, "harness_worktree_proof", json!({"taskId": task}))
        };
        let host = HarnessHost::open(data.clone());
        let ready = host.ready_ref().unwrap();
        let task = ready
            .harness
            .create_task(&repo, "desk-proof", "HEAD")
            .unwrap();
        let first = read(&host, "desk-proof").unwrap();
        assert_eq!(first["taskId"], "desk-proof");
        assert_eq!(first["origin"], json!(repo.canonicalize().unwrap()));
        let folder = data.join("worktrees/desk-proof").canonicalize().unwrap();
        assert_eq!(first["folder"], json!(folder));
        let admin = std::path::Path::new(first["adminDir"].as_str().unwrap());
        assert_eq!(
            admin.parent().unwrap(),
            repo.join(".git/worktrees").canonicalize().unwrap()
        );
        assert_eq!(first["generation"], first["created"]);
        ready.harness.close_task(task).unwrap();
        assert_eq!(read(&host, "desk-proof").unwrap(), first);
        let other = ready
            .harness
            .create_task(&repo, "desk-proof-w1", "HEAD")
            .unwrap();
        let worker = read(&host, "desk-proof-w1").unwrap();
        assert_ne!(worker["identity"], first["identity"]);
        assert_ne!(worker["adminDir"], first["adminDir"]);
        ready.harness.close_task(other).unwrap();
        drop(host);
        let host = HarnessHost::open(data.clone());
        assert_eq!(read(&host, "desk-proof").unwrap(), first);
        assert!(read(&host, "desk-absent").is_err());
        assert!(!data.join("worktrees/desk-absent").exists());
        assert!(dispatch(
            &host,
            "harness_worktree_proof",
            json!({"taskId":"desk-proof", "folder": repo})
        )
        .is_err());
        let ready = host.ready_ref().unwrap();
        let journal = ready.harness.journal();
        journal
            .append(
                "desk-proof-w1",
                None,
                "task.worktree_release_started",
                json!({}),
            )
            .unwrap();
        assert!(read(&host, "desk-proof-w1").is_err());
        journal
            .append(
                "desk-proof-w1",
                None,
                "task.worktree_release_cancelled",
                json!({}),
            )
            .unwrap();
        assert_eq!(read(&host, "desk-proof-w1").unwrap(), worker);
        ready
            .harness
            .release_worktree("desk-proof-w1", false)
            .unwrap();
        assert!(read(&host, "desk-proof-w1").is_err());
        assert!(!data.join("worktrees/desk-proof-w1").exists());
        let reopened = ready.harness.reopen_task("desk-proof-w1").unwrap();
        let new_worker = read(&host, "desk-proof-w1").unwrap();
        assert_eq!(new_worker["created"], worker["created"]);
        assert_ne!(new_worker["generation"], worker["generation"]);
        assert_ne!(new_worker["identity"], worker["identity"]);
        ready.harness.close_task(reopened.task).unwrap();
        let moved = folder.with_file_name("original");
        std::fs::rename(&folder, &moved).unwrap();
        assert!(read(&host, "desk-proof").is_err());
        assert!(!folder.exists());
        std::os::unix::fs::symlink(&moved, &folder).unwrap();
        assert!(read(&host, "desk-proof").is_err());
        std::fs::remove_file(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::fs::copy(moved.join(".git"), folder.join(".git")).unwrap();
        assert!(read(&host, "desk-proof").is_err());
        assert_eq!(read(&host, "desk-proof-w1").unwrap(), new_worker);

        // A genuine old worktree and a complete creation record except for
        // the binding. Reading it cannot upgrade it by adopting the folder.
        let old = orcharness_kernel_git::Worktree::create_at(
            &repo,
            &data.join("worktrees/desk-old"),
            "desk-old",
            "HEAD",
            None,
        )
        .unwrap();
        journal
            .append(
                "desk-old",
                None,
                "task.created",
                json!({
                    "repo": old.repo, "worktree": old.path, "inPlace": false,
                    "gitDir": null, "commonDir": old.common_dir().unwrap(),
                    "checkpointRef": old.checkpoint_ref,
                }),
            )
            .unwrap();
        assert!(read(&host, "desk-old").is_err());
        let entry = std::path::Path::new(new_worker["adminDir"].as_str().unwrap());
        let admin_before = entry.with_file_name("admin-before");
        std::fs::rename(entry, &admin_before).unwrap();
        std::fs::create_dir(entry).unwrap();
        for marker in ["commondir", "gitdir"] {
            std::fs::copy(admin_before.join(marker), entry.join(marker)).unwrap();
        }
        assert!(read(&host, "desk-proof-w1").is_err());
    }

    /// A plain folder that holds the repository of a worktree task is a folder like any
    /// other: the protection of that repository belongs to the kernel of the session
    /// started there (its mode decides), not to this read.
    #[test]
    fn a_folder_holding_a_worktree_task_s_repository_is_a_folder() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let work = dir.path().join("work");
        let repo = work.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "init"]);
        let ready = host.ready_ref().unwrap();
        let task = ready.harness.create_task(&repo, "wt-1", "HEAD").unwrap();
        let call = json!({ "folder": work.display().to_string() });
        let kind = dispatch(&host, "harness_folder_kind", call).unwrap();
        assert_eq!(kind["kind"], "folder");
        ready.harness.close_task(task).unwrap();
    }

    /// `harness_catalog`: two lists by name, never a body; a folder that is not there
    /// refused as `harness_folder_kind` refuses it, and an unknown engine too.
    #[test]
    fn a_folder_s_catalog_is_read_without_a_task() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join(".claude/skills/review")).unwrap();
        std::fs::write(
            project.join(".claude/skills/review/SKILL.md"),
            "---
name: review
description: Reviews.
---
Body.
",
        )
        .unwrap();
        let folder = project.display().to_string();
        let call = json!({ "folder": folder, "engine": "codex" });
        let read = dispatch(&host, "harness_catalog", call).unwrap();
        let skills = read["skills"].as_array().unwrap();
        assert!(skills.iter().all(|s| s["name"] != "review"), "untrusted");
        assert!(!read.to_string().contains("Body."));
        let agents = read["agents"].as_array().unwrap();
        if orcharness_kernel_sandbox::host_reason().is_none() {
            let review = agents.iter().find(|a| a["name"] == "codex-review").unwrap();
            assert_eq!(review["engine"], "codex");
            assert_eq!(review["access"], "read");
        }
        let names: Vec<&str> = agents.iter().map(|a| a["name"].as_str().unwrap()).collect();
        assert!(names.windows(2).all(|pair| pair[0] <= pair[1]));

        let absent = dir.path().join("absent").display().to_string();
        let kind = dispatch(&host, "harness_folder_kind", json!({ "folder": absent }));
        let catalog = dispatch(&host, "harness_catalog", json!({ "folder": absent }));
        assert_eq!(catalog.unwrap_err(), kind.unwrap_err());
        let call = json!({ "folder": folder, "engine": "nope" });
        assert!(dispatch(&host, "harness_catalog", call).is_err());
    }

    #[test]
    fn project_trust_is_read_and_revoked_by_the_names_of_the_console() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join(".mcp.json"),
            r#"{"mcpServers":{"a":{"command":"a"}}}"#,
        )
        .unwrap();
        let folder = project.display().to_string();
        let read = dispatch(&host, "harness_project_trust", json!({ "folder": folder })).unwrap();
        assert_eq!(read["state"], "undecided");
        let digest = read["declarations"][0]["sha256"].clone();
        let bad = dispatch(
            &host,
            "harness_trust_project",
            json!({ "folder": folder, "digests": ["nope"] }),
        );
        assert!(bad.is_err());
        let call = json!({ "folder": folder, "digests": [digest] });
        let trusted = dispatch(&host, "harness_trust_project", call).unwrap();
        assert_eq!(trusted["state"], "trusted");
        let listed = dispatch(&host, "harness_trusted_projects", Value::Null).unwrap();
        assert_eq!(listed[0]["trusted"][0]["name"], "a");
        let project = listed[0]["project"].clone();
        let removed = dispatch(
            &host,
            "harness_distrust_project",
            json!({ "project": project }),
        );
        assert_eq!(removed.unwrap(), true);
        let relative = dispatch(&host, "harness_distrust_project", json!({ "project": "a" }));
        assert!(relative.is_err());
    }

    /// The commands name the engine; the former names that put Claude in the method are
    /// unknown.
    #[test]
    fn engine_accounts_answer_by_engine() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let add = json!({ "engine": "claude", "name": "Work" });
        let created = dispatch(&host, "harness_engine_account_add", add).unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        let rename = json!({ "engine": "claude", "account": id, "name": "Équipe" });
        let renamed = dispatch(&host, "harness_engine_account_rename", rename).unwrap();
        assert_eq!(
            (renamed["id"].as_str(), &renamed["label"]),
            (Some(id.as_str()), &json!("Équipe"))
        );
        let former = dispatch(
            &host,
            "harness_claude_account_add",
            json!({ "name": "Personal" }),
        );
        assert!(former.unwrap_err().contains("unknown method"));
        // An engine with a single account, an unknown one, or none named.
        let opencode = dispatch(
            &host,
            "harness_engine_accounts",
            json!({ "engine": "opencode" }),
        );
        assert_eq!(opencode.unwrap_err(), "OpenCode has only one account");
        // Codex has its accounts too, the default one first after the CLI's login.
        let codex = dispatch(
            &host,
            "harness_engine_accounts",
            json!({ "engine": "codex" }),
        )
        .unwrap();
        assert!(codex
            .as_array()
            .unwrap()
            .iter()
            .any(|account| account["id"] == "default"));
        // Where an account keeps its login, for the harness beside this one: the CLI's has none.
        let home = |engine: &str, account: &str| {
            let call = json!({ "engine": engine, "account": account });
            dispatch(&host, "harness_engine_account_home", call)
        };
        let work = dir.path().join("data").join("claude-accounts").join(&id);
        assert_eq!(home("claude", &id).unwrap(), json!({ "home": work }));
        assert!(home("claude", "gone")
            .unwrap_err()
            .contains("does not exist"));
        assert!(home("claude", "../x").is_err());
        let add = json!({ "engine": "codex", "name": "Work" });
        let codex = dispatch(&host, "harness_engine_account_add", add).unwrap();
        let codex = codex["id"].as_str().unwrap();
        let work = dir.path().join("data").join("codex-accounts").join(codex);
        assert_eq!(home("codex", codex).unwrap(), json!({ "home": work }));
        assert!(home("codex", "gone")
            .unwrap_err()
            .contains("does not exist"));
        let unknown = dispatch(&host, "harness_engine_accounts", json!({ "engine": "api" }));
        assert!(unknown.unwrap_err().contains("not plugged"));
        assert!(dispatch(&host, "harness_engine_accounts", json!({})).is_err());
        assert!(dispatch(&host, "harness_codex_accounts", json!({}))
            .unwrap_err()
            .contains("unknown method"));
        // The same accounts, as provider instances of the machine.
        let instances = dispatch(&host, "harness_provider_instances", json!({})).unwrap();
        let ids: Vec<&str> = instances
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|instance| instance["id"].as_str())
            .collect();
        assert!(ids.contains(&"claude") && ids.contains(&"codex"), "{ids:?}");
        assert!(
            ids.iter()
                .any(|id| id.starts_with("claude-") && *id != "claude-cli"),
            "added accounts not imported: {ids:?}"
        );
        // The CLI's login, listed first, may be refused by the sandbox of this system.
        let listed = instances.as_array().unwrap();
        let claude = listed.iter().find(|one| one["id"] == "claude").unwrap();
        assert_eq!(claude["availability"]["state"], "ready");
    }

    #[test]
    fn session_titles_and_archive_are_durable_and_update_subscribers() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let ready = host.ready_ref().unwrap();
        let task_id = "desk-titled";
        let journal = ready.harness.journal();
        journal
            .append(
                task_id,
                None,
                "task.created",
                json!({"repo":"/some/project","instance":"codex"}),
            )
            .unwrap();
        journal
            .append(
                task_id,
                None,
                "engine.codex.isolation",
                json!({"isolation":"kernel"}),
            )
            .unwrap();
        journal
            .append(
                task_id,
                Some(1),
                "turn.started",
                json!({"consigne":"Premier titre\nDétails"}),
            )
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        host.subscribe(move |update| sender.send(update).is_ok())
            .unwrap();
        let call = |method, params| dispatch(&host, method, params);
        let title = |title: &str| {
            call(
                "harness_session_title_set",
                json!({"taskId":task_id,"title":title}),
            )
        };
        let archive = |archived| {
            call(
                "harness_session_archive_set",
                json!({"taskId":task_id,"archived":archived}),
            )
        };
        let list = |include| call("harness_sessions", json!({"includeArchived":include})).unwrap();

        assert_eq!(list(false)[0]["title"], "Premier titre");
        assert_eq!(list(false)[0]["engine"], "codex");
        assert_eq!(list(false)[0]["instance"], "codex");
        assert!(title("  ").is_err());
        assert!(title(&"é".repeat(121)).is_err());
        assert!(title("  Réception  ").unwrap().is_null());
        assert!(archive(true).unwrap().is_null());
        assert_eq!(list(false), json!([]));
        assert_eq!(list(true)[0]["archived"], true);
        assert_eq!(list(true)[0]["title"], "Réception");
        assert!(archive(false).unwrap().is_null());
        assert_eq!(list(false)[0]["archived"], false);
        assert!(!host.transcript(task_id).unwrap().is_empty());

        let updates: Vec<_> = receiver
            .try_iter()
            .filter_map(|update| {
                let mut update = serde_json::to_value(update).unwrap();
                if update["type"] != "sessionMetadataChanged" {
                    return None;
                }
                assert!(
                    update
                        .as_object_mut()
                        .unwrap()
                        .remove("seq")
                        .unwrap()
                        .as_i64()
                        .unwrap()
                        > 0
                );
                Some(update)
            })
            .collect();
        assert_eq!(
            updates,
            [
                json!({"type":"sessionMetadataChanged","taskId":task_id,"title":"Réception"}),
                json!({"type":"sessionMetadataChanged","taskId":task_id,"archived":true}),
                json!({"type":"sessionMetadataChanged","taskId":task_id,"archived":false}),
            ]
        );

        drop(host);
        let host = HarnessHost::open(dir.path().to_path_buf());
        let listing = dispatch(&host, "harness_sessions", Value::Null).unwrap();
        assert_eq!(listing[0]["title"], "Réception");
        assert_eq!(listing[0]["archived"], false);
    }

    /// B7 (fifth review): an unattended answer is checked as any answer before it is
    /// dispatched, and only a refusal may be unattended: an invalid one leaves the card
    /// pending.
    #[test]
    fn rpc_validates_unattended_answers_without_consuming_the_pending_card() {
        use orcharness_kernel_core::permissions::{Approver, Card, RequestKind};
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let ready = host.ready_ref().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        ready.hub.subscribe(move |update| send.send(update).is_ok());
        let approver = ready.approver.clone();
        let turn = std::thread::spawn(move || {
            approver.decide_answered(
                &Card {
                    id: "card-1".into(),
                    task_id: "desk-123".into(),
                    turn: 1,
                    kind: RequestKind::HostCall,
                    name: "net.connect".into(),
                    summary: "Connect to example.test:443".into(),
                    input: json!({"host": "example.test", "port": 443}),
                    groupable: true,
                    taint: None,
                    secret_request: None,
                    root: None,
                    project: None,
                },
                orcharness_kernel_core::permissions::CardPayload::from_redacted(&json!({})),
                None,
            )
        });
        assert!(matches!(
            receive
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            crate::hub::Update::Card { .. }
        ));
        let answer = |params| dispatch(&host, "harness_answer", params);
        for invalid in [
            json!({"cardId": "card-1", "decision": "deny", "scope": "forever", "unattended": true}),
            json!({"cardId": "card-1", "decision": "deny", "scope": "once", "note": "  ", "unattended": true}),
            json!({"cardId": "card-1", "decision": "allow", "scope": "once", "unattended": true}),
            json!({"cardId": "card-1", "decision": "deny", "scope": "project", "unattended": true}),
        ] {
            assert!(answer(invalid.clone()).is_err(), "{invalid}");
        }
        let unattended =
            json!({"cardId": "card-1", "decision": "deny", "scope": "once", "unattended": true});
        assert_eq!(answer(unattended.clone()).unwrap(), Value::Null);
        assert!(matches!(
            turn.join().unwrap(),
            Err(orcharness_kernel_core::permissions::Unanswered::Unattended(
                _
            ))
        ));
        assert!(answer(unattended).unwrap_err().contains("already handled"));
    }

    #[test]
    fn rpc_validates_question_answers_without_consuming_the_pending_request() {
        use orcharness_kernel_core::permissions::Approver;
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let ready = host.ready_ref().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        ready.hub.subscribe(move |update| send.send(update).is_ok());
        let approver = ready.approver.clone();
        let turn = std::thread::spawn(move || {
            let request = serde_json::from_value(json!({
                "id": "q1", "taskId": "desk-123", "turn": 1,
                "questions": [
                    {"id": "single", "header": "One", "question": "One?", "multiSelect": false,
                     "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]},
                    {"id": "multiple", "header": "Many", "question": "Many?", "multiSelect": true,
                     "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}
                ]
            })).unwrap();
            approver.ask(&request, &|| false)
        });
        assert!(matches!(
            receive
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            crate::hub::Update::Question { .. }
        ));
        let status = dispatch(&host, "harness_status", json!({})).unwrap();
        assert_eq!(status["questionProtocol"], 1);
        assert_eq!(status["rpcProtocol"], orcharness_rpc::PROTOCOL_VERSION);
        let snapshot = serde_json::to_value(host.subscribe(|_| true).unwrap()).unwrap();
        assert_eq!(snapshot["questions"][0]["id"], "q1");
        assert_eq!(snapshot["cards"], json!([]));
        let answer = |params| dispatch(&host, "harness_answer_question", params);
        assert!(answer(json!({"questionId": "unknown"}))
            .unwrap_err()
            .contains("unknown"));
        for invalid in [
            json!({"unknown": ["A"]}),
            json!({"single": []}),
            json!({"single": ["A", "B"]}),
            json!({"single": [1]}),
            json!({"multiple": ["1", "2", "3", "4", "5"]}),
            json!({"multiple": ["é".repeat(2001)]}),
        ] {
            assert!(
                answer(json!({"questionId": "q1", "answers": invalid})).is_err(),
                "{invalid}"
            );
        }
        assert_eq!(answer(json!({"questionId": "q1"})).unwrap(), Value::Null);
        assert!(turn.join().unwrap().is_empty());
        assert!(answer(json!({"questionId": "q1"}))
            .unwrap_err()
            .contains("already handled"));
    }

    /// What orcli calls: each method is in the table and reaches a handler, whatever
    /// its parameters (a refusal of them is not "unknown method").
    #[test]
    fn every_method_orcli_calls_is_served() {
        const ORCLI: [&str; 26] = [
            "harness_status",
            "harness_engines",
            "harness_provider_instances",
            "harness_provider_instance_add",
            "harness_account",
            "harness_models",
            "harness_folder_kind",
            "harness_catalog",
            "harness_start",
            "harness_prepare",
            "harness_resume",
            "harness_send",
            "harness_stop",
            "harness_interrupt",
            "harness_answer",
            "harness_answer_question",
            "harness_close",
            "harness_delete",
            "harness_apply_changes",
            "harness_journal",
            "harness_transcript",
            "harness_changes",
            "harness_login",
            "harness_login_url",
            "harness_login_cancel",
            "harness_engine_login_terminal",
        ];
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        for name in ORCLI {
            assert!(
                orcharness_rpc::methods::find(name).is_some(),
                "{name} missing from METHODS"
            );
            // Invalid parameters: refused before any work, never as an unknown method.
            if let Err(error) = dispatch(&host, name, json!({ "taskId": 7 })) {
                assert!(!error.contains("unknown method"), "{name}: {error}");
            }
        }
        for removed in [
            "harness_claude_accounts",
            "harness_review_remark",
            "harness_budget_pool",
            "harness_worker_projects",
            "harness_plan_assembly",
            "harness_schedules",
            "harness_quota_fallbacks",
        ] {
            let error = dispatch(&host, removed, json!({})).unwrap_err();
            assert!(error.contains("unknown method"), "{removed}: {error}");
        }
    }

    #[test]
    fn status_reports_persistent_kernel_snapshot_bytes_and_limit() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let state = dir
            .path()
            .join(orcharness_kernel_python::STATE_DIR)
            .join("task-fixture");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("snapshot"), b"fixture").unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let status = dispatch(&host, "harness_status", Value::Null).unwrap();
        assert_eq!(
            status["kernelState"],
            json!({"usedBytes": 7, "limitBytes": 1_073_741_824})
        );
    }

    /// What the window's own commands checked before they all went through here.
    #[test]
    fn the_window_s_former_checks_hold_on_every_path() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let journal = |params: Value| dispatch(&host, "harness_journal", params);
        let kind = journal(json!({ "limit": 5, "kind": "" })).unwrap_err();
        assert_eq!(kind, "invalid event type");
        let long = "t".repeat(201);
        let task = journal(json!({ "limit": 5, "taskId": long })).unwrap_err();
        assert!(task.starts_with("invalid task id"), "{task}");
        assert!(journal(json!({ "limit": 5, "taskId": "cli-1" })).is_ok());
        // `folders: null` reads as none, as an absent `Option`.
        let mcp = dispatch(&host, "harness_mcp_servers", json!({ "folders": null }));
        assert_eq!(mcp.unwrap()["servers"], json!([]));
        // A bad account is refused even beside an instance.
        let named = json!({ "engine": "codex", "account": "../x", "instance": "codex" });
        assert!(dispatch(&host, "harness_models", named).is_err());
        let named = json!({ "provider": "codex", "account": "../x", "instance": "codex" });
        assert!(dispatch(&host, "harness_account", named).is_err());
    }

    #[test]
    fn a_host_without_harness_reports_it_instead_of_failing_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        assert!(dispatch(&host, "unknown", Value::Null).is_err());
        let status = dispatch(&host, "harness_status", Value::Null).unwrap();
        // The version of a machine is read with its status, available or not.
        assert_eq!(status["version"], orcharness_kernel_core::VERSION);
        assert_eq!(status["rpcProtocol"], orcharness_rpc::PROTOCOL_VERSION);
    }

    /// A period the usage page cannot read is refused with why, before the journal.
    #[test]
    fn the_usage_summary_refuses_a_period_it_cannot_read() {
        const QUARTER: i64 = 900_000;
        const DAY: i64 = 86_400_000;
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let call = |host: &HarnessHost, since: i64, until: i64| {
            let params = json!({ "sinceMs": since, "untilMs": until });
            dispatch(host, "harness_usage_summary", params)
        };
        let refused = |since, until| call(&host, since, until).unwrap_err();
        assert!(refused(QUARTER, QUARTER).contains("empty"));
        assert!(refused(2 * QUARTER, QUARTER).contains("empty"));
        assert!(refused(QUARTER + 1, 2 * QUARTER).contains("quarter hour"));
        assert!(refused(0, QUARTER - 60_000).contains("quarter hour"));
        assert!(refused(0, 100 * DAY + QUARTER).contains("100 days"));
        // Bounds so far apart that their difference overflows: refused, not wrapped.
        let far = i64::MAX / QUARTER * QUARTER;
        assert!(refused(-far, far).contains("100 days"));
        assert!(refused(i64::MIN / QUARTER * QUARTER, far).contains("100 days"));
        let unknown = json!({ "sinceMs": 0, "untilMs": QUARTER, "utcOffsetMinutes": 60 });
        let unknown = dispatch(&host, "harness_usage_summary", unknown).unwrap_err();
        assert!(unknown.starts_with("invalid parameters"), "{unknown}");
        let read = call(&host, 0, 100 * DAY).unwrap();
        assert_eq!(read["buckets"], json!([]));
        assert_eq!(
            read["pricesAsOf"],
            orcharness_kernel_core::harness::PRICES_AS_OF
        );
        let closed = HarnessHost::unavailable("harness unavailable");
        assert_eq!(call(&closed, 0, DAY).unwrap_err(), "harness unavailable");
    }

    #[test]
    fn codex_activity_and_summary_replay_the_same_journal_across_the_boundary() {
        const QUARTER: i64 = 900_000;
        const SINCE: i64 = 86_400_000;
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let sqlite = rusqlite::Connection::open(dir.path().join("data/journal.sqlite3")).unwrap();
        let insert = |ts: i64, turn: u32, kind: &str, payload: Value| {
            sqlite.execute(
                "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, 'a', ?2, ?3, ?4)",
                rusqlite::params![ts, turn, kind, payload.to_string()],
            ).unwrap();
        };
        let engine = orcharness_kernel_engine_codex::Mode::Orcharness.name();
        assert_eq!(engine, "orcharness");
        let usage = |ts: i64, turn: u32, total: u64| {
            let (cached, output) = if total >= 120 { (10, 8) } else { (6, 4) };
            insert(
                ts,
                turn,
                "engine.codex.usage",
                json!({
                    "threadId":"thread", "turnId":format!("turn-{turn}"),
                    "tokenUsage":{
                        "total":{"totalTokens":total, "inputTokens":total - output,
                            "cachedInputTokens":cached, "outputTokens":output, "reasoningOutputTokens":2},
                        "last":{"totalTokens":20, "inputTokens":16, "cachedInputTokens":4,
                            "outputTokens":4, "reasoningOutputTokens":2}
                    }
                }),
            );
        };
        insert(SINCE - 5, 1, "turn.started", json!({"engine":engine}));
        usage(SINCE - 4, 1, 100);
        usage(SINCE - 3, 1, 80);
        insert(
            SINCE - 2,
            1,
            "budget.usage",
            json!({"source":"engine","added":{"usd":5.0}}),
        );
        insert(SINCE, 2, "turn.started", json!({"engine":engine}));
        usage(SINCE, 2, 120);
        usage(SINCE + 1, 2, 120);
        usage(SINCE + 2, 2, 110);
        insert(
            SINCE + 3,
            2,
            "budget.usage",
            json!({
                "source":"engine","engine":engine,"tokens":120,"usd":5.0,
                "added":{"tokens":20,"usd":null,"estimated":false},
                "models":[{"model":"gpt-6.3-astra","input":12,"cacheRead":4,"cacheWrite":0,
                    "cacheWriteLong":0,"output":4,"usd":null,"estimated":false}]
            }),
        );
        let activity = dispatch(
            &host,
            "harness_activity",
            json!({
                "sinceMs": SINCE, "utcOffsetMinutes": 60
            }),
        )
        .unwrap();
        let chat = &activity[0];
        assert_eq!(chat["provider"], "chatgpt");
        assert_eq!(chat["tasks"], 1);
        assert_eq!(chat["hours"][1], 1);
        assert_eq!(chat["days"], json!([{"day":1, "turns":1, "tokens":20}]));
        assert_eq!(chat["costComplete"], true);
        assert_eq!(chat["costEstimated"], true);
        let expected = (12.0 * 8.0 + 4.0 * 0.4 + 4.0 * 40.0) / 1_000_000.0;
        assert!((chat["costUsd"].as_f64().unwrap() - expected).abs() < 1e-12);
        let summary = dispatch(
            &host,
            "harness_usage_summary",
            json!({
                "sinceMs":SINCE, "untilMs":SINCE+QUARTER
            }),
        )
        .unwrap();
        let bucket = &summary["buckets"][0];
        assert_eq!(
            summary["providers"],
            json!([{"provider":"chatgpt","tasks":1}])
        );
        assert_eq!(bucket["provider"], "chatgpt");
        assert_eq!(bucket["costUsd"], chat["costUsd"]);
        assert_eq!(bucket["costEstimated"], true);
        assert_eq!(bucket["reports"], 1);
    }

    /// Reports of the period by provider and model, the engine of an older report read
    /// from a turn started before it.
    #[test]
    fn the_usage_summary_counts_by_provider_from_the_journal() {
        const QUARTER: i64 = 900_000;
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let since = 1_800_000_000_000_i64 / QUARTER * QUARTER;
        let sqlite = rusqlite::Connection::open(dir.path().join("data/journal.sqlite3")).unwrap();
        let insert = |ts: i64, task: &str, kind: &str, payload: Value| {
            sqlite
                .execute(
                    "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (?1, ?2, 1, ?3, ?4)",
                    rusqlite::params![ts, task, kind, payload.to_string()],
                )
                .unwrap();
        };
        let model = |name: &str, usd: Option<f64>| {
            let mut model = json!({ "model": name, "input": 100, "cacheRead": 0,
                "cacheWrite": 0, "cacheWriteLong": 0, "output": 10 });
            if let Some(usd) = usd {
                model["usd"] = json!(usd);
            }
            model
        };
        insert(
            since - QUARTER,
            "old",
            "turn.started",
            json!({ "engine": "orcharness-codex" }),
        );
        let old = json!({ "source": "engine", "added": { "usd": 0.5 }, "models": [model("gpt-6.2-sol", None)] });
        insert(since + 1, "old", "budget.usage", old);
        let new = json!({ "source": "agent", "agentId": "d1-1", "engine": "claude",
            "models": [model("claude-opus-5-5", Some(0.25))] });
        insert(since + QUARTER, "new", "budget.usage", new.clone());
        insert(since + 2 * QUARTER, "new", "budget.pool_usage", new.clone());
        insert(since + 4 * QUARTER, "new", "budget.usage", new);

        let read = dispatch(
            &host,
            "harness_usage_summary",
            json!({ "sinceMs": since, "untilMs": since + 4 * QUARTER }),
        )
        .unwrap();
        assert_eq!(
            read["buckets"],
            json!([
                { "slotStartMs": since, "provider": "chatgpt", "model": "gpt-6.2-sol",
                  "input": 100, "cacheRead": 0, "cacheWrite": 0, "cacheWriteLong": 0,
                  "output": 10, "costUsd": 0.5, "costSplit": "exact", "reports": 1 },
                { "slotStartMs": since + QUARTER, "provider": "claude", "model": "claude-opus-5-5",
                  "input": 100, "cacheRead": 0, "cacheWrite": 0, "cacheWriteLong": 0,
                  "output": 10, "costUsd": 0.25, "costSplit": "exact", "reports": 1 },
            ])
        );
        assert_eq!(
            read["providers"],
            json!([{ "provider": "chatgpt", "tasks": 1 }, { "provider": "claude", "tasks": 1 }])
        );
        assert_eq!(
            (read["sinceMs"].as_i64(), read["untilMs"].as_i64()),
            (Some(since), Some(since + 4 * QUARTER))
        );
    }

    #[test]
    fn no_rpc_method_echoes_long_client_fields_in_errors() {
        let host = HarnessHost::unavailable("offline");
        let marker = "client-payload-that-must-never-be-echoed";
        let mut params = json!({"attachments": [], "images": []});
        for field in [
            "taskId",
            "engine",
            "model",
            "effort",
            "fast",
            "consigne",
            "repo",
            "folder",
            "account",
            "provider",
            "instance",
            "name",
            "id",
            "url",
            "path",
            "code",
            "apiKey",
            "label",
            "value",
            "key",
            "title",
            "kind",
            "placement",
            "permissionMode",
            "mode",
            "system",
            "systemDigest",
            "reason",
            "message",
            "driver",
            "checkpoint",
        ] {
            params[field] = json!(marker);
        }
        for method in orcharness_rpc::METHODS {
            if let Err(error) = dispatch(&host, method.name, params.clone()) {
                assert!(!error.contains(marker), "{}", method.name);
            }
        }
        let error = dispatch(&host, marker, Value::Null).unwrap_err();
        assert!(!error.contains(marker));
        let params = json!({"nested":[{"name": format!("start-{marker}-end")}]});
        assert!(!public_error(&params, format!("invalid {marker}"), &[]).contains(marker));
        assert!(!public_error(&json!({ marker: 1 }), marker.into(), &[]).contains(marker));
        assert_eq!(
            public_error(&params, "missing field: account".into(), &[]),
            "missing field: account"
        );
    }

    /// The folder the user chose for the session is the one echo a refusal may make: of
    /// that field only, when it is a folder, never of the message or of anything else.
    #[test]
    fn a_refusal_of_the_chosen_folder_reaches_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("a-project-with-a-long-name");
        std::fs::create_dir(&chosen).unwrap();
        let sent = chosen.display().to_string();
        let resolved = folder(&sent).unwrap().display().to_string();
        let refusal = format!("{resolved} holds more than 20,000 files: choose a subfolder.");
        for (method, field) in [
            ("harness_folder_kind", "folder"),
            ("harness_start", "repo"),
            ("harness_prepare", "repo"),
        ] {
            let params = json!({ field: sent, "consigne": "Fix the build" });
            let allowed = session_folder(method, &params);
            assert_eq!(public_error(&params, refusal.clone(), &allowed), refusal);
            // The protection holds for the rest of the request, beside the folder.
            let secret = "sk-ant-a-key-the-client-sent-in-its-message";
            let params = json!({ field: sent, "consigne": secret });
            let echoed = format!("{resolved}: {secret}");
            let allowed = session_folder(method, &params);
            assert!(public_error(&params, echoed, &allowed).contains("client data"));
        }
        // Another method's field, or a value that is no folder, stays hidden.
        let params = json!({ "path": sent });
        assert!(session_folder("harness_read_file", &params).is_empty());
        assert!(public_error(&params, refusal.clone(), &[]).contains("client data"));
        let params = json!({ "folder": "client-payload-that-must-never-be-echoed" });
        assert!(session_folder("harness_folder_kind", &params).is_empty());
    }

    /// A refusal says which session it is about: its id, sent in `taskId`, is no secret of
    /// the client. Nothing else of the request passes with it.
    #[test]
    fn a_refusal_names_the_task_it_was_asked_about() {
        let task = "desk-1798224300000-169797603a7c";
        let refusal = format!("task {task} unknown in this app window");
        let told = |params: &Value, error: String| {
            let allowed: Vec<String> = named_task(params).into_iter().collect();
            public_error(params, error, &allowed)
        };
        let secret = "sk-ant-a-key-the-client-sent-in-its-message";
        let params = json!({ "taskId": task, "objective": secret });
        assert_eq!(told(&params, refusal.clone()), refusal);
        for echoed in [
            format!("task {task}: {secret}"),
            format!("{secret}{task}"),
            format!("{task} {}", &secret[..24]),
        ] {
            assert!(told(&params, echoed).contains("client data"));
        }
        // Not a task's id, or not in its field: hidden as before.
        let params = json!({ "taskId": secret });
        assert!(told(&params, format!("task {secret}")).contains("client data"));
        let params = json!({ "consigne": task });
        assert!(told(&params, refusal).contains("client data"));
        // The same through the host, for a session no window opened.
        let host = HarnessHost::unavailable("offline");
        let params = json!({ "taskId": task, "objective": "Do it" });
        let error = dispatch(&host, "harness_goal_set", params).unwrap_err();
        assert!(!error.contains("client data"), "{error}");
    }

    /// The harness beside this one asks for a server with a long name: it reads why that server
    /// gave nothing, and never what it sent to a tool.
    #[test]
    fn a_refusal_names_the_server_the_other_harness_asked_for() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let _ = socket.read(&mut [0; 4096]);
                let _ = socket.write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let (data, folder) = (dir.path().join("data"), dir.path().join("work"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let name = "company-documentation-server";
        let url = format!("http://127.0.0.1:{port}/mcp");
        let declared = json!({ "mcp": { "servers": { name: { "type": "remote", "url": url } } } });
        std::fs::write(data.join("mcp.json"), declared.to_string()).unwrap();
        let host = HarnessHost::open(data);
        let ask = |params: Value| dispatch(&host, "harness_mcp_gateway", params);
        ask(json!({ "op": "servers", "session": "s", "folder": folder, "engine": "claude" }))
            .unwrap();
        let tools = json!({ "op": "tools", "session": "s", "call": "1", "server": name });
        let error = ask(tools).unwrap_err();
        assert!(
            error.contains(name) && error.contains("HTTP 401"),
            "{error}"
        );

        let sent = "what-the-agent-sent-to-the-tool";
        let call = json!({ "op": "call", "session": "s", "call": "2", "server": name,
            "tool": "search", "arguments": { "text": sent } });
        let told = |method: &str, params: &Value, error: String| {
            let allowed: Vec<String> = named_server(method, params).into_iter().collect();
            public_error(params, error, &allowed)
        };
        let gateway = "harness_mcp_gateway";
        let gone = format!("MCP server {name}: gone");
        assert_eq!(told(gateway, &call, gone.clone()), gone);
        for echoed in [
            format!("MCP server {name}: {sent}"),
            format!("{name}{sent}"),
        ] {
            assert!(told(gateway, &call, echoed).contains("client data"));
        }
        // Not the form of a name, or not this method's field: hidden as before.
        let wrong = json!({ "op": "tools", "server": "not the name of a server" });
        let error = "no server not the name of a server".to_owned();
        assert!(told(gateway, &wrong, error).contains("client data"));
        assert!(told("harness_mcp_probe", &call, gone).contains("client data"));
    }

    /// The live case of 21/12/2026: a folder over the limit, asked about by the app. The
    /// user reads why, the folder named, and what to do.
    #[test]
    fn a_crowded_folder_is_refused_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let chosen = dir.path().join("tmp");
        let photos = chosen.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for index in 0..=20_000 {
            std::fs::File::create(photos.join(index.to_string())).unwrap();
        }
        let modules = chosen.join("api/node_modules/pkg");
        std::fs::create_dir_all(&modules).unwrap();
        std::fs::write(modules.join("index.js"), "x").unwrap();
        let params = json!({ "folder": chosen.display().to_string() });
        let refused = dispatch(&host, "harness_folder_kind", params.clone()).unwrap_err();
        assert!(!refused.contains("client data"), "{refused}");
        assert!(refused.contains("more than 20,000 files"), "{refused}");
        assert!(refused.contains("most of them in photos"), "{refused}");
        std::fs::remove_dir_all(&photos).unwrap();
        // Dependency folders alone do not count.
        let info = dispatch(&host, "harness_folder_kind", params).unwrap();
        assert_eq!(info["kind"], "folder", "{info}");
    }

    /// The method table (`orcharness_rpc::METHODS`) is what `dispatch` serves, both ways: a
    /// method routed here but absent from the table fails, and so does one of the table
    /// that nothing routes, or that its handler has no arm for. Read from the sources, as
    /// the console's tests read the commands of `lib.rs`: running every method would
    /// install programs.
    #[test]
    fn dispatch_serves_the_method_table_and_nothing_else() {
        use std::collections::BTreeSet;
        let source = include_str!("rpc.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap()];
        // Resolve the shared method name in both the route and the handler.
        let source = source.replace(
            "orcharness_rpc::methods::RESUME_AFTER_TURN",
            &format!("{:?}", orcharness_rpc::methods::RESUME_AFTER_TURN),
        );
        let (before, after) = source.split_once("fn route(").unwrap();
        let end = after.find("\n}\n").unwrap();
        // A preflight check alone does not route a method.
        let (_, body) = after[..end].split_once("match method {").unwrap();
        let routed: BTreeSet<&str> = body
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|literal| literal.starts_with("harness_"))
            .collect();
        let table: BTreeSet<&str> = orcharness_rpc::METHODS.iter().map(|m| m.name).collect();
        let unlisted: Vec<_> = routed.difference(&table).collect();
        assert!(
            unlisted.is_empty(),
            "served, missing from the table: {unlisted:?}"
        );
        let unrouted: Vec<_> = table.difference(&routed).collect();
        assert!(
            unrouted.is_empty(),
            "in the table, never routed: {unrouted:?}"
        );
        // Each routed method has its arm in the handler it is routed to.
        let handlers = [
            before,
            &after[end..],
            include_str!("maintenance/mod.rs"),
            include_str!("places/mod.rs"),
            include_str!("modules.rs"),
            include_str!("memory.rs"),
            include_str!("extensions.rs"),
            include_str!("org.rs"),
        ];
        for name in &routed {
            let arm = format!("\"{name}\" =>");
            let served = handlers.iter().any(|handler| handler.contains(&arm));
            assert!(served, "{name} routed, with no arm that serves it");
        }
    }

    /// The window adds, changes and removes an instance by the same names over the RPC;
    /// the key goes in and never comes back, not even in an error.
    #[test]
    fn a_machine_adds_changes_and_removes_an_instance_without_sending_its_key_back() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let key = "Qk8Zt2Lp6Wm0Rv4Xs9Hb";
        let added = dispatch(
            &host,
            "harness_provider_instance_add",
            json!({ "driver": "codex", "label": "Clé API", "auth": "api-key", "apiKey": key }),
        )
        .unwrap();
        assert_eq!(added["id"], "codex-cle-api");
        assert_eq!(added["auth"], "api-key");
        assert_eq!(added["availability"]["state"], "ready");
        assert!(!added.to_string().contains(key));
        let updated = dispatch(
            &host,
            "harness_provider_instance_update",
            json!({ "instance": "codex-cle-api", "enabled": false, "apiKey": format!("{key}2") }),
        )
        .unwrap();
        assert_eq!(updated["availability"]["state"], "disabled");
        assert!(!updated.to_string().contains(key));
        let refused = dispatch(
            &host,
            "harness_provider_instance_add",
            json!({ "driver": "codex", "label": "x", "auth": "api-key", "apiKey": format!("{key}\u{7}") }),
        )
        .unwrap_err();
        assert!(!refused.contains(key), "{refused}");
        // The catalog and the account of a disabled instance: refused, or said so.
        let models = dispatch(
            &host,
            "harness_models",
            json!({ "engine": "codex", "instance": "codex-cle-api" }),
        );
        assert!(models.unwrap_err().contains("disabled"));
        let removed = dispatch(
            &host,
            "harness_provider_instance_remove",
            json!({ "instance": "codex-cle-api" }),
        )
        .unwrap();
        assert_eq!(removed, Value::Null);
        assert!(dispatch(
            &host,
            "harness_provider_instance_remove",
            json!({ "instance": "codex" })
        )
        .is_err());
        assert!(dispatch(
            &host,
            "harness_provider_instance_remove",
            json!({ "instance": "../x" })
        )
        .is_err());
        for method in [
            "harness_provider_instance_add",
            "harness_provider_instance_update",
            "harness_provider_instance_remove",
        ] {
            assert!(crate::daemon::STARTS_WORK.contains(&method), "{method}");
        }
    }
    /// A paused plan of a removed feature never advances: resuming it is refused rather
    /// than announced, and its state says to declare a new plan, not to resume it.
    #[cfg(feature = "orchestration")]
    #[test]
    fn a_retired_plan_is_not_announced_as_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let journal = host.ready_ref().unwrap().harness.journal();
        journal
            .append("desk-old", None, "task.created", json!({}))
            .unwrap();
        journal
            .append(
                "desk-old",
                Some(1),
                "plan.declared",
                json!({"plan":"p1","automatic":{},"nodes":[{"id":"a","title":"a","prompt":"work"}]}),
            )
            .unwrap();
        journal
            .append(
                "desk-old",
                Some(1),
                "plan.held",
                json!({"plan":"p1", "node":"a", "reason":"incomplete budget"}),
            )
            .unwrap();
        journal
            .append("desk-old", None, "plan.paused", json!({}))
            .unwrap();
        let error = dispatch(
            &host,
            "harness_plan_control",
            json!({"taskId":"desk-old", "action":"resume"}),
        )
        .unwrap_err();
        assert!(error.contains("retired"), "{error}");
        let state = dispatch(&host, "harness_plan_state", json!({"taskId":"desk-old"})).unwrap();
        assert_eq!(state["paused"], true);
        assert_eq!(state["holds"][0]["state"], "retired");
        assert!(!state["holds"][0]["action"]
            .as_str()
            .unwrap()
            .contains("resume"));
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn workers_rpc_reports_saved_opt_in_and_the_same_closed_children() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let ready = host.ready_ref().unwrap();
        let journal = ready.harness.journal();
        let parent = "desk-workers";
        journal
            .append(parent, None, "task.created", json!({}))
            .unwrap();
        assert_eq!(
            dispatch(&host, "harness_status", json!({})).unwrap()["workersProtocol"],
            1
        );
        assert_eq!(
            dispatch(&host, "harness_workers", json!({"taskId":parent})).unwrap(),
            json!({"enabled":false, "workers":[], "plan":null})
        );
        ready.harness.record_workers_enabled(parent, true).unwrap();
        for (task, terminal) in [
            ("desk-workers-w1", "turn.finished"),
            ("desk-workers-w2", "turn.interrupted"),
        ] {
            journal
                .append(
                    parent,
                    Some(1),
                    "worker.spawned",
                    json!({"task":task,"title":task,"engine":"codex"}),
                )
                .unwrap();
            journal
                .append(
                    task,
                    None,
                    "task.created",
                    json!({"worktree":"/project/worker","worker":{"coordinator":parent}}),
                )
                .unwrap();
            journal.append(task, Some(1), terminal, json!({})).unwrap();
        }
        let reply = dispatch(&host, "harness_workers", json!({"taskId":parent})).unwrap();
        assert_eq!(reply["enabled"], true);
        assert_eq!(reply["workers"][0]["state"], "done");
        assert_eq!(reply["workers"][1]["state"], "interrupted");
        assert_eq!(reply["workers"][1]["taskId"], "desk-workers-w2");
        assert_eq!(reply["workers"][1]["worktree"], "/project/worker");
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn plan_controls_are_durable_and_validate_actions() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let journal = host.ready_ref().unwrap().harness.journal();
        journal
            .append("desk-plan", None, "task.created", json!({}))
            .unwrap();
        journal
            .append(
                "desk-plan",
                Some(1),
                "plan.declared",
                json!({"plan":"p1","nodes":[{"id":"a","title":"a","prompt":"work"},{"id":"b","title":"b","prompt":"work"}]}),
            )
            .unwrap();
        let call = |method, params| dispatch(&host, method, params).unwrap();
        assert_eq!(call("harness_status", json!({}))["planControlProtocol"], 1);
        journal
            .append(
                "desk-plan",
                Some(1),
                "plan.held",
                json!({"plan":"p1", "node":"a", "reason":"incomplete budget"}),
            )
            .unwrap();
        let held = call("harness_plan_state", json!({"taskId":"desk-plan"}));
        assert_eq!(held["holds"][0]["reason"], "incomplete budget");
        assert!(held["holds"][0]["action"]
            .as_str()
            .unwrap()
            .contains("resume"));
        assert_eq!(
            call("harness_plan_state", json!({"taskId":"desk-plan"}))["paused"],
            false
        );
        assert_eq!(
            call(
                "harness_plan_control",
                json!({"taskId":"desk-plan", "action":"pause"})
            )["paused"],
            true
        );
        assert_eq!(
            call("harness_plan_state", json!({"taskId":"desk-plan"}))["paused"],
            true
        );
        assert_eq!(
            call(
                "harness_plan_control",
                json!({"taskId":"desk-plan", "action":"resume"})
            )["paused"],
            false
        );
        assert_eq!(
            call(
                "harness_plan_control",
                json!({"taskId":"desk-plan", "action":"stop"})
            )["paused"],
            true
        );
        assert!(dispatch(
            &host,
            "harness_plan_control",
            json!({"taskId":"desk-plan", "action":"unknown"})
        )
        .is_err());
        assert_eq!(
            journal
                .task_events("desk-plan")
                .unwrap()
                .iter()
                .filter(|event| event.kind == "plan.paused")
                .count(),
            2
        );
        journal
            .append(
                "desk-plan",
                Some(1),
                "plan.attempt_intent",
                json!({"plan":"p1", "node":"a", "attempt":1}),
            )
            .unwrap();
        let uncertain = call("harness_plan_state", json!({"taskId":"desk-plan"}));
        assert_eq!(uncertain["holds"][0]["state"], "uncertain");
        assert!(uncertain["holds"][0]["action"]
            .as_str()
            .unwrap()
            .contains("Reconcile"));
        journal
            .append(
                "desk-plan",
                Some(1),
                "plan.node",
                json!({
                    "plan":"p1", "node":"b", "state":"failed", "error":"conflict: src/file.rs",
                    "conflict":{"paths":["src/file.rs"]}
                }),
            )
            .unwrap();
        let conflict = call("harness_plan_state", json!({"taskId":"desk-plan"}));
        assert!(conflict["holds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["state"] == "conflict"
                && entry["reason"].as_str().unwrap().contains("src/file.rs")));
    }

    #[cfg(all(feature = "orchestration", not(windows), not(feature = "server")))]
    #[test]
    fn stopping_a_plan_interrupts_a_worker_even_if_the_coordinator_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let host = HarnessHost::open(data.clone());
        let ready = host.ready_ref().unwrap();
        let journal = ready.harness.journal();
        journal
            .append("desk-parent", None, "task.created", json!({}))
            .unwrap();
        journal
            .append(
                "desk-parent",
                Some(1),
                "plan.declared",
                json!({"plan":"p1","nodes":[{"id":"a","title":"a","prompt":"work"}]}),
            )
            .unwrap();
        journal.append("desk-parent", Some(1), "worker.spawned", json!({"plan":"p1","node":"a","task":"desk-parent-w1","title":"a","engine":"codex"})).unwrap();
        host.sessions().unwrap().insert(
            "desk-parent-w1".into(),
            crate::session::Session::reset_fixture(data, "desk-parent-w1", None),
        );
        dispatch(
            &host,
            "harness_plan_control",
            json!({"taskId":"desk-parent", "action":"stop"}),
        )
        .unwrap();
        assert!(ready.harness.plan_is_paused("desk-parent").unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if host.sessions().unwrap()["desk-parent-w1"].view().state
                == orcharness_rpc::session::TaskState::Closed
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "worker did not stop");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(journal
            .task_events("desk-parent")
            .unwrap()
            .iter()
            .any(|event| event.kind == "worker.stopped"));
    }

    #[test]
    fn codex_login_methods_are_explicit_and_never_accepted_for_claude() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let engines = dispatch(&host, "harness_engines", Value::Null).unwrap();
        let codex = engines
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "codex")
            .unwrap();
        assert_eq!(
            codex["loginMethods"],
            if REMOTE {
                json!(["device"])
            } else {
                json!(["browser", "device"])
            }
        );
        let grok = engines
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "grok")
            .unwrap();
        assert_eq!(grok["loginMethods"], json!(["device"]));
        assert_eq!(grok["accounts"], true);
        assert_ne!(grok["api"], true);
        for (provider, method) in [
            ("chatgpt", "unknown"),
            ("claude", "device"),
            ("grok", "browser"),
        ] {
            assert!(dispatch(
                &host,
                "harness_login",
                json!({
                    "provider":provider,"loginMethod":method
                })
            )
            .is_err());
        }
        assert_eq!(host.provider_busy("chatgpt"), Ok(false));
        assert_eq!(host.provider_busy("claude"), Ok(false));
        assert!(dispatch(
            &host,
            "harness_login",
            json!({
                "provider":"grok","account":"cli","loginMethod":"device"
            })
        )
        .is_err());
        assert_eq!(host.provider_busy("grok"), Ok(false));
    }

    /// A ChatGPT sign-in by device code: the window reads its URL
    /// and code while it waits, and `harness_login_url` keeps answering the bare URL.
    #[test]
    fn a_device_code_sign_in_reaches_the_window_and_the_url_keeps_its_shape() {
        use std::time::{Duration, Instant};
        const URL: &str = "https://auth.openai.com/codex/device";
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        *host.ready_ref().unwrap().reset_login.lock().unwrap() = Some(|_, login| {
            assert_eq!(
                login.method,
                Some(orcharness_rpc::accounts::LoginMethod::Device)
            );
            login.set_device_code(URL, "ABCD-1234");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !login.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(crate::accounts::LoginEnd::Cancelled)
        });
        let chatgpt = json!({ "provider": "chatgpt", "loginMethod":"device" });
        let read = |method| dispatch(&host, method, chatgpt.clone()).unwrap();
        assert_eq!(read("harness_login_device_code"), Value::Null);
        std::thread::scope(|scope| {
            let login = scope.spawn(|| dispatch(&host, "harness_login", chatgpt.clone()));
            let deadline = Instant::now() + Duration::from_secs(5);
            // Both reads use the same published prompt.
            while read("harness_login_device_code").is_null() || read("harness_login_url").is_null()
            {
                assert!(
                    Instant::now() < deadline,
                    "device code never reached the window"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(
                read("harness_login_device_code"),
                json!({ "url": URL, "code": "ABCD-1234" })
            );
            assert_eq!(read("harness_login_url"), json!(URL));
            read("harness_login_cancel");
            assert_eq!(login.join().unwrap().unwrap(), json!("cancelled"));
        });
        assert_eq!(read("harness_login_device_code"), Value::Null);
        assert_eq!(read("harness_login_url"), Value::Null);
    }

    /// A callback on a remote server cannot reach the local browser.
    #[cfg(feature = "server")]
    #[test]
    fn the_ssh_server_requires_explicit_device_login_for_chatgpt() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let chatgpt = json!({ "provider": "chatgpt" });
        let error = dispatch(&host, "harness_login", chatgpt.clone()).unwrap_err();
        assert!(
            error.contains("requires Claude or a device code"),
            "{error}"
        );
        let browser = json!({"provider":"chatgpt","loginMethod":"browser"});
        assert!(dispatch(&host, "harness_login", browser)
            .unwrap_err()
            .contains("device code"));
        assert_eq!(
            dispatch(&host, "harness_login_device_code", chatgpt).unwrap(),
            Value::Null
        );
    }

    /// `harness_status.dataDir` is absolute, the daemon's own folder, even when it was
    /// given relative (`ORCHARNESS_KERNEL_DATA=state/data`): another shell that follows it
    /// reaches the same data, never a folder of its own current directory.
    #[cfg(unix)]
    #[test]
    fn harness_status_publishes_the_absolute_data_dir() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        // In the build folder (`target/tmp`, cargo's CARGO_TARGET_TMPDIR), spelled from
        // this process's current directory (the crate's) up to the folder both share:
        // spelled up to the root, the socket path would grow with the checkout's depth
        // past macOS's 104 bytes.
        let target = std::env::current_exe().unwrap();
        let target = target.ancestors().nth(3).unwrap().join("tmp");
        std::fs::create_dir_all(&target).unwrap();
        let dir = tempfile::tempdir_in(&target).unwrap();
        let here =
            orcharness_kernel_platform::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let there = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let shared = here
            .ancestors()
            .find(|folder| there.starts_with(folder))
            .unwrap();
        let up: std::path::PathBuf = here
            .strip_prefix(shared)
            .unwrap()
            .components()
            .map(|_| "..")
            .collect();
        let relative = up.join(there.strip_prefix(shared).unwrap()).join("data");
        assert!(relative.is_relative(), "{relative:?}");
        let host = HarnessHost::open(relative.clone());
        // The local API's address keeps the spelling given: the CLI's `--data <same
        // relative path>` reaches that API.
        let health = orcharness_kernel_api::get_blocking(
            &orcharness_kernel_api::socket_path(&relative),
            "/v1/health",
        )
        .unwrap();
        assert_eq!(health.status, 200);
        let status = dispatch(&host, "harness_status", Value::Null).unwrap();
        let published = std::path::PathBuf::from(status["dataDir"].as_str().unwrap());
        assert!(published.is_absolute(), "{published:?}");
        assert_eq!(
            orcharness_kernel_platform::canonicalize(&published).unwrap(),
            orcharness_kernel_platform::canonicalize(dir.path().join("data")).unwrap()
        );
    }

    /// A data folder given relative: Codex, confined and started in its own home, gets
    /// that home and its model catalog as absolute paths, which it finds from there.
    #[cfg(unix)]
    #[test]
    fn a_confined_codex_from_a_relative_data_dir_finds_its_home() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_sandbox::unwrapped()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let up: std::path::PathBuf = std::env::current_dir()
            .unwrap()
            .components()
            .skip(1)
            .map(|_| "..")
            .collect();
        // Deeper than this process's folder: read from Codex's home, its `..` do not all
        // stop at the root and lead elsewhere.
        let deep = (0..up.components().count()).fold(dir.path().to_path_buf(), |path, n| {
            path.join(format!("d{n}"))
        });
        let relative = up.join(deep.strip_prefix("/").unwrap()).join("data");
        let host = HarnessHost::open(relative);
        let ready = host.ready_ref().unwrap();
        // Standing in for Codex: each path it is handed, looked for from its own folder.
        let fake = dir.path().join("bin/codex");
        std::fs::create_dir_all(fake.parent().unwrap()).unwrap();
        std::fs::write(
            &fake,
            "#!/bin/sh\n\
             test -d \"$CODEX_HOME\" || { echo \"CODEX_HOME $CODEX_HOME\" >&2; exit 3; }\n\
             test \"$1\" = debug && { echo '{\"models\":[{\"slug\":\"m\"}]}'; exit 0; }\n\
             for a in \"$@\"; do case \"$a\" in model_catalog_json=*)\n\
             f=${a#model_catalog_json=}; f=${f#\\\"}; f=${f%\\\"}\n\
             test -f \"$f\" || { echo \"catalog $f\" >&2; exit 4; };; esac; done\n\
             echo ok\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let mut config = crate::engines::codex_config(&ready.data_dir, None).unwrap();
        config.program = vec![fake.into_os_string()];
        config.sandbox = Some(orcharness_kernel_sandbox::EngineSandbox::default());
        let output = config
            .command()
            .unwrap()
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
    }
}
