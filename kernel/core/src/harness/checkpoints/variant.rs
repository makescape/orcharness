//! A new task that goes on from a message of another one (`variantForkProtocol`): the turns
//! before that message, and either the files of that moment or a copy of the current ones.
//!
//! It is a [`super::fork`] a client can ask for again: `task.fork_started` on the source names
//! the variant before anything is made, `task.forked` once it is whole. The same request then
//! finds its variant, finishes one a stop of the application cut, and never makes a second
//! one. The source is only read: its folder, its refs and its conversation stay as they are.
//! One in the user's own folder gives its files to a copy beside it ([`super::copy`]).

use super::fork::Origin;
use super::history::{
    in_user_folder, prompt_of, running_reason, turns, RequestKey, TurnFilesEffect, TurnRef,
};
use super::restore::{before_turn, pending_restore};
use super::{resolve, Copy, Known};
use crate::harness::placement::remove_session_folder;
use crate::harness::resume::variant_recap;
use crate::harness::taint::Taint;
use crate::harness::{Harness, HarnessError, KernelPython};
use orcharness_kernel_git::Worktree;
use orcharness_kernel_store::journal::{Event, JournalError};
use orcharness_kernel_store::turn_edits::TurnEdits;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The files a variant starts with, as asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariantFiles {
    /// A copy of the source's current files. In a worktree, the files git does not track
    /// there are copied only when named.
    Keep {
        /// Paths relative to the source's folder.
        untracked: Vec<String>,
    },
    /// The files just before the message it goes back to.
    FromPoint,
}

/// The variant asked for.
#[derive(Debug, Clone)]
pub struct VariantFork {
    /// The new task.
    pub task_id: String,
    /// The last turn it keeps, 0 for none.
    pub anchor_turn: u32,
    /// Its files.
    pub files: VariantFiles,
    /// Names the request.
    pub key: RequestKey,
}

/// What was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantReceipt {
    /// The new task, closed until its first message.
    pub task_id: String,
    /// The task it comes from.
    pub source: String,
    /// The last turn kept, 0 for none.
    pub anchor_turn: u32,
    /// The turns kept, in order.
    pub prefix: Vec<TurnRef>,
    /// `Kept`: a copy of the source's files as they were then.
    pub files: TurnFilesEffect,
    /// The commit its files start from.
    pub checkpoint: String,
    /// The Git tree of these files.
    pub tree: String,
    /// The untracked files copied, as asked.
    pub copied: Vec<String>,
    /// The untracked files that stay in the source alone.
    pub left_out: Vec<String>,
    /// The project of a worktree, or the folder of a session without a project.
    pub repo: PathBuf,
    /// It works in a worktree.
    pub worktree: bool,
    /// Where it works, for a copy made beside the user's repository.
    pub folder: Option<PathBuf>,
}

/// What became of the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariantOutcome {
    /// The variant is there, made now or by the same request before.
    Done(Box<VariantReceipt>),
    /// Nothing was made.
    Refused(VariantRefusal, String),
}

/// Why nothing was made; the host adds that of a source it holds for something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantRefusal {
    /// A turn of the source runs, or an accepted message waits.
    TurnRunning,
    /// The source's conversation has no such turn.
    AnchorUnknown,
    /// The source works in a folder of the user that no copy can start from: in no Git
    /// repository, or in one that a session may have made.
    NoRepository,
    /// That repository has no commit yet.
    NoCommit,
    /// The files of the point are gone.
    CheckpointMissing,
    /// The source's folder is gone: only the files of a point remain.
    SourceMissing,
    /// A file named is not an untracked file of the source any more.
    UntrackedChanged,
    /// Another task has this id.
    TaskExists,
    /// The variant was made, then deleted.
    VariantDeleted,
}

/// What became of the variant a key names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariantLookup {
    /// It is there.
    Done(Box<VariantReceipt>),
    /// Begun, its end not journaled.
    Pending,
    /// Made, then deleted.
    Deleted,
    /// No request has this key.
    None,
}

/// The point of the source a variant goes back to.
struct Point {
    /// The turns kept.
    prefix: Vec<u32>,
    /// The turn left out first, if any.
    next: Option<u32>,
    /// The last event that counts.
    seq: i64,
}

