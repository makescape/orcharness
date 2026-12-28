//! A turn taken back or put back in the user's own folder, with its files.
//!
//! Only the files the turn changed are written: those that differ between the checkpoint just
//! before it and the one at its end, one by one. Each must first be exactly as the turn left
//! it (its bytes, its executable bit, or its absence), else nothing is written and the answer
//! names it: what the user did by hand since is theirs. The rest of the folder, the user's
//! repository, ignored files, files that hold secrets, links and what lies behind them are
//! never written.
//!
//! `checkpoint.restore_started` keeps the plan before the first write. A file is replaced by a
//! rename, so a stop leaves each one old or new, and the next opening of the task finishes
//! the plan ([`Harness::settle_in_place`]), leaving aside a file changed by hand meanwhile.
//! What puts the turn back is the same plan the other way, checked the same way.

pub(in crate::harness) use crate::folder_file as files;

use super::history::{TurnChange, TurnFilesEffect, TurnHistoryRefusal, TurnHistoryRefused};
use super::preview::FileEffect;
use super::restore::TurnEditState;
use crate::harness::fs::{list_beneath, EntryKind};
use crate::harness::{Harness, HarnessError, Task};
use files::Look;
use orcharness_kernel_git::files::read_blobs;
use orcharness_kernel_git::{Entry, GitError, Side, Worktree};
use orcharness_kernel_store::journal::Event;
use orcharness_kernel_store::turn_edits::change;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

#[cfg(all(test, unix))]
mod tests;

/// Paths a refusal names, at most.
const NAMED: usize = 100;
/// Entries of a folder looked at where a file must come back, at most.
const LISTED: usize = 10_000;

/// What a file holds: a blob of the private history, which keeps the bytes as they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Content {
    exec: bool,
    id: String,
}

/// One file, from what it must be now to what it becomes; `None`: no file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Step {
    path: String,
    from: Option<Content>,
    to: Option<Content>,
    /// The permission bits of the file as it was, for the one that takes its place.
    perm: Option<u32>,
}

impl Step {
    fn inverse(&self) -> Self {
        Self {
            path: self.path.clone(),
            from: self.to.clone(),
            to: self.from.clone(),
            perm: self.perm,
        }
    }

    fn status(&self) -> &'static str {
        match (&self.from, &self.to) {
            (_, None) => "D",
            (None, _) => "A",
            _ => "M",
        }
    }
}

type Sum = [u8; 32];

fn sum(bytes: &[u8]) -> Sum {
    Sha256::digest(bytes).into()
}

/// The files to write, all as they must be when it was made.
pub(super) struct Plan(Vec<Work>);

impl Plan {
    /// What happens to each file.
    pub(super) fn files(&self) -> Vec<(String, FileEffect)> {
        self.0
            .iter()
            .filter(|work| work.writes())
            .map(|work| (work.step.path.clone(), FileEffect::of(work.step.status())))
            .collect()
    }
}

/// A step and the digests of its two contents.
#[derive(Clone)]
struct Work {
    step: Step,
    from: Option<Sum>,
    to: Option<Sum>,
}

impl Work {
    fn inverse(&self) -> Self {
        Self {
            step: self.step.inverse(),
            from: self.to,
            to: self.from,
        }
    }

    fn writes(&self) -> bool {
        self.step.from != self.step.to
    }
}

/// Where a file stands in its step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    From,
    To,
    /// Neither: changed since.
    Elsewhere,
    /// A link, a second name, a device.
    Unsafe,
}

/// Why a file was not written.
enum Failure {
    Changed,
    System(std::io::Error),
}

/// What became of the works of a plan, by their index.
#[derive(Default)]
struct Written {
    done: Vec<usize>,
    failed: Vec<(usize, Failure)>,
}

/// Where the two states of the files of a turn are.
enum Source {
    /// Two commits: as they must be, as they become.
    Between(String, String),
    /// The plan of the edit this one takes back.
    Planned(Vec<Step>),
    /// The files were kept: they are already as this edit would leave them.
    Nothing,
}

