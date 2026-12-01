//! The methods of the harness surface, the one list of them: their names (those of the
//! Tauri commands), whether one starts work, and the former name an older window may
//! still send. `termorcharness-host` serves exactly these in `rpc::dispatch`, which a test there
//! checks both ways; [`STARTS_WORK`] and the legacy aliases are read from this table.
//!
//! A new method goes here first, then into `dispatch`.

/// What belongs to a connection or to the daemon, not to [`METHODS`]: served by the
/// daemon itself, never by `dispatch`.
pub const SUBSCRIBE: &str = "subscribe";
/// The build of the daemon, a bare string, so that a newer window may replace it.
pub const SERVER_VERSION: &str = "server_version";
/// Ends the daemon, refused while agents work.
pub const SERVER_SHUTDOWN: &str = "server_shutdown";
/// Shutdown with the host's internal admissions reserved; unsupported by older daemons.
pub const SERVER_SHUTDOWN_FOR_UPDATE: &str = "server_shutdown_for_update";
/// [`METHODS`] as this daemon serves them (`[{name, startsWork, legacy}]`), so that a
/// window that does not compile this table knows which calls start work.
pub const SERVER_METHODS: &str = "server_methods";

/// [`METHODS`] as [`SERVER_METHODS`] answers them.
pub fn declared() -> serde_json::Value {
    serde_json::Value::Array(
        METHODS
            .iter()
            .map(|method| {
                serde_json::json!({
                    "name": method.name,
                    "startsWork": method.starts_work,
                    "legacy": method.legacy.map(|legacy| legacy.name),
                })
            })
            .collect(),
    )
}

/// One method of the harness surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Method {
    pub name: &'static str,
    /// May start or change work on disk: refused while a shutdown is reserved.
    pub starts_work: bool,
    /// The name an older window sends for it.
    pub legacy: Option<Legacy>,
}

/// The name of a command of a window older than the generic one, which named its engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Legacy {
    pub name: &'static str,
    /// The engine that name implied, put in the parameters of the generic call.
    pub engine: &'static str,
}

const fn reads(name: &'static str) -> Method {
    Method {
        name,
        starts_work: false,
        legacy: None,
    }
}

const fn works(name: &'static str) -> Method {
    Method {
        name,
        starts_work: true,
        legacy: None,
    }
}

const fn formerly(method: Method, name: &'static str, engine: &'static str) -> Method {
    Method {
        legacy: Some(Legacy { name, engine }),
        ..method
    }
}

