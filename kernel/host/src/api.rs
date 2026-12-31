//! The DTOs and input checks of the harness surface, shared by the embedded calls
//! and the RPC of `orcharness-kernel-server`. Inputs are checked here, at the border.
use crate::attachments::{self, AttachmentInput, ImageInput, Turn};
use orcharness_kernel_core::engine::ModelChoice;
use orcharness_kernel_core::permissions::{Answer, Card, Decision, PermissionMode, Scope};
use orcharness_rpc::session::SubscribedTask;
use serde::Serialize;
use std::path::PathBuf;

pub use orcharness_rpc::models::{CatalogModel, ModelCatalogView};

/// Longest consigne accepted from the window.
const MAX_CONSIGNE: usize = 64 * 1024;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
/// Availability and the protocol capabilities this host advertises to a client.
pub struct StatusView {
    /// Version of the runtime option and control fields.
    pub runtime_protocol: u32,
    /// Storage usage and maximum size of retained kernel state, if available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_state: Option<orcharness_kernel_python::StateStorage>,
    /// Version of review execution and scheduling controls.
    pub review_protocol: u32,
    /// Version of blocking questions and their answer protocol.
    pub question_protocol: u32,
    /// A connection can hold MCP servers itself (`harness_mcp_serve`).
    pub client_servers_protocol: u32,
    /// Version of isolated, non-persisted questions, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_question_protocol: Option<u32>,
    /// Version of `harness_rewrite_text`, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewrite_text_protocol: Option<u32>,
    /// Version of checkpoint-bound plan decisions offered to interactive clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_decision_protocol: Option<u32>,
    #[serde(flatten)]
    /// Supported approval decisions and their scopes.
    pub approvals: orcharness_rpc::session::ApprovalCapabilities,
    #[serde(flatten)]
    /// Whether a client can steer an active turn.
    pub steering: orcharness_rpc::session::SteeringCapabilities,
    #[serde(flatten)]
    /// Supported structured output requests.
    pub output_schema: orcharness_rpc::session::OutputSchemaCapabilities,
    /// Support for cost and tool-call limits on one message.
    #[serde(flatten)]
    pub turn_limits: orcharness_rpc::session::TurnLimitCapabilities,
    /// Additional working folders pinned by the daemon.
    #[serde(flatten)]
    pub directories: orcharness_rpc::session::DirectoryCapabilities,
    #[serde(flatten)]
    /// Whether a client can run a user-initiated shell cell.
    pub shell: orcharness_rpc::session::ShellCapabilities,
    #[serde(flatten)]
    /// Capabilities for sessions delegated to an agent.
    pub agents: orcharness_rpc::session::AgentCapabilities,
    #[serde(flatten)]
    /// Capabilities for orchestration workers and their sessions.
    pub workers: orcharness_rpc::session::WorkerCapabilities,
    #[serde(flatten)]
    /// Supported lifetime and retention controls for sessions.
    pub retention: orcharness_rpc::session::SessionRetentionCapabilities,
    /// Checkpoint-backed turn undo and redo.
    pub turn_edit_protocol: u32,
    /// Undo and redo of the turn the client names; absent from older hosts.
    #[serde(flatten)]
    pub turn_history: orcharness_rpc::turn_history::TurnHistoryCapabilities,
    /// A new session from a message of another; absent from older hosts.
    #[serde(flatten)]
    pub variant_fork: orcharness_rpc::variant_fork::VariantForkCapabilities,
    /// Manual compaction of an idle runtime context, when built.
    pub compaction_protocol: u32,
    /// Durable session listings, titles and archive state.
    pub session_metadata_protocol: u32,
    /// Keyed send and resume admissions; absent from older hosts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_protocol: Option<u32>,
    /// Starts admitted once under the client's key; absent from older hosts.
    #[serde(flatten)]
    pub start_admission: orcharness_rpc::admission::StartAdmissionCapabilities,
    /// Messages bound to the turn their client saw; absent from older hosts.
    #[serde(flatten)]
    pub send_admission: orcharness_rpc::admission::SendAdmissionCapabilities,
    /// Conversations of a CLI that a start can go on in; absent from older hosts.
    #[serde(flatten)]
    pub native_import: orcharness_rpc::native_import::NativeImportCapabilities,
    /// Decisions on a closed session (`dormantDecisionProtocol`).
    #[serde(flatten)]
    pub dormant_decision: orcharness_rpc::session::DormantDecisionCapabilities,
    /// Worktrees released against a preview; absent from older hosts.
    #[serde(flatten)]
    pub worktree_release: orcharness_rpc::worktree_release::WorktreeReleaseCapabilities,
    /// Durable pause, resume and stop controls for an orchestration plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_control_protocol: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Version of opt-in mission decisions when enabled.
    pub missions_protocol: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Version of installed system selection and management, when available.
    pub systems_protocol: Option<u32>,
    /// Exact installed revisions selected by systemDigest at prepare and start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_digest_protocol: Option<u32>,
    /// `harness_goal_set`, `harness_goal_control`, `harness_goal_get` (`runtime.goal`).
    /// Version 2 reopens a closed session to set or resume its goal, takes `idempotencyKey`
    /// and `attended`, and reports `costUsd`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_protocol: Option<u32>,
    /// Version 1 accepts `expectedGoalId` on goal controls to reject a stale target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_identity_protocol: Option<u32>,
    /// Version 1 accepts a bounded `goal` in a keyed `harness_start` with an empty prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_goal_protocol: Option<u32>,
    /// `harness_prepare`: a session set up before its first message. Absent from an
    /// older host, which answers that call "unknown method".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepare_protocol: Option<u32>,
    /// Programmatic diagnostics in Kernel jobs. Absent without job support.
    #[serde(flatten)]
    pub code_mode: orcharness_rpc::session::CodeModeCapabilities,
    /// Sessions with no way out but their model. Absent where a command's network is not cut.
    #[serde(flatten)]
    pub offline: orcharness_rpc::session::OfflineCapabilities,
    /// Notes the user approved, given to the next sessions.
    #[serde(flatten)]
    pub memory: orcharness_rpc::memory::MemoryCapabilities,
    /// Packages of skills, commands and MCP servers the user installs.
    #[serde(flatten)]
    pub extensions: orcharness_rpc::extensions::ExtensionCapabilities,
    /// The rules of this machine's organization, and its audit log.
    #[serde(flatten)]
    pub policy: orcharness_rpc::policy::PolicyCapabilities,
    /// `harness_send` with `engine`: the open session switches engine between two turns
    /// (`orcharness_rpc::session::SendEngine`). Absent from an older host, which ignores
    /// `engine` and sends on the session's engine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_switch_protocol: Option<u32>,
    /// Version 1 accepts a guarded, keyed plain message on a fresh Claude SDK conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fresh_context_protocol: Option<u32>,
    /// Version 1 proves a keyed start's first command, even when it ran no turn.
    /// A Kernel-isolated first turn in a separate checkout without workers can
    /// be stopped with the same proof as an in-place turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_turn_protocol: Option<u32>,
    /// Version 1 accepts a scheduledTimeLimit object containing the admitted start's
    /// idempotencyKey on harness_stop_turn. Only that start's first turn is eligible.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_time_limit_protocol: Option<u32>,
    /// Version 1 accepts a targeted stop for a persistent in-place Kernel turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_turn_protocol: Option<u32>,
    /// Version 1 accepts an attended Auto message for a verified closed in-place task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_after_turn_protocol: Option<u32>,
    /// Mask known host identifiers in tool results. The window can have a different environment.
    pub host_identity_masked: bool,
    /// The version of the wire this machine speaks (`orcharness_rpc::PROTOCOL_VERSION`).
    /// Absent from an older machine. orcli refuses a daemon that announces another version,
    /// or none.
    pub rpc_protocol: u32,
    /// Whether this host can open and run a task.
    pub available: bool,
    /// Reason tasks are unavailable, when the host can identify one.
    pub reason: Option<String>,
    /// Selected sandbox backend, when one is available.
    pub sandbox: Option<&'static str>,
    /// Why this machine runs without sandbox (`host`, orcharness-kernel-server only): what Landlock
    /// lacks there, or `ORCHARNESS_KERNEL_SANDBOX=host`. Under `landlock` without user namespaces,
    /// why the confinement is partial and what it loses (`partial_reason`). Absent from an
    /// older orcharness-kernel-server.
    pub sandbox_reason: Option<&'static str>,
    /// Python interpreter selected for the runtime, if found.
    pub python: Option<String>,
    /// Data directory this host is serving, when initialized.
    pub data_dir: Option<String>,
    /// Engines start under their own profile: the `engine.sandbox` flag, on a backend
    /// that confines (`engine_sandboxed`; never on an SSH machine left on `host`).
    pub engine_sandbox: bool,
    /// Where the flag's value comes from (`default`, `file`, `env`, `cli`), for
    /// « Réglages → Sandbox »; `None` when the harness is unavailable.
    pub engine_sandbox_source: Option<orcharness_kernel_core::flags::Source>,
    /// Version of orcharness on this machine (`orcharness_kernel_core::VERSION`), even when the harness is unavailable.
    pub version: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
/// The current tasks and unresolved requests when a client subscribes.
pub struct Snapshot {
    /// Tracked tasks and their state at subscription.
    pub tasks: Vec<SubscribedTask>,
    /// Approval requests waiting for a decision.
    pub cards: Vec<Card>,
    /// Questions waiting for a user answer.
    pub questions: Vec<orcharness_kernel_core::questions::QuestionRequest>,
}

/// Becomes a file and branch name in the harness: letters, digits, `-`, `_`.
pub fn task_id(value: &str) -> Result<String, String> {
    let valid = (8..=80).contains(&value.len())
        && value.starts_with("desk-")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(value.to_string())
    } else {
        Err("invalid task id".into())
    }
}

