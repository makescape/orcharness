//! A task's work comes back to its repository only by this decision of the user.

use super::{Harness, HarnessError};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use termorcharness_git::{
    apply_changes, matches_apply_image, pin_apply_commits, pin_apply_images, prepare_apply,
    read_history, validate_apply_images, ApplyImages, GitError,
};
use termorcharness_store::journal::Event;

static PROJECT_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

pub(super) fn project_lock(repo: &Path) -> Result<Arc<Mutex<()>>, HarnessError> {
    let repo = termorcharness_platform::canonicalize(repo)?;
    let locks = PROJECT_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&repo).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(repo, Arc::downgrade(&lock));
    Ok(lock)
}

pub(super) fn project_file_lock(repo: &Path) -> Result<std::fs::File, HarnessError> {
    let common = termorcharness_git::common_dir(repo)?;
    let path = common.join("termorcharness-apply.lock");
    if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(HarnessError::Apply(
            "verrou du projet remplacé par un lien".into(),
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: inspect the opened object itself, not its target.
        options.custom_flags(0x0020_0000);
    }
    let file = termorcharness_platform::private_file(&mut options).open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT also covers non-symlink reparse points.
        if file.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(HarnessError::Apply(
                "verrou du projet remplacé par un lien".into(),
            ));
        }
    }
    file.try_lock().map_err(|error| {
        HarnessError::Apply(format!(
            "verrou d’application du projet indisponible : {error}"
        ))
    })?;
    Ok(file)
}

/// What the user's working tree received, uncommitted.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub commit: String,
    pub files: Vec<String>,
}

struct ApplyHistory<'a> {
    pending: Option<&'a Event>,
    last: Option<&'a str>,
}

/// Replay application intents and outcomes without letting a late receipt
/// settle another attempt. Legacy unkeyed events remain readable in order.
fn apply_history(events: &[Event]) -> Result<ApplyHistory<'_>, &'static str> {
    let inconsistent =
        "journal d’application incohérent : vérifier les événements avant de continuer";
    let mut pending: Option<&Event> = None;
    let mut completed: HashMap<i64, (&str, &str, &str)> = HashMap::new();
    let mut legacy_outcomes = std::collections::HashSet::new();
    let mut versioned = false;
    let mut last = None;
    let mut pending_crossed_base = false;
    for event in events {
        if super::rebase::moves_base(event) {
            last = None;
            pending_crossed_base |= pending.is_some();
        }
        match event.kind.as_str() {
            "task.apply_intent" => {
                if pending.is_some()
                    || event.payload["from"].as_str().is_none_or(str::is_empty)
                    || event.payload["to"].as_str().is_none_or(str::is_empty)
                {
                    return Err(inconsistent);
                }
                match event.payload.get("protocol") {
                    None if !versioned => {}
                    Some(value) if value.as_u64() == Some(1) => versioned = true,
                    _ => return Err(inconsistent),
                }
                pending_crossed_base = false;
                pending = Some(event);
            }
            "task.apply_aborted" | "task.changes_applied" => {
                let id = event.payload.get("intentSeq");
                if let Some(id) = id {
                    versioned = true;
                    let id = id.as_i64().ok_or(inconsistent)?;
                    let from = event.payload["from"].as_str().ok_or(inconsistent)?;
                    let to = event.payload["to"].as_str().ok_or(inconsistent)?;
                    if let Some(intent) = pending.filter(|intent| intent.seq == id) {
                        if intent.payload["from"] != from || intent.payload["to"] != to {
                            return Err(inconsistent);
                        }
                        pending = None;
                        completed.insert(id, (event.kind.as_str(), from, to));
                        if event.kind == "task.changes_applied" && !pending_crossed_base {
                            last = Some(to);
                        }
                    } else if completed.get(&id) != Some(&(event.kind.as_str(), from, to)) {
                        return Err(inconsistent);
                    }
                } else if let Some(intent) = pending {
                    // Older intents had unkeyed outcomes containing both endpoints.
                    if intent.payload.get("protocol").is_some() {
                        if let (Some(from), Some(to)) =
                            (event.payload["from"].as_str(), event.payload["to"].as_str())
                        {
                            if legacy_outcomes.contains(&(event.kind.as_str(), from, to)) {
                                continue;
                            }
                        }
                        return Err(inconsistent);
                    }
                    if intent.payload["from"] != event.payload["from"]
                        || intent.payload["to"] != event.payload["to"]
                    {
                        return Err(inconsistent);
                    }
                    let from = event.payload["from"].as_str().ok_or(inconsistent)?;
                    let to = event.payload["to"].as_str().ok_or(inconsistent)?;
                    if !legacy_outcomes.insert((event.kind.as_str(), from, to)) {
                        // This could be a late duplicate of an older unkeyed
                        // outcome. Keep the intent for image reconciliation.
                        continue;
                    }
                    pending = None;
                    if event.kind == "task.changes_applied" && !pending_crossed_base {
                        last = event.payload["to"].as_str();
                    }
                } else if versioned || event.kind == "task.apply_aborted" {
                    if let (Some(from), Some(to)) =
                        (event.payload["from"].as_str(), event.payload["to"].as_str())
                    {
                        if legacy_outcomes.contains(&(event.kind.as_str(), from, to)) {
                            continue;
                        }
                    }
                    return Err(inconsistent);
                } else if event.kind == "task.changes_applied" {
                    // Before intents existed, only the destination was required.
                    let to = event.payload["to"].as_str();
                    if let (Some(from), Some(to)) = (event.payload["from"].as_str(), to) {
                        if !legacy_outcomes.insert((event.kind.as_str(), from, to)) {
                            continue;
                        }
                    }
                    last = to;
                }
            }
            _ => {}
        }
    }
    Ok(ApplyHistory { pending, last })
}