pub const METHODS: &[Method] = &[
    works("harness_factory_reset"),
    works("harness_system_import"),
    reads("harness_systems"),
    reads("harness_system_inspect"),
    works("harness_system_revoke"),
    reads("harness_worker_projects"),
    works("harness_worker_project_allow"),
    works("harness_worker_project_revoke"),
    reads("harness_budget_pool"),
    works("harness_budget_set"),
    works("harness_review_remark"),
    // What a window reads: status, folders, journal, transcript, changes, models.
    reads("harness_status"),
    reads("harness_kernels"),
    reads("harness_activity"),
    // Tokens and cost over time, per provider and model (usage page, 30/11/2026).
    reads("harness_usage_summary"),
    reads("harness_opencode_questions"),
    // An answer resumes OpenCode's turn; a save writes its settings (10/11/2026).
    works("harness_opencode_question_reply"),
    reads("harness_opencode_settings"),
    works("harness_opencode_settings_save"),
    reads("harness_engines"),
    // Switches an API driver (OpenRouter) on or off on the machine (13/11/2026).
    works("harness_driver_enable"),
    reads("harness_provider_instances"),
    // Provider instances: an account, or a home and a key in the vault (`providers`).
    works("harness_provider_instance_add"),
    works("harness_provider_instance_update"),
    works("harness_provider_instance_remove"),
    reads("harness_models"),
    reads("harness_model_catalog"),
    reads("harness_session_folder"),
    reads("harness_browse"),
    reads("harness_folder_kind"),
    // The skills and declared agents a task started in a folder would get (30/11/2026).
    reads("harness_catalog"),
    reads("harness_transcript"),
    reads("harness_changes"),
    reads("harness_read_file"),
    reads("harness_list_dir"),
    reads("harness_journal"),
    // The life of a task.
    works("harness_start"),
    // Sets a new task up before its first message, which `harness_start` then brings
    // (30/11/2026); an older harness lacks it.
    works("harness_prepare"),
    works("harness_resume"),
    works("harness_send"),
    works("harness_wake_set"),
    // The goal loop (`runtime.goal`, 21/11/2026).
    works("harness_goal_set"),
    works("harness_goal_control"),
    reads("harness_goal_get"),
    works("harness_plan_control"),
    reads("harness_plan_state"),
    reads("harness_interrupt"),
    // Stops the running turn and keeps the session (29/11/2026); an older harness lacks it.
    reads("harness_stop"),
    reads("harness_close"),
    works("harness_delete"),
    works("harness_answer"),
    works("harness_apply_changes"),
    works("harness_plan_assembly"),
    // Rewrite the folder of a task, or make a new one from a checkpoint (DEV-ESC-81).
    works("harness_restore_checkpoint"),
    works("harness_fork_task"),
    // Engine accounts, and the pinned Codex a machine may lack.
    reads("harness_account"),
    works("harness_install_codex"),
    reads("harness_install_cancel"),
    works("harness_login"),
    reads("harness_login_url"),
    reads("harness_login_code"),
    reads("harness_login_cancel"),
    works("harness_logout"),
    // The accounts of an engine that has several; an older window named Claude's.
    formerly(
        reads("harness_engine_accounts"),
        "harness_claude_accounts",
        "claude",
    ),
    formerly(
        works("harness_engine_account_add"),
        "harness_claude_account_add",
        "claude",
    ),
    formerly(
        works("harness_engine_account_rename"),
        "harness_claude_account_rename",
        "claude",
    ),
    formerly(
        works("harness_engine_account_remove"),
        "harness_claude_account_remove",
        "claude",
    ),
    // Install an engine; sign an ACP agent's provider in from a terminal, or out.
    works("harness_engine_install"),
    works("harness_engine_login_terminal"),
    works("harness_engine_sign_out"),
    // Reading the program writes nothing; removing termorcharness's copy does (DEV-ESC-82).
    reads("harness_engine_maintenance"),
    works("harness_engine_runtime_remove"),
    // Project trust.
    reads("harness_project_trust"),
    works("harness_trust_project"),
    works("harness_distrust_project"),
    reads("harness_trusted_projects"),
    // Write the user's `mcp.json`, or start a server to list its tools.
    reads("harness_mcp_servers"),
    works("harness_mcp_add"),
    works("harness_mcp_remove"),
    works("harness_mcp_enable"),
    works("harness_mcp_probe"),
    // Updates an engine's program on the machine (DEV-ESC-82).
    works("harness_engine_update"),
    // Places of the engines of the machine; writing a limit frees places (DEV-ESC-45).
    reads("harness_engine_places"),
    works("harness_set_engine_limit"),
    // The experimental modules (phase 2 of the module roadmap, 13/11/2026). A flag is
    // kept in `flags.json` and applied when the harness next opens.
    reads("harness_flags"),
    works("harness_flag_set"),
    // Each module's settings file of the data directory, read and replaced whole.
    reads("harness_quota_fallbacks"),
    works("harness_quota_fallbacks_save"),
    reads("harness_schedules"),
    works("harness_schedules_save"),
    reads("harness_secret_identities"),
    works("harness_secret_identities_save"),
    // A value goes to the machine's vault and is never read back.
    works("harness_secret_value_set"),
    works("harness_secret_value_remove"),
    // An instance of the OpenAI-compatible driver (`providers.declarative`).
    works("harness_provider_endpoint_add"),
    // A task's change pushed as one commit on a new branch, or replayed on the project's
    // current commit: human-initiated, never during a turn.
    works("harness_publish_changes"),
    works("harness_rebase_task"),
];

/// The method an older window names by `name`, and that former name.
pub fn by_legacy_name(name: &str) -> Option<(&'static Method, &'static Legacy)> {
    METHODS.iter().find_map(|method| match &method.legacy {
        Some(legacy) if legacy.name == name => Some((method, legacy)),
        _ => None,
    })
}

/// A method by its current name.
pub fn find(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|method| method.name == name)
}

const fn starts_work_len(methods: &[Method]) -> usize {
    let (mut count, mut at) = (0, 0);
    while at < methods.len() {
        if methods[at].starts_work {
            count += if methods[at].legacy.is_some() { 2 } else { 1 };
        }
        at += 1;
    }
    count
}

const fn starts_work_names<const N: usize>(methods: &[Method]) -> [&'static str; N] {
    let mut names = [""; N];
    let (mut at, mut next) = (0, 0);
    while at < methods.len() {
        let method = &methods[at];
        if method.starts_work {
            names[next] = method.name;
            next += 1;
            if let Some(legacy) = &method.legacy {
                names[next] = legacy.name;
                next += 1;
            }
        }
        at += 1;
    }
    names
}

