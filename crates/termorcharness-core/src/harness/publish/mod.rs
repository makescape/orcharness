//! "Publier" (flag `changes.publish`): apply's sibling. A human publishes a
//! task's change as ONE commit on a new branch `termorcharness/<slug>` pushed to the
//! project's `origin`, then gets a draft pull request or the address to open
//! one; the platform's own review stays the gate.
//!
//! Human-initiated only, like apply: a host function and a CLI command, no tool,
//! no `termorcharness.*` call, nothing an engine reaches. Never during a turn. Only a
//! worktree task of a Git repository has a change to publish. The commit is the
//! latest checkpoint's tree on the task's current base (`task_base`: moved by a
//! rebase), refused while a rebase's conflicts are unresolved, as apply is;
//! checkpoint commits never leave
//! the machine, and the project's working copy, index, HEAD and branches are
//! never touched (Git plumbing in `termorcharness_git::publish`). Before any branch is
//! made, a change that publishes a secret file or a known secret value is
//! refused, with no override ([`guard`]; a value a modified file already held at
//! a base `origin` has is not a publication of it, [`guard::held_at_base`]); a tainted task is refused unless the
//! human says to go on ([`PublishRequest::allow_tainted`]), which the journal
//! keeps. Every decision is journaled: `task.changes_published` or
//! `task.publish_refused`, never a credential nor a secret value.

mod forge;
mod guard;
#[cfg(test)]
mod tests;

pub use guard::SecretScan;

use super::rebase::{task_base, unresolved_rebase};
use super::resume::unfinished_turn;
use super::{Harness, HarnessError};
use crate::flags::Flag;
use serde::Serialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use termorcharness_git::publish::{
    added_or_modified, branch_ref, changed_files, commit_change, create_branch, display_url,
    origin_url, push_branch, redact_credentials, remote_branch_exists, remove_branch,
    slug_for_task, tree_of, validate_slug, PublishError, BRANCH_PREFIX,
};
use termorcharness_git::{read_history, GitError};

/// What the human chose; everything else comes from the task's journal.
#[derive(Debug, Clone, Default)]
pub struct PublishRequest {
    /// The branch is `termorcharness/<branch>`; the task id's slug when `None`.
    pub branch: Option<String>,
    /// The commit message; its first line titles the pull request.
    pub message: Option<String>,
    /// The session title the window shows: the default message when `message` is `None`.
    pub title: Option<String>,
    /// The human read the diff of a tainted task and publishes it all the same
    /// (`--allow-tainted`). Lifts the taint refusal only: never a secret file's or
    /// a secret value's.
    pub allow_tainted: bool,
}

/// Where `gh` is: on the login PATH, or given (tests, another caller).
#[derive(Debug, Clone)]
pub enum GhProgram {
    LoginPath,
    At(PathBuf),
    Absent,
}

/// The outside programs publishing reaches and how long each may take.
#[derive(Debug, Clone)]
pub struct PublishTools {
    pub gh: GhProgram,
    /// Per network command (`ls-remote`, `push`, each `gh` call) and for `commit-tree`.
    pub timeout: Duration,
}

impl Default for PublishTools {
    fn default() -> Self {
        Self {
            gh: GhProgram::LoginPath,
            timeout: Duration::from_secs(120),
        }
    }
}

impl GhProgram {
    fn find(&self) -> Option<PathBuf> {
        match self {
            GhProgram::LoginPath => {
                let path = termorcharness_platform::shell_path::login_path();
                termorcharness_platform::shell_path::find_all("gh", &path)
                    .into_iter()
                    .next()
            }
            GhProgram::At(path) => Some(path.clone()),
            GhProgram::Absent => None,
        }
    }
}

