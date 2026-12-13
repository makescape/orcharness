//! Project trust as the window reads and changes it (DEV-ESC-62): one decision per
//! project, kept by `orcharness-kernel-core`. The question itself comes as a card while a
//! session starts ([`crate::session`]).
use crate::HarnessHost;
use orcharness_kernel_core::harness::ProjectTrust;
use std::path::Path;

impl HarnessHost {
    /// What the project of a session on `folder` declares, and the user's decision.
    pub fn project_trust(&self, folder: &Path) -> Result<ProjectTrust, String> {
        let harness = &self.ready_ref()?.harness;
        harness.project_trust(folder).map_err(|e| e.to_string())
    }

    /// Trusts the declarations the user read, `digests`: changed since, refused.
    pub fn trust_project(&self, folder: &Path, digests: &[String]) -> Result<ProjectTrust, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .trust_project(folder, digests)
            .map_err(|e| e.to_string())
    }

    /// Forget the decision and stop sessions that were using the project's authority.
    pub fn distrust_project(&self, project: &Path) -> Result<bool, String> {
        if !project.is_absolute() {
            return Err("relative project path".into());
        }
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let sessions = self.sessions()?;
        let removed = ready.harness.distrust_project(project);
        // The trust file may already be gone if journaling failed. Stop in that
        // case too: an error must not leave work running with uncertain authority.
        if !matches!(removed, Ok(false)) {
            let reason = "The project's trust was revoked.";
            let mut linked: std::collections::HashSet<_> = sessions
                .iter()
                .filter(|(_, session)| {
                    Path::new(&session.view().repo).starts_with(project)
                        || session
                            .coordinator_repo
                            .as_deref()
                            .is_some_and(|repo| repo.starts_with(project))
                })
                .map(|(id, _)| id.clone())
                .collect();
            // Include workers on another project even if only the coordinator's
            // session provides the project identity.
            loop {
                let previous = linked.len();
                for (id, session) in sessions.iter() {
                    if session
                        .coordinator_id
                        .as_ref()
                        .is_some_and(|parent| linked.contains(parent))
                    {
                        linked.insert(id.clone());
                    }
                }
                if linked.len() == previous {
                    break;
                }
            }
            for (id, session) in sessions.iter() {
                if linked.contains(id) {
                    session.stop_turn(reason);
                    session.interrupt();
                    ready.approver.deny_task(id, reason);
                    session.close();
                }
            }
        }
        removed.map_err(|e| e.to_string())
    }

    /// Lists project trust decisions recorded by the host.
    pub fn trusted_projects(&self) -> Result<Vec<ProjectTrust>, String> {
        let harness = &self.ready_ref()?.harness;
        harness.trusted_projects().map_err(|e| e.to_string())
    }
}

#[cfg(all(test, not(windows), not(feature = "server")))]
mod tests {
    use super::*;
    use crate::{hub::TaskState, session::Session};
    use std::time::{Duration, Instant};

    #[test]
    fn revocation_stops_linked_sessions_even_if_its_journal_write_fails() {
        for fail_journal in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
            let project = root.join("project");
            let other = root.join("other");
            std::fs::create_dir_all(&project).unwrap();
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(
                project.join(".mcp.json"),
                r#"{"mcpServers":{"a":{"command":"a"}}}"#,
            )
            .unwrap();
            let host = HarnessHost::open(root.join("data"));
            let view = host.project_trust(&project).unwrap();
            let digests: Vec<_> = view.declarations.iter().map(|d| d.sha256.clone()).collect();
            host.trust_project(&project, &digests).unwrap();
            {
                let mut sessions = host.sessions().unwrap();
                sessions.insert(
                    "coordinator".into(),
                    Session::reset_fixture(project.clone(), "coordinator", None),
                );
                sessions.insert(
                    "worker".into(),
                    Session::reset_fixture(project.clone(), "worker", None),
                );
                let mut cross = Session::reset_fixture(other.clone(), "cross", None);
                cross.coordinator_id = Some("coordinator".into());
                sessions.insert("cross".into(), cross);
                let mut orphan = Session::reset_fixture(other.clone(), "orphan", None);
                orphan.coordinator_id = Some("closed-coordinator".into());
                orphan.coordinator_repo = Some(project.clone());
                sessions.insert("orphan".into(), orphan);
                sessions.insert("other".into(), Session::reset_fixture(other, "other", None));
            }
            if fail_journal {
                host.ready_ref().unwrap().harness.journal().close().unwrap();
            }
            let result = host.distrust_project(&project);
            assert_eq!(result.is_err(), fail_journal);
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut sessions = host.sessions().unwrap();
            for id in ["coordinator", "worker", "cross", "orphan"] {
                let session = sessions.get_mut(id).unwrap();
                while !session.join_if_finished().unwrap() {
                    assert!(Instant::now() < deadline, "{id} was not stopped");
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(session.view().state, TaskState::Closed);
            }
            assert_eq!(sessions["other"].view().state, TaskState::Running);
            let other = sessions.get_mut("other").unwrap();
            other.close();
            while !other.join_if_finished().unwrap() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
