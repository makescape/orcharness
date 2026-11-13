//! The harness surface, one call by its method name (`escape_rpc::METHODS`): for
//! `escape-server` and `escaped` as one line of JSON, and for the window's own harness
//! through its one Tauri command `harness_call`. The console sends the same names and
//! fields wherever the harness runs. `subscribe` belongs to the connection, not here.
use crate::api::{
    answer, checkpoint, digests, dir_path, file_path, folder, project_path, task_id, turn,
    JournalEventView,
};
use crate::attachments::{AttachmentInput, Turn};
use crate::engines::EngineChoice;
use crate::logins::{account_id, email};
use crate::workspace::Placement;
use crate::HarnessHost;
use escape_core::permissions::PermissionMode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use escape_rpc::envelope::{Request, Response};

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
    runtime: Option<escape_core::harness::RuntimeOptions>,
    #[serde(default)]
    review: Option<escape_core::harness::ReviewConfig>,
    #[serde(default)]
    request_review: bool,
    consigne: String,
    attachments: Vec<AttachmentInput>,
    model: Option<String>,
    effort: Option<String>,
    fast: Option<String>,
    permission_mode: Option<PermissionMode>,
}

impl TurnFields {
    fn into_turn(self) -> Result<Turn, String> {
        refuse_plan(self.permission_mode)?;
        turn(
            self.consigne,
            self.attachments,
            self.model,
            self.effort,
            self.fast,
            self.permission_mode,
        )
        .map(|turn| turn.with_runtime(self.runtime))
        .and_then(|turn| turn.with_review(self.review, self.request_review))
    }
}

/// Plan mode promises a read-only kernel, which nothing enforces on an SSH host left
/// without sandbox (`host`); with Landlock there, it holds as in the Linux app.
fn refuse_plan(mode: Option<PermissionMode>) -> Result<(), String> {
    match (mode, escape_sandbox::host_reason()) {
        (Some(PermissionMode::Plan), Some(reason)) => Err(format!(
            "le mode Plan n’existe pas sur cette machine : rien n’y isole le code de l’agent ({reason})"
        )),
        _ => Ok(()),
    }
}

/// `escape-server`: this machine is reached over SSH, whatever its sandbox. Its
/// localhost and its terminals are not the window's.
const REMOTE: bool = escape_sandbox::HOST_BUILD;

fn args<T: DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("paramètres invalides : {e}"))
}

fn json(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// The life of a task: start, resume, send, interrupt, close, delete, answer a card.
fn sessions(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    match method {
        "harness_start" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                repo: String,
                engine: String,
                /// Absent from an older window: the default account.
                #[serde(default)]
                account: Option<String>,
                /// The provider instance, which wins over `account`; absent from an older window.
                #[serde(default)]
                instance: Option<String>,
                placement: Placement,
                permission_mode: PermissionMode,
                /// Workers on (mode dev `workers`); absent from an older window.
                #[serde(default)]
                workers: bool,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let call: Call = args(params)?;
            refuse_plan(Some(call.permission_mode))?;
            let turn = TurnFields {
                permission_mode: None,
                ..call.turn
            };
            json(host.start(
                task_id(&call.task_id)?,
                &folder(&call.repo)?,
                host.engine_named(&call.engine)?,
                account_id(call.account.as_deref())?,
                instance_id(call.instance.as_deref())?,
                call.placement,
                call.permission_mode,
                turn.into_turn()?,
                call.workers,
            )?)
        }
        "harness_apply_changes" => {
            let call: TaskCall = args(params)?;
            json(host.apply_changes(&task_id(&call.task_id)?)?)
        }
        "harness_restore_checkpoint" => {
            let call: CheckpointCall = args(params)?;
            json(host.restore_checkpoint(&task_id(&call.task_id)?, &checkpoint(&call.checkpoint)?)?)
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
        "harness_resume" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                engine: String,
                /// Absent: the account of the journal.
                #[serde(default)]
                account: Option<String>,
                /// Wins over `account`; absent: the instance of the journal on this engine.
                #[serde(default)]
                instance: Option<String>,
                #[serde(default)]
                workers: bool,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let call: Call = args(params)?;
            let account = call
                .account
                .as_deref()
                .map(|a| account_id(Some(a)))
                .transpose()?;
            json(host.resume_with_quota_fallback(
                task_id(&call.task_id)?,
                host.engine_named(&call.engine)?,
                account,
                instance_id(call.instance.as_deref())?,
                call.turn.into_turn()?,
                call.workers,
            )?)
        }
        "harness_send" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                #[serde(flatten)]
                turn: TurnFields,
            }
            let call: Call = args(params)?;
            json(host.send_with_quota_fallback(&task_id(&call.task_id)?, call.turn.into_turn()?)?)
        }
        "harness_interrupt" => {
            let call: TaskCall = args(params)?;
            json(host.interrupt(&task_id(&call.task_id)?)?)
        }
        "harness_close" => {
            let call: TaskCall = args(params)?;
            json(host.close(&task_id(&call.task_id)?)?)
        }
        "harness_delete" => {
            let call: TaskCall = args(params)?;
            json(host.delete(&task_id(&call.task_id)?)?)
        }
        "harness_answer" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                card_id: String,
                decision: String,
                scope: String,
            }
            let call: Call = args(params)?;
            json(host.answer(&call.card_id, answer(&call.decision, &call.scope)?)?)
        }
        other => Err(format!("méthode inconnue : {other}")),
    }
}

