//! Project trust as the window reads and changes it (DEV-ESC-62): one decision per
//! project, kept by `escape-core`. The question itself comes as a card while a
//! session starts ([`crate::session`]).
use crate::HarnessHost;
use escape_core::harness::ProjectTrust;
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

    /// Forgets the decision: the project's sessions are asked again at their next message.
    pub fn distrust_project(&self, project: &Path) -> Result<bool, String> {
        let harness = &self.ready_ref()?.harness;
        harness.distrust_project(project).map_err(|e| e.to_string())
    }

    pub fn trusted_projects(&self) -> Result<Vec<ProjectTrust>, String> {
        let harness = &self.ready_ref()?.harness;
        harness.trusted_projects().map_err(|e| e.to_string())
    }
}
