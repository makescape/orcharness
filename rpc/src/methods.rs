//! The methods of the harness surface, the one list of them: their names and whether one
//! starts work. `orcharness-kernel-host` serves exactly these in `rpc::dispatch`, which a test
//! there checks both ways; [`STARTS_WORK`] is read from this table.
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
/// [`METHODS`] as this daemon serves them (`[{name, startsWork}]`), so that a
/// window that does not compile this table knows which calls start work.
pub const SERVER_METHODS: &str = "server_methods";
/// This connection holds MCP servers itself (`{servers: [name…]}`, none when empty): each
/// request for one comes as an `mcpRequest` event. Served by the daemon, for a connection.
pub const MCP_SERVE: &str = "harness_mcp_serve";
/// The answer to an `mcpRequest` (`{id, result}` or `{id, error}`).
pub const MCP_REPLY: &str = "harness_mcp_reply";
/// Start a new provider conversation on the same thread. An older host must refuse this call.
pub const SEND_FRESH: &str = "harness_send_fresh";
/// Stop only the observed running turn. An older host must refuse the method.
pub const STOP_TURN: &str = "harness_stop_turn";
/// Reopen a closed in-place task only after the observed last turn.
pub const RESUME_AFTER_TURN: &str = "harness_resume_after_turn";
/// The worktrees that deleted sessions left ([`crate::kept_copies`]). Orcharness Bash alone serves
/// it, under `keptCopiesProtocol`: [`METHODS`] holds what the Kernel serves, no more.
pub const KEPT_COPIES: &str = "harness_kept_copies";
/// Bash alone: open a new managed checkout with an explicit project proof.
pub const START_MANAGED_WORKTREE: &str = "harness_start_managed_worktree";
/// Bash alone: explicitly resume a released checkout under its release receipt.
pub const RESUME_MANAGED_WORKTREE: &str = "harness_resume_managed_worktree";
/// Bash alone: inspect this checkout without releasing or changing it.
pub const MANAGED_WORKTREE_CHECK: &str = "harness_managed_worktree_check";
/// Bash alone: read a measured turn, without asserting a Git checkpoint.
pub const TURN_CHANGES: &str = "harness_turn_changes";
/// Bash alone: explicitly retain or forget one measured turn on the local host.
pub const SET_TURN_RETENTION: &str = "harness_set_turn_retention";
/// Bash alone: read the visible turns and an edit receipt under `conversationHistoryProtocol`.
pub const CONVERSATION_HISTORY: &str = "harness_conversation_history";
/// Bash alone: remove one named turn, keeping all project files.
pub const UNDO_CONVERSATION_TURN: &str = "harness_undo_conversation_turn";
/// Bash alone: put one removed turn back, keeping all project files.
pub const REDO_CONVERSATION_TURN: &str = "harness_redo_conversation_turn";
/// Bash alone: continue after a reply in a new conversation sharing the project.
pub const FORK_CONVERSATION: &str = "harness_fork_conversation";
/// Bash alone: check the reservation of a new conversation by its original key.
pub const CONVERSATION_FORK_RECEIPT: &str = "harness_conversation_fork_receipt";

/// [`METHODS`] as [`SERVER_METHODS`] answers them.
pub fn declared() -> serde_json::Value {
    serde_json::Value::Array(
        METHODS
            .iter()
            .map(|method| {
                serde_json::json!({
                    "name": method.name,
                    "startsWork": method.starts_work,
                })
            })
            .collect(),
    )
}

/// One method of the harness surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Method {
    /// The name a request gives in `method`.
    pub name: &'static str,
    /// May start or change work on disk: refused while a shutdown is reserved.
    pub starts_work: bool,
}

const fn reads(name: &'static str) -> Method {
    Method {
        name,
        starts_work: false,
    }
}

const fn works(name: &'static str) -> Method {
    Method {
        name,
        starts_work: true,
    }
}