/// A path found in the text of a model: only its form is checked here.
pub fn file_path(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 4096 || value.contains('\0') {
        return Err("invalid file path".into());
    }
    Ok(value.to_string())
}

/// A folder of the explorer, `""` for the task's folder: only its form is
/// checked here, `explorer` keeps it inside that folder.
pub fn dir_path(value: &str) -> Result<String, String> {
    if value.len() > 4096 || value.contains('\0') {
        return Err("invalid folder path".into());
    }
    Ok(value.to_string())
}

/// A checkpoint as the journal names it: a turn number, `base`, or a commit's hex. The
/// harness resolves it against the journal of the task; only its form is checked here.
pub fn checkpoint(value: &str) -> Result<String, String> {
    let valid = (1..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Ok(value.to_string())
    } else {
        Err(format!("invalid checkpoint: {value:?}"))
    }
}

pub use orcharness_rpc::session::ForkView;

fn consigne(value: String) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err("the prompt is empty".into());
    }
    if value.len() > MAX_CONSIGNE {
        return Err(format!("the prompt is over {} KiB", MAX_CONSIGNE / 1024));
    }
    Ok(value)
}

/// A message may hold only files or images; the text is then left empty.
pub fn turn(
    consigne: String,
    attachments: Vec<AttachmentInput>,
    images: Vec<ImageInput>,
    model: Option<String>,
    effort: Option<String>,
    fast: Option<String>,
    permission_mode: Option<PermissionMode>,
) -> Result<Turn, String> {
    let attachments = attachments::decode(attachments)?;
    let images = attachments::decode_images(images)?;
    let consigne = if (attachments.is_empty() && images.is_empty()) || !consigne.trim().is_empty() {
        self::consigne(consigne)?
    } else {
        String::new()
    };
    Ok(Turn {
        runtime: None,
        review: None,
        request_review: false,
        unattended: false,
        attended: false,
        output_schema: None,
        limits: Default::default(),
        consigne,
        attachments,
        images,
        model: model_choice(model, effort, fast)?,
        permission_mode,
    })
}

