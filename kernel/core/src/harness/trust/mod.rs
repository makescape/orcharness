//! Project trust (DEV-ESC-62): the user decides once per project whether orcharness may load
//! what it declares, skills, MCP servers and agents, before the agent sees any of it. The rules
//! (`AGENTS.md`) are no part of it: they are read anyway, as the user's text.
//!
//! - [`declare`]: what a project declares, read without following a link, with digests
//! - [`store`]: the decisions, one file per project in the data directory
//!
//! The project is the repository all its worktrees share, or the folder worked in: one
//! decision holds for all its sessions. It holds for the declarations as they were: one
//! added or changed asks again. A session told « not now » goes on without any of them
//! and is not asked again.
pub(super) mod declare;
pub(super) mod store;

pub(crate) use declare::{mcp_server_digest, sha256};
pub use declare::{Declaration, DeclarationKind, Declarations, Skipped as SkippedDeclaration};
pub use store::TrustRecord;

use super::{placement, shown, Harness, HarnessError, Task};
use crate::permissions::{Card, Decision, RequestKind};
use crate::secret_values::SecretValues;
use orcharness_kernel_git::{self as git, Worktree};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

static TRUST_WRITES: Mutex<()> = Mutex::new(());

/// Where a session stands with its project's declarations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TaskTrust {
    /// Not read yet from the journal: a reopened session may have declined.
    #[default]
    Unread,
    Open,
    /// The user said « not now »: none of the declarations, for the whole session.
    Declined,
}

/// What [`Harness::settle_trust`] ends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Settled {
    /// The project declares nothing: there was nothing to ask.
    Nothing,
    /// The user approved the project declarations as observed.
    Trusted,
    /// The user declined to trust the declarations.
    Declined,
}

/// A project as the window lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    /// Nothing declared now.
    Nothing,
    /// Declarations, never decided.
    Undecided,
    /// Every declaration is one the user trusted.
    Trusted,
    /// Trusted once, but something was added or changed since: asked again.
    Changed,
}

/// Snapshot of current declarations and the user's recorded project trust decision.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTrust {
    /// Resolved project directory that scopes this trust record.
    pub project: String,
    /// Trust state after comparing the stored decision with the current declarations.
    pub state: TrustState,
    /// As read now.
    pub declarations: Vec<Declaration>,
    /// Declarations the scanner found but could not read.
    pub skipped: Vec<SkippedDeclaration>,
    /// As the user trusted them; empty without a decision.
    pub trusted: Vec<Declaration>,
    /// Unix milliseconds of the saved trust decision, when present.
    pub decided_at_ms: Option<i64>,
    /// The project's folder is still there.
    pub present: bool,
}

impl ProjectTrust {
    /// As the window shows it: what the project declares escaped ([`Declarations::shown`]),
    /// the project's own folder as it is (`harness_distrust_project` names it back), the
    /// digests a decision names unchanged.
    pub fn shown(self) -> Self {
        let declarations = Declarations {
            items: self.declarations,
            skipped: self.skipped,
        }
        .shown();
        let trusted = Declarations {
            items: self.trusted,
            skipped: Vec::new(),
        }
        .shown();
        Self {
            declarations: declarations.items,
            skipped: declarations.skipped,
            trusted: trusted.items,
            ..self
        }
    }
}

/// The project a task belongs to: the repository whose `.git` its worktree shares,
/// else the folder it works in.
pub fn project_of(worktree: &Worktree) -> Result<PathBuf, HarnessError> {
    if worktree.repo == worktree.path {
        return Ok(orcharness_kernel_platform::canonicalize(&worktree.path)?);
    }
    match repository_of(&worktree.common_dir()?) {
        Some(repo) => Ok(repo),
        None => Ok(orcharness_kernel_platform::canonicalize(&worktree.repo)?),
    }
}

/// [`project_of`] a task: that of the user's folder for one in a copy of it, where every
/// declaration is still compared with what the user trusted.
pub(super) fn project_of_task(task: &Task) -> Result<PathBuf, HarnessError> {
    project_of_copy(task.copied_from.as_deref(), &task.worktree)
}

/// [`project_of_task`], the user's folder its own is a copy of given apart.
pub(super) fn project_of_copy(
    copied_from: Option<&Path>,
    worktree: &Worktree,
) -> Result<PathBuf, HarnessError> {
    match copied_from {
        Some(folder) => Ok(orcharness_kernel_platform::canonicalize(folder)
            .unwrap_or_else(|_| folder.to_path_buf())),
        None => project_of(worktree),
    }
}