impl Point {
    fn of(events: &[Event], anchor: u32) -> Option<Self> {
        let kept = turns(events, &TurnEdits::read(events));
        let count = match anchor {
            0 => 0,
            anchor => kept.iter().position(|turn| *turn == anchor)? + 1,
        };
        let next = kept.get(count).copied();
        let started = next.and_then(|turn| {
            events
                .iter()
                .find(|event| event.kind == "turn.started" && event.turn == Some(turn))
        });
        Some(Self {
            prefix: kept[..count].to_vec(),
            next,
            seq: match started {
                Some(event) => event.seq - 1,
                None => events.last()?.seq,
            },
        })
    }

    /// The files just before the message left out first, or as the last turn kept left them.
    fn files(&self, events: &[Event]) -> Result<Known, HarnessError> {
        match (self.next, self.prefix.last()) {
            (Some(next), _) => before_turn(events, next),
            (None, Some(turn)) => resolve(events, &turn.to_string()),
            (None, None) => resolve(events, "base"),
        }
    }

    /// The journal of the turns kept, and of nothing after them.
    fn journal(&self, events: &[Event]) -> Vec<Event> {
        let known = Known {
            commit: String::new(),
            turn: None,
            seq: self.seq,
        };
        let mut until = known.journal_until(events);
        until.retain(|event| event.turn.is_none_or(|turn| self.prefix.contains(&turn)));
        until
    }
}

type Refused = (VariantRefusal, String);

impl Harness {
    /// Makes the variant `asked` of `source`, then closes it: its first message reopens it,
    /// and its engine starts from the recap of the turns kept. No turn of the source runs.
    pub fn fork_variant(
        &self,
        source: &str,
        asked: &VariantFork,
    ) -> Result<VariantOutcome, HarnessError> {
        let events = self.known_task(source)?;
        let named = |kind: &str| variant_event(&events, kind, &asked.key.key_digest);
        let begun = named("task.fork_started");
        for event in [named("task.forked"), begun].into_iter().flatten() {
            if event.payload["variant"]["requestDigest"] != asked.key.request_digest.as_str() {
                return Err(JournalError::IdempotencyConflict.into());
            }
        }
        if named("task.forked").is_some() {
            return Ok(
                match self.lookup_variant(&events, source, &asked.key.key_digest)? {
                    VariantLookup::Done(receipt) => VariantOutcome::Done(receipt),
                    _ => VariantOutcome::Refused(
                        VariantRefusal::VariantDeleted,
                        "this variant was made, then deleted: ask for a new one".into(),
                    ),
                },
            );
        }
        let python = self.preflight(&asked.task_id)?;
        let created = created(&events);
        let existing = self.journal.task_events(&asked.task_id)?;
        let mine = existing.iter().any(|event| {
            event.kind == "task.created"
                && event.payload["forkedFrom"]["variant"] == asked.key.key_digest.as_str()
        });
        match begun {
            // Made whole but for the source's word: its taint may not have been told.
            Some(begun) if mine => {
                let read = tainting(&events, begun);
                self.record_fork_taint(&Taint::journaled(&read), source, &asked.task_id)?;
                let intent = begun.payload.clone();
                return self.variant_made(source, &asked.key, intent);
            }
            // Cut before the new task was journaled: what it left is of no task.
            Some(begun) if existing.is_empty() => {
                self.clear_cut_variant(created, &begun.payload, &asked.task_id)?;
            }
            _ if !existing.is_empty() || self.folder_taken(&asked.task_id) => {
                return Ok(VariantOutcome::Refused(
                    VariantRefusal::TaskExists,
                    format!("task {} already exists", asked.task_id),
                ));
            }
            _ => {}
        }
        match self.select_variant(source, &events, created, asked)? {
            Err((code, reason)) => Ok(VariantOutcome::Refused(code, reason)),
            Ok((point, intent)) => {
                self.make_variant(source, &events, &point, intent, asked, python)
            }
        }
    }

    /// What became of the variant of `source` a key names.
    pub fn variant(&self, source: &str, key_digest: &str) -> Result<VariantLookup, HarnessError> {
        self.lookup_variant(&self.known_task(source)?, source, key_digest)
    }

