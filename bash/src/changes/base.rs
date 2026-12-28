//! What the changes of a session are compared with: the commit it started from, so that what it
//! commits stays in view, less what came from elsewhere since.
//!
//! The folder is the user's too: a `git pull`, another branch or a rebase bring commits that the
//! session did not make. The moves of `HEAD` that Git notes (its reflog) tell those made here from
//! the others. From `HEAD` down, the first commit that was not made here since the start is the
//! base. Where that is not one commit, or nothing tells, the base is `HEAD` and the answer says
//! that it is partial: the work of others never passes for the session's.

use super::{capture, git, head, in_no_repository};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

/// A history longer than this, in bytes of its list, is not told apart.
const MOST: usize = 32 << 20;
/// Moves of `HEAD` read, the last ones.
const MOVES: &str = "--max-count=10000";
/// Points that Git compares at once.
const POINTS: usize = 100;

/// Where the repository of a session's folder stood at its first message, kept in its record.
#[derive(Clone, Debug, PartialEq)]
pub struct Start {
    /// Its `HEAD`; empty: no commit yet, or an empty folder. None: files in no repository. One
    /// made since says nothing of whose they are.
    commit: Option<String>,
    at_ms: u64,
}

/// What to compare with.
#[derive(Debug, PartialEq)]
pub struct Base {
    /// Empty: nothing, every file is new.
    pub commit: String,
    /// It does not show all that the session did.
    pub partial: bool,
}

/// A commit, with what a rebase or an amend keeps of it.
struct Commit {
    id: String,
    /// When its author wrote it, who they are and its title.
    author: String,
    parents: Vec<String>,
}

/// A move of `HEAD`.
struct Move {
    to: String,
    /// In seconds, as Git notes it.
    at: u64,
    what: String,
}

impl Move {
    /// It made the commit it names, here. None: words of a program that is not Git.
    fn made(&self) -> Option<bool> {
        let (action, told) = self.what.split_once(": ").unwrap_or((&self.what, ""));
        // `rebase (pick)`, `pull --rebase (start)`.
        let step = action.rsplit_once('(').map(|(_, step)| step);
        let moved = matches!(step, Some("start)" | "finish)" | "abort)" | "reset)"))
            || told.starts_with("returning to ")
            || told.eq_ignore_ascii_case("fast-forward")
            || told.starts_with("Fast-forward (");
        match action.split(' ').next()? {
            "commit" => Some(true),
            "cherry-pick" | "revert" | "am" | "merge" | "pull" | "rebase" => Some(!moved),
            "checkout" | "reset" | "clone" | "initial" | "Branch" => Some(false),
            _ => None,
        }
    }
}

/// The commits of `list` reached from `head` through those of `made` alone, and where they stop:
/// commits of the list that are not made here, and commits out of it.
fn walk<'l>(
    list: &'l [Commit],
    head: &'l str,
    made: &HashSet<&str>,
) -> (HashSet<&'l str>, BTreeSet<&'l str>, BTreeSet<&'l str>) {
    let listed: HashSet<&str> = list.iter().map(|commit| &*commit.id).collect();
    let (mut own, mut inside) = (HashSet::new(), BTreeSet::new());
    let mut reached = HashSet::from([head]);
    // A commit comes before its parents.
    for commit in list {
        if !reached.contains(&*commit.id) {
            continue;
        }
        if made.contains(&*commit.id) {
            own.insert(&*commit.id);
            reached.extend(commit.parents.iter().map(String::as_str));
        } else {
            inside.insert(&*commit.id);
        }
    }
    let outside = reached.into_iter().filter(|id| !listed.contains(id));
    (own, inside, outside.collect())
}

impl Start {
    /// Of a session that starts in `folder` at `at_ms`. None: Git does not say where it stands.
    pub fn of(folder: &Path, at_ms: u64) -> Option<Self> {
        let commit = match in_no_repository(folder) {
            true => {
                let mut files = std::fs::read_dir(folder).ok()?;
                files.next().is_none().then(String::new)
            }
            false => Some(match head(folder).ok()? {
                Some(head) => head,
                // On a branch without a commit, which is not a repository that Git refuses.
                None => {
                    let branch = git(folder).args(["symbolic-ref", "-q", "HEAD"]).output();
                    branch
                        .is_ok_and(|output| output.status.success())
                        .then(String::new)?
                }
            }),
        };
        Some(Self { commit, at_ms })
    }

    /// Of a session in a worktree made at `commit`.
    pub fn at(commit: &str, at_ms: u64) -> Self {
        Self {
            commit: Some(commit.to_owned()),
            at_ms,
        }
    }

    pub fn record(&self) -> Value {
        json!({"commit": self.commit, "atMs": self.at_ms})
    }

    pub fn recorded(record: &Value) -> Option<Self> {
        Some(Self {
            at_ms: record["atMs"].as_u64()?,
            commit: record["commit"].as_str().map(str::to_owned),
        })
    }

    /// The base of the changes at `root`, whose `HEAD` is `head`.
    pub fn base(&self, root: &Path, head: &str) -> Base {
        let found = self.found(root, head);
        found.unwrap_or_else(|| Base {
            commit: head.to_owned(),
            partial: true,
        })
    }