/// The interrupted intent, or an error when the journal cannot identify it.
pub fn pending_apply(events: &[Event]) -> Result<Option<&Event>, &'static str> {
    Ok(apply_history(events)?.pending)
}

/// Base-changing operations must not race or obscure an unfinished apply.
pub(super) fn ensure_apply_resolved(events: &[Event]) -> Result<(), HarnessError> {
    match pending_apply(events) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(HarnessError::Apply(
            "application interrompue : réconcilier les fichiers avant de modifier la base de la tâche".into(),
        )),
        Err(reason) => Err(HarnessError::Apply(reason.into())),
    }
}

/// The last accepted checkpoint since the latest rebase or restore.
pub fn last_applied(events: &[Event]) -> Option<&str> {
    apply_history(events).ok()?.last
}

impl Harness {
    /// Checks the immutable automatic-plan evidence before a candidate leaves its worktree.
    pub(super) fn validate_automatic_candidate(
        &self,
        events: &[Event],
        p: &serde_json::Value,
        task_id: &str,
        repo: &Path,
        commit: &str,
    ) -> Result<(), String> {
        #[cfg(not(feature = "orchestration"))]
        let _ = task_id;
        let refused = |reason: &str| reason.to_owned();
        let automatic_worker = !p["worker"]["intentSeq"].is_null();
        #[cfg(not(feature = "orchestration"))]
        if automatic_worker
            || events.iter().any(|event| {
                event.kind == "plan.declared" && event.payload.get("automatic").is_some()
            })
        {
            return Err(refused(
                "la vérification du plan automatique nécessite la fonctionnalité d’orchestration",
            ));
        }
        #[cfg(not(feature = "orchestration"))]
        let automatic_coordinator = false;
        #[cfg(feature = "orchestration")]
        let automatic_coordinator = if p["worker"].is_object() {
            false
        } else {
            super::plan::automatic_candidate_ready(events)?
        };
        // Automatic plan workers may deliver only the exact checkpoint
        // accepted by their coordinator.
        #[cfg(feature = "orchestration")]
        if automatic_worker {
            let intent = p["worker"]["intentSeq"]
                .as_i64()
                .ok_or_else(|| refused("identité de tentative invalide"))?;
            let coordinator = p["worker"]["coordinator"]
                .as_str()
                .ok_or_else(|| refused("coordinateur du candidat absent"))?;
            let plan = p["worker"]["plan"]
                .as_str()
                .ok_or_else(|| refused("plan du candidat absent"))?;
            let node = p["worker"]["node"]
                .as_str()
                .ok_or_else(|| refused("étape du candidat absente"))?;
            let accepted = super::plan::automatic_worker_accepted(
                &self
                    .journal
                    .task_events(coordinator)
                    .map_err(|error| error.to_string())?,
                plan,
                node,
                task_id,
                intent,
                commit,
            );
            if !accepted {
                return Err(refused(
                    "le checkpoint du candidat n'a pas été accepté par le coordinateur",
                ));
            }
        }
        // Both a worker and its coordinator must offer the exact tree that
        // passed native verification, even if the flag was later disabled.
        if automatic_worker || automatic_coordinator {
            let tree = read_history(
                repo,
                None,
                &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
            )
            .map_err(|error| error.to_string())?;
            let verified = events
                .iter()
                .rev()
                .find(|event| event.kind == "verification.finished")
                .is_some_and(|event| {
                    event.payload["status"] == "verified"
                        && event.payload["treeUnchanged"] == true
                        && event.payload["tree"]
                            .as_str()
                            .is_some_and(|checked| checked.trim() == tree.trim())
                });
            if !verified {
                return Err(refused(
                    "le candidat accepté n'a pas été vérifié sur cet arbre exact",
                ));
            }
        }
        // A verified tree alone does not prove that it descends from the
        // accepted inputs or that verification followed materialization.
        #[cfg(feature = "orchestration")]
        if automatic_coordinator {
            super::plan::validate_assembly_lineage(events, repo, commit)?;
        }
        Ok(())
    }