    /// The point and the files of the variant, as `task.fork_started` keeps them. Reads the
    /// source's folder; writes nothing but Git objects no ref holds yet.
    fn select_variant(
        &self,
        source: &str,
        events: &[Event],
        created: &Value,
        asked: &VariantFork,
    ) -> Result<Result<(Point, Value), Refused>, HarnessError> {
        let refuse = |code, reason: &str| Ok(Err((code, reason.to_owned())));
        // Cut by a stop of the application, the last turn runs no more: it can be read.
        let cut = self.cut_turn(source, events)?;
        if let Some(reason) = running_reason(events, cut.as_ref()) {
            return Ok(Err((VariantRefusal::TurnRunning, reason)));
        }
        if pending_restore(events).is_some() {
            return Err(HarnessError::Fork(
                "a return of the source to a checkpoint was cut: reopen the source first".into(),
            ));
        }
        let Some(point) = Point::of(events, asked.anchor_turn) else {
            return Ok(Err((
                VariantRefusal::AnchorUnknown,
                format!("the conversation has no turn {}", asked.anchor_turn),
            )));
        };
        if in_user_folder(&self.config.data_dir, events) {
            let known = point.files(events).ok();
            let at = known.as_ref().map(|known| known.commit.as_str());
            let (copy, files) = match self.select_copy(source, created, asked, at)? {
                Ok(selected) => selected,
                Err(refused) => return Ok(Err(refused)),
            };
            if copy.taken() {
                return Ok(Err((
                    VariantRefusal::TaskExists,
                    format!("the folder of a copy for {} already exists", asked.task_id),
                )));
            }
            let copied = match &asked.files {
                VariantFiles::Keep { untracked } => {
                    let left = |path: &&String| !files.left_out.contains(path);
                    untracked.iter().filter(left).cloned().collect()
                }
                VariantFiles::FromPoint => Vec::new(),
            };
            let mut intent = intent(
                asked,
                &point,
                files.commit,
                &files.tree,
                copied,
                files.left_out,
            );
            intent["variant"]["copy"] = json!(copy);
            return Ok(Ok((point, intent)));
        }
        let text = |name: &str| created[name].as_str().unwrap_or_default();
        let (repo, folder) = (Path::new(text("repo")), Path::new(text("worktree")));
        let git_dir = Some(text("gitDir")).filter(|dir| !dir.is_empty());
        let (commit, copied, left_out) = match &asked.files {
            VariantFiles::FromPoint => {
                let Ok(known) = point.files(events) else {
                    return refuse(VariantRefusal::CheckpointMissing, POINT_GONE);
                };
                (known.commit, Vec::new(), Vec::new())
            }
            VariantFiles::Keep { untracked } => {
                if !folder.is_dir() {
                    return refuse(
                        VariantRefusal::SourceMissing,
                        "the folder of this session is gone: a variant can only start from the \
                         files of a point of the conversation",
                    );
                }
                let base = crate::harness::rebase::task_base(events).unwrap_or_default();
                let (worktree, present) = match git_dir {
                    // No repository of the user's there: every file goes.
                    Some(dir) => (
                        Worktree::reopen_in_place(folder, Path::new(dir), source, &base)?,
                        Vec::new(),
                    ),
                    None => {
                        let worktree = Worktree::reopen(repo, folder, source, &base)?;
                        let present = worktree.untracked()?;
                        (worktree, present)
                    }
                };
                if let Some(gone) = untracked.iter().find(|path| !present.contains(path)) {
                    return Ok(Err((
                        VariantRefusal::UntrackedChanged,
                        format!("{gone} is not an untracked file of this session any more"),
                    )));
                }
                let (copied, left_out): (Vec<_>, Vec<_>) = present
                    .into_iter()
                    .partition(|path| untracked.contains(path));
                let commit = worktree.freeze_without(
                    &left_out,
                    &format!("orcharness {} · files of {source}", asked.task_id),
                    &self.scratch(&asked.task_id)?,
                )?;
                (commit, copied, left_out)
            }
        };
        let spec = format!("{commit}^{{tree}}");
        let tree = orcharness_kernel_git::read_history(
            if git_dir.is_some() { folder } else { repo },
            git_dir.map(Path::new),
            &["rev-parse", "--verify", "--end-of-options", &spec],
        );
        let Ok(tree) = tree else {
            return refuse(VariantRefusal::CheckpointMissing, POINT_GONE);
        };
        let intent = intent(asked, &point, commit, tree.trim(), copied, left_out);
        Ok(Ok((point, intent)))
    }

