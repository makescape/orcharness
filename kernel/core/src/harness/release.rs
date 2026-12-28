//! Releasing the worktree of a closed task against what its user saw of it.
//!
//! `retention` checks that a worktree is clean when it is asked to go, and knows nothing of
//! what was shown before. Here the caller first reads what the worktree holds
//! ([`Harness::worktree_copy`]), then gives that reading back ([`Harness::release_copy`]):
//! under the project's lock the harness reads again, compares, moves the worktree aside
//! where no path leads to it, compares once more, and only then removes it. Anything that
//! differs keeps it, named. The journal says each step, so that a stop halfway is settled
//! ([`Harness::settle_release`]) and the receipt of a release can be read again.
//!
//! What a checkpoint holds is never lost: its ref stays, and reopening the task makes the
//! worktree again from it. See `docs/agents/deletion.md`.
//!
//! The copy a session works in beside the user's repository ([`Copy`]) goes by the same steps.
//! Its checkpoints are in a history of its own, which the repository does not have: it is
//! compared with the commit checked out there, and made again from that one.
use super::checkpoints::Copy;
use super::{apply, assembly_recovery, checkpoints, rebase, Harness, HarnessError};
use crate::harness::resume::unfinished_turn;
use crate::harness::secrets::SKIPPED;
use crate::taint::secret_location;
use orcharness_kernel_git::{self as git, Aside, GitError, Inventory, Worktree};
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use std::path::{Path, PathBuf};

const STARTED: &str = "task.worktree_release_started";
const RELEASED: &str = "task.worktree_released";
const CANCELLED: &str = "task.worktree_release_cancelled";
const RECREATED: &str = "task.worktree_recreated";
/// Before the task id, in the folder of the worktrees: no task id starts so.
const ASIDE: &str = ".releasing-";
/// Names of one kind said in a sentence.
const NAMED: usize = 5;

/// The worktree of a task, as a release would find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeCopy {
    /// The harness made no worktree for this task, or no longer finds its own there: never
    /// released.
    Unmanaged {
        /// Where the task works.
        path: PathBuf,
        /// Why it is not one.
        reason: String,
    },
    /// Already released, and not made again since.
    Released(ReleaseReceipt),
    /// Present, with what it holds.
    Present(Box<CopyState>),
}

/// What a present worktree holds, and what holds it. Two equal ones: nothing changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyState {
    /// Its folder.
    pub path: PathBuf,
    /// The commit it would be made again from.
    pub checkpoint: String,
    /// What it holds beside that commit.
    pub inventory: Inventory,
    /// The checkpoint holds changes that were not applied to the project.
    pub unapplied: bool,
    /// Where these changes are published, exactly as they are here.
    pub published: Option<Publication>,
    /// Unfinished operations of the harness or of git.
    pub activities: Vec<String>,
    /// Other tasks that work in it.
    pub shared_with: Vec<String>,
}

/// A commit with the very files of the checkpoint, that a branch reaches: the work is found
/// there again without the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    /// The commit.
    pub commit: String,
    /// The full ref of the branch, local or remote-tracking.
    pub branch: String,
}

impl Publication {
    /// The branch as a user names it.
    pub fn branch_name(&self) -> &str {
        ["refs/heads/", "refs/remotes/"]
            .iter()
            .find_map(|prefix| self.branch.strip_prefix(prefix))
            .unwrap_or(&self.branch)
    }
}

/// A release that took place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseReceipt {
    /// Its name, the same at every reading.
    pub receipt: String,
    /// The folder that was removed.
    pub path: PathBuf,
    /// The commit the worktree is made again from.
    pub checkpoint: String,
}

/// Why a worktree was kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// It is not what the caller saw.
    Changed,
    /// Something is under way there.
    Busy,
    /// Another task works in it.
    Shared,
    /// It is not a worktree of the harness.
    NotManaged,
    /// It holds something nothing else does.
    Unrecoverable,
}

/// What [`Harness::release_copy`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyRelease {
    /// The worktree is gone, now or since an earlier release.
    Released(ReleaseReceipt),
    /// It is there, untouched.
    Kept(Kept, String),
}

/// The release that stands, from the last events that speak of it: `None` once cancelled or
/// made again.
struct Standing<'a> {
    started: &'a Event,
    done: Option<&'a Event>,
}