    /// None: nothing tells the session's commits from the others, or Git does not answer.
    fn found(&self, root: &Path, head: &str) -> Option<Base> {
        let start = self.commit.as_deref()?;
        let from = |commit: &str, partial| {
            let commit = commit.to_owned();
            Some(Base { commit, partial })
        };
        if start == head {
            return from(head, false);
        }
        if !start.is_empty() {
            let mut there = git(root);
            there.args(["cat-file", "-e", &format!("{start}^{{commit}}")]);
            there.status().ok().filter(|status| status.success())?;
        }
        let moves = moves(root)?;
        // Else they are not noted here.
        moves.first().filter(|last| last.to == head)?;
        let at = self.at_ms / 1000;
        let since = moves
            .iter()
            .position(|to| to.to == start && to.at <= at)
            .unwrap_or_else(|| moves.iter().take_while(|to| to.at >= at).count());
        let since = &moves[..since];
        let list = commits(root, head, start)?;
        let made = since.iter().filter(|to| to.made() == Some(true));
        let made: HashSet<&str> = made.map(|to| &*to.to).collect();
        let (mut own, mut inside, mut outside) = walk(&list, head, &made);
        if inside.is_empty() {
            // Nothing from elsewhere. The start is not below once it was amended, or left for an
            // older commit, on another branch.
            let older = outside.first().copied();
            let older = older.filter(|_| !start.is_empty() && !outside.contains(start));
            let left = |older: &&str| {
                let there = |to: &Move| to.to == **older && to.what.starts_with("checkout: ");
                own.is_empty() || (outside.len() == 1 && since.iter().any(there))
            };
            return from(older.filter(left).unwrap_or(start), false);
        }
        // A rebase wrote again, on what came from elsewhere, commits that were there at the start:
        // still not the session's.
        let mut rewritten = HashSet::new();
        let below = |commit: &Commit| commit.parents.iter().any(|parent| parent == start);
        if !start.is_empty() && !list.iter().any(below) {
            let before = commits(root, start, head)?;
            let before: HashSet<&str> = before.iter().map(|commit| &*commit.author).collect();
            let again = |commit: &&Commit| before.contains(&*commit.author);
            rewritten = list.iter().filter(again).map(|c| &*c.id).collect();
            let made = made.difference(&rewritten).copied().collect();
            (own, inside, outside) = walk(&list, head, &made);
        }
        let points: Vec<&str> = inside.iter().chain(&outside).copied().collect();
        let base = latest(root, &points)?;
        // Words that are not Git's put it there: it may be the session's.
        let doubt = |to: &Move| to.to == base && to.made().is_none();
        // Its own commits came back in what came from elsewhere: a pull request that was merged.
        let hidden = |commit: &Commit| {
            let id = &*commit.id;
            made.contains(id) && !own.contains(id) && !rewritten.contains(id)
        };
        // Written again with other changes: a conflict solved, or the session's own work in it.
        let changed = || {
            let args = ["--cherry-pick", "--right-only", "--no-merges"];
            let mut others = git(root);
            others.arg("rev-list").args(args);
            others.arg(format!("{head}...{start}"));
            !matches!(capture(&mut others, MOST, false), Ok((found, _)) if found.is_empty())
        };
        let partial = since.iter().any(doubt)
            || list.iter().any(hidden)
            || (!rewritten.is_empty() && changed());
        from(&base, partial)
    }
}

/// The moves of `HEAD` that Git kept, the last first.
fn moves(root: &Path) -> Option<Vec<Move>> {
    let mut log = git(root);
    log.args(["log", "--walk-reflogs", "--no-show-signature", MOVES]);
    // `HEAD@{1798222791}`.
    log.args(["--date=unix", "--format=%H%x09%gd%x09%gs", "HEAD", "--"]);
    let (listed, _) = capture(&mut log, MOST, false).ok()?;
    let listed = String::from_utf8_lossy(&listed);
    let read = |line: &str| {
        let mut parts = line.splitn(3, '\t');
        let (to, at) = (parts.next()?, parts.next()?);
        let at = at.split_once("@{")?.1.trim_end_matches('}');
        Some(Move {
            to: to.to_owned(),
            at: at.parse().ok()?,
            what: parts.next()?.to_owned(),
        })
    };
    Some(listed.lines().filter_map(read).collect())
}

/// The commits of `of` that `without` lacks (empty: all), each before its parents. None: too many.
fn commits(root: &Path, of: &str, without: &str) -> Option<Vec<Commit>> {
    let mut list = git(root);
    list.args([
        "rev-list",
        "--topo-order",
        "--format=%H%x09%P%x09%at %ae %s",
        of,
    ]);
    if !without.is_empty() {
        list.arg(format!("^{without}"));
    }
    let (listed, _) = capture(&mut list, MOST, false)
        .ok()
        .filter(|(_, cut)| !cut)?;
    let listed = String::from_utf8_lossy(&listed);
    // `commit <id>` comes before each.
    let read = |line: &str| {
        let mut parts = line.splitn(3, '\t');
        Some(Commit {
            id: parts
                .next()
                .filter(|id| !id.starts_with("commit "))?
                .to_owned(),
            parents: parts
                .next()?
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            author: parts.next()?.to_owned(),
        })
    };
    Some(listed.lines().filter_map(read).collect())
}

/// The one of `points` that all the others are below, if any.
fn latest(root: &Path, points: &[&str]) -> Option<String> {
    if let [point] = points {
        return Some((*point).to_owned());
    }
    if points.is_empty() || points.len() > POINTS {
        return None;
    }
    let mut compare = git(root);
    compare.args(["merge-base", "--independent"]).args(points);
    let (found, _) = capture(&mut compare, MOST, false).ok()?;
    let found = String::from_utf8_lossy(&found);
    let mut found = found.lines();
    let first = found.next()?.to_owned();
    found.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests;
