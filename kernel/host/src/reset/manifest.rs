//! The manifest of a factory reset, written before it starts: what it will remove and the
//! phases done, so an interrupted reset resumes where it stopped.
use super::fs;
use orcharness_rpc::reset::ResetReport;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) const PHASES: [&str; 7] = [
    "gate",
    "sessions",
    "claude_logout",
    "keychain",
    "git",
    "quarantine",
    "purge",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    pub version: u32,
    pub original: PathBuf,
    pub quarantine: PathBuf,
    pub keychain_references: Vec<String>,
    pub keychain_accounts: std::collections::BTreeMap<String, String>,
    pub claude_accounts: Vec<String>,
    pub claude_homes: std::collections::BTreeMap<String, PathBuf>,
    /// Canonical common Git directories from task.created, never task worktrees.
    pub repositories: Vec<PathBuf>,
    #[serde(default)]
    pub repository_tasks: std::collections::BTreeMap<PathBuf, std::collections::BTreeSet<String>>,
    pub phases_done: Vec<String>,
    pub leftovers: Vec<String>,
}

impl Manifest {
    pub fn report(&self) -> ResetReport {
        ResetReport {
            data_dir: self.original.display().to_string(),
            quarantine: self.quarantine.display().to_string(),
            phases_done: self.phases_done.clone(),
            leftovers: self.leftovers.clone(),
        }
    }

    pub fn done(&self, phase: &str) -> bool {
        self.phases_done.iter().any(|p| p == phase)
    }

    pub fn mark(&mut self, phase: &str) -> Result<(), String> {
        self.phases_done.push(phase.into());
        self.write()
    }

    pub fn validate(&self, data: &Path) -> Result<(), String> {
        fs::protect(data)?;
        let prefix = fs::sibling(data, ".reset-");
        let suffix = self
            .quarantine
            .as_os_str()
            .to_str()
            .and_then(|p| p.strip_prefix(prefix.to_str()?));
        if self.version != 1
            || self.original != data
            || self.quarantine.parent() != data.parent()
            || !suffix.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            || self.phases_done.len() > PHASES.len()
            || !self
                .phases_done
                .iter()
                .zip(PHASES)
                .all(|(done, expected)| done == expected)
        {
            return Err("invalid reset manifest: no folder deleted".into());
        }
        for (repository, tasks) in &self.repository_tasks {
            if !repository.is_absolute()
                || repository.starts_with(data)
                || !self.repositories.contains(repository)
            {
                return Err("invalid Git repository in the manifest".into());
            }
            for task in tasks {
                orcharness_kernel_git::validate_task_id(task).map_err(|e| e.to_string())?;
            }
        }
        for reference in &self.keychain_references {
            crate::providers::vault::check_reference(reference)?;
            if self.keychain_accounts.get(reference)
                != Some(&crate::providers::vault::reset_account(data, reference))
            {
                return Err("invalid keychain scope in the manifest".into());
            }
        }
        if self.keychain_accounts.len() != self.keychain_references.len() {
            return Err("invalid keychain inventory".into());
        }
        for account in &self.claude_accounts {
            let id = orcharness_kernel_engine_claude::accounts::AccountId::parse(account)
                .map_err(|e| e.to_string())?;
            if id.is_cli() || account == "codex-cli" {
                return Err("borrowed account in the manifest: refused".into());
            }
            if self.claude_homes.get(account)
                != Some(&orcharness_kernel_engine_claude::accounts::account_dir(
                    data, &id,
                ))
            {
                return Err("invalid Claude folder in the manifest".into());
            }
        }
        if self.claude_homes.len() != self.claude_accounts.len() {
            return Err("invalid Claude inventory".into());
        }
        Ok(())
    }

    /// Private, synced temporary file and atomic replacement beside the data directory.
    pub fn write(&self) -> Result<(), String> {
        let path = fs::sibling(&self.original, ".reset.json");
        let parent = path.parent().ok_or("manifest without a parent")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        temp.write_all(&bytes)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        temp.persist(&path)
            .map_err(|e| format!("manifest not saved: {e}"))?;
        fs::sync_parent(&path)
    }
}

pub(super) fn read(data: &Path) -> Result<Option<Manifest>, String> {
    let path = fs::sibling(data, ".reset.json");
    if !fs::exists(&path)? {
        return Ok(None);
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 16 * 1024 * 1024 {
        return Err("reset manifest refused (type or size)".into());
    }
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("manifest unreadable: {e}"))?;
    manifest.validate(data)?;
    Ok(Some(manifest))
}