fn standing(events: &[Event]) -> Option<Standing<'_>> {
    let mut found = None;
    for event in events {
        match event.kind.as_str() {
            STARTED => {
                found = Some(Standing {
                    started: event,
                    done: None,
                })
            }
            // The journal of an older harness always has the first one too.
            RELEASED => {
                let started = found.as_ref().map_or(event, |s: &Standing| s.started);
                found = Some(Standing {
                    started,
                    done: Some(event),
                });
            }
            CANCELLED | RECREATED => found = None,
            _ => {}
        }
    }
    found
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// Whether an ignored file is private: marked secret by the rule that masks its values in what
/// the model and the journal get, or in a secret store (`.ssh/`, `.aws/`), as a publication
/// judges it; and a `.key`, which that rule leaves out, since here a mistake loses the file. At
/// any depth, but what dependencies, builds and caches hold under such a name (`SKIPPED`, as
/// for the masking): nobody's secret.
fn private(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let key = name
        .rsplit_once('.')
        .is_some_and(|(stem, extension)| !stem.is_empty() && extension.eq_ignore_ascii_case("key"));
    (key || secret_location(path).is_some())
        && !folders.split('/').any(|folder| SKIPPED.contains(&folder))
}

fn named(names: &[&String]) -> String {
    let mut said: Vec<&str> = names.iter().take(NAMED).map(|name| name.as_str()).collect();
    let more = names.len().saturating_sub(NAMED);
    let rest = format!("{more} more");
    if more > 0 {
        said.push(&rest);
    }
    said.join(", ")
}