    fn make_variant(
        &self,
        source: &str,
        events: &[Event],
        point: &Point,
        intent: Value,
        asked: &VariantFork,
        python: KernelPython,
    ) -> Result<VariantOutcome, HarnessError> {
        let begun = self.record(source, None, "task.fork_started", intent.clone())?;
        let known = Known {
            commit: intent["checkpoint"].as_str().unwrap_or_default().into(),
            turn: Some(asked.anchor_turn),
            seq: point.seq,
        };
        let kept = matches!(asked.files, VariantFiles::Keep { .. });
        let recap = variant_recap(
            crate::harness::fresh::fork(events, &point.journal(events)),
            source,
            asked.anchor_turn,
            kept,
        );
        let mut forked_from = json!({
            "task": source, "checkpoint": known.commit, "turn": known.turn, "before": point.next,
            "recap": recap, "variant": asked.key.key_digest,
        });
        let copy = Copy::of(&intent["variant"]);
        if copy.is_some() {
            forked_from["copy"] = json!(copy);
        }
        let origin = Origin {
            source,
            events,
            created: created(events),
            known: &known,
            read: &tainting(events, &begun),
            copy: copy.as_ref(),
        };
        let task = match self.fork_from(origin, forked_from, &asked.task_id, python) {
            Ok(task) => task,
            Err(error) => {
                // Beside the user's repository, nothing stays of a variant that is not there.
                // What cannot go now is cleared by the same request, asked again.
                if let Some(copy) = &copy {
                    if self.journal.task_events(&asked.task_id)?.is_empty() {
                        let _ = self.clear_cut_copy(copy);
                    }
                }
                return Err(error);
            }
        };
        self.close_task(task)?;
        self.variant_made(source, &asked.key, intent)
    }

    /// The source says the variant is whole: from here the same request reads it back.
    fn variant_made(
        &self,
        source: &str,
        key: &RequestKey,
        intent: Value,
    ) -> Result<VariantOutcome, HarnessError> {
        self.record(source, None, "task.forked", intent)?;
        let events = self.journal.task_events(source)?;
        match self.lookup_variant(&events, source, &key.key_digest)? {
            VariantLookup::Done(receipt) => Ok(VariantOutcome::Done(receipt)),
            _ => Err(HarnessError::Fork("the variant left no receipt".into())),
        }
    }

    fn lookup_variant(
        &self,
        events: &[Event],
        source: &str,
        key_digest: &str,
    ) -> Result<VariantLookup, HarnessError> {
        let Some(forked) = variant_event(events, "task.forked", key_digest) else {
            return Ok(
                match variant_event(events, "task.fork_started", key_digest) {
                    Some(_) => VariantLookup::Pending,
                    None => VariantLookup::None,
                },
            );
        };
        let unreadable = || HarnessError::Fork("the receipt of this variant is unreadable".into());
        let p = &forked.payload;
        let task_id = p["to"].as_str().ok_or_else(unreadable)?;
        if self.journal.task_events(task_id)?.is_empty() {
            return Ok(VariantLookup::Deleted);
        }
        let list = |name: &str| -> Vec<String> {
            serde_json::from_value(p["variant"][name].clone()).unwrap_or_default()
        };
        let anchor_turn = p["turn"]
            .as_u64()
            .and_then(|turn| u32::try_from(turn).ok())
            .ok_or_else(unreadable)?;
        // As the conversation was then: a turn may have been taken back since.
        let then: Vec<Event> = events
            .iter()
            .filter(|event| event.seq <= forked.seq)
            .cloned()
            .collect();
        let point = Point::of(&then, anchor_turn).ok_or_else(unreadable)?;
        let created = created(events);
        let copy = Copy::of(&p["variant"]);
        let worktree = created["gitDir"].as_str().is_none_or(str::is_empty);
        Ok(VariantLookup::Done(Box::new(VariantReceipt {
            task_id: task_id.to_owned(),
            source: source.to_owned(),
            anchor_turn,
            prefix: point
                .prefix
                .iter()
                .map(|&turn| TurnRef {
                    turn,
                    prompt: prompt_of(events, turn).unwrap_or_default().to_owned(),
                })
                .collect(),
            files: if p["variant"]["files"] == KEPT {
                TurnFilesEffect::Kept
            } else {
                TurnFilesEffect::Restored
            },
            checkpoint: p["checkpoint"].as_str().ok_or_else(unreadable)?.to_owned(),
            tree: p["variant"]["tree"]
                .as_str()
                .ok_or_else(unreadable)?
                .to_owned(),
            copied: list("copied"),
            left_out: list("leftOut"),
            repo: match &copy {
                Some(copy) => copy.checkout.clone(),
                None if worktree => created["repo"].as_str().ok_or_else(unreadable)?.into(),
                None => self.config.data_dir.join("sessions").join(task_id),
            },
            worktree: worktree || copy.is_some(),
            folder: copy.map(|copy| copy.folder),
        })))
    }