/// The pull request side, once the branch is on `origin`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum PullRequest {
    /// Opened as a draft by the user's `gh`.
    Draft { url: String },
    /// The platform's page to open one.
    Compare { url: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Published {
    /// `termorcharness/<slug>`, on the project and on `origin`.
    pub branch: String,
    /// The one commit pushed: the checkpoint's tree, the base as its only parent.
    pub commit: String,
    pub base: String,
    /// The checkpoint it was made from (never pushed).
    pub checkpoint: String,
    /// `origin`'s URL without any userinfo.
    pub remote: String,
    pub files: Vec<String>,
    /// `None` for a host termorcharness does not know: not an error.
    pub pull_request: Option<PullRequest>,
    /// Why `gh` opened no draft when it was there; the address is given instead.
    pub pull_request_error: Option<String>,
    /// The task may have seen a secret: published only on the human's word.
    pub tainted: bool,
    /// The human lifted the taint refusal ([`PublishRequest::allow_tainted`]).
    pub allowed_tainted: bool,
    /// What the scan for known secret values read, and what it could not.
    pub secret_scan: SecretScan,
}

const TITLE_LIMIT: usize = 72;

/// The commit message: the caller's, else the session title, else the task id.
fn message_for(task_id: &str, request: &PublishRequest) -> Result<String, String> {
    if let Some(message) = &request.message {
        let message = message.trim();
        if message.is_empty() {
            return Err("message de commit vide".into());
        }
        if message.contains('\0') {
            return Err("message de commit illisible (octet nul)".into());
        }
        return Ok(message.to_owned());
    }
    let title = request
        .title
        .as_deref()
        .and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
        .filter(|t| !t.contains('\0'));
    Ok(match title {
        Some(title) if title.chars().count() > TITLE_LIMIT => {
            let cut: String = title.chars().take(TITLE_LIMIT - 1).collect();
            format!("{}…", cut.trim_end())
        }
        Some(title) => title.to_owned(),
        None => format!("Changements de la tâche termorcharness {task_id}"),
    })
}

/// The pull request's title and body, from the commit message.
fn title_and_body(message: &str, task_id: &str) -> (String, String) {
    let mut lines = message.lines();
    let title = lines.next().unwrap_or_default().trim().to_owned();
    let rest = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
    let note = format!(
        "Publié depuis la tâche termorcharness {task_id}, en brouillon : relis avant de fusionner."
    );
    let body = if rest.is_empty() {
        note
    } else {
        format!("{rest}\n\n{note}")
    };
    (title, body)
}

impl Harness {
    /// Publishes the task's change with `gh` from the login PATH ([`PublishTools::default`]).
    pub fn publish_changes(
        &self,
        task_id: &str,
        request: &PublishRequest,
    ) -> Result<Published, HarnessError> {
        self.publish_changes_with(task_id, request, &PublishTools::default())
    }

    /// One commit of the latest checkpoint on the task's base, on a new branch
    /// `termorcharness/<slug>` pushed to `origin`, then a draft pull request or its address.
    pub fn publish_changes_with(
        &self,
        task_id: &str,
        request: &PublishRequest,
        tools: &PublishTools,
    ) -> Result<Published, HarnessError> {
        if !self.config.flags.on(Flag::ChangesPublish) {
            return Err(HarnessError::Publish(format!(
                "la publication est expérimentale et coupée sur cette machine : active le flag {} \
                 (termorcharness flags set {} on)",
                Flag::ChangesPublish.name(),
                Flag::ChangesPublish.name()
            )));
        }
        let events = self.journal.task_events(task_id)?;
        super::assembly_recovery::ensure_resolved(&events)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| HarnessError::Publish("tâche absente du journal".into()))?;
        // Before anything is journaled: nothing is written into a running turn.
        if let Some(turn) = unfinished_turn(&events) {
            return Err(HarnessError::TurnRunning(turn));
        }
        let tainted = events.iter().any(|e| e.kind == "task.tainted");
        let allowed = tainted && request.allow_tainted;
        let mut branch: Option<String> = None;
        let refuse_with = |reason: String, branch: &Option<String>, extra: serde_json::Value| {
            let reason = redact_credentials(&reason);
            let mut payload = json!({ "reason": reason, "branch": branch, "tainted": tainted });
            if allowed {
                payload["allowedTainted"] = json!(true);
            }
            if let (Some(payload), serde_json::Value::Object(extra)) =
                (payload.as_object_mut(), extra)
            {
                payload.extend(extra);
            }
            // Best effort: the refusal is what the caller must hear.
            let _ = self.record(task_id, None, "task.publish_refused", payload);
            HarnessError::Publish(reason)
        };
        let refuse = |reason: String, branch: &Option<String>| {
            refuse_with(reason, branch, serde_json::Value::Null)
        };
        let p = &created.payload;
        if p["inPlace"].as_bool() == Some(true) {
            return Err(refuse(
                "cette session travaille sur place (dossier sans worktree ou session sans projet) : \
                 seule une tâche dans un worktree d’un dépôt git se publie"
                    .into(),
                &branch,
            ));
        }
        let field = |key: &str| {
            p[key]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("task.created sans {key}"))
        };
        let (repo, reference) = match (field("repo"), field("base"), field("checkpointRef")) {
            (Ok(repo), Ok(_), Ok(reference)) => (PathBuf::from(repo), reference),
            (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => return Err(refuse(e, &branch)),
        };
        // `task.created.base`, unless a rebase (or a restore across one) moved it
        // since: the one commit counts from where apply would count.
        let base = task_base(&events).unwrap_or_default();
        // As apply: a rebase whose conflicts are still in the folder is not a change.
        match unresolved_rebase(&events, &repo, &reference) {
            Ok(None) => {}
            Ok(Some(reason)) => return Err(refuse(reason, &branch)),
            Err(error) => return Err(refuse(error.to_string(), &branch)),
        }
        let slug = match &request.branch {
            Some(name) => name.trim().to_owned(),
            None => slug_for_task(task_id),
        };
        if let Err(error) = validate_slug(&slug) {
            return Err(refuse(error.to_string(), &branch));
        }
        branch = Some(format!("{BRANCH_PREFIX}{slug}"));
        let message = message_for(task_id, request).map_err(|e| refuse(e, &branch))?;
        let checkpoint = latest_checkpoint(&repo, &reference).map_err(|e| refuse(e, &branch))?;
        let Some(checkpoint) = checkpoint else {
            return Err(refuse("aucun changement à publier".into(), &branch));
        };
        self.validate_automatic_candidate(&events, p, task_id, &repo, &checkpoint)
            .map_err(|reason| refuse(reason, &branch))?;
        let same_tree =
            tree_of(&repo, &checkpoint).and_then(|tree| Ok((tree_of(&repo, &base)? == tree, tree)));
        let tree = match same_tree {
            Ok((true, _)) => {
                return Err(refuse(
                    "aucun changement à publier : le dernier checkpoint est identique au départ de la tâche"
                        .into(),
                    &branch,
                ))
            }
            Ok((false, tree)) => tree,
            Err(error) => return Err(refuse(error.to_string(), &branch)),
        };
        let files =
            changed_files(&repo, &base, &checkpoint).map_err(|e| refuse(e.to_string(), &branch))?;
        if files
            .iter()
            .any(|path| termorcharness_git::is_attachment_path(path))
        {
            return Err(refuse(
                "publication refusée : le changement contient des pièces jointes réservées au harness".into(),
                &branch,
            ));
        }
        // What would leave the machine, checked before any commit or branch exists.
        let entries = added_or_modified(&repo, &base, &checkpoint)
            .map_err(|e| refuse(e.to_string(), &branch))?;
        let secret_paths = guard::secret_paths(&entries, &self.config.policy);
        if !secret_paths.is_empty() {
            let reason = format!(
                "publication refusée : le changement ajoute ou modifie des fichiers secrets ({}) ; \
                 retire-les du checkpoint (un tour qui les supprime, ou une restauration), puis \
                 réessaie. Aucune option ne passe outre.",
                guard::named(&secret_paths)
            );
            let count = secret_paths.len();
            let listed: Vec<&String> = secret_paths.iter().take(guard::JOURNALED).collect();
            return Err(refuse_with(
                reason,
                &branch,
                json!({ "secretPaths": listed, "secretPathCount": count }),
            ));
        }
        let worktree = p["worktree"]
            .as_str()
            .filter(|w| !w.is_empty())
            .map(PathBuf::from);
        let folders: Vec<&Path> = worktree
            .iter()
            .map(PathBuf::as_path)
            .chain([repo.as_path()])
            .collect();
        let known = guard::known_values(&folders, self.secret_values(task_id));
        let limits = (guard::BLOB_BYTES, guard::TOTAL_BYTES, guard::SCAN_TIME);
        let scanned = guard::scan(&repo, &entries, &known, limits)
            .map_err(|e| refuse(e.to_string(), &branch))?;
        let (mut found, mut secret_scan) = (scanned.found.clone(), scanned.report.clone());
        // A modified file that already held the same values, in the same forms, at a
        // base `origin` has: nothing new is readable there, so it is not a refusal.
        let mut unpublished_base: Vec<String> = Vec::new();
        if !found.is_empty() {
            let held = guard::held_at_base(&repo, &scanned, &known, limits)
                .map_err(|e| refuse(e.to_string(), &branch))?;
            if !held.is_empty() {
                match termorcharness_git::publish::on_origin(&repo, &base) {
                    Ok(true) => {
                        found.retain(|hit| !held.contains(&hit.path));
                        secret_scan.already_published_count = held.len();
                        secret_scan.already_published =
                            held.into_iter().take(guard::JOURNALED).collect();
                    }
                    // Not known to be there (or git did not say): the refusal stands.
                    Ok(false) | Err(_) => unpublished_base = held,
                }
            }
        }
        if !found.is_empty() {
            let mut paths: Vec<String> = Vec::new();
            for hit in &found {
                if !paths.contains(&hit.path) {
                    paths.push(hit.path.clone());
                }
            }
            let first = &found[0];
            let mut reason = format!(
                "publication refusée : une valeur secrète connue figure dans le contenu publié ({}) ; \
                 par exemple une valeur de {} ({}) dans {}. Retire-la de ces fichiers (un tour \
                 qui la supprime, ou une restauration), puis réessaie. Aucune option ne passe outre.",
                guard::named(&paths),
                first.file,
                first.form,
                first.path
            );
            let count = paths.len();
            let listed: Vec<&guard::Found> = found.iter().take(guard::JOURNALED).collect();
            let mut extra = json!({ "secretValues": listed, "secretValuePathCount": count, "secretScan": secret_scan });
            if !unpublished_base.is_empty() {
                reason.push_str(&format!(
                    " Pour {} la valeur figurait déjà dans le fichier au départ de la tâche, mais \
                     ce départ n’est pas connu sur origin : une fois ce commit poussé (ou origin \
                     relu par git fetch), ces fichiers ne bloquent plus.",
                    guard::named(&unpublished_base)
                ));
                let listed: Vec<&String> = unpublished_base.iter().take(guard::JOURNALED).collect();
                extra["heldAtBase"] = json!(listed);
                extra["baseOnOrigin"] = json!(false);
            }
            return Err(refuse_with(reason, &branch, extra));
        }
        if tainted && !request.allow_tainted {
            return Err(refuse_with(
                "publication refusée : la tâche est contaminée (elle a peut-être vu un secret). \
                 Relis le diff ; si rien de secret n’y figure, publie avec --allow-tainted \
                 (termorcharness task publish) ou allow_tainted (hôte) : le journal le gardera."
                    .into(),
                &branch,
                json!({ "secretScan": secret_scan }),
            ));
        }
        let full = branch_ref(&slug);
        let url = origin_url(&repo).map_err(|e| refuse(e.to_string(), &branch))?;
        let raw_url = raw_origin_url(&repo).unwrap_or_else(|| url.clone());
        let remote = display_url(&raw_url);
        let published = self
            .push_change(&repo, &full, (&tree, &base, &message), tools)
            .map_err(|e| refuse(e, &branch))?;
        let branch = branch.unwrap_or_default();
        let (pull_request, pull_request_error) = pull_request(
            &[url.as_str(), raw_url.as_str()],
            &branch,
            &message,
            task_id,
            tools,
        );
        let result = Published {
            branch,
            commit: published,
            base,
            checkpoint,
            remote,
            files,
            pull_request,
            pull_request_error,
            tainted,
            allowed_tainted: allowed,
            secret_scan,
        };
        let payload = serde_json::to_value(&result).unwrap_or_default();
        self.record(task_id, None, "task.changes_published", payload)?;
        Ok(result)
    }

    /// The commit, the new local branch, the push; a failed push removes the
    /// branch it was about to publish, so a retry starts clean.
    fn push_change(
        &self,
        repo: &Path,
        full: &str,
        (tree, base, message): (&str, &str, &str),
        tools: &PublishTools,
    ) -> Result<String, String> {
        let short = full.strip_prefix("refs/heads/").unwrap_or(full);
        if termorcharness_git::publish::local_branch_exists(repo, full)
            .map_err(|e| e.to_string())?
        {
            return Err(PublishError::LocalBranchExists(short.into()).to_string());
        }
        if remote_branch_exists(repo, full, tools.timeout).map_err(|e| e.to_string())? {
            return Err(PublishError::RemoteBranchExists(short.into()).to_string());
        }
        let commit =
            commit_change(repo, tree, base, message, tools.timeout).map_err(|e| e.to_string())?;
        create_branch(repo, full, &commit).map_err(|e| e.to_string())?;
        if let Err(error) = push_branch(repo, full, tools.timeout) {
            let cleanup = match remove_branch(repo, full, &commit) {
                Ok(()) => format!("la branche locale {short} a été retirée : tu peux réessayer"),
                Err(e) => format!("la branche locale {short} n’a pas pu être retirée ({e}) : supprime-la avant de réessayer"),
            };
            return Err(format!("{error} ; {cleanup}"));
        }
        Ok(commit)
    }
}