fn missing(asked: &TurnChange, reason: &str) -> TurnHistoryRefused {
    TurnHistoryRefused {
        code: TurnHistoryRefusal::CheckpointMissing,
        reason: format!("{reason}: the files can only be kept as they are"),
        top: Some(asked.expected_turn),
        paths: Vec::new(),
    }
}

fn refused(
    asked: &TurnChange,
    code: TurnHistoryRefusal,
    reason: &str,
    mut paths: Vec<String>,
) -> TurnHistoryRefused {
    let more = paths.len().saturating_sub(NAMED);
    paths.truncate(NAMED);
    let mut said = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    if paths.len() + more > 5 {
        said.push_str(&format!(" and {} more", paths.len() + more - 5));
    }
    TurnHistoryRefused {
        code,
        reason: format!("{reason}: {said}. Nothing was changed"),
        top: Some(asked.expected_turn),
        paths,
    }
}

/// The checkpoints around `turn`, when they hold the bytes of the files: just before it, and
/// at its end.
fn around(events: &[Event], turn: u32) -> Option<(&Event, &Event)> {
    let of = |kind: &str| {
        events
            .iter()
            .rev()
            .find(|event| event.kind == kind && event.turn == Some(turn))
            .filter(|event| event.payload["exact"] == true)
    };
    Some((of("checkpoint.before_turn")?, of("checkpoint.created")?))
}

/// Whether the files of `turn` can be told from what the user did, for a client that asks
/// before it offers it.
pub(super) fn told_apart(events: &[Event], turn: u32) -> bool {
    around(events, turn).is_some()
}

fn commit(event: &Event) -> Option<String> {
    event.payload["commit"].as_str().map(str::to_owned)
}

fn source(events: &[Event], asked: &TurnChange) -> Result<Source, TurnHistoryRefused> {
    let turn = asked.expected_turn;
    let undone = || {
        events
            .iter()
            .rev()
            .find(|event| change(event) == Some((turn, true)))
    };
    if let Some(undone) = asked.redo.then(undone).flatten() {
        let p = &undone.payload;
        if p["turnEdit"]["files"] == "kept" {
            return Ok(Source::Nothing);
        }
        if let Ok(plan) = serde_json::from_value::<Vec<Step>>(p["plan"].clone()) {
            // Not written then, a file changed by hand during a stop is not written back.
            let left: Vec<String> = serde_json::from_value(p["left"].clone()).unwrap_or_default();
            return Ok(Source::Planned(
                plan.iter()
                    .filter(|step| !left.contains(&step.path))
                    .map(Step::inverse)
                    .collect(),
            ));
        }
    }
    let Some((before, after)) = around(events, turn) else {
        let ended = events
            .iter()
            .any(|event| event.kind == "checkpoint.created" && event.turn == Some(turn));
        return Err(missing(
            asked,
            if ended {
                "the files of this turn were recorded by an earlier version, which may have \
                 converted their line endings"
            } else {
                "this turn was cut before its end was recorded, so what it had changed cannot \
                 be told from what was changed since"
            },
        ));
    };
    let gone = || missing(asked, "the files of this turn are gone from the history");
    if asked.redo {
        // Taken back as a whole folder, by a client that did not name the turn.
        let undone = undone().ok_or_else(gone)?;
        let backup = undone.payload["backup"].as_str().map(str::to_owned);
        return Ok(Source::Between(
            commit(undone).ok_or_else(gone)?,
            backup.ok_or_else(gone)?,
        ));
    }
    Ok(Source::Between(
        commit(after).ok_or_else(gone)?,
        commit(before).ok_or_else(gone)?,
    ))
}