/// What a window reads: status, folders, journal, transcript, changes, models.
fn reads(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    match method {
        "harness_status" => json(host.status()),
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
        "harness_opencode_questions" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
            }
            let call: Call = args(params)?;
            json(host.opencode_questions(&call.task_id)?)
        }
        "harness_opencode_question_reply" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Call {
                task_id: String,
                form_id: String,
                answer: Option<Value>,
            }
            let call: Call = args(params)?;
            json(host.opencode_question_reply(&call.task_id, &call.form_id, call.answer)?)
        }
        "harness_opencode_settings" => json(host.opencode_settings()?),
        "harness_opencode_settings_save" => {
            #[derive(Deserialize)]
            struct Call {
                update: crate::opencode_native::settings::Update,
            }
            let call: Call = args(params)?;
            json(host.opencode_settings_save(call.update)?)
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
            match instance_id(call.instance.as_deref())? {
                Some(instance) => json(host.instance_models(engine, &instance)?),
                None => json(host.models(engine, &account)?),
            }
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
                escape_platform::home_dir().as_deref(),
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
        "harness_transcript" => {
            let call: TaskCall = args(params)?;
            json(host.transcript(&task_id(&call.task_id)?)?)
        }
        "harness_changes" => {
            let call: TaskCall = args(params)?;
            json(host.changes(&task_id(&call.task_id)?)?)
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
            }
            let call: Call = args(params)?;
            json(host.list_dir(&task_id(&call.task_id)?, &dir_path(&call.path)?)?)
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
                    return Err(format!("type d'événement invalide : {kind:?}"));
                }
            }
            // Any task of the journal may be read here (CLI, bench), not only desktop ones.
            if let Some(task) = &call.task_id {
                if task.is_empty() || task.len() > 200 {
                    return Err(format!("identifiant de tâche invalide : {task:?}"));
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
            json(
                events
                    .into_iter()
                    .map(JournalEventView::from)
                    .collect::<Vec<_>>(),
            )
        }
        other => Err(format!("méthode inconnue : {other}")),
    }
}

/// Project trust: what a project declares and the user's decision, kept per project.
fn trust(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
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
        other => Err(format!("méthode inconnue : {other}")),
    }
}