    fn folder_taken(&self, task_id: &str) -> bool {
        ["worktrees", "sessions"]
            .iter()
            .any(|kind| self.config.data_dir.join(kind).join(task_id).exists())
    }

    /// Removes what a variant cut while it was made left on disk. No task owns it: the
    /// journal has none of this id, and the id was free when the variant was begun.
    fn clear_cut_variant(
        &self,
        created: &Value,
        intent: &Value,
        task_id: &str,
    ) -> Result<(), HarnessError> {
        let data = &self.config.data_dir;
        if let Some(copy) = Copy::of(&intent["variant"]) {
            return self.clear_cut_copy(&copy);
        }
        if created["gitDir"].as_str().is_none_or(str::is_empty) {
            let repo = Path::new(created["repo"].as_str().unwrap_or_default());
            let path = data.join("worktrees").join(task_id);
            orcharness_kernel_git::remove_task(repo, &path, task_id)?;
            return Ok(());
        }
        remove_session_folder(data, task_id).map_err(HarnessError::Fork)
    }
}

const KEPT: &str = "kept";
pub(super) const POINT_GONE: &str =
    "the files of that point of the conversation are gone: a variant can \
    only start from a copy of the current ones";

/// What the source says before anything is made, and again once it is.
fn intent(
    asked: &VariantFork,
    point: &Point,
    commit: String,
    tree: &str,
    copied: Vec<String>,
    left_out: Vec<String>,
) -> Value {
    json!({
        "to": asked.task_id, "checkpoint": commit, "turn": asked.anchor_turn, "before": point.next,
        "variant": {
            "idempotencyKeyDigest": asked.key.key_digest,
            "requestDigest": asked.key.request_digest,
            "files": match asked.files {
                VariantFiles::Keep { .. } => KEPT,
                VariantFiles::FromPoint => "from_point",
            },
            "tree": tree, "copied": copied, "leftOut": left_out, "through": point.seq,
        },
    })
}

fn created(events: &[Event]) -> &Value {
    events
        .iter()
        .find(|event| event.kind == "task.created")
        .map_or(&Value::Null, |event| &event.payload)
}

fn variant_event<'a>(events: &'a [Event], kind: &str, key_digest: &str) -> Option<&'a Event> {
    events.iter().rev().find(|event| {
        event.kind == kind && event.payload["variant"]["idempotencyKeyDigest"] == key_digest
    })
}

/// What a variant may have read of its source: all of it when it copies the current files,
/// which any turn may have written.
fn tainting(events: &[Event], begun: &Event) -> Vec<Event> {
    let variant = &begun.payload["variant"];
    let through = match variant["files"] == KEPT {
        true => None,
        false => variant["through"].as_i64(),
    };
    events
        .iter()
        .filter(|event| through.is_none_or(|seq| event.seq <= seq))
        .cloned()
        .collect()
}