    /// Applies what the task changed since its start, or since the last time,
    /// to the working tree of its repository. Only a task in a worktree has
    /// anything to bring back.
    pub fn apply_changes(&self, task_id: &str) -> Result<Applied, HarnessError> {
        let refused = |reason: &str| HarnessError::Apply(reason.to_owned());
        let initial = self.journal.task_events(task_id)?;
        let initial_created = initial
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| refused("tâche absente du journal"))?;
        if initial_created.payload["inPlace"].as_bool() == Some(true) {
            return Err(refused("cette session travaille déjà dans son dossier"));
        }
        let initial_repo = initial_created.payload["repo"]
            .as_str()
            .filter(|repo| !repo.is_empty())
            .ok_or_else(|| refused("task.created sans repo"))?;
        let project_lock = project_lock(Path::new(initial_repo))?;
        let _project = project_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _project_file = project_file_lock(Path::new(initial_repo))?;
        // Re-read after acquiring the project lock: a prior application may
        // have advanced the journal while this request was waiting.
        let events = self.journal.task_events(task_id)?;
        super::assembly_recovery::ensure_resolved(&events)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| refused("tâche absente du journal"))?;
        let p = &created.payload;
        if p["inPlace"].as_bool() == Some(true) {
            return Err(refused("cette session travaille déjà dans son dossier"));
        }
        let field = |key: &str| {
            p[key]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| HarnessError::Apply(format!("task.created sans {key}")))
        };
        let (repo, reference) = (field("repo")?, field("checkpointRef")?);
        if repo != initial_repo {
            return Err(refused("le dépôt de la tâche a changé"));
        }
        field("base")?;
        // `task.created.base`, unless a rebase moved it since.
        let base = super::rebase::task_base(&events).unwrap_or_default();
        let base = base.as_str();
        let repo = Path::new(repo);
        if p["worker"]["project"].is_object() {
            let current = termorcharness_platform::canonicalize(repo)?;
            let common = termorcharness_git::common_dir(&current)?;
            if current != repo || p["commonDir"].as_str().map(Path::new) != Some(common.as_path()) {
                return Err(refused("le dépôt cible de la mission a changé"));
            }
            if p["worker"]["project"]["directoryIdentity"].as_str()
                != Some(termorcharness_platform::directory_identity(&common)?.as_str())
            {
                return Err(refused("le dépôt cible de la mission a été remplacé"));
            }
        }
        if let Some(intent) = pending_apply(&events).map_err(refused)? {
            let images: ApplyImages = serde_json::from_value(intent.payload["images"].clone())
                .map_err(|error| {
                    refused(&format!("intention d’application illisible : {error}"))
                })?;
            let previous_from = intent.payload["from"]
                .as_str()
                .ok_or_else(|| refused("intention sans base"))?;
            let previous_to = intent.payload["to"]
                .as_str()
                .ok_or_else(|| refused("intention sans checkpoint"))?;
            validate_apply_images(repo, previous_from, previous_to, &images).map_err(|error| {
                refused(&format!("intention d’application incohérente : {error}"))
            })?;
            let matches = |tree: &str| {
                matches_apply_image(repo, tree, &images.paths).map_err(|error| {
                    refused(&format!(
                        "vérification de l’application interrompue : {error}"
                    ))
                })
            };
            if matches(&images.after)? {
                self.record(task_id, None, "task.changes_applied", json!({
                    "from": previous_from, "to": previous_to, "files": images.paths, "recovered": true,
                    "intentSeq": intent.seq
                }))?;
                return Ok(Applied {
                    commit: previous_to.to_owned(),
                    files: images.paths,
                });
            }
            if matches(&images.before)? {
                self.record(task_id, None, "task.apply_aborted", json!({
                    "from": previous_from, "to": previous_to, "reason": "interrupted_before_apply",
                    "intentSeq": intent.seq
                }))?;
            } else {
                return Err(refused("application interrompue : les fichiers du projet ne correspondent ni à l’état initial ni au résultat attendu ; vérifie les changements avant de continuer"));
            }
        }
        if let Some(reason) = super::rebase::unresolved_rebase(&events, repo, reference)? {
            return Err(refused(&reason));
        }
        let commit =
            match read_history(repo, None, &["rev-parse", "--verify", "--quiet", reference]) {
                Ok(found) => found.trim().to_owned(),
                Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => String::new(),
                Err(error) => return Err(error.into()),
            };
        if commit.is_empty() {
            return Err(refused("aucun changement pour l’instant"));
        }
        self.validate_automatic_candidate(&events, p, task_id, repo, &commit)
            .map_err(|reason| refused(&reason))?;
        let from = last_applied(&events).unwrap_or(base);
        if from == commit {
            return Err(refused("ces changements sont déjà dans le projet"));
        }
        let images = prepare_apply(repo, from, &commit)
            .map_err(|error| HarnessError::Apply(error.to_string()))?;
        if !matches_apply_image(repo, &images.before, &images.paths)
            .map_err(|error| HarnessError::Apply(error.to_string()))?
        {
            return Err(refused(
                "le projet a changé pendant la préparation de l’application",
            ));
        }
        pin_apply_commits(repo, task_id, from, &commit)?;
        pin_apply_images(repo, task_id, &images)?;
        let intent = self.record(
            task_id,
            None,
            "task.apply_intent",
            json!({ "from": from, "to": commit, "images": images, "protocol": 1 }),
        )?;
        let files = apply_changes(repo, from, &commit)
            .map_err(|error| HarnessError::Apply(error.to_string()))?;
        if !matches_apply_image(repo, &images.after, &images.paths)
            .map_err(|error| HarnessError::Apply(error.to_string()))?
        {
            return Err(refused("application incertaine : le projet ne correspond pas au résultat attendu ; vérifie les fichiers avant de continuer"));
        }
        self.record(
            task_id,
            None,
            "task.changes_applied",
            json!({ "from": from, "to": commit, "files": files, "intentSeq": intent.seq }),
        )?;
        Ok(Applied { commit, files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interrupted_apply() -> (tempfile::TempDir, Harness, PathBuf, String, String) {
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let result = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        // The files are compared byte for byte, whatever the machine's git says
        // (Git for Windows sets it system-wide).
        git(&["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("a.txt"), "before\n").unwrap();
        std::fs::write(repo.join("b.txt"), "before\n").unwrap();
        git(&["add", "a.txt", "b.txt"]);
        git(&["commit", "-q", "-m", "base"]);
        let worktree =
            termorcharness_git::Worktree::create(&repo, &dir.path().join("wt"), "task", "HEAD")
                .unwrap();
        std::fs::write(worktree.path.join("a.txt"), "after\n").unwrap();
        std::fs::write(worktree.path.join("b.txt"), "after\n").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let to = worktree.checkpoint("change", &scratch).unwrap().commit;
        let from = worktree.base.clone();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        harness.record("task", None, "task.created", json!({"repo":repo,"base":from,"checkpointRef":worktree.checkpoint_ref,"inPlace":false})).unwrap();
        let images = prepare_apply(&repo, &from, &to).unwrap();
        harness
            .record(
                "task",
                None,
                "task.apply_intent",
                json!({"from":from,"to":to,"images":images}),
            )
            .unwrap();
        (dir, harness, repo, from, to)
    }

    #[test]
    fn interrupted_application_reconciles_before_after_and_changed_files() {
        let (_dir, harness, repo, _from, to) = interrupted_apply();
        let result = harness.apply_changes("task").unwrap();
        assert_eq!(result.commit, to);
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "after\n"
        );
        let events = harness.journal.task_events("task").unwrap();
        assert!(events.iter().any(|e| e.kind == "task.apply_aborted"));

        let (_dir, harness, repo, from, to) = interrupted_apply();
        apply_changes(&repo, &from, &to).unwrap();
        let result = harness.apply_changes("task").unwrap();
        assert_eq!(result.commit, to);
        let events = harness.journal.task_events("task").unwrap();
        assert_eq!(events.last().unwrap().payload["recovered"], true);

        let (_dir, harness, repo, _from, _to) = interrupted_apply();
        std::fs::write(repo.join("a.txt"), "user change\n").unwrap();
        assert!(harness
            .apply_changes("task")
            .unwrap_err()
            .to_string()
            .contains("interrompue"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "user change\n"
        );
        let events = harness.journal.task_events("task").unwrap();
        assert!(!events.iter().any(|e| e.kind == "task.changes_applied"));
    }

    #[test]
    fn interrupted_partial_application_stays_blocked_across_restart_until_resolved() {
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};

        let (dir, harness, repo, _from, to) = interrupted_apply();
        std::fs::write(repo.join("a.txt"), "after\n").unwrap();
        std::fs::write(repo.join("unrelated.txt"), "keep\n").unwrap();
        drop(harness);

        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        for _ in 0..2 {
            assert!(harness
                .apply_changes("task")
                .unwrap_err()
                .to_string()
                .contains("interrompue"));
            assert_eq!(
                std::fs::read_to_string(repo.join("a.txt")).unwrap(),
                "after\n"
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("b.txt")).unwrap(),
                "before\n"
            );
        }
        let events = harness.journal.task_events("task").unwrap();
        assert!(!events.iter().any(|event| matches!(
            event.kind.as_str(),
            "task.apply_aborted" | "task.changes_applied"
        )));

        // The user resolves the partial state to the recorded postimage.
        std::fs::write(repo.join("b.txt"), "after\n").unwrap();
        assert_eq!(harness.apply_changes("task").unwrap().commit, to);
        assert!(harness.apply_changes("task").is_err());
        assert_eq!(
            std::fs::read_to_string(repo.join("unrelated.txt")).unwrap(),
            "keep\n"
        );
        let events = harness.journal.task_events("task").unwrap();
        let receipts: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "task.changes_applied")
            .collect();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].payload["recovered"], true);
    }

    #[cfg(not(feature = "orchestration"))]
    #[test]
    fn automatic_candidates_are_held_when_orchestration_is_unavailable() {
        let (_dir, harness, repo, _from, _to) = interrupted_apply();
        harness
            .record(
                "task",
                None,
                "plan.declared",
                json!({
                    "plan":"p1", "automatic":{}, "nodes":[{"id":"a","title":"a","prompt":"do a"}]
                }),
            )
            .unwrap();
        assert!(harness
            .apply_changes("task")
            .unwrap_err()
            .to_string()
            .contains("orchestration"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );

        let (_dir, harness, repo, from, _to) = interrupted_apply();
        let events = harness.journal.task_events("task").unwrap();
        let reference = events[0].payload["checkpointRef"].as_str().unwrap();
        harness
            .record(
                "worker",
                None,
                "task.created",
                json!({
                    "repo":repo, "base":from, "checkpointRef":reference, "inPlace":false,
                    "worker":{"intentSeq":1}
                }),
            )
            .unwrap();
        assert!(harness
            .apply_changes("worker")
            .unwrap_err()
            .to_string()
            .contains("orchestration"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn an_automatic_join_applies_only_its_accepted_verified_tree() {
        let (_dir, harness, repo, from, to) = interrupted_apply();
        let task_events = harness.journal.task_events("task").unwrap();
        let reference = task_events[0].payload["checkpointRef"].as_str().unwrap();
        harness.record("coordinator", None, "plan.declared", json!({
            "plan":"p1", "automatic":{}, "nodes":[{"id":"join","title":"join","prompt":"join"}]
        })).unwrap();
        let intent = harness
            .record(
                "coordinator",
                None,
                "plan.attempt_intent",
                json!({
                    "plan":"p1", "node":"join", "attempt":1
                }),
            )
            .unwrap()
            .seq;
        harness
            .record(
                "coordinator",
                None,
                "worker.spawned",
                json!({
                    "plan":"p1", "node":"join", "task":"join", "attempt":1, "intentSeq":intent
                }),
            )
            .unwrap();
        harness.record("join", None, "task.created", json!({
            "repo": repo, "base": from, "checkpointRef": reference, "inPlace": false,
            "worker": {"coordinator":"coordinator", "plan":"p1", "node":"join", "intentSeq":intent, "combine":{}}
        })).unwrap();
        assert!(harness
            .apply_changes("join")
            .unwrap_err()
            .to_string()
            .contains("accepté"));
        harness
            .record(
                "coordinator",
                None,
                "plan.node",
                json!({
                    "plan":"p1", "node":"join", "task":"join", "state":"done",
                    "accepted":{"attempt":2,"intentSeq":intent,"turn":1,"base":from,"commit":to}
                }),
            )
            .unwrap();
        assert!(harness
            .apply_changes("join")
            .unwrap_err()
            .to_string()
            .contains("accepté"));
        harness
            .record(
                "coordinator",
                None,
                "plan.node",
                json!({
                    "plan":"p1", "node":"join", "task":"join", "state":"done",
                    "accepted":{"attempt":1,"intentSeq":intent,"turn":1,"base":from,"commit":to}
                }),
            )
            .unwrap();
        harness
            .record(
                "coordinator",
                None,
                "plan.node",
                json!({
                    "plan":"p1", "node":"join", "task":"join", "state":"done",
                    "accepted":{"attempt":1,"intentSeq":intent,"turn":2,"base":from,"commit":from}
                }),
            )
            .unwrap();
        let coordinator_events = harness.journal.task_events("coordinator").unwrap();
        assert!(!super::super::plan::automatic_worker_accepted(
            &coordinator_events,
            "p1",
            "join",
            "join",
            intent,
            &from
        ));
        harness
            .record(
                "join",
                Some(1),
                "verification.finished",
                json!({
                    "status":"verified", "treeUnchanged":true, "tree":"incorrect"
                }),
            )
            .unwrap();
        assert!(harness
            .apply_changes("join")
            .unwrap_err()
            .to_string()
            .contains("arbre exact"));
        let tree = read_history(&repo, None, &["rev-parse", &format!("{to}^{{tree}}")]).unwrap();
        harness
            .record(
                "join",
                Some(2),
                "verification.finished",
                json!({
                    "status":"verified", "treeUnchanged":false, "tree":tree.trim()
                }),
            )
            .unwrap();
        assert!(harness
            .apply_changes("join")
            .unwrap_err()
            .to_string()
            .contains("arbre exact"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );
        harness
            .record(
                "join",
                Some(2),
                "verification.finished",
                json!({
                    "status":"verified", "treeUnchanged":true, "tree":tree.trim()
                }),
            )
            .unwrap();
        assert_eq!(harness.apply_changes("join").unwrap().commit, to);
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "after\n"
        );
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn an_automatic_coordinator_refuses_an_invalid_journaled_graph() {
        for nodes in [
            json!([]),
            json!([{"id":"a","title":"A","prompt":"a","after":["missing"]}]),
            json!([{"id":"a","title":"A","prompt":"a","after":["b"]},
                   {"id":"b","title":"B","prompt":"b","after":["a"]}]),
            json!([{"id":"a","title":"A","prompt":"a"},
                   {"id":"a","title":"B","prompt":"b"}]),
            json!("unreadable"),
        ] {
            let (_dir, harness, repo, _from, _to) = interrupted_apply();
            harness
                .record(
                    "task",
                    None,
                    "plan.declared",
                    json!({
                        "plan":"p1", "automatic":{}, "nodes":nodes
                    }),
                )
                .unwrap();
            let error = harness.apply_changes("task").unwrap_err().to_string();
            assert!(
                error.contains("plan")
                    && (error.contains("invalide") || error.contains("illisible")),
                "{error}"
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("a.txt")).unwrap(),
                "before\n"
            );
        }
        let (_dir, harness, repo, _from, _to) = interrupted_apply();
        for _ in 0..2 {
            harness
                .record(
                    "task",
                    None,
                    "plan.declared",
                    json!({
                        "plan":"p1", "automatic":{}, "nodes":[{"id":"a","title":"A","prompt":"a"}]
                    }),
                )
                .unwrap();
        }
        assert!(harness
            .apply_changes("task")
            .unwrap_err()
            .to_string()
            .contains("dupliqué"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );
    }

    #[cfg(feature = "orchestration")]
    #[test]
    fn an_automatic_coordinator_waits_for_durable_assembly_lineage() {
        let (_dir, harness, repo, from, to) = interrupted_apply();
        harness
            .record(
                "task",
                None,
                "plan.declared",
                json!({
                    "plan":"p1", "automatic":{}, "nodes":[{"id":"a","title":"a","prompt":"do a"}]
                }),
            )
            .unwrap();
        assert!(harness
            .apply_changes("task")
            .unwrap_err()
            .to_string()
            .contains("checkpoint accepté"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );

        let intent = harness
            .record(
                "task",
                None,
                "plan.attempt_intent",
                json!({"plan":"p1","node":"a","attempt":1}),
            )
            .unwrap();
        harness
            .record(
                "task",
                None,
                "worker.spawned",
                json!({"plan":"p1","node":"a","task":"worker","attempt":1,"intentSeq":intent.seq}),
            )
            .unwrap();
        harness
            .record(
                "task",
                None,
                "plan.node",
                json!({
                    "plan":"p1","node":"a","task":"worker","state":"done",
                    "accepted":{"attempt":1,"intentSeq":intent.seq,"turn":1,"base":from,"commit":to}
                }),
            )
            .unwrap();
        harness
            .record(
                "task",
                Some(1),
                "verification.finished",
                json!({"status":"verified","treeUnchanged":true,"tree":"wrong"}),
            )
            .unwrap();
        assert!(harness
            .apply_changes("task")
            .unwrap_err()
            .to_string()
            .contains("arbre exact"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );

        let tree = read_history(&repo, None, &["rev-parse", &format!("{to}^{{tree}}")]).unwrap();
        harness
            .record(
                "task",
                Some(2),
                "verification.finished",
                json!({"status":"verified","treeUnchanged":true,"tree":tree.trim()}),
            )
            .unwrap();
        assert!(harness
            .apply_changes("task")
            .unwrap_err()
            .to_string()
            .contains("filiation"));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );
    }

    fn applied(seq: i64, to: &str) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "desk-task".into(),
            turn: None,
            kind: "task.changes_applied".into(),
            payload: json!({ "to": to }),
        }
    }

    fn application_event(seq: i64, kind: &str, payload: serde_json::Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "desk-task".into(),
            turn: None,
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn receipt_after_a_base_move_does_not_reinstate_the_old_checkpoint() {
        for versioned in [false, true] {
            for (kind, payload) in [
                ("task.rebased", json!({"newBase":"new"})),
                ("checkpoint.restored", json!({"base":"new"})),
            ] {
                let intent = if versioned {
                    json!({"protocol":1,"from":"a","to":"b"})
                } else {
                    json!({"from":"a","to":"b"})
                };
                let receipt = if versioned {
                    json!({"intentSeq":1,"from":"a","to":"b"})
                } else {
                    json!({"from":"a","to":"b"})
                };
                let events = vec![
                    application_event(1, "task.apply_intent", intent),
                    application_event(2, kind, payload),
                    application_event(3, "task.changes_applied", receipt),
                ];
                assert!(pending_apply(&events).unwrap().is_none());
                assert_eq!(last_applied(&events), None);
            }
        }
    }

    #[test]
    fn late_duplicate_receipts_do_not_settle_or_replace_another_application() {
        let intent1 = application_event(
            1,
            "task.apply_intent",
            json!({"protocol":1,"from":"a","to":"b"}),
        );
        let receipt1 = application_event(
            2,
            "task.changes_applied",
            json!({"intentSeq":1,"from":"a","to":"b"}),
        );
        let intent2 = application_event(
            3,
            "task.apply_intent",
            json!({"protocol":1,"from":"b","to":"c"}),
        );
        let duplicate = application_event(4, "task.changes_applied", receipt1.payload.clone());
        let mut events = vec![intent1, receipt1, intent2, duplicate];
        assert_eq!(pending_apply(&events).unwrap().unwrap().seq, 3);
        assert_eq!(last_applied(&events), Some("b"));
        events.push(application_event(
            5,
            "task.changes_applied",
            json!({"intentSeq":3,"from":"b","to":"c"}),
        ));
        events.push(application_event(
            6,
            "task.changes_applied",
            events[1].payload.clone(),
        ));
        assert!(pending_apply(&events).unwrap().is_none());
        assert_eq!(last_applied(&events), Some("c"));

        let mut mixed = vec![
            application_event(1, "task.apply_intent", json!({"from":"a","to":"b"})),
            application_event(2, "task.apply_aborted", json!({"from":"a","to":"b"})),
            application_event(
                3,
                "task.apply_intent",
                json!({"protocol":1,"from":"b","to":"c"}),
            ),
            application_event(4, "task.apply_aborted", json!({"from":"a","to":"b"})),
        ];
        assert_eq!(pending_apply(&mixed).unwrap().unwrap().seq, 3);
        mixed.push(application_event(
            5,
            "task.changes_applied",
            json!({"intentSeq":3,"from":"b","to":"c"}),
        ));
        mixed.push(application_event(
            6,
            "task.apply_aborted",
            json!({"from":"a","to":"b"}),
        ));
        assert!(pending_apply(&mixed).unwrap().is_none());
        assert_eq!(last_applied(&mixed), Some("c"));
    }

    #[test]
    fn mismatched_or_ambiguous_outcomes_hold_application() {
        let intent = application_event(
            1,
            "task.apply_intent",
            json!({"protocol":1,"from":"a","to":"b"}),
        );
        for outcome in [
            json!({"intentSeq":99,"from":"a","to":"b"}),
            json!({"intentSeq":1,"from":"a","to":"other"}),
            json!({"from":"a","to":"b"}),
            json!({"intentSeq":"1","from":"a","to":"b"}),
        ] {
            let events = vec![
                intent.clone(),
                application_event(2, "task.changes_applied", outcome),
            ];
            assert!(pending_apply(&events).is_err());
            assert_eq!(last_applied(&events), None);
        }
        let mut legacy = vec![
            application_event(1, "task.apply_intent", json!({"from":"a","to":"b"})),
            application_event(2, "task.apply_aborted", json!({"from":"a","to":"b"})),
            application_event(3, "task.apply_intent", json!({"from":"a","to":"b"})),
            application_event(4, "task.apply_aborted", json!({"from":"a","to":"b"})),
        ];
        assert_eq!(pending_apply(&legacy).unwrap().unwrap().seq, 3);
        legacy.push(application_event(
            5,
            "task.apply_aborted",
            json!({"intentSeq":3,"from":"a","to":"b"}),
        ));
        assert!(pending_apply(&legacy).unwrap().is_none());
        let old = vec![
            application_event(1, "task.changes_applied", json!({"from":"a","to":"b"})),
            application_event(2, "task.changes_applied", json!({"from":"b","to":"c"})),
            application_event(3, "task.changes_applied", json!({"from":"a","to":"b"})),
        ];
        assert_eq!(last_applied(&old), Some("c"));
    }

    #[test]
    fn an_unrelated_receipt_cannot_hide_an_interrupted_application() {
        let (_dir, harness, repo, _from, _to) = interrupted_apply();
        harness
            .record(
                "task",
                None,
                "task.changes_applied",
                json!({"from":"old","to":"old"}),
            )
            .unwrap();
        let error = harness.apply_changes("task").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("journal d’application incohérent"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("b.txt")).unwrap(),
            "before\n"
        );
    }

    #[test]
    fn corrupt_application_images_never_create_a_recovery_receipt() {
        for corruption in ["paths", "postimage", "option"] {
            let (_dir, harness, repo, from, to) = interrupted_apply();
            let initial = harness.journal.task_events("task").unwrap();
            let original = initial
                .iter()
                .find(|event| event.kind == "task.apply_intent")
                .unwrap();
            let mut images = original.payload["images"].clone();
            match corruption {
                "paths" => images["paths"] = json!([]),
                "postimage" => images["after"] = images["before"].clone(),
                "option" => images["before"] = json!("--empty"),
                _ => unreachable!(),
            }
            harness
                .record(
                    "task",
                    None,
                    "task.apply_aborted",
                    json!({"from":from,"to":to}),
                )
                .unwrap();
            harness
                .record(
                    "task",
                    None,
                    "task.apply_intent",
                    json!({"from":from,"to":to,"images":images}),
                )
                .unwrap();
            let error = harness.apply_changes("task").unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("intention d’application incohérente"),
                "{corruption}: {error}"
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("a.txt")).unwrap(),
                "before\n"
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("b.txt")).unwrap(),
                "before\n"
            );
            let events = harness.journal.task_events("task").unwrap();
            assert!(events
                .iter()
                .all(|event| event.kind != "task.changes_applied"));
        }
    }

    #[test]
    fn duplicate_legacy_outcome_keeps_the_new_intent_recoverable() {
        for after in [false, true] {
            let (_dir, harness, repo, from, to) = interrupted_apply();
            let initial = harness.journal.task_events("task").unwrap();
            let original = initial
                .iter()
                .find(|event| event.kind == "task.apply_intent")
                .unwrap();
            let images = original.payload["images"].clone();
            let abort = json!({"from":from,"to":to,"reason":"interrupted_before_apply"});
            harness
                .record("task", None, "task.apply_aborted", abort.clone())
                .unwrap();
            let intent = harness
                .record(
                    "task",
                    None,
                    "task.apply_intent",
                    json!({"from":from,"to":to,"images":images}),
                )
                .unwrap();
            harness
                .record("task", None, "task.apply_aborted", abort)
                .unwrap();
            if after {
                apply_changes(&repo, &from, &to).unwrap();
            }
            assert_eq!(
                pending_apply(&harness.journal.task_events("task").unwrap())
                    .unwrap()
                    .unwrap()
                    .seq,
                intent.seq
            );
            assert_eq!(harness.apply_changes("task").unwrap().commit, to);
            assert_eq!(
                std::fs::read_to_string(repo.join("a.txt")).unwrap(),
                "after\n"
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("b.txt")).unwrap(),
                "after\n"
            );
            let events = harness.journal.task_events("task").unwrap();
            assert!(pending_apply(&events).unwrap().is_none());
            assert_eq!(last_applied(&events), Some(to.as_str()));
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.kind == "task.changes_applied")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn deletion_rechecks_an_application_intent_under_the_project_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (_dir, harness, repo, from, to) = interrupted_apply();
        let initial = harness.journal.task_events("task").unwrap();
        let images = initial
            .iter()
            .find(|event| event.kind == "task.apply_intent")
            .unwrap()
            .payload["images"]
            .clone();
        harness
            .record(
                "task",
                None,
                "task.apply_aborted",
                json!({"from":from,"to":to}),
            )
            .unwrap();
        let harness = Arc::new(harness);
        let lock = project_lock(&repo).unwrap();
        let held = lock.lock().unwrap();
        let (started, ready) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let other = Arc::clone(&harness);
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            let _ = finished.send(other.delete_task("task"));
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        // The intent appears while deletion cannot acquire the project lock.
        harness
            .record(
                "task",
                None,
                "task.apply_intent",
                json!({"from":from,"to":to,"images":images,"protocol":1}),
            )
            .unwrap();
        drop(held);
        let error = result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap_err();
        worker.join().unwrap();
        assert!(
            error.to_string().contains("application interrompue"),
            "{error}"
        );
        assert!(!harness.journal.task_events("task").unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "before\n"
        );
        assert_eq!(harness.apply_changes("task").unwrap().commit, to);
        harness.delete_task("task").unwrap();
        assert!(harness.journal.task_events("task").unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "after\n"
        );
    }

    #[test]
    fn applications_to_the_same_project_share_a_lock() {
        let dir = tempfile::tempdir().unwrap();
        let first = project_lock(dir.path()).unwrap();
        let second = project_lock(dir.path()).unwrap();
        let other = tempfile::tempdir().unwrap();
        let separate = project_lock(other.path()).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &separate));
    }

    #[test]
    fn the_project_file_lock_excludes_another_opener() {
        let (_dir, _harness, repo, _from, _to) = interrupted_apply();
        let lock = project_file_lock(&repo).unwrap();
        assert!(project_file_lock(&repo).is_err());
        drop(lock);
        assert!(project_file_lock(&repo).is_ok());
    }

    #[test]
    fn the_last_application_is_where_the_next_one_starts() {
        assert_eq!(last_applied(&[]), None);
        assert_eq!(last_applied(&[applied(1, "a"), applied(2, "b")]), Some("b"));
    }
}
