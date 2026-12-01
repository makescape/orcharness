//! `combine` (flag `plan.combine`): a node of a plan whose worker starts with the
//! changes of the nodes it comes after already applied, so that one worker brings
//! them together, runs the tests and leaves one change for the human to apply.
//!
//! - **Its starting tree**: the coordinator's folder frozen as for any worker (`F`),
//!   then each dependency's change merged three ways onto it, in the order of the
//!   plan, with `git merge-tree --write-tree` and `commit-tree` (`termorcharness_git`): no
//!   working copy, index or ref moves. The result (`C`) is the commit its worktree
//!   checks out.
//! - **Its base stays `F`**: `task.created.base`, so `result`, the changes view and
//!   « Appliquer au projet » all count from the coordinator's folder, and its one
//!   change holds the pieces and the integration work together.
//! - **A dependency's change** is what its own `result` shows: from its current base
//!   (`task_base`: moved by a rebase) to its last checkpoint, nothing when it has none. A dependency that combined itself
//!   is taken apart: its own dependencies first (each once, whoever needs it), then
//!   only what it changed on top of its combined commit. A diamond (`d` combines `b`
//!   and `c`, which both combine `a`) applies `a` once.
//! - **A conflict** never starts a worker on a partial tree: the node fails with the
//!   dependency and the paths (`plan.node`), and the nodes after it wait for good.
//! - **Taint**: a worker that combines a tainted dependency's change is tainted from
//!   creation, its source the worker of that dependency (`TaintSource::Worker`).
//!
//! What a start needs is read from the journals when the node is ready, and used only
//! if its task is created then: a node whose task exists already is never combined
//! again.
use super::replay::ReplayedPlan;
use crate::harness::{Harness, HarnessError};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashSet;
use termorcharness_git::{Change, Combination, CombineError, Worktree, COMBINE_MIN_GIT};
use termorcharness_store::journal::Event;

#[cfg(test)]
mod tests;

/// Conflicting paths kept in `plan.node` and told to the model.
const PATHS_LIMIT: usize = 20;

/// One change merged into a combining worker's start.
#[derive(Debug, Clone)]
struct Part {
    node: String,
    title: String,
    task: String,
    /// What the change starts from: the dependency's base, or the combined commit of a
    /// dependency that combined itself (only its own work is merged then).
    from: String,
    /// Its last checkpoint; `None` when it has none or it equals `from`.
    to: Option<String>,
    own: bool,
}

/// What a combining node starts from, read from the journals once it is ready.
#[derive(Debug)]
pub(in crate::harness) struct Combine {
    /// The changes to merge, in order, or why the node cannot combine.
    parts: Result<Vec<Part>, String>,
    /// Workers of combined dependencies whose context is tainted.
    pub(in crate::harness) tainted: Vec<String>,
    /// The dependency and paths of a conflict, for `plan.node`.
    conflict: RefCell<Option<Value>>,
}

/// The start [`Combine::build`] made.
pub(in crate::harness) struct Combined {
    /// The commit the worker's files start from.
    pub(in crate::harness) commit: String,
    /// For `task.created.worker.combine` and `worker.spawned.combine`.
    pub(in crate::harness) journal: Value,
}

impl Combine {
    /// A node that cannot combine: told when its start comes.
    pub(in crate::harness) fn refused(reason: String) -> Self {
        Self {
            parts: Err(reason),
            tainted: Vec::new(),
            conflict: RefCell::default(),
        }
    }