/// The task's latest checkpoint, `None` before its first.
fn latest_checkpoint(repo: &Path, reference: &str) -> Result<Option<String>, String> {
    match read_history(repo, None, &["rev-parse", "--verify", "--quiet", reference]) {
        Ok(found) => Ok(Some(found.trim().to_owned()).filter(|c| !c.is_empty())),
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// `remote.origin.url` as the user wrote it, before `insteadOf`: a shortcut
/// that maps to a platform is read from either.
fn raw_origin_url(repo: &Path) -> Option<String> {
    read_history(repo, None, &["config", "--get", "remote.origin.url"])
        .ok()
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
}

/// After a successful push: a draft by `gh` on GitHub when it is signed in,
/// else the platform's page; no address for a host termorcharness does not know.
fn pull_request(
    urls: &[&str],
    branch: &str,
    message: &str,
    task_id: &str,
    tools: &PublishTools,
) -> (Option<PullRequest>, Option<String>) {
    let Some(hosted) = urls.iter().find_map(|url| forge::hosted(url)) else {
        return (None, None);
    };
    let compare = PullRequest::Compare {
        url: forge::compare_url(&hosted, branch),
    };
    if hosted.platform != forge::Platform::GitHub {
        return (Some(compare), None);
    }
    let Some(gh) = tools.gh.find() else {
        return (Some(compare), None);
    };
    let (title, body) = title_and_body(message, task_id);
    match forge::open_draft(&gh, &hosted, branch, (&title, &body), tools.timeout) {
        Ok(url) => (Some(PullRequest::Draft { url }), None),
        Err(error) => (Some(compare), Some(redact_credentials(&error))),
    }
}