/// They go to an engine's command line: a name of the catalog, nothing else. A catalog name
/// can hold a `/`: OpenCode and OpenRouter name a model `provider/model`.
pub(crate) fn model_choice(
    model: Option<String>,
    effort: Option<String>,
    fast: Option<String>,
) -> Result<Option<ModelChoice>, String> {
    // Named by its field, never by what the client sent.
    let name = |(field, value): (&str, &Option<String>)| {
        let Some(value) = value else {
            return Ok(());
        };
        let valid = !value.is_empty()
            && value.len() <= 80
            && !value.starts_with('-')
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:-[]/".contains(c));
        match valid {
            true => Ok(()),
            false => Err(format!(
                "{field}: invalid name (letters, digits and ._:-[]/ only, 80 characters at most)"
            )),
        }
    };
    [("model", &model), ("effort", &effort), ("fast", &fast)]
        .into_iter()
        .try_for_each(name)?;
    let names = [&model, &effort, &fast];
    let chosen = names.into_iter().any(Option::is_some);
    Ok(chosen.then_some(ModelChoice {
        model_context: Default::default(),
        model,
        effort,
        fast,
    }))
}

/// An absolute path to an existing folder.
pub fn folder(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(format!("the folder must be an absolute path: {value}"));
    }
    let path = orcharness_kernel_platform::canonicalize(&path)
        .map_err(|e| format!("folder {value}: {e}"))?;
    if !path.is_dir() {
        return Err(format!("{} is not a folder", path.display()));
    }
    Ok(path)
}