/// Every method of the surface, in the order `server_methods` lists them.
pub const METHODS: &[Method] = &[
    works("harness_factory_reset"),
    works("harness_system_import"),
    reads("harness_systems"),
    reads("harness_system_inspect"),
    works("harness_system_revoke"),
    // What a window reads: status, folders, journal, transcript, changes, models.
    reads("harness_status"),
    reads("harness_kernels"),
    reads("harness_activity"),
    // Tokens and cost over time, per provider and model (usage page, 30/11/2026).
    reads("harness_usage_summary"),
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
    reads("harness_sessions"),
    reads("harness_changes"),
    // The folders of a session with rights by folder, and what the task did in one of them
    // taken back ([`crate::roots`]).
    reads("harness_session_roots"),
    works("harness_root_restore"),
    reads("harness_worktree_proof"),
    reads("harness_read_file"),
    reads("harness_list_dir"),
    reads("harness_journal"),
    reads("harness_card_payload"),
    reads("harness_project_rules"),
    works("harness_project_rule_revoke"),
    // The life of a task.
    works("harness_start"),
    // What became of a key given to `harness_start`: admitted or not, and by which task.
    reads("harness_start_admission"),
    // Whether `nativeImport` of `harness_start` would go on in a conversation of the CLI.
    reads("harness_native_import_check"),
    // Sets a new task up before its first message, which `harness_start` then brings
    // (30/11/2026); an older harness lacks it.
    works("harness_prepare"),
    works("harness_resume"),
    works("harness_resume_after_turn"),
    works("harness_send"),
    // What became of a key given to `harness_send` or `harness_resume`: taken or not.
    reads("harness_send_admission"),
    works("harness_send_fresh"),
    works("harness_steer"),
    works("harness_side_question"),
    // One short text, away from any session (dictation cleaned up before it is sent).
    works("harness_rewrite_text"),
    works("harness_plan_decide"),
    works("harness_user_shell"),
    works("harness_wake_set"),
    // The goal loop (`runtime.goal`, 21/11/2026).
    works("harness_goal_set"),
    works("harness_goal_control"),
    reads("harness_goal_get"),
    works("harness_plan_control"),
    reads("harness_plan_state"),
    reads("harness_mission_state"),
    works("harness_mission_decide"),
    reads("harness_workers"),
    reads("harness_interrupt"),
    works("harness_interrupt_agent"),
    // Stops the running turn and keeps the session (29/11/2026); an older harness lacks it.
    reads("harness_stop"),
    reads("harness_stop_turn"),
    reads("harness_close"),
    works("harness_delete"),
    works("harness_answer"),
    works("harness_answer_question"),
    // The question a closed session is still waiting on (25/12/2026).
    reads("harness_question_left"),
    works("harness_apply_changes"),
    reads("harness_worktree_release_preview"),
    works("harness_worktree_release"),
    // Rewrite the folder of a task, or make a new one from a checkpoint (DEV-ESC-81).
    works("harness_restore_checkpoint"),
    works("harness_undo_turn"),
    works("harness_redo_turn"),
    // Where the undo and redo of a task stand, and the receipt of one whose answer was lost.
    reads("harness_turn_history"),
    reads("harness_turn_attachments"),
    works("harness_compact"),
    works("harness_session_title_set"),
    works("harness_session_archive_set"),
    works("harness_fork_task"),
    // What became of a variant (`variantId` of `harness_fork_task`) whose answer was lost.
    reads("harness_fork_receipt"),
    // Engine accounts, and the pinned Codex a machine may lack.
    reads("harness_account"),
    works("harness_install_codex"),
    reads("harness_install_cancel"),
    works("harness_login"),
    reads("harness_login_url"),
    // The URL and code of a ChatGPT sign-in by device code (Linux); an older harness lacks it.
    reads("harness_login_device_code"),
    reads("harness_login_cancel"),
    works("harness_logout"),
    // The accounts of an engine that has several.
    reads("harness_engine_accounts"),
    // The folder of one of them, for the harness beside this one (`accountHome` of Bash).
    reads("harness_engine_account_home"),
    works("harness_engine_account_add"),
    works("harness_engine_account_rename"),
    works("harness_engine_account_remove"),
    // Install an engine; sign an ACP agent's provider in from a terminal, or out.
    works("harness_engine_install"),
    works("harness_engine_login_terminal"),
    works("harness_engine_sign_out"),
    // Reading the program writes nothing; removing orcharness's copy does (DEV-ESC-82).
    reads("harness_engine_maintenance"),
    works("harness_engine_runtime_remove"),
    // Project trust.
    reads("harness_project_trust"),
    works("harness_trust_project"),
    works("harness_distrust_project"),
    reads("harness_trusted_projects"),
    // The notes kept between sessions ([`crate::memory`]).
    reads("harness_memory"),
    works("harness_memory_add"),
    works("harness_memory_decide"),
    works("harness_memory_forget"),
    works("harness_memory_resume"),
    // The extensions the user installs ([`crate::extensions`]). A review writes what it reads,
    // and may go to the network.
    reads("harness_extensions"),
    works("harness_extension_review"),
    works("harness_extension_install"),
    works("harness_extension_set"),
    works("harness_extension_hook"),
    works("harness_extension_remove"),
    // The rules of an organization, and the audit log ([`crate::policy`]).
    reads("harness_policy"),
    reads("harness_audit"),
    // An action of the client itself, in that log before it happens.
    works("harness_audit_note"),
    // Write the user's `mcp.json`, or start a server to list its tools.
    reads("harness_mcp_servers"),
    works("harness_mcp_add"),
    works("harness_mcp_remove"),
    works("harness_mcp_enable"),
    works("harness_mcp_probe"),
    // A task's servers (issue #136): their statuses; connecting one, or turning it off
    // as a stop does; an OAuth login started, followed, pasted or cancelled; a logout.
    // A login and a logout write the vault, a connection starts a server.
    reads("harness_mcp_statuses"),
    works("harness_mcp_connect"),
    reads("harness_mcp_disconnect"),
    works("harness_mcp_login"),
    reads("harness_mcp_login_status"),
    works("harness_mcp_login_paste"),
    reads("harness_mcp_login_cancel"),
    works("harness_mcp_logout"),
    // A task's prompts (issue #146), listed or one fetched: either may start a server.
    works("harness_mcp_prompts"),
    works("harness_mcp_prompt"),
    // The servers of a session another harness runs here (orcharness-bash).
    works("harness_mcp_gateway"),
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

/// A method by its current name.
pub fn find(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|method| method.name == name)
}