    /// The commit the worker starts from: `base` (the coordinator's frozen folder) with
    /// every part merged onto it, in the repository of `coordinator`.
    pub(in crate::harness) fn build(
        &self,
        coordinator: &Worktree,
        base: &str,
        label: &str,
    ) -> Result<Combined, String> {
        let parts = self.parts.as_ref().map_err(Clone::clone)?;
        let changes: Vec<Change> = parts
            .iter()
            .map(|part| Change {
                from: part.from.clone(),
                to: part.to.clone().unwrap_or_else(|| part.from.clone()),
                message: format!("termorcharness {label} · combinaison de {}", part.node),
            })
            .collect();
        let combination = coordinator.combine(base, &changes).map_err(|error| match error {
            CombineError::GitTooOld { found } => format!(
                "combine: {found} cannot merge changes without a working copy; git {}.{} or newer is \
needed. Tell the user to update git, then to start this task again",
                COMBINE_MIN_GIT.0, COMBINE_MIN_GIT.1
            ),
            CombineError::Missing(commit) => {
                let node = parts
                    .iter()
                    .find(|p| p.from == commit || p.to.as_deref() == Some(commit.as_str()))
                    .map_or_else(|| "the coordinator".to_owned(), |p| format!("`{}`", p.node));
                format!("combine: the commit {commit} of {node} is not in the repository any more")
            }
            CombineError::Git(error) => format!("combine: git failed: {error}"),
            CombineError::Attachments => "combine: a change contains harness attachment files".into(),
        })?;
        let (commit, applied) = match combination {
            Combination::Combined { commit, applied } => (commit, applied),
            Combination::Conflict { index, paths } => {
                let part = &parts[index];
                let more = paths.len().saturating_sub(PATHS_LIMIT);
                let shown: Vec<String> = paths.iter().take(PATHS_LIMIT).cloned().collect();
                *self.conflict.borrow_mut() = Some(json!({
                    "node": part.node, "task": part.task, "paths": shown, "more": more,
                }));
                let before: Vec<&str> = parts[..index].iter().map(|p| p.node.as_str()).collect();
                let against = match before.is_empty() {
                    true => "your working directory".to_owned(),
                    false => format!("your working directory and {}", before.join(", ")),
                };
                let mut listed = shown.join(", ");
                if more > 0 {
                    listed += &format!(" and {more} more");
                }
                return Err(format!(
                    "combine: the change of `{}` conflicts with {against} on: {listed}. No worker started \
for this task, and the tasks after it do not start",
                    part.node
                ));
            }
        };
        let merged: Vec<Value> = parts
            .iter()
            .zip(&applied)
            .map(|(part, applied)| {
                json!({
                    "node": part.node, "task": part.task, "from": part.from, "to": part.to,
                    "part": if part.own { "own" } else { "whole" }, "applied": applied,
                })
            })
            .collect();
        Ok(Combined {
            journal: json!({ "base": base, "commit": commit, "merged": merged }),
            commit,
        })
    }

    /// The dependency and paths of the conflict that stopped [`Self::build`], if one did.
    pub(in crate::harness) fn conflict(&self) -> Option<Value> {
        self.conflict.borrow().clone()
    }

    /// What the worker reads after its prompt: what its copy already holds.
    pub(in crate::harness) fn note(&self) -> String {
        let Ok(parts) = &self.parts else {
            return String::new();
        };
        let lines: Vec<String> = parts
            .iter()
            .map(|part| {
                let change = match &part.to {
                    Some(to) => format!("`git diff {} {to}`", part.from),
                    None => "no change".to_owned(),
                };
                let own = match part.own {
                    true => " (its own work, on top of what it combined)",
                    false => "",
                };
                format!("- {} · {}{own}: {change}", part.node, part.title)
            })
            .collect();
        format!(
            "This task brings together the work of other tasks of the same plan, done by other workers. \
Their changes are already applied in your copy, on top of the coordinator's working directory, in this order:\n{}\n\
Check that they fit together, run the tests and fix what does not work. Your change, as the user will apply it, \
holds theirs and yours.",
            lines.join("\n")
        )
    }
}

impl Harness {
    /// All accepted changes of an automatic plan, with shared dependencies once.
    pub(super) fn combine_all(&self, plan: &ReplayedPlan) -> Result<Combine, HarnessError> {
        let mut parts = Vec::new();
        let mut tainted = Vec::new();
        let mut seen = HashSet::new();
        let mut walk = Walk {
            harness: self,
            plan,
            parts: &mut parts,
            tainted: &mut tainted,
            seen: &mut seen,
        };
        let mut failure = None;
        for index in 0..plan.view.nodes.len() {
            if let Err(reason) = walk.node(index)? {
                failure = Some(reason);
                break;
            }
        }
        Ok(Combine {
            parts: failure.map_or(Ok(parts), Err),
            tainted,
            conflict: RefCell::default(),
        })
    }

    /// What node `i` of `plan` combines, from the journals of the workers it comes after.
    pub(super) fn combine_of(
        &self,
        plan: &ReplayedPlan,
        i: usize,
    ) -> Result<Combine, HarnessError> {
        let mut parts = Vec::new();
        let mut tainted = Vec::new();
        let mut seen = HashSet::new();
        let mut walk = Walk {
            harness: self,
            plan,
            parts: &mut parts,
            tainted: &mut tainted,
            seen: &mut seen,
        };
        let parts = match walk.after(i) {
            Ok(Ok(())) => Ok(parts),
            Ok(Err(reason)) => Err(reason),
            Err(error) => return Err(error),
        };
        Ok(Combine {
            parts,
            tainted,
            conflict: RefCell::default(),
        })
    }
}