/// The checkout that holds `common`, a `.git` folder; `None` for a bare repository.
fn repository_of(common: &Path) -> Option<PathBuf> {
    let repo = common.parent().filter(|_| common.ends_with(".git"))?;
    orcharness_kernel_platform::canonicalize(repo).ok()
}

impl Harness {
    /// The project a session on `folder` would belong to, decided as its placement is.
    pub fn project_of_folder(&self, folder: &Path) -> Result<PathBuf, HarnessError> {
        let folder = orcharness_kernel_platform::canonicalize(folder)?;
        match placement::placement(&self.config.data_dir, &folder).map_err(HarnessError::Trust)? {
            placement::Placement::Worktree => {
                Ok(repository_of(&git::common_dir(&folder)?).unwrap_or(folder))
            }
            placement::Placement::Folder => Ok(folder),
        }
    }

    /// Before the engine starts, and before each turn: when the project declares skills
    /// or MCP servers the user has not trusted as they are, a card asks, and the caller
    /// waits for the answer. Nothing is started here; the driver starts the engine after.
    pub fn settle_trust(&self, task: &mut Task) -> Result<Settled, HarnessError> {
        self.check_task_system(task)?;
        task.system_ready = false;
        // Nothing of the project is loaded there, so nothing is asked about it.
        if task.offline {
            task.trust = TaskTrust::Declined;
            return settle_declined(task);
        }
        if self.declined(task)? {
            task.trust = TaskTrust::Declined;
            return settle_declined(task);
        }
        task.trust = TaskTrust::Open;
        let found = task_declarations(task);
        if found.is_empty() {
            return Ok(Settled::Nothing);
        }
        let project = project_of_task(task)?;
        let record = store::read(&self.config.data_dir, &project)?;
        if record
            .as_ref()
            .is_some_and(|r| found.covered_by(&r.declarations))
        {
            task.system_ready = task.system.is_some();
            return Ok(Settled::Trusted);
        }
        let mut card = trust_card(
            format!("card-{}", self.next_card.fetch_add(1, Ordering::SeqCst) + 1),
            task,
            &project,
            &found,
            record.as_ref(),
        );
        // Masked on the text as written, then on one line, nothing hidden: once.
        let values = self.secret_values(&task.id);
        shown::value(&mut card.input, values.as_deref());
        // On disk before anyone can answer it, as a permission card.
        let asked = serde_json::to_value(&card).unwrap_or(Value::Null);
        self.record(&task.id, None, "project.trust_asked", asked)?;
        match self.approver.decide(&card).decision {
            Decision::Allow => {
                self.check_task_system(task)?;
                self.keep_trust(&project, &found)?;
                self.record(
                    &task.id,
                    None,
                    "project.trusted",
                    shown_payload(
                        json!({ "project": project, "cardId": card.id, "declarations": found.items }),
                        values.as_deref(),
                    ),
                )?;
                task.system_ready = task.system.is_some();
                Ok(Settled::Trusted)
            }
            Decision::Deny { reason } => {
                task.trust = TaskTrust::Declined;
                self.record(
                    &task.id,
                    None,
                    "project.trust_declined",
                    shown_payload(
                        json!({ "project": project, "cardId": card.id, "reason": reason, "declarations": found.items }),
                        values.as_deref(),
                    ),
                )?;
                settle_declined(task)
            }
        }
    }

    /// What orcharness may load for `task` (DEV-ESC-63 skills, DEV-ESC-64 MCP servers): the
    /// project's declarations as they are now, if the user trusted every one of them
    /// as it is; none otherwise, nor in a session told « not now ». A loader reads its
    /// files again beneath the task's folder and checks the digest before using them.
    pub fn trusted_declarations(&self, task: &Task) -> Result<Vec<Declaration>, HarnessError> {
        if self.declined(task)? {
            return Ok(Vec::new());
        }
        self.trusted_of(task_declarations(task), || project_of_task(task))
    }

    /// The declarations of `task`'s project the user last trusted, whatever its folder
    /// holds now: none without a decision kept (or a folder in no project).
    pub(crate) fn approved_declarations(
        &self,
        task: &Task,
    ) -> Result<Vec<Declaration>, HarnessError> {
        let Ok(project) = project_of_task(task) else {
            return Ok(Vec::new());
        };
        Ok(store::read(&self.config.data_dir, &project)?
            .map(|record| record.declarations)
            .unwrap_or_default())
    }