/// The lists of a state, with how a sentence calls an entry of each. The ignored files that a
/// user may give up are not among them ([`CopyState::blocker`], [`drift`]).
fn lists(state: &CopyState) -> [(&'static str, &Vec<String>); 8] {
    let held = &state.inventory;
    [
        ("in use", &state.activities),
        ("shared with", &state.shared_with),
        ("modified", &held.tracked),
        ("untracked", &held.untracked),
        ("private", &held.ignored_files.private),
        ("submodule", &held.submodules),
        ("link", &held.links),
        ("nowhere else", &held.unrecoverable),
    ]
}

/// What `now` has that `seen` had not, and the reverse, by name.
fn drift(seen: &CopyState, now: &CopyState) -> String {
    let mut said = Vec::new();
    for ((kind, before), (_, after)) in lists(seen).into_iter().zip(lists(now)) {
        let new: Vec<_> = after.iter().filter(|n| !before.contains(n)).collect();
        let gone: Vec<_> = before.iter().filter(|n| !after.contains(n)).collect();
        if !new.is_empty() {
            said.push(format!("new, {kind}: {}", named(&new)));
        }
        if !gone.is_empty() {
            said.push(format!("gone, {kind}: {}", named(&gone)));
        }
    }
    let ignored = now
        .inventory
        .ignored_files
        .since(&seen.inventory.ignored_files);
    if !ignored.new.is_empty() {
        said.push(format!(
            "new, ignored: {}",
            named(&ignored.new.iter().collect::<Vec<_>>())
        ));
    }
    if !ignored.changed.is_empty() {
        said.push(format!(
            "changed, ignored: {}",
            named(&ignored.changed.iter().collect::<Vec<_>>())
        ));
    }
    if ignored.gone > 0 {
        said.push(format!("gone, ignored: {} files", ignored.gone));
    }
    if seen.inventory.head != now.inventory.head || seen.inventory.branch != now.inventory.branch {
        said.push(format!("HEAD is now {}", short(&now.inventory.head)));
    }
    if seen.checkpoint != now.checkpoint {
        said.push(format!("new checkpoint {}", short(&now.checkpoint)));
    }
    if seen.unapplied != now.unapplied {
        said.push("the changes applied to the project are not the same".into());
    }
    if seen.published != now.published {
        said.push(match (&seen.published, &now.published) {
            (Some(before), _) => format!(
                "the branch {} does not hold its work as it did",
                before.branch_name()
            ),
            _ => "its work was published".into(),
        });
    }
    if said.is_empty() {
        said.push("its state is not the one of the preview".into());
    }
    said.join("; ")
}

impl CopyState {
    /// Drops what only names a difference with an earlier reading: enough to be compared later.
    pub fn compact(&mut self) {
        self.inventory.ignored_files.forget_names();
    }

    /// Whether the work of the session is only found by reopening it.
    fn unpublished(&self) -> bool {
        self.unapplied && self.published.is_none()
    }

    /// Why this worktree cannot go, even unchanged: what is under way, then what would be
    /// lost with it. `discard_ignored`: the user gives up the ignored files they were shown,
    /// but the private ones.
    pub fn blocker(&self, discard_ignored: bool) -> Option<(Kept, String)> {
        for (reason, kinds) in [
            (Kept::Busy, 0..1),
            (Kept::Shared, 1..2),
            (Kept::Unrecoverable, 2..8),
        ] {
            let said: Vec<_> = lists(self)[kinds]
                .iter()
                .filter(|(_, names)| !names.is_empty())
                .map(|(kind, names)| {
                    format!("{kind}: {}", named(&names.iter().collect::<Vec<_>>()))
                })
                .collect();
            if !said.is_empty() {
                return Some((reason, said.join("; ")));
            }
        }
        let ignored = &self.inventory.ignored;
        if !ignored.is_empty() && !discard_ignored {
            let detail = format!(
                "ignored: {}, removed only with discardIgnored",
                named(&ignored.iter().collect::<Vec<_>>())
            );
            return Some((Kept::Unrecoverable, detail));
        }
        self.unpublished().then(|| {
            (
                Kept::Unrecoverable,
                "its last checkpoint is neither applied to the project nor on a branch".into(),
            )
        })
    }
}

/// A task's place in a repository, from its `task.created`.
struct Place {
    created: i64,
    repo: PathBuf,
    worktree: PathBuf,
    /// Where the harness made that worktree.
    slot: PathBuf,
    /// Where it waits while it is released.
    aside: PathBuf,
    /// It is a copy beside the user's repository, this one.
    copy: Option<Copy>,
}

impl Place {
    /// Runs `act` on the worktree at `path`, started from `base`.
    fn on_worktree<T>(
        &self,
        path: &Path,
        task_id: &str,
        base: &str,
        act: impl FnOnce(&Worktree) -> Result<T, HarnessError>,
    ) -> Result<T, HarnessError> {
        match &self.copy {
            Some(_) => git::in_copy(&self.repo, path, task_id, base, |copy, _| act(copy)),
            None => act(&Worktree::reopen(&self.repo, path, task_id, base)?),
        }
    }
}

impl Harness {
    /// Where the task's worktree is; `Err`: the harness made none, with the folder.
    fn place(
        &self,
        task_id: &str,
        events: &[Event],
    ) -> Result<Result<Place, PathBuf>, HarnessError> {
        let created = events
            .iter()
            .find(|event| event.kind == "task.created")
            .ok_or_else(|| {
                HarnessError::Reopen(format!("{task_id} is missing from the journal"))
            })?;
        let p = &created.payload;
        let field = |name: &str| {
            p[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let (repo, worktree) = (field("repo"), field("worktree"));
        if let Some(copy) = Copy::of_task(p) {
            return Ok(Ok(Place {
                created: created.seq,
                repo: copy.repository.clone(),
                worktree: copy.root.clone(),
                slot: copy.root.clone(),
                aside: copy_aside(&copy, task_id),
                copy: Some(copy),
            }));
        }
        if p["inPlace"].as_bool() == Some(true) || field("gitDir").is_some() {
            return Ok(Err(worktree.or(repo).unwrap_or_default()));
        }
        let missing = |name: &str| HarnessError::Reopen(format!("task.created without {name}"));
        Ok(Ok(Place {
            created: created.seq,
            repo: repo.ok_or_else(|| missing("repo"))?,
            worktree: worktree.ok_or_else(|| missing("worktree"))?,
            slot: self.config.data_dir.join("worktrees").join(task_id),
            aside: aside_path(&self.config.data_dir, task_id),
            copy: None,
        }))
    }

    /// Runs `act` with the project of the task locked against any other operation on it, in
    /// this process and in others, on its events as they are then.
    fn with_place<T>(
        &self,
        task_id: &str,
        unmanaged: impl FnOnce(PathBuf) -> T,
        act: impl FnOnce(&Place, Vec<Event>) -> Result<T, HarnessError>,
    ) -> Result<T, HarnessError> {
        git::validate_task_id(task_id)?;
        let place = match self.place(task_id, &self.journal.task_events(task_id)?)? {
            Ok(place) => place,
            Err(folder) => return Ok(unmanaged(folder)),
        };
        let lock = apply::project_lock(&place.repo)?;
        let _project = lock.lock().unwrap_or_else(|p| p.into_inner());
        let _project_file = apply::project_file_lock(&place.repo)?;
        let events = self.journal.task_events(task_id)?;
        if !events
            .iter()
            .any(|e| e.seq == place.created && e.kind == "task.created")
        {
            return Err(HarnessError::Reopen(
                "the task changed during worktree release".into(),
            ));
        }
        act(&place, events)
    }

    /// What a release of the task's worktree would take, read now. The caller holds the
    /// task. Nothing is written, but the end of a release an earlier stop left halfway.
    pub fn worktree_copy(&self, task_id: &str) -> Result<WorktreeCopy, HarnessError> {
        self.with_place(task_id, in_folder, |place, events| {
            let events = self.settle(task_id, place, events)?;
            self.read_copy(task_id, place, &events)
        })
    }

    /// The receipt of the release made under this token, while it stands.
    pub fn released_under(
        &self,
        task_id: &str,
        token_digest: &str,
    ) -> Result<Option<ReleaseReceipt>, HarnessError> {
        git::validate_task_id(task_id)?;
        let events = self.journal.task_events(task_id)?;
        let under = standing(&events)
            .and_then(|release| release.done)
            .is_some_and(|done| done.payload["tokenDigest"] == token_digest);
        Ok(match under {
            true => self.receipt(task_id, &events),
            false => None,
        })
    }

    fn receipt(&self, task_id: &str, events: &[Event]) -> Option<ReleaseReceipt> {
        let release = standing(events)?;
        let last = release.done.unwrap_or(release.started);
        Some(ReleaseReceipt {
            receipt: format!("release-{}", release.started.seq),
            path: last.payload["path"].as_str().map_or_else(
                || self.config.data_dir.join("worktrees").join(task_id),
                PathBuf::from,
            ),
            checkpoint: last.payload["checkpoint"].as_str()?.to_owned(),
        })
    }

    fn read_copy(
        &self,
        task_id: &str,
        place: &Place,
        events: &[Event],
    ) -> Result<WorktreeCopy, HarnessError> {
        let slot = place.slot.clone();
        let unmanaged = |reason: &str| {
            Ok(WorktreeCopy::Unmanaged {
                path: slot.clone(),
                reason: reason.into(),
            })
        };
        match std::fs::symlink_metadata(&slot) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => return unmanaged("the task worktree was replaced"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return self
                    .receipt(task_id, events)
                    .map(WorktreeCopy::Released)
                    .ok_or(HarnessError::FolderGone(slot));
            }
            Err(error) => return Err(error.into()),
        }
        let path = orcharness_kernel_platform::canonicalize(&slot)?;
        if orcharness_kernel_platform::canonicalize(&place.worktree)? != path {
            return unmanaged("the task worktree does not match its journaled location");
        }
        let state = match &place.copy {
            Some(copy) => git::in_copy(&place.repo, &path, task_id, &copy.commit, |copy, head| {
                self.read_state(task_id, place, events, copy, head.to_owned())
            })?,
            None => {
                let base = rebase::task_base(events)
                    .ok_or_else(|| HarnessError::Reopen("task.created without base".into()))?;
                let worktree = Worktree::reopen(&place.repo, &path, task_id, &base)?;
                let checkpoint = worktree.commit_of(&worktree.checkpoint_ref).unwrap_or(base);
                self.read_state(task_id, place, events, &worktree, checkpoint)?
            }
        };
        Ok(WorktreeCopy::Present(Box::new(state)))
    }

    /// What `worktree` holds beside `checkpoint`, the commit it would be made again from.
    fn read_state(
        &self,
        task_id: &str,
        place: &Place,
        events: &[Event],
        worktree: &Worktree,
        checkpoint: String,
    ) -> Result<CopyState, HarnessError> {
        let path = worktree.path.clone();
        let applied = apply::last_applied(events).unwrap_or(&worktree.base);
        let unapplied = worktree.tree_of(applied)? != worktree.tree_of(&checkpoint)?;
        let scratch = tempfile::tempdir()?;
        let inventory = worktree.inventory(&checkpoint, &scratch.path().join("index"), &private)?;
        let published = publication(worktree, events, &checkpoint, &inventory.head)?;

        let mut activities = inventory.operations.clone();
        if unfinished_turn(events).is_some() {
            activities.push("a turn that did not end".into());
        }
        if !matches!(apply::pending_apply(events), Ok(None)) {
            activities.push("an interrupted apply to the project".into());
        }
        if checkpoints::pending_restore(events).is_some()
            || assembly_recovery::ensure_resolved(events).is_err()
        {
            activities.push("an interrupted file operation".into());
        }
        if let Some(reason) =
            rebase::unresolved_rebase(events, &place.repo, &worktree.checkpoint_ref)?
        {
            activities.push(reason);
        }
        // On a branch, with the very files of the checkpoint: nothing of it goes.
        let held = published.as_ref().map(|published| &published.commit);
        if inventory.elsewhere && held != Some(&inventory.head) {
            activities.push(match &inventory.branch {
                Some(branch) => format!("the branch {branch}, checked out there"),
                None => format!(
                    "commit {}, checked out there and not in the checkpoint",
                    short(&inventory.head)
                ),
            });
        }
        // Never so by design: a worktree is no project for another session.
        let inside = |value: &serde_json::Value| {
            value
                .as_str()
                .is_some_and(|other| Path::new(other).starts_with(&path))
        };
        let shared_with = self
            .journal
            .task_creations()?
            .into_iter()
            .filter(|other| other.task_id != task_id)
            .filter(|other| inside(&other.payload["worktree"]) || inside(&other.payload["repo"]))
            .map(|other| other.task_id)
            .collect();
        Ok(CopyState {
            path,
            checkpoint,
            inventory,
            unapplied,
            published,
            activities,
            shared_with,
        })
    }

    /// Removes the worktree of the task if it is still exactly `seen`, its ignored files with
    /// it when `discard_ignored`. The caller holds the task, closed. `token_digest` names the
    /// release in the journal, for its receipt to be found again ([`Self::released_under`]).
    pub fn release_copy(
        &self,
        task_id: &str,
        seen: &CopyState,
        discard_ignored: bool,
        token_digest: &str,
    ) -> Result<CopyRelease, HarnessError> {
        let mut left = None;
        let released = self.with_place(
            task_id,
            |folder| kept_unmanaged(in_folder(folder)),
            |place, events| {
                let events = self.settle(task_id, place, events)?;
                let now = match self.read_copy(task_id, place, &events)? {
                    WorktreeCopy::Present(now) => now,
                    WorktreeCopy::Released(receipt) => return Ok(CopyRelease::Released(receipt)),
                    unmanaged => return Ok(kept_unmanaged(unmanaged)),
                };
                if *now != *seen {
                    return Ok(CopyRelease::Kept(Kept::Changed, drift(seen, &now)));
                }
                if let Some((reason, detail)) = now.blocker(discard_ignored) {
                    return Ok(CopyRelease::Kept(reason, detail));
                }
                let _exclusive = self.exclude_worktree_readers(task_id)?;
                let (released, aside) =
                    place.on_worktree(&now.path, task_id, &now.checkpoint, |worktree| {
                        self.remove_copy(task_id, place, worktree, &now, token_digest)
                    })?;
                left = aside;
                Ok(released)
            },
        );
        // The journal says it is released: what is left is only room to free, which the other
        // sessions of the project do not wait for.
        if let Some(Err(error)) = left.map(|aside| aside.delete()) {
            eprintln!("[orcharness] released worktree not fully removed yet: {error}");
        }
        if matches!(released, Ok(CopyRelease::Released(_))) {
            git::leave_beside(&seen.path);
        }
        match released {
            // The project's lock, held elsewhere: nothing was read nor touched.
            Err(HarnessError::Apply(reason)) => Ok(CopyRelease::Kept(Kept::Busy, reason)),
            released => released,
        }
    }

    fn remove_copy(
        &self,
        task_id: &str,
        place: &Place,
        worktree: &Worktree,
        now: &CopyState,
        token_digest: &str,
    ) -> Result<(CopyRelease, Option<Aside>), HarnessError> {
        let kept = |reason, detail| Ok((CopyRelease::Kept(reason, detail), None));
        if place.copy.is_some() {
            // Pinned by an earlier release, and made again since.
            git::remove_checkpoints(&place.repo, task_id)?;
        }
        worktree.pin_checkpoint_if_absent(&now.checkpoint)?;
        let mut payload = json!({
            "checkpoint": now.checkpoint, "path": now.path, "tokenDigest": token_digest,
        });
        let ignored = &now.inventory.ignored_files;
        if ignored.files() > 0 {
            payload["discardedIgnored"] =
                json!({ "files": ignored.files(), "bytes": ignored.bytes() });
        }
        if let Some(published) = &now.published {
            payload["published"] =
                json!({ "commit": published.commit, "branch": published.branch });
        }
        let started = self.record(task_id, None, STARTED, payload.clone())?;
        let scratch = tempfile::tempdir()?;
        let taken = worktree.take_aside(
            &place.aside,
            &now.inventory,
            &now.checkpoint,
            &scratch.path().join("index"),
            &private,
        );
        let aside = match taken {
            Ok(Ok(aside)) => aside,
            Ok(Err(found)) => {
                self.record(task_id, None, CANCELLED, json!({}))?;
                let changed = CopyState {
                    inventory: found,
                    ..now.clone()
                };
                return kept(Kept::Changed, drift(now, &changed));
            }
            Err(error) => {
                // Still aside when it could not be put back: settled by the next reading.
                if now.path.exists() && !place.aside.exists() {
                    self.record(task_id, None, CANCELLED, json!({}))?;
                }
                return match error {
                    GitError::InUse(_) => kept(Kept::Busy, error.to_string()),
                    error => Err(error.into()),
                };
            }
        };
        // The branch may have gone while the files were read: asked last.
        if let Some(published) = &now.published {
            let still =
                git::branch_holding(&place.repo, &published.commit, Some(&published.branch));
            if !matches!(&still, Ok(Some(branch)) if *branch == published.branch) {
                aside.put_back()?;
                self.record(task_id, None, CANCELLED, json!({}))?;
                still?;
                let gone = CopyState {
                    published: None,
                    ..now.clone()
                };
                return kept(Kept::Changed, drift(now, &gone));
            }
        }
        if let Err(error) = self.record(task_id, None, RELEASED, payload) {
            // Without its receipt, it did not take place.
            aside.put_back()?;
            return Err(error);
        }
        // Its files only once nothing in the repository names them: kept aside otherwise, and
        // the next reading of the task ends it.
        let left = match aside.unregister() {
            Ok(()) => Some(aside),
            Err(error) => {
                eprintln!("[orcharness] released worktree still registered: {error}");
                None
            }
        };
        let receipt = ReleaseReceipt {
            receipt: format!("release-{}", started.seq),
            path: now.path.clone(),
            checkpoint: now.checkpoint.clone(),
        };
        Ok((CopyRelease::Released(receipt), left))
    }

    /// Ends a release stopped halfway, under the project's lock: released according to the
    /// journal, its files go; not yet, they go back. The events, read again if it wrote any.
    fn settle(
        &self,
        task_id: &str,
        place: &Place,
        events: Vec<Event>,
    ) -> Result<Vec<Event>, HarnessError> {
        if place.aside.symlink_metadata().is_err() {
            return Ok(events);
        }
        let aside = Aside {
            repo: place.repo.clone(),
            path: place.slot.clone(),
            aside: place.aside.clone(),
        };
        if standing(&events).is_some_and(|release| release.done.is_some()) {
            aside.discard()?;
            git::leave_beside(&place.slot);
            return Ok(events);
        }
        aside.put_back()?;
        self.record(task_id, None, CANCELLED, json!({ "interrupted": true }))?;
        Ok(self.journal.task_events(task_id)?)
    }

    /// [`Self::settle`] for one task, if a release of its worktree was stopped halfway.
    pub(super) fn settle_release(&self, task_id: &str) -> Result<(), HarnessError> {
        let aside = aside_path(&self.config.data_dir, task_id);
        self.settle_aside(task_id, &aside)
    }

    /// [`Self::settle_release`] of the copy the task works in.
    pub(super) fn settle_copy_release(
        &self,
        task_id: &str,
        copy: &Copy,
    ) -> Result<(), HarnessError> {
        self.settle_aside(task_id, &copy_aside(copy, task_id))
    }

    fn settle_aside(&self, task_id: &str, aside: &Path) -> Result<(), HarnessError> {
        if aside.symlink_metadata().is_err() {
            return Ok(());
        }
        self.with_place(
            task_id,
            |_| (),
            |place, events| self.settle(task_id, place, events).map(drop),
        )
    }

    /// [`Self::settle_release`] for every task, when a harness opens: no session runs yet. One
    /// that cannot be settled stays aside, said, and is tried again when its task is read.
    pub fn settle_releases(&self) {
        let kept_aside = |task_id: &str, error| {
            eprintln!("[orcharness] interrupted worktree release of {task_id} kept aside: {error}");
        };
        // Those beside a repository of the user's: only the journal says where.
        for created in self.journal.task_creations().unwrap_or_default() {
            if let Some(copy) = Copy::of_task(&created.payload) {
                if let Err(error) = self.settle_copy_release(&created.task_id, &copy) {
                    kept_aside(&created.task_id, error);
                }
            }
        }
        let Ok(entries) = std::fs::read_dir(self.config.data_dir.join("worktrees")) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(task_id) = name.to_str().and_then(|name| name.strip_prefix(ASIDE)) else {
                continue;
            };
            if let Err(error) = self.settle_release(task_id) {
                kept_aside(task_id, error);
            }
        }
    }
}

/// Where the work of the checkpoint is published with its very files: the commit checked out
/// in the worktree, or one the harness published for this task, still on a branch. `None` for a
/// task that changed nothing.
fn publication(
    worktree: &Worktree,
    events: &[Event],
    checkpoint: &str,
    head: &str,
) -> Result<Option<Publication>, HarnessError> {
    let tree = worktree.tree_of(checkpoint)?;
    if tree == worktree.tree_of(&worktree.base)? {
        return Ok(None);
    }
    let published = events.iter().rev().filter_map(|event| {
        let p = &event.payload;
        let branch = p["branch"]
            .as_str()
            .map(|name| format!("refs/heads/{name}"));
        (event.kind == "task.changes_published").then_some((p["commit"].as_str()?, branch))
    });
    for (commit, branch) in std::iter::once((head, None)).chain(published) {
        // Asked first: a commit that is gone has no tree to compare.
        let held = git::branch_holding(&worktree.repo, commit, branch.as_deref())?;
        if let Some(branch) = held {
            if worktree.tree_of(commit)? == tree {
                return Ok(Some(Publication {
                    commit: commit.to_owned(),
                    branch,
                }));
            }
        }
    }
    Ok(None)
}

/// Where a task's worktree waits while it is released.
pub(super) fn aside_path(data: &Path, task_id: &str) -> PathBuf {
    data.join("worktrees").join(format!("{ASIDE}{task_id}"))
}

/// Where a copy beside the user's repository waits: there too, on the same volume.
pub(super) fn copy_aside(copy: &Copy, task_id: &str) -> PathBuf {
    copy.root.with_file_name(format!("{ASIDE}{task_id}"))
}

fn in_folder(path: PathBuf) -> WorktreeCopy {
    WorktreeCopy::Unmanaged {
        path,
        reason: "the task works in a folder without a linked worktree".into(),
    }
}

fn kept_unmanaged(copy: WorktreeCopy) -> CopyRelease {
    let reason = match copy {
        WorktreeCopy::Unmanaged { reason, .. } => reason,
        _ => String::new(),
    };
    CopyRelease::Kept(Kept::NotManaged, reason)
}

#[cfg(test)]
mod tests {
    use super::private;

    #[test]
    fn private_files_are_those_the_masking_knows_and_keys() {
        for path in [
            ".env",
            "apps/web/.env.production",
            "certs/server.pem",
            "certs/server.KEY",
            "home/.ssh/config",
            ".npmrc",
        ] {
            assert!(private(path), "{path}");
        }
        for path in [
            ".env.example",
            "node_modules/pkg/test/server.pem",
            "target/debug/.env",
            "apps/web/node_modules/pkg/.npmrc",
            ".key",
            "cache/model.bin",
        ] {
            assert!(!private(path), "{path}");
        }
    }
}