/// `Err`: a path no step may name.
fn step(entry: Entry) -> Result<Step, String> {
    let content = |side: Option<Side>| match side {
        None => Ok(None),
        Some(side) if matches!(side.mode.as_str(), "100644" | "100755") => Ok(Some(Content {
            exec: side.mode == "100755",
            id: side.id,
        })),
        // A link, or a repository of its own.
        Some(_) => Err(entry.path.clone()),
    };
    let (from, to) = (content(entry.before)?, content(entry.after)?);
    let named = entry.named && crate::permissions::validate_relative_path(&entry.path).is_ok();
    if !named || crate::taint::secret_location(&entry.path).is_some() {
        return Err(entry.path);
    }
    Ok(Step {
        path: entry.path,
        from,
        to,
        perm: None,
    })
}

/// The digests of both contents of every step; `None`: the history lost one.
fn summed(worktree: &Worktree, steps: Vec<Step>) -> Result<Option<Vec<Work>>, GitError> {
    let ids: Vec<String> = steps
        .iter()
        .flat_map(|step| [&step.from, &step.to])
        .flatten()
        .map(|content| content.id.clone())
        .collect();
    let mut sums = Vec::with_capacity(ids.len());
    let read = read_blobs(&worktree.path, &ids, |_, bytes| {
        sums.push(sum(&bytes));
        true
    });
    match read {
        Err(GitError::Failed { stderr, .. }) if stderr.contains("missing") => return Ok(None),
        read => read?,
    }
    let mut sums = sums.into_iter();
    let mut next = |content: &Option<Content>| content.as_ref().and_then(|_| sums.next());
    Ok(Some(
        steps
            .into_iter()
            .map(|step| {
                let (from, to) = (next(&step.from), next(&step.to));
                Work { step, from, to }
            })
            .collect(),
    ))
}

/// The files of a plan on disk, looked at together: a file may take the place of a folder.
struct Folder<'a> {
    root: &'a Path,
    works: &'a [Work],
    names: HashSet<&'a str>,
}

impl<'a> Folder<'a> {
    fn new(root: &'a Path, works: &'a [Work]) -> Self {
        Self {
            root,
            works,
            names: works.iter().map(|work| work.step.path.as_str()).collect(),
        }
    }

    /// Where the file of `work` stands; its permission bits when it is there.
    fn at(&self, work: &Work) -> std::io::Result<(At, Option<u32>)> {
        let path = &work.step.path;
        let seen = files::look(self.root, path)?;
        let perm = match &seen {
            Look::File(found) => Some(found.perm),
            _ => None,
        };
        for (at, content, sum) in [
            (At::From, &work.step.from, work.from),
            (At::To, &work.step.to, work.to),
        ] {
            let there = match (content, &seen) {
                (Some(content), Look::File(found)) => {
                    Some(self::sum(&found.bytes)) == sum
                        && (found.perm & 0o100 != 0) == content.exec
                }
                (Some(_), _) => false,
                (None, Look::Absent) => true,
                (None, Look::Beneath(file)) => self.names.contains(file.as_str()),
                (None, Look::Folder) => self.only_planned(path)?,
                (None, Look::File(_) | Look::Link | Look::Other) => false,
            };
            if there {
                return Ok((at, perm));
            }
        }
        Ok(match seen {
            Look::Link | Look::Other => (At::Unsafe, None),
            _ => (At::Elsewhere, perm),
        })
    }