    /// Of `found`, what the project's decision allows: all of them when the user trusted
    /// every one as it is, none otherwise. `project` is asked only when there is any.
    pub(super) fn trusted_of(
        &self,
        found: Declarations,
        project: impl FnOnce() -> Result<PathBuf, HarnessError>,
    ) -> Result<Vec<Declaration>, HarnessError> {
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let record = store::read(&self.config.data_dir, &project()?)?;
        match record {
            Some(record) if found.covered_by(&record.declarations) => Ok(found.items),
            _ => Ok(Vec::new()),
        }
    }

    /// The trust of the project a session on `folder` would belong to, its declarations
    /// read in the project's folder, as the window shows them ([`ProjectTrust::shown`]).
    pub fn project_trust(&self, folder: &Path) -> Result<ProjectTrust, HarnessError> {
        self.project_trust_read(folder).map(ProjectTrust::shown)
    }

    /// [`Harness::project_trust`] as read, names and files as written: for a loader.
    pub(super) fn project_trust_read(&self, folder: &Path) -> Result<ProjectTrust, HarnessError> {
        let project = self.project_of_folder(folder)?;
        let record = store::read(&self.config.data_dir, &project)?;
        let dir = session_dir(&project, folder);
        Ok(view(project, record, &dir))
    }

    /// Trusts the declarations of the project of `folder`, which must be those the user
    /// read: `digests`, their sha256. Anything changed since is refused, never trusted unseen.
    pub fn trust_project(
        &self,
        folder: &Path,
        digests: &[String],
    ) -> Result<ProjectTrust, HarnessError> {
        let project = self.project_of_folder(folder)?;
        let dir = session_dir(&project, folder);
        let found = Declarations::read_down(&project, &dir);
        let mut seen = digests.to_vec();
        seen.sort();
        if found.is_empty() || found.digests() != seen {
            return Err(HarnessError::Trust(
                "the project's declarations changed since they were read: read them again before deciding".into(),
            ));
        }
        self.keep_trust(&project, &found)?;
        let payload = shown_payload(
            json!({ "project": project, "declarations": found.items }),
            None,
        );
        self.journal.append("", None, "project.trusted", payload)?;
        let record = store::read(&self.config.data_dir, &project)?;
        Ok(view(project, record, &dir).shown())
    }

    /// Forgets the decision for `project`, as listed: its sessions are asked again at
    /// their next message. Whether there was one.
    pub fn distrust_project(&self, project: &Path) -> Result<bool, HarnessError> {
        if !project.is_absolute() {
            return Err(HarnessError::Trust(format!(
                "{}: relative project path",
                project.display()
            )));
        }
        let _write = TRUST_WRITES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = store::remove(&self.config.data_dir, project)?;
        if removed {
            let payload = json!({ "project": project });
            self.journal
                .append("", None, "project.distrusted", payload)?;
        }
        Ok(removed)
    }

    /// Every decision kept, newest first, each with what its project declares now, as
    /// the window shows them ([`ProjectTrust::shown`]).
    pub fn trusted_projects(&self) -> Result<Vec<ProjectTrust>, HarnessError> {
        Ok(self
            .trusted_projects_read()?
            .into_iter()
            .map(ProjectTrust::shown)
            .collect())
    }

    /// [`Harness::trusted_projects`] as read, names and files as written: for a loader.
    pub(super) fn trusted_projects_read(&self) -> Result<Vec<ProjectTrust>, HarnessError> {
        Ok(store::list(&self.config.data_dir)?
            .into_iter()
            .map(|record| view(record.project.clone(), Some(record), ""))
            .collect())
    }

    /// Keeps what was trusted before beside `found`: the skills of another folder of the
    /// project, read by its own sessions, stay trusted. A declaration read again replaces
    /// its earlier content. MCP permissions are replaced whole, a removed one included:
    /// the restrictions an approved file kept after it changed last until this decision.
    fn keep_trust(&self, project: &Path, found: &Declarations) -> Result<(), HarnessError> {
        let _write = TRUST_WRITES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let earlier = store::read(&self.config.data_dir, project)?;
        let kept = earlier
            .into_iter()
            .flat_map(|r| r.declarations)
            .filter(|old| {
                old.kind != DeclarationKind::McpPermissions
                    && !found.items.iter().any(|d| {
                        (d.kind, &d.source, &d.name) == (old.kind, &old.source, &old.name)
                            && (d.kind != DeclarationKind::System || d.sha256 == old.sha256)
                    })
            });
        let record = TrustRecord {
            project: project.to_path_buf(),
            decided_at_ms: now_ms(),
            declarations: found.items.iter().cloned().chain(kept).collect(),
        };
        Ok(store::write(&self.config.data_dir, &record)?)
    }