const fn starts_work_len(methods: &[Method]) -> usize {
    let (mut count, mut at) = (0, 0);
    while at < methods.len() {
        if methods[at].starts_work {
            count += 1;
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
        }
        at += 1;
    }
    names
}

const STARTS_WORK_LEN: usize = starts_work_len(METHODS);

/// Calls that may start or change work on disk: none passes a reserved shutdown.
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
            assert!(entry.get("legacy").is_none());
        }
    }

    #[test]
    fn every_name_is_unique_and_a_harness_command() {
        let mut names = BTreeSet::new();
        for method in METHODS {
            let name = method.name;
            assert!(name.starts_with("harness_"), "{name}");
            assert!(names.insert(name), "{name} twice");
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

    /// The list `orcharness-kernel-host` kept by hand before the table, name for name.
    #[test]
    fn starts_work_is_the_list_the_daemon_kept() {
        let former: BTreeSet<&str> = [
            "harness_factory_reset",
            "harness_system_import",
            "harness_system_revoke",
            "harness_start",
            // Since 30/11/2026: it creates a worktree and starts an engine's process.
            "harness_prepare",
            "harness_resume",
            RESUME_AFTER_TURN,
            "harness_send",
            SEND_FRESH,
            "harness_steer",
            "harness_side_question",
            "harness_rewrite_text",
            "harness_plan_decide",
            "harness_interrupt_agent",
            "harness_user_shell",
            "harness_wake_set",
            "harness_goal_set",
            "harness_goal_control",
            "harness_plan_control",
            "harness_mission_decide",
            "harness_answer",
            "harness_project_rule_revoke",
            "harness_answer_question",
            "harness_delete",
            "harness_apply_changes",
            "harness_worktree_release",
            "harness_restore_checkpoint",
            "harness_undo_turn",
            "harness_redo_turn",
            "harness_root_restore",
            "harness_compact",
            "harness_session_title_set",
            "harness_session_archive_set",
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
            "harness_trust_project",
            "harness_distrust_project",
            "harness_audit_note",
            "harness_memory_add",
            "harness_memory_decide",
            "harness_memory_forget",
            "harness_memory_resume",
            "harness_extension_review",
            "harness_extension_install",
            "harness_extension_set",
            "harness_extension_hook",
            "harness_extension_remove",
            "harness_mcp_add",
            "harness_mcp_remove",
            "harness_mcp_enable",
            "harness_mcp_probe",
            "harness_mcp_connect",
            "harness_mcp_login",
            "harness_mcp_login_paste",
            "harness_mcp_logout",
            "harness_mcp_prompts",
            "harness_mcp_prompt",
            "harness_mcp_gateway",
            "harness_set_engine_limit",
            // The modules (13/11/2026): everything of them that writes.
            "harness_flag_set",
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
    fn the_former_engine_named_and_removed_methods_are_gone() {
        assert_eq!(
            find("harness_engine_accounts").map(|m| m.starts_work),
            Some(false)
        );
        for removed in [
            "harness_claude_accounts",
            "harness_claude_account_remove",
            "harness_review_remark",
            "harness_budget_pool",
            "harness_budget_set",
            "harness_worker_projects",
            "harness_plan_assembly",
            "harness_schedules",
            "harness_quota_fallbacks",
        ] {
            assert!(find(removed).is_none(), "{removed}");
        }
    }
}