/// A project as the trust list names it: absolute, but maybe gone since.
pub fn project_path(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if value.len() > 4096 || value.contains('\0') || !path.is_absolute() {
        return Err(format!("invalid project path: {value:?}"));
    }
    Ok(path)
}

/// The sha256 of the declarations the user read before deciding.
pub fn digests(values: Vec<String>) -> Result<Vec<String>, String> {
    let valid = |d: &String| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit());
    if values.is_empty() || values.len() > 1024 || !values.iter().all(valid) {
        return Err("invalid declaration digests".into());
    }
    Ok(values)
}

/// Parses an approval decision and scope, accepting a bounded note only for a denial.
pub fn answer(decision: &str, scope: &str, note: Option<&str>) -> Result<Answer, String> {
    let decision = match (decision, note) {
        ("allow", None) => Decision::Allow,
        ("allow", Some(_)) => return Err("a note only goes with a refusal".into()),
        ("deny", Some(note)) => {
            if note.trim().is_empty() || note.chars().take(2001).count() > 2000 {
                return Err("the note must hold 1 to 2,000 characters".into());
            }
            Decision::Deny {
                reason: format!("The user refused this request and wrote:\n{note}"),
            }
        }
        ("deny", None) => Decision::Deny {
            reason: "the user refused this request".into(),
        },
        _ => return Err("unknown decision".into()),
    };
    let scope = Scope::parse(scope).ok_or("unknown scope")?;
    Ok(Answer { decision, scope })
}

/// One journal event as the window lists it; long payloads are cut.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalEventView {
    /// Monotonic sequence of the event in the journal.
    pub seq: i64,
    /// Event time in Unix milliseconds.
    pub ts_ms: i64,
    /// Task to which the event belongs.
    pub task_id: String,
    /// Turn number, when the event belongs to a turn.
    pub turn: Option<u32>,
    /// Discriminator for the event payload.
    pub kind: String,
    /// Journal payload, abbreviated when its JSON exceeds the display limit. A proposed plan
    /// and the notes given to a conversation stay whole.
    pub payload: serde_json::Value,
}

/// Longest payload sent to the window, in characters of JSON.
const MAX_PAYLOAD: usize = 4 * 1024;
/// What is never cut, bounded where it is written: a proposed plan is decided on its exact text,
/// and the notes a conversation was given are identifiers alone, all of them or a wrong list.
const NEVER_CUT: [&str; 2] = ["plan.proposed", "memory.given"];
/// What a cut payload still says: which admission it is, what it decided and in which mode. A
/// decision carries the text of its plan.
const KEPT_WHEN_CUT: [&str; 3] = ["admissionId", "decision", "permissionMode"];