    /// Whether the user said « not now » in this session, a reopened one included.
    fn declined(&self, task: &Task) -> Result<bool, HarnessError> {
        Ok(match task.trust {
            _ if task.offline => true,
            TaskTrust::Declined => true,
            TaskTrust::Open => false,
            TaskTrust::Unread => self
                .journal
                .task_kinds(&[&task.id], &["project.trust_declined", "project.trusted"])?
                .last()
                .is_some_and(|event| event.kind == "project.trust_declined"),
        })
    }
}

fn task_declarations(task: &Task) -> Declarations {
    let mut found = Declarations::read_down(&task.worktree.path, &task.rules.dir);
    if let Some(system) = &task.system {
        found.items.push(system.declaration());
    }
    found
}

fn settle_declined(task: &mut Task) -> Result<Settled, HarnessError> {
    if task.system.is_some() {
        task.mcp.take();
        return Err(HarnessError::System(
            "Trust in the system was refused for this session".into(),
        ));
    }
    Ok(Settled::Declined)
}

fn trust_card(
    id: String,
    task: &Task,
    project: &Path,
    found: &Declarations,
    record: Option<&TrustRecord>,
) -> Card {
    let count = |kind| found.items.iter().filter(|d| d.kind == kind).count();
    let (servers, skills) = (count(DeclarationKind::Mcp), count(DeclarationKind::Skill));
    let agents = count(DeclarationKind::Agent);
    let systems = count(DeclarationKind::System);
    let permissions = count(DeclarationKind::McpPermissions);
    let plural = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    let what: Vec<String> = [
        (servers > 0).then(|| plural(servers, "MCP server", "MCP servers")),
        (skills > 0).then(|| plural(skills, "skill", "skills")),
        (agents > 0).then(|| plural(agents, "agent", "agents")),
        (systems > 0).then(|| plural(systems, "orchestration system", "orchestration systems")),
        // They can let MCP tools run without a card in Auto and Plan: said apart.
        (permissions > 0).then(|| "MCP permission rules".to_owned()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let what = match what.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => what.join(""),
    };
    // Which ones the user has not trusted as they are.
    let new: Vec<&str> = found
        .items
        .iter()
        .filter(|d| !record.is_some_and(|r| r.declarations.iter().any(|t| t.same(d))))
        .map(|d| d.sha256.as_str())
        .collect();
    Card {
        secret_request: None,
        root: None,
        project: None,
        id,
        task_id: task.id.clone(),
        turn: task.turn + 1,
        kind: RequestKind::Trust,
        name: "project".into(),
        summary: format!("Load what this project declares: {what}"),
        // As written: `settle_trust` masks then escapes it ([`shown::value`]), once.
        input: json!({
            "project": project, "declarations": found.items, "skipped": found.skipped,
            "changed": record.is_some(), "new": new,
        }),
        groupable: false,
        taint: None,
    }
}

/// `payload` as the card, the journal and the window show it: every string a project
/// or a package wrote masked with `values`, then escaped ([`shown::value`]); the
/// declarations themselves unchanged.
fn shown_payload(mut payload: Value, values: Option<&SecretValues>) -> Value {
    shown::value(&mut payload, values);
    payload
}

/// The folder `folder` relative to its project, as a session there reads it.
fn session_dir(project: &Path, folder: &Path) -> String {
    let folder =
        orcharness_kernel_platform::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    super::rules::relative_dir(project, &folder)
}

/// `dir`: the folder of the session within the project, whose skills count too.
fn view(project: PathBuf, record: Option<TrustRecord>, dir: &str) -> ProjectTrust {
    let present = project.is_dir();
    let found = match present {
        true => Declarations::read_down(&project, dir),
        false => Declarations::default(),
    };
    let state = match &record {
        _ if found.is_empty() => TrustState::Nothing,
        None => TrustState::Undecided,
        Some(record) if found.covered_by(&record.declarations) => TrustState::Trusted,
        Some(_) => TrustState::Changed,
    };
    ProjectTrust {
        project: project.display().to_string(),
        state,
        declarations: found.items,
        skipped: found.skipped,
        decided_at_ms: record.as_ref().map(|r| r.decided_at_ms),
        trusted: record.map(|r| r.declarations).unwrap_or_default(),
        present,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests;