const STARTS_WORK_LEN: usize = starts_work_len(METHODS);

/// Calls that may start or change work on disk, under their current and former names:
/// none passes a reserved shutdown.
pub const STARTS_WORK: &[&str] = &starts_work_names::<STARTS_WORK_LEN>(METHODS);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// What `server_methods` answers is the table itself, with the same work flags.
    #[test]
    fn the_declared_table_is_the_table() {
        let declared = declared();
        let declared = declared.as_array().unwrap();
        assert_eq!(declared.len(), METHODS.len());
        for (entry, method) in declared.iter().zip(METHODS) {
            assert_eq!(entry["name"], method.name);
            assert_eq!(entry["startsWork"], method.starts_work);
            assert_eq!(
                entry["legacy"],
                serde_json::json!(method.legacy.map(|l| l.name))
            );
        }
    }

    #[test]
    fn every_name_is_unique_and_a_harness_command() {
        let mut names = BTreeSet::new();
        for method in METHODS {
            let legacy = method.legacy.map(|legacy| legacy.name);
            for name in std::iter::once(method.name).chain(legacy) {
                assert!(name.starts_with("harness_"), "{name}");
                assert!(names.insert(name), "{name} deux fois");
            }
            assert!(![
                SUBSCRIBE,
                SERVER_VERSION,
                SERVER_SHUTDOWN,
                SERVER_SHUTDOWN_FOR_UPDATE,
                SERVER_METHODS
            ]
            .contains(&method.name));
        }
    }

    /// The list `termorcharness-host` kept by hand before the table, name for name, and OpenCode's
    /// two methods the window alone served until 10/11/2026.
    #[test]
    fn starts_work_is_the_list_the_daemon_kept() {
        let former: BTreeSet<&str> = [
            "harness_factory_reset",
            "harness_system_import",
            "harness_system_revoke",
            "harness_worker_project_allow",
            "harness_worker_project_revoke",
            "harness_budget_set",
            "harness_review_remark",
            "harness_opencode_question_reply",
            "harness_opencode_settings_save",
            "harness_start",
            // Since 30/11/2026: it creates a worktree and starts an engine's process.
            "harness_prepare",
            "harness_resume",
            "harness_send",
            "harness_wake_set",
            "harness_goal_set",
            "harness_goal_control",
            "harness_plan_control",
            "harness_answer",
            "harness_delete",
            "harness_apply_changes",
            "harness_plan_assembly",
            "harness_restore_checkpoint",
            "harness_fork_task",
            "harness_install_codex",
            "harness_engine_install",
            "harness_engine_login_terminal",
            "harness_engine_sign_out",
            "harness_engine_runtime_remove",
            "harness_engine_update",
            "harness_login",
            "harness_logout",
            "harness_engine_account_add",
            "harness_engine_account_rename",
            "harness_engine_account_remove",
            "harness_driver_enable",
            "harness_provider_instance_add",
            "harness_provider_instance_update",
            "harness_provider_instance_remove",
            "harness_claude_account_add",
            "harness_claude_account_rename",
            "harness_claude_account_remove",
            "harness_trust_project",
            "harness_distrust_project",
            "harness_mcp_add",
            "harness_mcp_remove",
            "harness_mcp_enable",
            "harness_mcp_probe",
            "harness_set_engine_limit",
            // The modules (13/11/2026): everything of them that writes.
            "harness_flag_set",
            "harness_quota_fallbacks_save",
            "harness_schedules_save",
            "harness_secret_identities_save",
            "harness_secret_value_set",
            "harness_secret_value_remove",
            "harness_provider_endpoint_add",
            "harness_publish_changes",
            "harness_rebase_task",
        ]
        .into();
        let derived: BTreeSet<&str> = STARTS_WORK.iter().copied().collect();
        assert_eq!(derived, former);
        assert_eq!(STARTS_WORK.len(), former.len());
    }

    #[test]
    fn a_former_name_leads_to_its_generic_method_and_engine() {
        let (method, legacy) = by_legacy_name("harness_claude_account_remove").unwrap();
        assert_eq!(
            (method.name, legacy.engine),
            ("harness_engine_account_remove", "claude")
        );
        assert!(by_legacy_name("harness_engine_accounts").is_none());
        assert!(by_legacy_name("harness_codex_accounts").is_none());
        assert_eq!(
            find("harness_engine_accounts").map(|m| m.starts_work),
            Some(false)
        );
        assert!(find("harness_claude_accounts").is_none());
    }
}
