//! Additional working folders selected by the operator at session creation.
//! They never change the primary checkout, history or rules of the task.
use super::{
    app_data_dirs, folder_history, kernel_confined, legacy_data_dirs, mark_worked, narrow_trust,
    worked_mark, Harness, HarnessError, Held, Identity, Start, Task, FOLDER_HISTORY,
};
use crate::harness::placement::Placement;
use crate::permissions::PermissionMode;
use orcharness_kernel_python::{DirectoryGrant, KernelError};
use orcharness_kernel_sandbox as sandbox;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn refused(reason: &str) -> HarnessError {
    KernelError::Sandbox(sandbox::SandboxError::InvalidPath(format!(
        "Additional directories: {reason}"
    )))
    .into()
}

fn overlaps(path: &Path, other: &Path) -> bool {
    path.starts_with(other) || other.starts_with(path)
}

impl Harness {
    /// Validate a request before admission. Only the daemon captures directory identities.
    pub fn extra_directories(
        &self,
        project: &Path,
        mode: PermissionMode,
        paths: &[PathBuf],
    ) -> Result<Vec<DirectoryGrant>, HarnessError> {
        if paths.len() > 16 {
            return Err(refused("at most 16 directories per session"));
        }
        let mut granted = Vec::new();
        for path in paths {
            let grant = DirectoryGrant::capture(path)?;
            if !granted.contains(&grant) {
                granted.push(grant);
            }
        }
        self.check_extra_directories(project, mode, &granted)?;
        Ok(granted)
    }

    pub(in crate::harness) fn check_extra_directories(
        &self,
        project: &Path,
        mode: PermissionMode,
        grants: &[DirectoryGrant],
    ) -> Result<(), HarnessError> {
        if grants.is_empty() {
            return Ok(());
        }
        if !cfg!(unix) || !kernel_confined(mode) || sandbox::backend().is_none() {
            return Err(refused("a confined Auto or Plan session is required"));
        }
        let resolve = |path: &Path| sandbox::resolve_existing(path).map_err(KernelError::Sandbox);
        let project = resolve(project)?;
        let home = orcharness_kernel_platform::home_dir();
        let mut protected =
            legacy_data_dirs(home.as_deref(), |k| std::env::var_os(k), cfg!(windows));
        protected.extend(app_data_dirs(home.as_deref(), |k| std::env::var_os(k)));
        protected.push(self.config.data_dir.clone());
        protected.extend(self.config.user_hooks.iter().cloned());
        if let Some(home) = home {
            protected.extend(
                crate::taint::SECRET_STORES
                    .iter()
                    .map(|name| home.join(name)),
            );
            // Host configuration and programs are not project workspaces.
            protected.extend(
                [".config", ".local/bin", ".codex", ".claude", ".grok"].map(|p| home.join(p)),
            );
        }
        protected.extend(
            [
                "/dev", "/etc", "/proc", "/sys", "/usr", "/bin", "/sbin", "/lib", "/lib64",
            ]
            .map(PathBuf::from),
        );
        let denied = sandbox::default_denied_roots();
        for (index, grant) in grants.iter().enumerate() {
            // Gone, a folder written on approval alone holds nothing back: no process and no
            // host write reaches it ([`crate::harness::roots`]).
            match grant.verify() {
                Err(_) if grant.is_asked() => continue,
                verified => verified?,
            }
            let path = grant.path();
            if path
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
                || overlaps(path, &project)
                || grants[..index]
                    .iter()
                    .any(|earlier| overlaps(path, earlier.path()))
            {
                return Err(refused(
                    "select separate working directories outside Git metadata",
                ));
            }
            sandbox::refuse_around(path, &denied).map_err(KernelError::Sandbox)?;
            for root in &protected {
                if overlaps(path, root) || overlaps(path, &resolve(root)?) {
                    return Err(refused(
                        "a directory overlaps protected data or configuration",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Create an ordinary session with previously validated additional working folders.
    /// A fork, a worker or an orchestration system cannot inherit a grant.
    pub fn create_task_with_directories(
        &self,
        project: &Path,
        task_id: &str,
        placement: Placement,
        mode: PermissionMode,
        identity: Identity,
        directories: Vec<DirectoryGrant>,
    ) -> Result<Task, HarnessError> {
        self.check_extra_directories(project, mode, &directories)?;
        let mut start = Start::new(mode, identity);
        start.held.extra = directories;
        match placement {
            Placement::Worktree => self.create_in_worktree(project, task_id, ("HEAD", None), start),
            Placement::Folder => self.create_folder_start(project, task_id, start),
        }
    }

    /// Validate every grant again under PLACEMENT. All existing Git state beneath an
    /// additional root stays read-only. Track it as an in-place write for future sessions.
    pub(in crate::harness) fn hold_extra_directories(
        &self,
        project: &Path,
        mode: PermissionMode,
        held: &mut Held,
        history_locked: bool,
    ) -> Result<(), HarnessError> {
        if held.extra.is_empty() {
            return Ok(());
        }
        self.check_extra_directories(project, mode, &held.extra)?;
        let _history =
            (!history_locked).then(|| FOLDER_HISTORY.lock().unwrap_or_else(|p| p.into_inner()));
        for grant in &held.extra {
            if grant.is_asked() && grant.verify().is_err() {
                continue;
            }
            let path = grant.path();
            let mut guards = self.held_git_dirs(path)?;
            guards.refuse(true)?;
            let git = path.join(sandbox::GIT_ENTRY);
            if !guards.paths.contains(&git) {
                guards.paths.push(git);
            }
            let history = folder_history(&self.config.data_dir, path)?;
            let name = history
                .file_name()
                .ok_or_else(|| refused("invalid folder history"))?;
            let fresh = !history.exists() && !worked_mark(&self.config.data_dir, name).exists();
            mark_worked(&self.config.data_dir, path, name)?;
            narrow_trust(&self.config.data_dir, name, &guards.paths, true, fresh)?;
            held.paths.extend(guards.paths);
        }
        Ok(())
    }
}

impl Held {
    pub(in crate::harness) fn restore_extra_directories(
        created: &Value,
    ) -> Result<Vec<DirectoryGrant>, HarnessError> {
        let Some(paths) = created.get("extraDirectories") else {
            if created.get("extraDirectoryGrants").is_some() {
                return Err(refused("missing directory list"));
            }
            return Ok(Vec::new());
        };
        let grants =
            serde_json::from_value::<Vec<DirectoryGrant>>(created["extraDirectoryGrants"].clone())
                .map_err(|_| refused("invalid directory identities"))?;
        if grants.len() > 16
            || paths
                != &serde_json::json!(grants.iter().map(DirectoryGrant::path).collect::<Vec<_>>())
        {
            return Err(refused("directory list does not match the recorded grants"));
        }
        for grant in grants.iter().filter(|grant| !grant.is_asked()) {
            grant.verify()?;
        }
        Ok(grants)
    }
}
