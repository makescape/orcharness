//! What a window reads: status, folders, journal, transcript, changes, models, activity,
//! usage.

use crate::engines::EngineChoice;
use crate::hub::TaskState;
use crate::{activity, api, changes, engines, explorer, files, hub, HarnessHost};
use orcharness_kernel_core::engine::{Engine, ModelInfo};
use orcharness_kernel_core::flags::Flag;
use orcharness_kernel_core::harness::placement as workspace;
use orcharness_kernel_core::harness::usage_summary;
use orcharness_kernel_core::harness::{AgentSource, FolderCatalog, RulesFor, SessionMetadata};
use orcharness_kernel_store::journal::{Event, UsageQuery};
use orcharness_kernel_store::transcript;
use orcharness_kernel_store::transcript::Entry;
use orcharness_rpc::session::{SessionListing, SubscribedTask};
use orcharness_rpc::usage::{CostSplit, UsageBucket, UsageProvider, UsageSummary};
use std::collections::BTreeMap;
use std::path::Path;

/// Kinds of event one read of [`HarnessHost::journal_of_kinds`] takes.
const MAX_KINDS: usize = 16;
/// `reviewProtocol` of `harness_status`: 0 without the `orchestration` feature, as on an
/// older machine, so that a window sends no review configuration here.
const REVIEW_PROTOCOL: u32 = if cfg!(feature = "orchestration") {
    1
} else {
    0
};

/// The longest period `harness_usage_summary` reads.
const USAGE_MAX_DAYS: i64 = 100;

/// A period of quarter hours, not empty, of [`USAGE_MAX_DAYS`] at most.
fn usage_range(since_ms: i64, until_ms: i64) -> Result<(), String> {
    if until_ms <= since_ms {
        return Err("empty usage period: untilMs must come after sinceMs".into());
    }
    let slot = usage_summary::SLOT_MS;
    if since_ms.rem_euclid(slot) != 0 || until_ms.rem_euclid(slot) != 0 {
        return Err("invalid usage period: its bounds must fall on a UTC quarter hour".into());
    }
    // Checked: bounds far apart overflow and would wrap into a short period.
    let length = until_ms.checked_sub(since_ms);
    if length.is_none_or(|length| length > USAGE_MAX_DAYS * 86_400_000) {
        return Err(format!(
            "usage period too long: {USAGE_MAX_DAYS} days at most"
        ));
    }
    Ok(())
}

