//! The RPC methods of the orchestration package catalog: import, list and revoke.
use crate::HarnessHost;
use orcharness_kernel_core::harness::systems::CatalogEntry;
use orcharness_rpc::systems::SystemView;
use std::path::Path;

impl HarnessHost {
    /// Verifies and imports an orchestration system package from this directory.
    pub fn import_system(&self, path: &Path) -> Result<SystemView, String> {
        self.ready_ref()?
            .harness
            .import_system(path)
            .map(view)
            .map_err(|error| error.to_string())
    }

    /// Lists installed orchestration systems.
    pub fn systems(&self) -> Result<Vec<SystemView>, String> {
        self.ready_ref()?
            .harness
            .systems()
            .map(|entries| entries.into_iter().map(view).collect())
            .map_err(|error| error.to_string())
    }

    /// Reads the installed catalog entry for the given system ID.
    pub fn inspect_system(&self, id: &str) -> Result<SystemView, String> {
        self.ready_ref()?
            .harness
            .inspect_system(id)
            .map(view)
            .map_err(|error| error.to_string())
    }

    /// Revokes a system and stops its use by this host's sessions.
    pub fn revoke_system(&self, id: &str) -> Result<SystemView, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        // Serialize against host admission. A task being created by a running
        // coordinator also rechecks the catalog before its engine can start.
        let sessions = self.sessions()?;
        let entry = ready
            .harness
            .revoke_system(id)
            .map_err(|error| error.to_string())?;
        let reason = "The orchestration system was revoked by the user.";
        for (task, session) in sessions.iter() {
            if session.system_id.as_deref() == Some(id) {
                session.stop_turn(reason);
                session.interrupt();
                ready.approver.deny_task(task, reason);
                session.close();
            }
        }
        drop(sessions);
        ready
            .harness
            .mark_revoked_system_tasks(id)
            .map_err(|error| {
                format!("System revoked and sessions asked to stop. Journal incomplete: {error}")
            })?;
        Ok(view(entry))
    }
}

fn view(entry: CatalogEntry) -> SystemView {
    SystemView {
        id: entry.binding.id,
        version: entry.binding.version,
        digest: entry.binding.digest,
        name: entry.name,
        imported_at_ms: entry.imported_at_ms,
        revoked: entry.revoked,
    }
}

#[cfg(all(test, feature = "orchestration", not(windows), not(feature = "server")))]
mod tests {
    use super::*;
    use crate::{hub::TaskState, session::Session};
    use std::time::{Duration, Instant};

    #[test]
    fn revocation_closes_only_bound_sessions_when_the_journal_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let data = root.join("data");
        let package = root.join("package");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&package).unwrap();
        std::fs::write(data.join("flags.json"), r#"{"orchestration.systems":true}"#).unwrap();
        std::fs::write(package.join("system.json"), r#"{"schemaVersion":1,"id":"mission","version":"1.0.0","name":"Mission","orchestrator":"orchestrator.md"}"#).unwrap();
        std::fs::write(package.join("orchestrator.md"), "Plan the mission.").unwrap();
        let host = HarnessHost::open(data.clone());
        host.import_system(&package).unwrap();
        let ready = host.ready_ref().unwrap();
        {
            let mut sessions = host.sessions().unwrap();
            for (task, system) in [
                ("coordinator", "mission"),
                ("worker", "mission"),
                ("unrelated", "other"),
            ] {
                let mut session = Session::reset_fixture(data.clone(), task, None);
                session.system_id = Some(system.to_owned());
                sessions.insert(task.to_owned(), session);
            }
        }
        ready.harness.journal().close().unwrap();
        let error = host.revoke_system("mission").unwrap_err();
        assert!(error.contains("Journal incomplete"), "{error}");
        assert!(host.inspect_system("mission").unwrap().revoked);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut sessions = host.sessions().unwrap();
        for task in ["coordinator", "worker"] {
            let session = sessions.get_mut(task).unwrap();
            while !session.join_if_finished().unwrap() {
                assert!(Instant::now() < deadline, "{task} was not closed");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(session.view().state, TaskState::Closed);
        }
        assert_eq!(sessions["unrelated"].view().state, TaskState::Running);
        let unrelated = sessions.get_mut("unrelated").unwrap();
        unrelated.close();
        while !unrelated.join_if_finished().unwrap() {
            assert!(
                Instant::now() < deadline,
                "unrelated session was not closed"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