    /// Everything beneath the folder `path` is of the plan: it empties as the plan goes.
    fn only_planned(&self, path: &str) -> std::io::Result<bool> {
        let (entries, more) = list_beneath(self.root, path, LISTED)?;
        if more {
            return Ok(false);
        }
        for entry in entries {
            let inside = format!("{path}/{}", entry.name);
            let planned = match entry.kind {
                EntryKind::Dir => self.only_planned(&inside)?,
                EntryKind::File => self.names.contains(inside.as_str()),
                EntryKind::Link => false,
            };
            if !planned {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Writes the plan, the files that go first: another may take their place. `stop`: at the
    /// first file that is no longer as it must be. Gives the files written and the others.
    fn write(&self, worktree: &Worktree, tag: &str, stop: bool) -> Result<Written, GitError> {
        let mut written = Written::default();
        let mut one = |index: usize, bytes: Option<&[u8]>| -> bool {
            #[cfg(all(test, unix))]
            tests::before_a_file();
            let work = &self.works[index];
            let wrote = (|| {
                // Again, just before: the user may have saved it since the plan was made.
                let perm = match self.at(work).map_err(Failure::System)? {
                    (At::From, perm) => perm,
                    _ => return Err(Failure::Changed),
                };
                let path = &work.step.path;
                let done = match (bytes, &work.step.to) {
                    (Some(bytes), Some(to)) => {
                        let like = work.step.from.is_some();
                        self.clear(path).and_then(|()| {
                            files::put(
                                self.root,
                                path,
                                &temporary(tag, path),
                                bytes,
                                perm.or(work.step.perm),
                                to.exec,
                                like,
                            )
                        })
                    }
                    _ => files::remove(self.root, path),
                };
                done.map_err(Failure::System)
            })();
            match wrote {
                Ok(()) => written.done.push(index),
                Err(failure) => written.failed.push((index, failure)),
            }
            written.failed.is_empty() || !stop
        };
        let (mut there, mut go) = (Vec::new(), true);
        for (index, work) in self.works.iter().enumerate().filter(|(_, w)| w.writes()) {
            match &work.step.to {
                Some(to) => there.push((index, to.id.clone())),
                None => go = go && one(index, None),
            }
        }
        if go {
            let ids: Vec<String> = there.iter().map(|(_, id)| id.clone()).collect();
            read_blobs(&worktree.path, &ids, |at, bytes| {
                one(there[at].0, Some(&bytes))
            })?;
        }
        Ok(written)
    }

    /// Removes the empty folders where a file comes back.
    fn clear(&self, path: &str) -> std::io::Result<()> {
        if !matches!(files::look(self.root, path)?, Look::Folder) {
            return Ok(());
        }
        for entry in list_beneath(self.root, path, LISTED)?.0 {
            self.clear(&format!("{path}/{}", entry.name))?;
        }
        files::remove_folder(self.root, path)
    }
}

/// The name of the new file for `path` until it takes its place: known from the plan, so that
/// what a stop left is found again.
fn temporary(tag: &str, path: &str) -> String {
    let digest: String = sum(path.as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(".orcharness-{tag}-{digest}")
}

fn tag(backup: &str) -> &str {
    backup.get(..12).unwrap_or(backup)
}

impl Harness {
    /// The files to write for `asked` in the folder of `worktree`, or why none is: `None` when
    /// they were kept by the edit it takes back, and stay as they are. Writes nothing.
    pub(super) fn plan_in_place(
        &self,
        task_id: &str,
        worktree: &Worktree,
        events: &[Event],
        asked: &TurnChange,
    ) -> Result<Result<Option<Plan>, TurnHistoryRefused>, HarnessError> {
        if cfg!(not(unix)) {
            let reason = "this system has no way to write in your folder without following a link";
            return Ok(Err(missing(asked, reason)));
        }
        let mut protected = Vec::new();
        let steps = match source(events, asked) {
            Err(refused) => return Ok(Err(refused)),
            Ok(Source::Nothing) => return Ok(Ok(None)),
            Ok(Source::Planned(steps)) => steps,
            Ok(Source::Between(from, to)) => {
                if worktree.commit_of(&from).is_err() || worktree.commit_of(&to).is_err() {
                    let reason = "the files of this turn are gone from the history";
                    return Ok(Err(missing(asked, reason)));
                }
                let mut steps = Vec::new();
                for entry in worktree.entries_between(&from, &to)? {
                    match step(entry) {
                        Ok(step) => steps.push(step),
                        Err(path) => protected.push(path),
                    }
                }
                steps
            }
        };
        let paths: Vec<String> = steps.iter().map(|step| step.path.clone()).collect();
        let Some(mut works) = summed(worktree, steps)? else {
            let reason = "the files of this turn are gone from the history";
            return Ok(Err(missing(asked, reason)));
        };
        let mut changed = Vec::new();
        let mut safe = Vec::with_capacity(works.len());
        let mut perms = Vec::with_capacity(works.len());
        {
            let folder = Folder::new(&worktree.path, &works);
            for work in &works {
                let (at, perm) = folder.at(work)?;
                let path = &work.step.path;
                match at {
                    At::From => {}
                    At::Unsafe => protected.push(path.clone()),
                    At::To | At::Elsewhere => changed.push(path.clone()),
                }
                if at != At::Unsafe {
                    safe.push(path.clone());
                }
                perms.push(perm);
            }
        }
        // Git refuses to be asked about what is behind a link.
        protected.extend(worktree.set_aside(&safe)?);
        if !protected.is_empty() {
            protected.sort();
            protected.dedup();
            return Ok(Err(refused(
                asked,
                TurnHistoryRefusal::FilesProtected,
                "files of this turn are never written back in your folder (a link, a file that \
                 holds secrets, an ignored one, one Git stores in another form)",
                protected,
            )));
        }
        if !changed.is_empty() {
            return Ok(Err(refused(
                asked,
                TurnHistoryRefusal::FilesChanged,
                "these files are no longer as this turn left them",
                changed,
            )));
        }
        if let Some((before, after)) = around(events, asked.expected_turn) {
            let others = self.changed_by_others(task_id, events, (before.ts_ms, after.ts_ms))?;
            let shared: Vec<String> = paths.into_iter().filter(|p| others.contains(p)).collect();
            if !shared.is_empty() {
                return Ok(Err(refused(
                    asked,
                    TurnHistoryRefusal::FilesChanged,
                    "another session of this folder was changing these files during this turn",
                    shared,
                )));
            }
        }
        for (work, perm) in works.iter_mut().zip(perms) {
            work.step.perm = perm.or(work.step.perm);
        }
        Ok(Ok(Some(Plan(works))))
    }

    /// The files the cells of the other sessions of this folder changed while `during` ran:
    /// the checkpoints of a turn hold them too.
    fn changed_by_others(
        &self,
        task_id: &str,
        events: &[Event],
        during: (i64, i64),
    ) -> Result<BTreeSet<String>, HarnessError> {
        let history = |event: &Event| event.payload["gitDir"].as_str().map(str::to_owned);
        let mine = events
            .iter()
            .find(|e| e.kind == "task.created")
            .and_then(history);
        let created = self.journal.task_creations()?;
        let others: Vec<&str> = created
            .iter()
            .filter(|event| event.task_id != task_id && mine.is_some() && history(event) == mine)
            .map(|event| event.task_id.as_str())
            .collect();
        let mut found = BTreeSet::new();
        if others.is_empty() {
            return Ok(found);
        }
        let mut begun = std::collections::HashMap::new();
        for event in self
            .journal
            .task_kinds(&others, &["kernel.exec", "kernel.files"])?
        {
            let cell = (event.task_id.clone(), event.payload["toolId"].to_string());
            if event.kind == "kernel.exec" {
                begun.insert(cell, event.ts_ms);
                continue;
            }
            let began = begun.get(&cell).copied().unwrap_or(event.ts_ms);
            if event.ts_ms < during.0 || began > during.1 {
                continue;
            }
            let changes = event.payload["changes"].as_array().into_iter().flatten();
            found.extend(changes.filter_map(|c| c["path"].as_str().map(str::to_owned)));
        }
        Ok(found)
    }

    /// Carries out `plan`: `Some`, a file changed at the last moment, and those written before
    /// it are back as they were.
    pub(super) fn restore_in_place(
        &self,
        task: &mut Task,
        plan: Plan,
        edit: TurnEditState,
        asked: &TurnChange,
    ) -> Result<Option<TurnHistoryRefused>, HarnessError> {
        self.stop_rlm_jobs(task)?;
        // Nothing of the task writes in the folder any more; its variables describe files
        // that go back.
        task.kernel.shutdown();
        task.kernel.discard_state();
        task.last_tree = None;
        let (turn, way) = (
            edit.turn,
            if edit.reverted {
                "taken back"
            } else {
                "put back"
            },
        );
        let message = format!("orcharness {} · turn {turn} {way}", task.id);
        let backup = task
            .worktree
            .checkpoint(&format!("{message}: before"), &task.scratch)?;
        let works = plan.0;
        let sides: Vec<(String, Option<Side>)> = works
            .iter()
            .filter(|work| work.writes())
            .map(|work| {
                let side = work.step.to.as_ref().map(|to| Side {
                    mode: if to.exec { "100755" } else { "100644" }.into(),
                    id: to.id.clone(),
                });
                (work.step.path.clone(), side)
            })
            .collect();
        let tree = task
            .worktree
            .tree_with(&backup.commit, &sides, &task.scratch)?;
        let commit = task
            .worktree
            .commit_of_tree(&tree, &backup.commit, &message)?;
        let mut journaled = json!({ "turn": turn, "reverted": edit.reverted });
        if let Some(asked) = &edit.asked {
            let before = task.worktree.tree_of(&backup.commit)?;
            asked.journal(&mut journaled, TurnFilesEffect::Restored, &before, &tree);
        }
        let steps: Vec<&Step> = works.iter().map(|work| &work.step).collect();
        let base = &task.worktree.base;
        let intent = json!({
            "target": commit, "backup": backup.commit, "turn": null,
            "previousBase": base, "targetBase": base, "turnEdit": journaled, "plan": steps,
        });
        self.record(&task.id, None, "checkpoint.restore_started", intent.clone())?;
        let root = task.worktree.path.clone();
        let Written { done, failed } =
            Folder::new(&root, &works).write(&task.worktree, tag(&backup.commit), true)?;
        if let Some((index, failure)) = failed.into_iter().next() {
            let path = works[index].step.path.clone();
            // Back as they were, those written before it; one changed since stays.
            let back: Vec<Work> = done.iter().map(|i| works[*i].inverse()).collect();
            let undone =
                Folder::new(&root, &back).write(&task.worktree, tag(&backup.commit), false)?;
            let stuck: Vec<String> = undone
                .failed
                .iter()
                .filter(|(_, failure)| matches!(failure, Failure::System(_)))
                .map(|(index, _)| back[*index].step.path.clone())
                .collect();
            if !stuck.is_empty() {
                // The intent stays open: the next opening of the task finishes it.
                return Err(HarnessError::Restore(format!(
                    "{path} could not go back, nor {} be left as before; checkpoint {} keeps the \
                     folder, and reopening this task finishes the change",
                    stuck.join(", "),
                    super::short(&backup.commit)
                )));
            }
            let error = match &failure {
                Failure::Changed => format!("{path} changed during the restore"),
                Failure::System(error) => format!("{path}: {error}"),
            };
            self.record(
                &task.id,
                None,
                "checkpoint.restore_failed",
                json!({ "target": commit, "backup": backup.commit, "error": error }),
            )?;
            task.add_note(
                "The kernel restarted between turns: variables and imports of earlier cells are \
                 gone."
                    .into(),
            );
            return match failure {
                Failure::Changed => Ok(Some(refused(
                    asked,
                    TurnHistoryRefusal::FilesChanged,
                    "these files changed while they were going back",
                    vec![path],
                ))),
                Failure::System(_) => Err(HarnessError::Restore(format!(
                    "{error} (nothing was changed; checkpoint {} keeps the folder)",
                    super::short(&backup.commit)
                ))),
            };
        }
        task.worktree.advance_checkpoint(&commit, &backup.commit)?;
        let changes = task.worktree.diff(base, &commit)?;
        let note = note(edit.reverted, &[]);
        self.record_in_place(&task.id, &intent, &commit, json!(changes), &[], &note)?;
        task.add_note(note);
        Ok(None)
    }

    fn record_in_place(
        &self,
        task_id: &str,
        intent: &Value,
        commit: &str,
        changes: Value,
        left: &[String],
        note: &str,
    ) -> Result<(), HarnessError> {
        let steps: Vec<Step> = serde_json::from_value(intent["plan"].clone()).unwrap_or_default();
        let files: Vec<Value> = steps
            .iter()
            .filter(|step| step.from != step.to && !left.contains(&step.path))
            .map(|step| json!({ "status": step.status(), "path": step.path }))
            .collect();
        let mut payload = json!({
            "target": intent["target"], "turn": null, "backup": intent["backup"],
            "commit": commit, "files": files, "changes": changes, "kernelRestarted": true,
            "turnEdit": intent["turnEdit"], "plan": intent["plan"], "note": note,
        });
        if !left.is_empty() {
            payload["left"] = json!(left);
        }
        self.record(task_id, None, "checkpoint.restored", payload)?;
        Ok(())
    }

    /// Finishes a plan a stop cut, before anything else is done in the task: the files still
    /// as they were are written, those already written stay. One that is neither was changed
    /// by hand since: it is left as it is, and named.
    pub(super) fn settle_in_place(
        &self,
        task_id: &str,
        worktree: &Worktree,
        scratch: &Path,
        intent: &Value,
    ) -> Result<(), HarnessError> {
        let unreadable = || HarnessError::Restore("unreadable checkpoint.restore_started".into());
        let steps: Vec<Step> =
            serde_json::from_value(intent["plan"].clone()).map_err(|_| unreadable())?;
        let backup = intent["backup"].as_str().ok_or_else(unreadable)?;
        let mut left = BTreeSet::new();
        for step in &steps {
            let temporary = temporary(tag(backup), &step.path);
            if files::sweep(&worktree.path, &step.path, &temporary).is_err() {
                left.insert(step.path.clone());
            }
        }
        let Some(works) = summed(worktree, steps)? else {
            // Nothing can be finished: the session goes on from the folder as it is.
            self.record(
                task_id,
                None,
                "checkpoint.restore_failed",
                json!({
                    "target": intent["target"], "backup": backup,
                    "error": "the private history lost files of this turn",
                }),
            )?;
            return Ok(());
        };
        let mut todo = Vec::new();
        {
            let folder = Folder::new(&worktree.path, &works);
            for work in &works {
                match folder.at(work) {
                    Ok((At::To, _)) => {}
                    Ok((At::From, _)) => todo.push(work.clone()),
                    // Changed since, or not readable: a session must open whatever it holds.
                    Ok((At::Elsewhere | At::Unsafe, _)) | Err(_) => {
                        left.insert(work.step.path.clone());
                    }
                }
            }
        }
        let written = Folder::new(&worktree.path, &todo).write(worktree, tag(backup), false)?;
        left.extend(
            written
                .failed
                .iter()
                .map(|(index, _)| todo[*index].step.path.clone()),
        );
        let left: Vec<String> = left.into_iter().collect();
        let now = worktree.checkpoint(
            &format!("orcharness {task_id} · interrupted turn change settled"),
            scratch,
        )?;
        let mut intent = intent.clone();
        intent["turnEdit"]["treeAfter"] = json!(worktree.tree_of(&now.commit)?);
        let note = note(intent["turnEdit"]["reverted"] == true, &left);
        self.record_in_place(
            task_id,
            &intent,
            &now.commit,
            json!(now.changes),
            &left,
            &note,
        )
    }
}

fn note(reverted: bool, left: &[String]) -> String {
    let what = if reverted {
        "took back the last turn and goes on from before it. The files that turn had changed are \
         as they were before it"
    } else {
        "put a turn taken back before into the conversation again. The files it had changed are \
         as it left them"
    };
    let but = match left.is_empty() {
        true => String::new(),
        false => format!(
            ", but for {}, no longer as expected and left as they are",
            left.join(", ")
        ),
    };
    format!(
        "Between turns, the user {what}{but}; the rest of the task folder was not touched. The \
         kernel restarted: variables and imports of earlier cells are gone."
    )
}