/// « Réglages → MCP »: the user's servers of this machine and its projects', read-only.
fn mcp(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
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
            json(host.remove_mcp_server(&crate::mcp::server_name(&call.name)?)?)
        }
        "harness_mcp_enable" => {
            #[derive(Deserialize)]
            struct Call {
                name: String,
                enabled: bool,
            }
            let call: Call = args(params)?;
            let name = crate::mcp::server_name(&call.name)?;
            json(host.enable_mcp_server(&name, call.enabled)?)
        }
        "harness_mcp_probe" => {
            let call: Name = args(params)?;
            json(host.probe_mcp_server(&crate::mcp::server_name(&call.name)?)?)
        }
        other => Err(format!("méthode inconnue : {other}")),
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
fn accounts(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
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
        // ChatGPT answers on the machine's localhost, out of the window's reach.
        "harness_login" => {
            #[derive(Deserialize)]
            struct Call {
                #[serde(flatten)]
                provider: Provider,
                #[serde(default)]
                email: Option<String>,
            }
            let call: Call = args(params)?;
            // `escaped` runs on this machine: ChatGPT's localhost is the window's.
            if REMOTE && call.provider.provider != "claude" {
                return Err("seul Claude se connecte depuis l’app sur une machine distante".into());
            }
            let email = email(call.email.as_deref())?;
            let account = call.provider.account()?;
            json(host.login(&call.provider.provider, &account, email.as_deref(), |_| {})?)
        }
        "harness_login_url" => {
            let call: Provider = args(params)?;
            json(host.login_url(&call.provider, &call.account()?)?)
        }
        "harness_login_code" => {
            #[derive(Deserialize)]
            struct Call {
                #[serde(flatten)]
                provider: Provider,
                code: String,
            }
            let call: Call = args(params)?;
            let account = call.provider.account()?;
            json(host.send_login_code(&call.provider.provider, &account, &call.code)?)
        }
        "harness_login_cancel" => {
            let call: Provider = args(params)?;
            json(host.cancel_login(&call.provider, &call.account()?)?)
        }
        "harness_logout" => {
            let call: Provider = args(params)?;
            json(host.logout(&call.provider, &call.account()?)?)
        }
        other => Err(format!("méthode inconnue : {other}")),
    }
}

/// A legacy account command, as the generic one with its engine in the parameters. The
/// former names and their engine are in the method table (`escape_rpc::methods`).
fn legacy_accounts(method: &str, params: Value) -> Option<(&'static str, Value)> {
    let (generic, legacy) = escape_rpc::methods::by_legacy_name(method)?;
    let (engine, generic) = (legacy.engine, generic.name);
    let mut params = match params {
        Value::Object(fields) => fields,
        _ => serde_json::Map::new(),
    };
    params.insert("engine".into(), Value::from(engine));
    Some((generic, Value::Object(params)))
}

/// The accounts of an engine that has several (`has_accounts`), named by its id.
fn engine_accounts(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Engine {
        engine: String,
    }
    let Engine { engine } = args(params.clone())?;
    let engine = EngineChoice::parse(&engine)?;
    match method {
        "harness_engine_accounts" => json(host.engine_accounts(engine)?),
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
        other => Err(format!("méthode inconnue : {other}")),
    }
}