fn bucket(bucket: usage_summary::ProviderBucket) -> UsageBucket {
    let counts = bucket.counts;
    UsageBucket {
        slot_start_ms: bucket.slot_start_ms,
        provider: bucket.provider,
        model: bucket.model,
        input: counts.input,
        cache_read: counts.cache_read,
        cache_write: counts.cache_write,
        cache_write_long: counts.cache_write_long,
        output: counts.output,
        cost_usd: counts.cost_usd,
        cost_split: match counts.cost_split {
            usage_summary::CostSplit::Exact => CostSplit::Exact,
            usage_summary::CostSplit::Proportional => CostSplit::Proportional,
        },
        reports: counts.reports,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl HarnessHost {
    /// Returns host capabilities and whether the harness can run sessions.
    pub fn status(&self) -> api::StatusView {
        let ready = self.ready_ref().and_then(|ready| {
            orcharness_kernel_sandbox::require()
                .map(|_| ready)
                .map_err(|e| e.to_string())
        });
        match ready {
            Ok(ready) => {
                let status = ready.harness.status();
                let systems_protocol = (cfg!(feature = "orchestration")
                    && ready.flags.on(Flag::OrchestrationSystems))
                .then_some(1);
                api::StatusView {
                    runtime_protocol: 1,
                    kernel_state: Some(orcharness_kernel_python::StateStorage::read(
                        &ready.data_dir,
                    )),
                    review_protocol: REVIEW_PROTOCOL,
                    question_protocol: 1,
                    side_question_protocol: Some(1),
                    plan_decision_protocol: Some(1),
                    approvals: orcharness_rpc::session::ApprovalCapabilities {
                        card_payload_protocol: 1,
                        card_write_diff_protocol: 1,
                        denial_note_protocol: 1,
                        project_rule_protocol: 1,
                    },
                    steering: orcharness_rpc::session::SteeringCapabilities {
                        steer_protocol: 1,
                        steering_engines: if ready.flags.on(Flag::ClaudeSdk) {
                            vec!["codex", "claude"]
                        } else {
                            vec!["codex"]
                        },
                    },
                    shell: orcharness_rpc::session::ShellCapabilities {
                        user_shell_protocol: 1,
                    },
                    output_schema: orcharness_rpc::session::OutputSchemaCapabilities {
                        output_schema_protocol: Some(1),
                    },
                    turn_limits: orcharness_rpc::session::TurnLimitCapabilities {
                        turn_limits_protocol: Some(1),
                    },
                    directories: orcharness_rpc::session::DirectoryCapabilities {
                        extra_directories_protocol: (cfg!(unix)
                            && orcharness_kernel_sandbox::host_reason().is_none()
                            && orcharness_kernel_sandbox::backend().is_some_and(|backend| {
                                backend != orcharness_kernel_sandbox::CONTAINER
                            }))
                        .then_some(1),
                    },
                    agents: orcharness_rpc::session::AgentCapabilities {
                        codex_checklist_protocol: 1,
                        model_ran_protocol: 1,
                        agent_interrupt_protocol: 1,
                    },
                    workers: orcharness_rpc::session::WorkerCapabilities {
                        workers_protocol: u32::from(cfg!(feature = "orchestration")),
                    },
                    retention: orcharness_rpc::session::SessionRetentionCapabilities {
                        ephemeral_session_protocol: Some(1),
                    },
                    turn_edit_protocol: 1,
                    compaction_protocol: u32::from(cfg!(feature = "orchestration")),
                    session_metadata_protocol: 1,
                    idempotency_protocol: Some(1),
                    plan_control_protocol: cfg!(feature = "orchestration").then_some(1),
                    missions_protocol: (cfg!(feature = "orchestration")
                        && ready.flags.on(Flag::Missions))
                    .then_some(1),
                    systems_protocol,
                    system_digest_protocol: systems_protocol,
                    goal_protocol: ready.harness.goal_enabled().then_some(1),
                    prepare_protocol: Some(1),
                    code_mode: orcharness_rpc::session::CodeModeCapabilities {
                        code_mode_protocol: ready.harness.jobs_enabled().then_some(1),
                    },
                    engine_switch_protocol: Some(1),
                    rpc_protocol: orcharness_rpc::PROTOCOL_VERSION,
                    available: true,
                    reason: None,
                    sandbox: status.sandbox,
                    sandbox_reason: orcharness_kernel_sandbox::host_reason()
                        .or_else(orcharness_kernel_sandbox::partial_reason),
                    python: status.python,
                    // Absolute (`HarnessHost::open`), for another shell to follow.
                    data_dir: Some(status.data_dir),
                    engine_sandbox: orcharness_kernel_core::engine::engine_sandboxed(&ready.flags),
                    engine_sandbox_source: Some(ready.flags.source(Flag::EngineSandbox)),
                    version: orcharness_kernel_core::VERSION,
                }
            }
            Err(reason) => api::StatusView {
                runtime_protocol: 1,
                kernel_state: None,
                review_protocol: REVIEW_PROTOCOL,
                question_protocol: 1,
                side_question_protocol: None,
                plan_decision_protocol: None,
                approvals: orcharness_rpc::session::ApprovalCapabilities {
                    card_payload_protocol: 1,
                    card_write_diff_protocol: 1,
                    denial_note_protocol: 1,
                    project_rule_protocol: 1,
                },
                steering: orcharness_rpc::session::SteeringCapabilities {
                    steer_protocol: 1,
                    steering_engines: vec![],
                },
                shell: orcharness_rpc::session::ShellCapabilities {
                    user_shell_protocol: 1,
                },
                output_schema: orcharness_rpc::session::OutputSchemaCapabilities {
                    output_schema_protocol: None,
                },
                turn_limits: Default::default(),
                directories: Default::default(),
                agents: orcharness_rpc::session::AgentCapabilities {
                    codex_checklist_protocol: 1,
                    model_ran_protocol: 1,
                    agent_interrupt_protocol: 1,
                },
                workers: orcharness_rpc::session::WorkerCapabilities {
                    workers_protocol: 0,
                },
                retention: Default::default(),
                turn_edit_protocol: 1,
                compaction_protocol: u32::from(cfg!(feature = "orchestration")),
                session_metadata_protocol: 1,
                idempotency_protocol: None,
                plan_control_protocol: None,
                missions_protocol: None,
                systems_protocol: None,
                system_digest_protocol: None,
                goal_protocol: None,
                prepare_protocol: None,
                code_mode: Default::default(),
                engine_switch_protocol: None,
                rpc_protocol: orcharness_rpc::PROTOCOL_VERSION,
                available: false,
                reason: Some(reason),
                sandbox: None,
                sandbox_reason: None,
                python: None,
                data_dir: None,
                engine_sandbox: false,
                engine_sandbox_source: None,
                version: orcharness_kernel_core::VERSION,
            },
        }
    }

    /// Returns the folder in which the named task works.
    pub fn session_folder(&self, task_id: &str) -> Result<String, String> {
        let ready = self.ready_ref()?;
        let path = workspace::session_folder(&ready.data_dir, task_id)?;
        Ok(path.display().to_string())
    }

    /// Refuses early what the task would refuse at its start.
    /// A folder that is gone is an answer, not an error: the app offers another
    /// one. Starting there is refused all the same (`workspace::placement`).
    pub fn folder_kind(&self, folder: &Path) -> Result<workspace::FolderInfo, String> {
        let ready = self.ready_ref()?;
        if !workspace::exists(folder)? {
            return Ok(workspace::FolderInfo {
                kind: workspace::Placement::Folder,
                branch: None,
                reason: Some(workspace::FolderReason::Missing),
            });
        }
        let (kind, reason) = workspace::placement_and_reason(&ready.data_dir, folder)?;
        let branch = if kind == workspace::Placement::Folder {
            workspace::check_size(folder)?;
            None
        } else {
            workspace::current_branch(folder)?
        };
        Ok(workspace::FolderInfo {
            kind,
            branch,
            reason,
        })
    }

    /// The skills and declared agents a task started in `folder` on `engine` would get
    /// (`harness_catalog`), resolved by the core as for that task: the project's only once
    /// trusted. Without `engine`, an agent is not checked against the engines the task's
    /// own would offer, and one on the task's engine names none. Nothing is started: no
    /// engine is asked for its models.
    pub fn catalog(
        &self,
        folder: &Path,
        engine: Option<EngineChoice>,
    ) -> Result<FolderCatalog, String> {
        let ready = self.ready_ref()?;
        let source = Listing(engine);
        // The user's skills are those of the engine a task would run on.
        let home = engine.map_or("", EngineChoice::id);
        // As a session: a sub-agent's kernel is read-only, which a host left without
        // sandbox cannot enforce, so no `delegate` there, and no agent.
        let delegates = orcharness_kernel_sandbox::host_reason().is_none();
        let agents = delegates.then_some(&source as &dyn AgentSource);
        ready
            .harness
            .folder_catalog(folder, RulesFor::of(home), agents)
            .map_err(|e| e.to_string())
    }

    /// Tasks with a Python process running now, not merely open.
    pub fn kernels(&self) -> Result<Vec<String>, String> {
        Ok(self
            .sessions()?
            .iter()
            .filter(|(_, session)| session.kernel_alive())
            .map(|(task_id, _)| task_id.clone())
            .collect())
    }

    /// Whether stopping this host now would cut an agent at work. A task being prepared
    /// ahead of its first message is nobody's work yet: the next opening removes it.
    pub fn has_running_tasks(&self) -> Result<bool, String> {
        Ok(self.sessions()?.values().any(|session| {
            !session.unclaimed()
                && matches!(
                    session.view().state,
                    TaskState::Starting | TaskState::Running
                )
        }))
    }

    /// Subscribes the local client to updates and returns its current visible sessions.
    pub fn subscribe(
        &self,
        channel: impl Fn(hub::Update) -> bool + Send + 'static,
    ) -> Result<api::Snapshot, String> {
        self.subscribe_with_archived(0, false, channel)
    }

    /// The snapshot, and the updates from now on in `channel`, the channel of the client
    /// `key` beside the other clients' (`Hub::subscribe_as`).
    pub(crate) fn subscribe_with_archived(
        &self,
        key: usize,
        include_archived: bool,
        channel: impl Fn(hub::Update) -> bool + Send + 'static,
    ) -> Result<api::Snapshot, String> {
        let ready = self.ready_ref()?;
        ready.hub.subscribe_as(key, channel);
        // A task prepared ahead of its first message is not a session to list yet.
        let tasks: Vec<_> = self
            .sessions()?
            .values()
            .filter(|session| !session.unclaimed() && !session.ephemeral())
            .map(|session| (session.view(), session.code_mode()))
            .collect();
        let ids: Vec<_> = tasks
            .iter()
            .map(|(task, _)| task.task_id.as_str())
            .collect();
        let events = ready
            .harness
            .journal()
            .task_kinds(&ids, SESSION_METADATA_KINDS)
            .map_err(|error| error.to_string())?;
        let mut events = group_session_events(events);
        let tasks = tasks
            .into_iter()
            .filter_map(|(task, code_mode)| {
                let metadata = events
                    .remove(&task.task_id)
                    .map_or_else(SessionMetadata::default, |events| {
                        SessionMetadata::read(&events)
                    });
                (include_archived || !metadata.archived).then_some(SubscribedTask {
                    task,
                    code_mode: code_mode.then_some(true),
                    title: metadata.title,
                    archived: metadata.archived,
                })
            })
            .collect();
        let cards = ready.approver.waiting();
        let questions = ready.approver.waiting_questions();
        Ok(api::Snapshot {
            tasks,
            cards,
            questions,
        })
    }

    /// Lists durable sessions, optionally including archived ones.
    pub fn list_sessions(&self, include_archived: bool) -> Result<Vec<SessionListing>, String> {
        let ready = self.ready_ref()?;
        let engine_events: Vec<_> = EngineChoice::all()
            .chain(std::iter::once(EngineChoice::declarative()))
            .map(|engine| format!("engine.{}.isolation", engine.id()))
            .collect();
        let mut kinds = SESSION_METADATA_KINDS.to_vec();
        kinds.extend(["task.created", "task.engine_changed"]);
        kinds.extend(engine_events.iter().map(String::as_str));
        let events = ready
            .harness
            .journal()
            .kinds_since(0, &kinds)
            .map_err(|e| e.to_string())?;
        let mut rows: Vec<_> = group_session_events(events)
            .values()
            .filter_map(|events| {
                let created = events.iter().find(|e| e.kind == "task.created")?;
                if ready.prepared.hides(&created.task_id) {
                    return None;
                }
                let metadata = SessionMetadata::read(events);
                if !include_archived && metadata.archived {
                    return None;
                }
                let changed = events
                    .iter()
                    .rev()
                    .find(|e| e.kind == "task.engine_changed");
                let field = |original: &str, updated: &str| {
                    changed
                        .map_or(&created.payload[original], |e| &e.payload[updated])
                        .as_str()
                        .map(str::to_owned)
                };
                let engine = events.iter().rev().find_map(|e| {
                    if e.kind == "task.engine_changed" {
                        return e.payload["to"].as_str().map(str::to_owned);
                    }
                    e.kind
                        .strip_prefix("engine.")
                        .and_then(|kind| kind.strip_suffix(".isolation"))
                        .map(str::to_owned)
                });
                Some(SessionListing {
                    task_id: created.task_id.clone(),
                    repo: created.payload["repo"].as_str().map(str::to_owned),
                    engine,
                    instance: field("instance", "toInstance"),
                    account: field("account", "toAccount"),
                    title: metadata.title,
                    archived: metadata.archived,
                    created_at_ms: created.ts_ms,
                    updated_at_ms: events.last().map_or(created.ts_ms, |e| e.ts_ms),
                })
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at_ms));
        Ok(rows)
    }

    /// The models `engine` offers now, in its own order.
    pub fn models(
        &self,
        engine: EngineChoice,
        account: &crate::engines::AccountId,
    ) -> Result<Vec<ModelInfo>, String> {
        let identity = engines::EngineIdentity::account(account.clone());
        engines::models(engine, &identity, &self.ready_ref()?.data_dir)
    }

    /// The journal's work since `since_ms`, on the viewer's days.
    pub fn activity(
        &self,
        since_ms: i64,
        utc_offset_minutes: i32,
    ) -> Result<Vec<activity::ProviderActivity>, String> {
        let events = self
            .ready_ref()?
            .harness
            .journal()
            .kinds_since(since_ms, &activity::kinds())
            .map_err(|e| e.to_string())?;
        Ok(activity::summarize(&events, utc_offset_minutes))
    }

    /// Tokens and cost of `[since_ms, until_ms)` per quarter hour, provider and model,
    /// deleted tasks included (`usage_summary`).
    pub fn usage_summary(&self, since_ms: i64, until_ms: i64) -> Result<UsageSummary, String> {
        usage_range(since_ms, until_ms)?;
        let journal = self.ready_ref()?.harness.journal();
        // The turns, sub-agents and engines' usage: what says the engine of a report.
        let mut kinds = activity::kinds();
        kinds.extend(usage_summary::STARTS);
        kinds.sort_unstable();
        kinds.dedup();
        let starts: Vec<&str> = kinds
            .iter()
            .copied()
            .filter(|kind| *kind != usage_summary::USAGE)
            .collect();
        // One snapshot: a task deleted meanwhile is counted live or retained, never both
        // nor without its engine. Turns and sub-agents started out of the period are read
        // for the few tasks that need them; `usage.retained`, one per deleted task,
        // whenever it was deleted: its slots are filtered by period.
        let query = UsageQuery {
            since_ms,
            until_ms,
            kinds: &kinds,
            starts: &starts,
            retained: usage_summary::RETAINED,
        };
        let read = journal
            .usage_read(&query, |period| {
                usage_summary::unresolved_tasks(period, since_ms, until_ms)
            })
            .map_err(|e| e.to_string())?;
        let mut events = read.period;
        events.extend(read.earlier);
        events.extend(read.retained);
        let summary = usage_summary::summarize(&events, since_ms, until_ms, |engine| {
            activity::provider_of(engine).map(str::to_owned)
        });
        Ok(UsageSummary {
            since_ms,
            until_ms,
            read_at_ms: now_ms(),
            prices_as_of: orcharness_kernel_core::harness::PRICES_AS_OF.to_owned(),
            buckets: summary.buckets.into_iter().map(bucket).collect(),
            providers: summary
                .providers
                .into_iter()
                .map(|p| UsageProvider {
                    provider: p.provider,
                    tasks: p.tasks,
                })
                .collect(),
        })
    }

    /// Shows committed task changes from its recorded base to its latest checkpoint.
    pub fn changes(&self, task_id: &str) -> Result<changes::Changes, String> {
        changes::task_changes(self.ready_ref()?.harness.journal(), task_id)
    }

    /// Reads a supported file under the task's worktree with the display limit.
    pub fn read_file(&self, task_id: &str, path: &str) -> Result<files::TaskFile, String> {
        files::read_task_file(self.ready_ref()?.harness.journal(), task_id, path)
    }

    /// Lists a directory within the task's worktree.
    pub fn list_dir(&self, task_id: &str, path: &str) -> Result<explorer::TaskDir, String> {
        explorer::list_task_dir(self.ready_ref()?.harness.journal(), task_id, path)
    }

    /// Latest journal events, newest first; one task's, or one kind's, when given.
    pub fn journal(
        &self,
        limit: u32,
        before_seq: Option<i64>,
        task_id: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Vec<orcharness_kernel_store::journal::Event>, String> {
        let ready = self.ready_ref()?;
        let journal = ready.harness.journal();
        // A task prepared ahead of its first message is not a session yet: only a read
        // that names it sees it (`prepare`). Rare and few: the page is not filled again.
        let listed = |mut events: Vec<orcharness_kernel_store::journal::Event>| {
            if ready.prepared.any() {
                events.retain(|e| !ready.prepared.hides(&e.task_id));
            }
            events
        };
        // One task's events of one kind: all of them, however old (`skills.loaded`).
        if let (Some(task), Some(kind)) = (task_id, kind) {
            let mut events = journal.task_events(task).map_err(|e| e.to_string())?;
            events.retain(|e| e.kind == kind && before_seq.is_none_or(|before| e.seq < before));
            events.reverse();
            events.truncate(limit as usize);
            return Ok(events);
        }
        if let Some(kind) = kind {
            let mut events = journal
                .latest_of_kind(kind, limit.saturating_mul(4))
                .map_err(|e| e.to_string())?;
            events.retain(|e| {
                task_id.is_none_or(|task| e.task_id == task)
                    && before_seq.is_none_or(|before| e.seq < before)
            });
            events.truncate(limit as usize);
            return Ok(match task_id {
                Some(_) => events,
                None => listed(events),
            });
        }
        match task_id {
            Some(task) => {
                let mut events = journal.task_events(task).map_err(|e| e.to_string())?;
                events.retain(|e| before_seq.is_none_or(|before| e.seq < before));
                events.reverse();
                events.truncate(limit as usize);
                Ok(events)
            }
            None => journal
                .recent(limit, before_seq)
                .map(listed)
                .map_err(|e| e.to_string()),
        }
    }

    /// All the events of one task of these kinds, however old, newest first, at most
    /// `limit`: what a reader of the journal needs of a task, in one read (the plan of
    /// an orchestration and its workers, DEV-ESC-72).
    pub fn journal_of_kinds(
        &self,
        task_id: &str,
        kinds: &[String],
        limit: u32,
    ) -> Result<Vec<orcharness_kernel_store::journal::Event>, String> {
        if kinds.is_empty() || kinds.len() > MAX_KINDS {
            return Err(format!("1 to {MAX_KINDS} event types"));
        }
        if let Some(kind) = kinds.iter().find(|k| k.is_empty() || k.len() > 64) {
            return Err(format!("invalid event type: {kind:?}"));
        }
        let journal = self.ready_ref()?.harness.journal();
        let mut events = journal.task_events(task_id).map_err(|e| e.to_string())?;
        events.retain(|e| kinds.contains(&e.kind));
        events.reverse();
        events.truncate(limit as usize);
        Ok(events)
    }

    /// The task as a conversation, rebuilt from the journal (source of truth).
    pub fn transcript(&self, task_id: &str) -> Result<Vec<Entry>, String> {
        let events = self
            .ready_ref()?
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        Ok(transcript::project(&events))
    }
}

const SESSION_METADATA_KINDS: &[&str] = &[
    "turn.started",
    "checkpoint.restored",
    "task.title_set",
    "task.archive_set",
];

fn group_session_events(events: Vec<Event>) -> BTreeMap<String, Vec<Event>> {
    let mut tasks: BTreeMap<String, Vec<Event>> = BTreeMap::new();
    for event in events {
        tasks.entry(event.task_id.clone()).or_default().push(event);
    }
    tasks
}

/// The sub-agents a session on an engine would offer, for a listing: which engines, and
/// none started. A catalog of models is never read, so a declared model stays unchecked.
struct Listing(Option<EngineChoice>);

impl AgentSource for Listing {
    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Err("a catalog launches no subagent".into())
    }

    /// Empty without an engine: the catalog then says none for an agent on it.
    fn home_engine(&self) -> &str {
        self.0.map_or("", EngineChoice::id)
    }

    fn engines(&self) -> Vec<String> {
        self.0.map_or_else(Vec::new, |engine| {
            engine
                .agent_engines()
                .iter()
                .map(|id| (*id).to_owned())
                .collect()
        })
    }

    fn withheld(&self) -> Vec<String> {
        self.0.map_or_else(Vec::new, EngineChoice::withheld_engines)
    }
}