/// The parts of a combining node, each dependency once.
struct Walk<'a> {
    harness: &'a Harness,
    plan: &'a ReplayedPlan,
    parts: &'a mut Vec<Part>,
    tainted: &'a mut Vec<String>,
    seen: &'a mut HashSet<String>,
}

type Walked = Result<Result<(), String>, HarnessError>;

impl Walk<'_> {
    /// The dependencies of node `i`, in the order the plan declares them.
    fn after(&mut self, i: usize) -> Walked {
        let plan = self.plan;
        let after = &plan.view.nodes[i].node.after;
        for (j, view) in plan.view.nodes.iter().enumerate() {
            if after.contains(&view.node.id) {
                if let Err(reason) = self.node(j)? {
                    return Ok(Err(reason));
                }
            }
        }
        Ok(Ok(()))
    }

    fn node(&mut self, j: usize) -> Walked {
        let plan = self.plan;
        let view = &plan.view.nodes[j];
        let id = &view.node.id;
        if plan.automatic.is_some() && !plan.accepted.contains_key(id) {
            return Ok(Err(format!(
                "combine: `{id}` has no accepted checkpoint for this automatic plan"
            )));
        }
        if !self.seen.insert(id.clone()) {
            return Ok(Ok(()));
        }
        let Some(task) = view.task.clone() else {
            return Ok(Err(format!("combine: `{id}` has no worker")));
        };
        let events = self.harness.journal.task_events(&task)?;
        if events.iter().any(|e| e.kind == "task.tainted") && !self.tainted.contains(&task) {
            self.tainted.push(task.clone());
        }
        let Some(created) = events.iter().find(|e| e.kind == "task.created") else {
            return Ok(Err(format!(
                "combine: the worker {task} of `{id}` is not in the journal"
            )));
        };
        // Its current base, as its `result` reads it: `task.created.base`, unless a
        // rebase (or a restore across one) moved it since.
        let base = match plan.accepted.get(id) {
            Some(accepted) => Some(accepted.base.clone()),
            None => crate::harness::rebase::task_base(&events),
        };
        let Some(base) = base else {
            return Ok(Err(format!(
                "combine: the worker {task} of `{id}` has no base"
            )));
        };
        let rebased = created.payload["base"].as_str() != Some(base.as_str());
        let last = match plan.accepted.get(id) {
            Some(accepted) => Some(accepted.commit.clone()),
            None => last_checkpoint(&events),
        };
        // Nothing to apply, as its own `result` and apply show: journaled, a no-op.
        let Some(last) = last.filter(|last| *last != base) else {
            self.parts.push(Part {
                node: id.clone(),
                title: view.node.title.clone(),
                task,
                from: base,
                to: None,
                own: false,
            });
            return Ok(Ok(()));
        };
        let combined = created.payload["worker"]["combine"]["commit"].as_str();
        let from = match (view.node.combine, combined) {
            // A rebased combiner's checkpoint no longer sits on its combined commit:
            // taken whole from its new base (pieces already in the tree merge cleanly).
            _ if rebased => base,
            (false, _) => base,
            (true, Some(combined)) => {
                // Its dependencies first, once each: then only its own work on top.
                if let Err(reason) = self.after(j)? {
                    return Ok(Err(reason));
                }
                combined.to_owned()
            }
            (true, None) => {
                return Ok(Err(format!(
                    "combine: the worker {task} of `{id}` does not say what it combined"
                )))
            }
        };
        let to = Some(last).filter(|last| *last != from);
        self.parts.push(Part {
            node: id.clone(),
            title: view.node.title.clone(),
            task,
            from,
            to,
            own: view.node.combine && !rebased,
        });
        Ok(Ok(()))
    }
}

/// The last checkpoint a worker's journal names, as `result` reads it: a rebase's
/// commit counts as one.
fn last_checkpoint(events: &[Event]) -> Option<String> {
    events
        .iter()
        .rev()
        .filter(|e| e.kind == "checkpoint.created" || e.kind == "task.rebased")
        .find_map(|e| e.payload["commit"].as_str())
        .map(str::to_owned)
}