/// Installing an engine, and the providers of an ACP agent (`engine_setup`). On an SSH
/// machine too, but its login opens no terminal there: the machine only writes its
/// script, which the window runs through the user's `ssh -t` in a terminal of the PC.
fn engine_setup(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Engine {
        engine: String,
    }
    let Engine { engine } = args(params.clone())?;
    let engine = EngineChoice::parse(&engine)?;
    match method {
        // The program this machine runs for the engine, its compatibility and escape's
        // copy (DEV-ESC-82): read here, on the machine of the session.
        "harness_engine_maintenance" => json(host.engine_maintenance(engine)?),
        "harness_engine_runtime_remove" => json(host.remove_engine_runtime(engine)?),
        "harness_engine_install" => json(host.install_engine(engine, |_, _| {})?),
        "harness_engine_login_terminal" => {
            // `escaped` runs on the PC: its terminal is the user's, as in the window.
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
        other => Err(format!("méthode inconnue : {other}")),
    }
}

pub fn dispatch(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    match method {
        "harness_status"
        | "harness_kernels"
        | "harness_activity"
        | "harness_opencode_questions"
        | "harness_opencode_question_reply"
        | "harness_opencode_settings"
        | "harness_opencode_settings_save"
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
        | "harness_transcript"
        | "harness_changes"
        | "harness_read_file"
        | "harness_list_dir"
        | "harness_journal" => reads(host, method, params),
        "harness_start"
        | "harness_resume"
        | "harness_send"
        | "harness_interrupt"
        | "harness_close"
        | "harness_delete"
        | "harness_answer"
        | "harness_apply_changes"
        | "harness_restore_checkpoint"
        | "harness_fork_task" => sessions(host, method, params),
        "harness_account"
        | "harness_install_codex"
        | "harness_install_cancel"
        | "harness_login"
        | "harness_login_url"
        | "harness_login_code"
        | "harness_login_cancel"
        | "harness_logout" => accounts(host, method, params),
        "harness_engine_accounts"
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
        "harness_mcp_servers"
        | "harness_mcp_add"
        | "harness_mcp_remove"
        | "harness_mcp_enable"
        | "harness_mcp_probe" => mcp(host, method, params),
        // Updates an engine's program with the tool that installed it (DEV-ESC-82): on an
        // SSH machine and in `escaped` too, so that a window or a phone triggers it remotely.
        "harness_engine_update" => crate::maintenance::rpc(host, method, params),
        // Places of the machine's engines, for « Exécution et file » (DEV-ESC-45).
        "harness_engine_places" | "harness_set_engine_limit" => {
            crate::places::rpc(host, method, params)
        }
        // The experimental modules: their flags, their settings files, and a task's
        // change published or replayed on its project (`modules`).
        "harness_flags"
        | "harness_flag_set"
        | "harness_quota_fallbacks"
        | "harness_quota_fallbacks_save"
        | "harness_schedules"
        | "harness_schedules_save"
        | "harness_secret_identities"
        | "harness_secret_identities_save"
        | "harness_secret_value_set"
        | "harness_secret_value_remove"
        | "harness_provider_endpoint_add"
        | "harness_publish_changes"
        | "harness_rebase_task" => crate::modules::rpc(host, method, params),
        other => match legacy_accounts(other, params) {
            Some((generic, params)) => engine_accounts(host, generic, params),
            None => Err(format!("méthode inconnue : {other}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn turn_fields_read_the_names_of_the_console() {
        let fields: TurnFields = args(json!({
            "consigne": "Bonjour", "attachments": [], "model": null, "effort": null,
            "fast": null, "permissionMode": "auto",
        }))
        .unwrap();
        assert_eq!(fields.permission_mode, Some(PermissionMode::Auto));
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
            escape_core::harness::ReviewTrigger::Manual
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
    /// escape does not install says so. (The terminal login is tested without a window,
    /// in `engine_setup`.)
    #[test]
    fn engine_setup_is_reached_by_the_names_of_the_console() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let out = json!({ "engine": "opencode", "provider": "--all", "credential": "x" });
        let refused = dispatch(&host, "harness_engine_sign_out", out).unwrap_err();
        assert_eq!(refused, "OpenCode ne se règle pas ainsi depuis escape");
        let claude = dispatch(
            &host,
            "harness_engine_install",
            json!({ "engine": "claude" }),
        );
        assert!(claude.unwrap_err().contains("ne s’installe pas"));
        let unknown = dispatch(
            &host,
            "harness_engine_install",
            json!({ "engine": "gemini" }),
        );
        assert!(unknown.unwrap_err().contains("non branché"));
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
        assert!(refused.contains("n’installe pas"), "{refused}");
        let unknown = dispatch(
            &host,
            "harness_engine_maintenance",
            json!({ "engine": "gemini" }),
        );
        assert!(unknown.unwrap_err().contains("non branché"));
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
        assert!(refused.contains("ses connexions"), "{refused}");
        let unknown = json!({ "driver": "gemini", "enabled": false });
        assert!(dispatch(&host, "harness_driver_enable", unknown).is_err());
        assert!(dispatch(&host, "harness_driver_enable", json!({})).is_err());
    }

    /// « Réglages → MCP » by the console's names: a server added, turned off,
    /// listed and removed; neither a value of a header nor a literal token comes back.
    #[test]
    fn mcp_servers_are_kept_by_the_names_of_the_console_without_a_value() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let config = json!({ "url": "https://h.example/mcp", "headers": { "Authorization": "Bearer literal-token-0123456789", "X-Key": "${ESCAPE_TEST_NO_SUCH_VAR}" } });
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
        assert_eq!(server["missing"], json!(["ESCAPE_TEST_NO_SUCH_VAR"]));
        assert!(!listed.to_string().contains("literal-token"));
        let probe = dispatch(&host, "harness_mcp_probe", json!({ "name": "api" })).unwrap();
        assert_eq!(probe["error"], "serveur coupé");
        dispatch(&host, "harness_mcp_remove", json!({ "name": "api" })).unwrap();
        let listed = dispatch(&host, "harness_mcp_servers", json!({}));
        assert_eq!(listed.unwrap()["servers"], json!([]));
    }

    #[test]
    fn project_trust_is_read_and_revoked_by_the_names_of_the_console() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let project = dir.path().join("projet");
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

    /// The generic commands name the engine; those of an older window, which named
    /// Claude in the method, still reach the same accounts.
    #[test]
    fn engine_accounts_answer_by_engine_and_by_their_former_names() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let add = json!({ "engine": "claude", "name": "Travail" });
        let created = dispatch(&host, "harness_engine_account_add", add).unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        let rename = json!({ "account": id, "name": "Équipe" });
        let renamed = dispatch(&host, "harness_claude_account_rename", rename).unwrap();
        assert_eq!(
            (renamed["id"].as_str(), &renamed["label"]),
            (Some(id.as_str()), &json!("Équipe"))
        );
        let older = dispatch(
            &host,
            "harness_claude_account_add",
            json!({ "name": "Perso" }),
        );
        assert_eq!(older.unwrap()["label"], "Perso");
        // An engine with a single account, an unknown one, or none named.
        let opencode = dispatch(
            &host,
            "harness_engine_accounts",
            json!({ "engine": "opencode" }),
        );
        assert_eq!(opencode.unwrap_err(), "OpenCode n’a qu’un compte");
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
        let unknown = dispatch(&host, "harness_engine_accounts", json!({ "engine": "api" }));
        assert!(unknown.unwrap_err().contains("non branché"));
        assert!(dispatch(&host, "harness_engine_accounts", json!({})).is_err());
        assert!(dispatch(&host, "harness_codex_accounts", json!({}))
            .unwrap_err()
            .contains("méthode inconnue"));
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
            "comptes ajoutés non importés : {ids:?}"
        );
        assert_eq!(instances[0]["availability"]["state"], "ready");
    }

    #[test]
    fn a_former_account_command_reads_as_the_generic_one_for_its_engine() {
        let (method, params) = legacy_accounts("harness_claude_accounts", Value::Null).unwrap();
        assert_eq!(
            (method, params),
            ("harness_engine_accounts", json!({ "engine": "claude" }))
        );
        let call = json!({ "account": "travail-1" });
        let (method, params) = legacy_accounts("harness_claude_account_remove", call).unwrap();
        assert_eq!(method, "harness_engine_account_remove");
        assert_eq!(
            params,
            json!({ "engine": "claude", "account": "travail-1" })
        );
        assert!(legacy_accounts("harness_engine_accounts", json!({})).is_none());
    }

    /// What the window's own commands checked before they all went through here.
    #[test]
    fn the_window_s_former_checks_hold_on_every_path() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let journal = |params: Value| dispatch(&host, "harness_journal", params);
        let kind = journal(json!({ "limit": 5, "kind": "" })).unwrap_err();
        assert_eq!(kind, "type d'événement invalide : \"\"");
        let long = "t".repeat(201);
        let task = journal(json!({ "limit": 5, "taskId": long })).unwrap_err();
        assert!(task.starts_with("identifiant de tâche invalide"), "{task}");
        assert!(journal(json!({ "limit": 5, "taskId": "cli-1" })).is_ok());
        // `folders: null` reads as none, as `Option` did in the Tauri command.
        let mcp = dispatch(&host, "harness_mcp_servers", json!({ "folders": null }));
        assert_eq!(mcp.unwrap()["servers"], json!([]));
        // A bad account is refused even beside an instance.
        let named = json!({ "engine": "codex", "account": "../x", "instance": "codex" });
        assert!(dispatch(&host, "harness_models", named).is_err());
        let named = json!({ "provider": "codex", "account": "../x", "instance": "codex" });
        assert!(dispatch(&host, "harness_account", named).is_err());
        // OpenCode's questions and settings are served, not unknown.
        for method in [
            "harness_opencode_question_reply",
            "harness_opencode_settings_save",
        ] {
            let refused = dispatch(&host, method, json!({})).unwrap_err();
            assert!(refused.starts_with("paramètres invalides"), "{refused}");
            assert!(crate::daemon::STARTS_WORK.contains(&method), "{method}");
        }
    }

    #[test]
    fn a_host_without_harness_reports_it_instead_of_failing_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        assert!(dispatch(&host, "inconnue", Value::Null).is_err());
        let status = dispatch(&host, "harness_status", Value::Null).unwrap();
        // The version of a machine is read with its status, available or not.
        assert_eq!(status["version"], escape_core::VERSION);
        assert_eq!(status["rpcProtocol"], escape_rpc::PROTOCOL_VERSION);
    }

    /// The method table (`escape_rpc::METHODS`) is what `dispatch` serves, both ways: a
    /// method routed here but absent from the table fails, and so does one of the table
    /// that nothing routes, or that its handler has no arm for. Read from the sources, as
    /// the console's tests read the commands of `lib.rs`: running every method would
    /// install programs.
    #[test]
    fn dispatch_serves_the_method_table_and_nothing_else() {
        use std::collections::BTreeSet;
        let source = include_str!("rpc.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap()];
        let (before, after) = source.split_once("pub fn dispatch(").unwrap();
        let end = after.find("\n}\n").unwrap();
        let body = &after[..end];
        let routed: BTreeSet<&str> = body
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|literal| literal.starts_with("harness_"))
            .collect();
        let table: BTreeSet<&str> = escape_rpc::METHODS.iter().map(|m| m.name).collect();
        let unlisted: Vec<_> = routed.difference(&table).collect();
        assert!(
            unlisted.is_empty(),
            "servies, absentes de la table : {unlisted:?}"
        );
        let unrouted: Vec<_> = table.difference(&routed).collect();
        assert!(
            unrouted.is_empty(),
            "dans la table, jamais routées : {unrouted:?}"
        );
        // Each routed method has its arm in the handler it is routed to.
        let handlers = [
            before,
            &after[end..],
            include_str!("maintenance/mod.rs"),
            include_str!("places/mod.rs"),
            include_str!("modules.rs"),
        ];
        for name in &routed {
            let arm = format!("\"{name}\" =>");
            let served = handlers.iter().any(|handler| handler.contains(&arm));
            assert!(served, "{name} routée, sans branche qui la serve");
        }
        // A former name is never routed as such: it reaches its generic method.
        for method in escape_rpc::METHODS {
            if let Some(legacy) = method.legacy {
                assert!(!routed.contains(legacy.name), "{}", legacy.name);
                assert!(legacy_accounts(legacy.name, Value::Null).is_some());
            }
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
        assert!(models.unwrap_err().contains("désactivée"));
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
}