// A variant's recap may precede both paths in the serialized payload. Keep
// the complete placement or none of it. Only the displayed prefix shrinks.
fn keep_creation_paths(payload: &serde_json::Value, cut: &mut serde_json::Value) {
    let (Some(repo), Some(copy), Some(in_place)) = (
        payload["repo"].as_str(),
        payload["worktree"].as_str(),
        payload["inPlace"].as_bool(),
    ) else {
        return;
    };
    if repo.is_empty()
        || copy.is_empty()
        || in_place != (repo == copy)
        || repo.chars().chain(copy.chars()).take(MAX_PAYLOAD).count() == MAX_PAYLOAD
    {
        return;
    }
    let mut projection = serde_json::json!({
        "repo": repo, "worktree": copy, "inPlace": in_place,
        "sessionPathsComplete": true, "truncated": ""
    });
    for key in KEPT_WHEN_CUT {
        if let Some(value) = cut.get(key) {
            projection[key] = value.clone();
        }
    }
    let Some(mut left) = MAX_PAYLOAD.checked_sub(projection.to_string().chars().count()) else {
        return;
    };
    // A variant can live inside a Git worktree while its checkpoints are
    // private. Preserve that distinction, including an explicit null. Never
    // shorten a path or sacrifice the placement if it does not fit.
    if let Some(history) = payload.get("gitDir").filter(|v| {
        v.is_null()
            || (in_place
                && v.as_str()
                    .is_some_and(|s| !s.is_empty() && s.chars().take(left + 1).count() <= left))
    }) {
        projection["gitDir"] = history.clone();
        if let Some(rest) = MAX_PAYLOAD.checked_sub(projection.to_string().chars().count()) {
            left = rest;
        } else {
            projection.as_object_mut().unwrap().remove("gitDir");
        }
    }
    // The prefix is already JSON. Only quotes and backslashes need a
    // second escape when the prefix itself is encoded as a JSON string.
    let prefix = cut["truncated"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .scan(left, |remaining, c| {
            *remaining = remaining.checked_sub(if matches!(c, '"' | '\\') { 2 } else { 1 })?;
            Some(c)
        })
        .collect::<String>();
    projection["truncated"] = serde_json::Value::String(prefix);
    *cut = projection;
}

impl From<orcharness_kernel_store::journal::Event> for JournalEventView {
    fn from(event: orcharness_kernel_store::journal::Event) -> Self {
        let text = event.payload.to_string();
        let whole = NEVER_CUT.contains(&event.kind.as_str()) || text.chars().count() <= MAX_PAYLOAD;
        let payload = if whole {
            event.payload
        } else {
            let mut cut = serde_json::json!({
                "truncated": text.chars().take(MAX_PAYLOAD).collect::<String>()
            });
            for name in KEPT_WHEN_CUT {
                if let Some(value) = event.payload.get(name).filter(|value| !value.is_null()) {
                    cut[name] = value.clone();
                }
            }
            if event.kind == "task.created" {
                keep_creation_paths(&event.payload, &mut cut);
            }
            // A long prompt still needs to match its admission. Only the digest
            // generated by the host belongs here, never a key or tool-supplied data.
            if let Some(digest) = event.payload["idempotencyKeyDigest"].as_str().filter(|s| {
                event.kind == "turn.queued_by_user"
                    && s.len() == 64
                    && s.bytes().all(|b| b.is_ascii_hexdigit())
            }) {
                cut["idempotencyKeyDigest"] = serde_json::Value::String(digest.to_owned());
            }
            cut
        };
        Self {
            seq: event.seq,
            ts_ms: event.ts_ms,
            task_id: event.task_id,
            turn: event.turn,
            kind: event.kind,
            payload,
        }
    }
}

pub use orcharness_rpc::accounts::InstallProgress;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkpoint_is_a_turn_base_or_hex_never_an_option() {
        for good in ["3", "base", "0", "a1b2c3d", &"f".repeat(64)] {
            assert_eq!(checkpoint(good).as_deref(), Ok(good));
        }
        for bad in ["", "-3", "--help", "HEAD~1", "a b", "../x", &"f".repeat(65)] {
            assert!(checkpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_model_name_cannot_become_an_option() {
        let name = |value: &str| model_choice(Some(value.into()), None, None);
        assert!(name("gpt-6.1-sol").is_ok());
        assert!(name("claude-opus-5-5[1m]").is_ok());
        assert!(name("opencode/big-pickle").is_ok());
        assert!(name("anthropic/claude-sonnet-5.5").is_ok());
        assert!(name("--dangerous").is_err());
        assert!(name("a b").is_err());
        assert_eq!(model_choice(None, None, None), Ok(None));
    }

    #[test]
    fn task_ids_are_safe_file_and_branch_names() {
        assert!(task_id("desk-1730000000000-ab12cd").is_ok());
        assert!(task_id("desk-../../etc").is_err());
        assert!(task_id("run-1730000000").is_err());
        assert!(task_id("desk-a b").is_err());
        assert!(task_id("desk-").is_err());
    }

    #[test]
    fn only_an_absolute_existing_folder_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        assert!(folder("relative/path").is_err());
        assert!(folder(dir.path().join("absent").to_str().unwrap()).is_err());
        assert_eq!(
            folder(dir.path().to_str().unwrap()).unwrap(),
            orcharness_kernel_platform::canonicalize(dir.path()).unwrap()
        );
    }

    #[test]
    fn empty_or_huge_consignes_are_refused() {
        assert!(consigne("  \n".into()).is_err());
        assert!(consigne("x".repeat(MAX_CONSIGNE + 1)).is_err());
        assert_eq!(consigne("Hello".into()).unwrap(), "Hello");
    }

    #[test]
    fn a_denial_note_is_bounded_and_attributed_to_the_user() {
        let note = "Prefer a read-only access";
        let result = answer("deny", "once", Some(note)).unwrap();
        assert_eq!(
            result.decision,
            Decision::Deny {
                reason: format!("The user refused this request and wrote:\n{note}"),
            }
        );
        assert!(answer("allow", "once", Some(note)).is_err());
        assert!(answer("deny", "once", Some("  ")).is_err());
        assert!(answer("deny", "once", Some(&"é".repeat(2001))).is_err());
    }

    #[test]
    fn answers_are_parsed_strictly() {
        assert_eq!(
            answer("allow", "turn", None).unwrap(),
            Answer {
                decision: Decision::Allow,
                scope: Scope::Turn
            }
        );
        assert!(matches!(
            answer("deny", "once", None).unwrap().decision,
            Decision::Deny { .. }
        ));
        assert!(answer("maybe", "once", None).is_err());
        assert!(answer("allow", "forever", None).is_err());
    }

    #[test]
    fn a_long_creation_keeps_exact_paths_within_the_display_budget() {
        let project = "/épices.worktrees/kernel-desk-test/à lire";
        for folder in [project, "/local/worktrees/desk-test"] {
            let payload = serde_json::json!({
                "forkedFrom": {"recap": "\"é\\\n".repeat(1600)},
                "repo": project, "worktree": folder, "inPlace": project == folder,
                "permissionMode": "ask", "worker": null,
            });
            let text = payload.to_string();
            let cut = creation_view("task.created", payload);
            assert_eq!(cut["sessionPathsComplete"], true);
            assert_eq!(cut["repo"], project);
            assert_eq!(cut["worktree"], folder);
            assert_eq!(cut["inPlace"], project == folder);
            assert_eq!(cut["permissionMode"], "ask");
            let prefix = cut["truncated"].as_str().unwrap();
            assert!(!prefix.is_empty() && text.starts_with(prefix));
            assert!(cut.to_string().chars().count() <= MAX_PAYLOAD);
            assert!(cut.get("forkedFrom").is_none() && cut.get("worker").is_none());
        }
    }

    fn creation_view(kind: &str, payload: serde_json::Value) -> serde_json::Value {
        JournalEventView::from(orcharness_kernel_store::journal::Event {
            seq: 854,
            ts_ms: 1,
            task_id: "desk-test".into(),
            turn: None,
            kind: kind.into(),
            payload,
        })
        .payload
    }

    #[test]
    fn a_long_creation_preserves_the_private_history_of_the_variant() {
        let project = "/épices.worktrees/kernel-desk-test/à lire";
        let history = "/profile/repos/folder-0123456789abcdef";
        let cut = |git_dir: serde_json::Value| {
            creation_view(
                "task.created",
                serde_json::json!({
                    "forkedFrom": {"recap": "\"é\\\n".repeat(1600), "gitDir": "/unrelated"},
                    "repo": project, "worktree": project, "inPlace": true,
                    "gitDir": git_dir,
                }),
            )
        };
        for value in [serde_json::json!(history), serde_json::Value::Null] {
            let projection = cut(value.clone());
            assert_eq!(projection.get("gitDir"), Some(&value));
            assert_eq!(projection["sessionPathsComplete"], true);
            assert_eq!(projection["repo"], project);
            assert!(projection.to_string().chars().count() <= MAX_PAYLOAD);
        }
        for value in [
            serde_json::json!("x".repeat(MAX_PAYLOAD)),
            serde_json::json!({"gitDir": history}),
            serde_json::json!(""),
        ] {
            let projection = cut(value);
            assert!(projection.get("gitDir").is_none());
            assert_eq!(projection["sessionPathsComplete"], true);
            assert_eq!(projection["worktree"], project);
            assert!(projection.to_string().chars().count() <= MAX_PAYLOAD);
        }
    }

    #[test]
    fn creation_paths_are_an_atomic_projection_of_top_level_fields_only() {
        let short = serde_json::json!({"repo":"/source", "worktree":"/copy", "inPlace":false});
        assert_eq!(creation_view("task.created", short.clone()), short);
        for (kind, mut payload) in [
            ("tool.output", short.clone()),
            ("task.created", serde_json::json!({"nested": short})),
            (
                "task.created",
                serde_json::json!({"repo":"/source", "inPlace":true}),
            ),
            (
                "task.created",
                serde_json::json!({"repo":"/p","worktree":"/p","inPlace":"true"}),
            ),
            (
                "task.created",
                serde_json::json!({"repo":"/p","worktree":"/q","inPlace":true}),
            ),
            (
                "task.created",
                serde_json::json!({"repo":"/p","worktree":"a".repeat(MAX_PAYLOAD),"inPlace":false}),
            ),
        ] {
            payload["forkedFrom"] = serde_json::json!({"recap":"é".repeat(5978)});
            let cut = creation_view(kind, payload);
            assert!(cut["truncated"].is_string());
            for key in ["repo", "worktree", "inPlace", "sessionPathsComplete"] {
                assert!(cut.get(key).is_none());
            }
        }
    }

    #[test]
    fn a_long_queued_message_still_identifies_its_admission_key() {
        let payload = |kind: &str| {
            JournalEventView::from(orcharness_kernel_store::journal::Event {
                seq: 1,
                ts_ms: 1,
                task_id: "t".into(),
                turn: None,
                kind: kind.into(),
                payload: serde_json::json!({
                    "admissionId": "aa", "consigne": "é".repeat(MAX_PAYLOAD),
                    "idempotencyKeyDigest": "a".repeat(64), "idempotencyKey": "never"
                }),
            })
            .payload
        };
        let cut = payload("turn.queued_by_user");
        assert_eq!(cut["idempotencyKeyDigest"], "a".repeat(64));
        assert!(cut["truncated"].is_string() && cut.get("consigne").is_none());
        assert!(cut.get("idempotencyKey").is_none());
        assert!(payload("tool.output").get("idempotencyKeyDigest").is_none());
    }

    #[test]
    fn a_long_plan_stays_whole_and_its_decision_readable() {
        let view = |kind: &str, payload| {
            JournalEventView::from(orcharness_kernel_store::journal::Event {
                seq: 1,
                ts_ms: 1,
                task_id: "t".into(),
                turn: None,
                kind: kind.into(),
                payload,
            })
            .payload
        };
        let long = "é".repeat(MAX_PAYLOAD);
        let plan = serde_json::json!({"planId": "plan-1", "text": long});
        assert_eq!(view("plan.proposed", plan.clone()), plan);
        let decided = serde_json::json!({
            "admissionId": "aa", "consigne": long, "decision": {"plan": "plan-1"},
            "model": null, "permissionMode": "auto",
        });
        let cut = view("turn.queued_by_user", decided);
        assert_eq!(cut["decision"]["plan"], "plan-1");
        assert_eq!(cut["admissionId"], "aa");
        assert_eq!(cut["permissionMode"], "auto");
        assert!(cut["truncated"].is_string() && cut.get("consigne").is_none());
        let ids: Vec<String> = (0..300).map(|n| format!("m{n:016x}")).collect();
        let given = serde_json::json!({"added": ids, "withdrawn": []});
        assert_eq!(view("memory.given", given.clone()), given);
        let other = view("tool.output", serde_json::json!({"text": long}));
        assert_eq!(other.as_object().unwrap().len(), 1);
    }
}
