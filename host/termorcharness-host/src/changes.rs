//! What a task changed: the diff between its base commit and its latest
//! checkpoint, read from the user's repository. The worktree and the
//! checkout are never touched; git runs without external diff or textconv.
use std::path::Path;
use termorcharness_core::harness::{last_applied, pending_apply};
use termorcharness_git::GitError;
use termorcharness_store::journal::Journal;

fn apply_recovery(repo: &Path, event: &termorcharness_store::journal::Event) -> ApplyRecovery {
    let observed =
        serde_json::from_value::<termorcharness_git::ApplyImages>(event.payload["images"].clone())
            .ok()
            .and_then(|images| {
                let from = event.payload["from"].as_str()?;
                let to = event.payload["to"].as_str()?;
                termorcharness_git::validate_apply_images(repo, from, to, &images).ok()?;
                let after =
                    termorcharness_git::matches_apply_image(repo, &images.after, &images.paths)
                        .ok()?;
                let before =
                    termorcharness_git::matches_apply_image(repo, &images.before, &images.paths)
                        .ok()?;
                Some((before, after))
            });
    let (state, reason, action) = match observed {
        Some((_, true)) => (
            "after",
            "Les fichiers correspondent au résultat attendu de l’application interrompue.",
            "Demander à nouveau l’application pour enregistrer son reçu.",
        ),
        Some((true, false)) => (
            "before",
            "Les fichiers correspondent à l’état précédant l’application interrompue.",
            "Demander à nouveau l’application pour réconcilier et poursuivre.",
        ),
        _ => (
            "uncertain",
            "Le résultat de l’application interrompue ne peut pas être déterminé.",
            "Vérifier les fichiers du projet et résoudre les divergences avant de réessayer.",
        ),
    };
    ApplyRecovery {
        state: state.into(),
        reason: reason.into(),
        action: action.into(),
        checkpoint: event.payload["to"].as_str().map(str::to_owned),
    }
}

/// Lines kept for the whole diff; the file list stays complete beyond it.
pub(crate) const MAX_LINES: usize = 4000;

pub use termorcharness_rpc::changes::{ApplyRecovery, Changes, ChangesState, DiffLine, FileChange};

/// `@@ -12,3 +12,4 @@` → (12, 12).
fn hunk_start(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split_whitespace().skip(1);
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let first = |range: &str| range.split(',').next()?.parse().ok();
    Some((first(old)?, first(new)?))
}

/// Parses `git diff` output; stops keeping lines after `max_lines`.
pub fn parse(diff: &str, max_lines: usize) -> (Vec<FileChange>, bool) {
    let mut files: Vec<FileChange> = Vec::new();
    let (mut a, mut b) = (0u32, 0u32);
    let mut kept = 0usize;
    let mut truncated = false;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.split_once(" b/").map_or(rest, |(_, p)| p).to_string();
            files.push(FileChange {
                path,
                status: "M".into(),
                add: 0,
                del: 0,
                binary: false,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if line.starts_with("new file mode") {
            file.status = "A".into();
        } else if line.starts_with("deleted file mode") {
            file.status = "D".into();
        } else if let Some(to) = line.strip_prefix("rename to ") {
            file.status = "R".into();
            file.path = to.to_string();
        } else if line.starts_with("Binary files ") {
            file.binary = true;
        } else if line.starts_with("@@") {
            if let Some((old, new)) = hunk_start(line) {
                (a, b) = (old, new);
            }
        } else if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with('\\') {
            continue;
        } else if let Some(kind) = line.chars().next().filter(|c| matches!(c, ' ' | '+' | '-')) {
            let text = line[1..].to_string();
            let (left, right) = match kind {
                '+' => {
                    file.add += 1;
                    b += 1;
                    (None, Some(b - 1))
                }
                '-' => {
                    file.del += 1;
                    a += 1;
                    (Some(a - 1), None)
                }
                _ => {
                    a += 1;
                    b += 1;
                    (Some(a - 1), Some(b - 1))
                }
            };
            if kept < max_lines {
                kept += 1;
                file.lines.push(DiffLine {
                    a: left,
                    b: right,
                    kind: kind.to_string(),
                    text,
                });
            } else {
                truncated = true;
            }
        }
    }
    (files, truncated)
}

/// `Changes` lives in `termorcharness_rpc`: its empty constructor is a function of its own here.
fn empty(state: ChangesState, repo: String, base: String, applied: Option<String>) -> Changes {
    Changes {
        state,
        repo,
        base,
        checkpoint: None,
        applied,
        apply_recovery: None,
        assembly_recovery: None,
        files: Vec::new(),
        truncated: false,
    }
}

pub fn task_changes(journal: &Journal, task_id: &str) -> Result<Changes, String> {
    let events = journal.task_events(task_id).map_err(|e| e.to_string())?;
    // The window knows the task before `harness_start` journals it.
    let Some(created) = events.iter().find(|e| e.kind == "task.created") else {
        return Ok(empty(
            ChangesState::Starting,
            String::new(),
            String::new(),
            None,
        ));
    };
    let field = |key: &str| {
        created.payload[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("task.created sans {key}"))
    };
    let (repo, reference) = (field("repo")?, field("checkpointRef")?);
    field("base")?;
    // `task.created.base`, unless a rebase moved it since.
    let base = termorcharness_core::harness::task_base(&events).unwrap_or_default();
    let applied = last_applied(&events).map(str::to_owned);
    let recovery = match pending_apply(&events) {
        Ok(Some(event)) => Some(apply_recovery(Path::new(&repo), event)),
        Ok(None) => None,
        Err(reason) => Some(ApplyRecovery {
            state: "uncertain".into(),
            reason: reason.into(),
            action: "Vérifier le journal avant toute nouvelle application.".into(),
            checkpoint: events
                .iter()
                .rev()
                .find(|event| event.kind == "task.apply_intent")
                .and_then(|event| event.payload["to"].as_str())
                .map(str::to_owned),
        }),
    };
    // A read must not mutate the worktree while an assembly may still be in
    // progress. Only explicit reconciliation classifies the actual images.
    let assembly_recovery =
        termorcharness_core::harness::assembly_recovery_needed(&events).then(|| ApplyRecovery {
            state: "uncertain".into(),
            reason: "L’état de l’assemblage est incertain ou son journal est incohérent.".into(),
            action: "Réconcilier l’assemblage avant de continuer.".into(),
            checkpoint: events
                .iter()
                .rev()
                .find(|event| event.kind == "plan.assembly_intent")
                .and_then(|event| event.payload["proposal"]["candidate"].as_str())
                .map(str::to_owned),
        });
    // git would fail on it at every read: `cannot change to …`.
    if matches!(std::fs::metadata(&repo), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        let mut changes = empty(ChangesState::FolderMissing, repo, base, applied);
        changes.apply_recovery = recovery;
        changes.assembly_recovery = assembly_recovery;
        return Ok(changes);
    }
    // A task without a worktree has its history in termorcharness's data, not in its folder.
    let git_dir = created.payload["gitDir"].as_str().map(Path::new);
    let read = |args: &[&str]| termorcharness_git::read_history(Path::new(&repo), git_dir, args);
    // `--quiet`: git says nothing of a ref that does not exist yet, and fails aloud
    // for the rest. A repository it refuses is an error, not a task with no change.
    let checkpoint = match read(&["rev-parse", "--verify", "--quiet", &reference]) {
        Ok(found) => Some(found.trim().to_string()).filter(|s| !s.is_empty()),
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => None,
        Err(error) => return Err(error.to_string()),
    };
    let Some(commit) = checkpoint.clone() else {
        let mut changes = empty(ChangesState::Ready, repo, base, applied);
        changes.apply_recovery = recovery;
        changes.assembly_recovery = assembly_recovery;
        return Ok(changes);
    };
    let diff = read(&[
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--find-renames",
        &base,
        &commit,
    ])
    .map_err(|e| e.to_string())?;
    let (files, truncated) = parse(&diff, MAX_LINES);
    Ok(Changes {
        state: ChangesState::Ready,
        repo,
        base,
        checkpoint,
        applied,
        apply_recovery: recovery,
        assembly_recovery,
        files,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const DIFF: &str = "diff --git a/inventory.py b/inventory.py
index 1111111..2222222 100644
--- a/inventory.py
+++ b/inventory.py
@@ -10,2 +10,2 @@ ITEMS = [
 def total_value(items):
-    return sum(item[\"price\"] for item in items)
+    return sum(item[\"price\"] * item[\"qty\"] for item in items)
diff --git a/test_inventory.py b/test_inventory.py
new file mode 100644
index 0000000..3333333
--- /dev/null
+++ b/test_inventory.py
@@ -0,0 +1,2 @@
+import unittest
+from inventory import total_value
\\ No newline at end of file
diff --git a/logo.png b/logo.png
new file mode 100644
Binary files /dev/null and b/logo.png differ
";

    #[test]
    fn a_unified_diff_becomes_files_with_numbered_lines() {
        let (files, truncated) = parse(DIFF, 100);
        assert!(!truncated);
        assert_eq!(files.len(), 3);
        let inventory = &files[0];
        assert_eq!(
            (inventory.path.as_str(), inventory.status.as_str()),
            ("inventory.py", "M")
        );
        assert_eq!((inventory.add, inventory.del), (1, 1));
        assert_eq!(
            inventory.lines[0],
            DiffLine {
                a: Some(10),
                b: Some(10),
                kind: " ".into(),
                text: "def total_value(items):".into()
            }
        );
        assert_eq!(
            (inventory.lines[1].a, inventory.lines[1].b),
            (Some(11), None)
        );
        assert_eq!(
            (inventory.lines[2].a, inventory.lines[2].b),
            (None, Some(11))
        );
        assert_eq!(
            (files[1].status.as_str(), files[1].add, files[1].lines.len()),
            ("A", 2, 2)
        );
        assert!(files[2].binary);
    }

    #[test]
    fn lines_beyond_the_limit_are_counted_but_not_kept() {
        let (files, truncated) = parse(DIFF, 2);
        assert!(truncated);
        assert_eq!(files[0].lines.len(), 2);
        assert_eq!(files[1].lines.len(), 0);
        assert_eq!(files[1].add, 2);
    }

    #[test]
    fn a_folder_task_reads_its_diff_from_termorcharness_s_repository() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        let git_dir = dir.path().join("repos");
        std::fs::create_dir_all(&folder).unwrap();
        let git_args = [
            format!("--git-dir={}", git_dir.display()),
            format!("--work-tree={}", folder.display()),
            "-c".into(),
            "user.name=t".into(),
            "-c".into(),
            "user.email=t@t".into(),
        ];
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&folder)
                .args(&git_args)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        run(&["init", "-q"]);
        std::fs::write(folder.join("a.txt"), "un\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "base"]);
        let base = run(&["rev-parse", "HEAD"]);
        std::fs::write(folder.join("a.txt"), "deux\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "next"]);
        let reference = "refs/termorcharness/checkpoints/desk-f";
        run(&["update-ref", reference, "HEAD"]);

        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        journal
            .append(
                "desk-f",
                None,
                "task.created",
                serde_json::json!({
                    "repo": folder, "base": base, "checkpointRef": reference, "gitDir": git_dir,
                }),
            )
            .unwrap();
        let changes = task_changes(&journal, "desk-f").unwrap();
        assert_eq!(changes.state, ChangesState::Ready);
        assert_eq!(changes.files.len(), 1);
        assert_eq!(changes.files[0].path, "a.txt");
        assert!(!folder.join(".git").exists());
    }

    #[test]
    fn a_task_not_journaled_yet_is_starting_and_a_deleted_folder_is_said_so() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        let starting = task_changes(&journal, "desk-new").unwrap();
        assert_eq!(starting.state, ChangesState::Starting);
        assert!(starting.files.is_empty() && starting.checkpoint.is_none());

        let gone = dir.path().join("supprime");
        journal
            .append(
                "desk-gone",
                None,
                "task.created",
                serde_json::json!({ "repo": gone, "base": "abc", "checkpointRef": "refs/termorcharness/checkpoints/desk-gone" }),
            )
            .unwrap();
        let missing = task_changes(&journal, "desk-gone").unwrap();
        assert_eq!(missing.state, ChangesState::FolderMissing);
        assert_eq!(missing.repo, gone.display().to_string());
        assert!(missing.files.is_empty());
        let json = serde_json::to_value(&missing).unwrap();
        assert_eq!(json["state"], "folderMissing");
        assert!(json.get("applyRecovery").is_none());
        journal
            .append(
                "desk-gone",
                None,
                "task.apply_intent",
                serde_json::json!({"from":"base", "to": "abc"}),
            )
            .unwrap();
        let recovery = task_changes(&journal, "desk-gone")
            .unwrap()
            .apply_recovery
            .unwrap();
        assert_eq!(recovery.checkpoint.as_deref(), Some("abc"));
        assert_eq!(recovery.state, "uncertain");
        assert!(!recovery.reason.is_empty() && !recovery.action.is_empty());
        journal
            .append(
                "desk-gone",
                None,
                "task.apply_aborted",
                serde_json::json!({"from":"base", "to":"abc"}),
            )
            .unwrap();
        assert!(task_changes(&journal, "desk-gone")
            .unwrap()
            .apply_recovery
            .is_none());
    }

    #[test]
    fn interrupted_apply_view_distinguishes_before_after_and_diverged() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("file"), "before").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", "base"]);
        let worktree = termorcharness_git::Worktree::create(
            &repo,
            &dir.path().join("wt"),
            "apply-view",
            "HEAD",
        )
        .unwrap();
        std::fs::write(worktree.path.join("file"), "after").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let to = worktree.checkpoint("change", &scratch).unwrap().commit;
        let images = termorcharness_git::prepare_apply(&repo, &worktree.base, &to).unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        let event = journal
            .append(
                "task",
                None,
                "task.apply_intent",
                serde_json::json!({"from": worktree.base, "to": to, "images": images}),
            )
            .unwrap();
        assert_eq!(apply_recovery(&repo, &event).state, "before");
        let mut corrupted = event.clone();
        corrupted.payload["images"]["paths"] = serde_json::json!([]);
        assert_eq!(apply_recovery(&repo, &corrupted).state, "uncertain");
        let mut corrupted = event.clone();
        corrupted.payload["images"]["after"] = corrupted.payload["images"]["before"].clone();
        assert_eq!(apply_recovery(&repo, &corrupted).state, "uncertain");
        std::fs::write(repo.join("file"), "after").unwrap();
        assert_eq!(apply_recovery(&repo, &event).state, "after");
        std::fs::write(repo.join("file"), "other").unwrap();
        assert_eq!(apply_recovery(&repo, &event).state, "uncertain");
    }

    #[test]
    fn inconsistent_application_receipt_is_visible_as_uncertain() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        journal.append("task", None, "task.created", serde_json::json!({
            "repo":dir.path().join("missing"), "base":"base", "checkpointRef":"refs/termorcharness/checkpoints/task"
        })).unwrap();
        journal
            .append(
                "task",
                None,
                "task.apply_intent",
                serde_json::json!({
                    "protocol":1,"from":"base","to":"candidate"
                }),
            )
            .unwrap();
        journal
            .append(
                "task",
                None,
                "task.changes_applied",
                serde_json::json!({
                    "intentSeq":999,"from":"base","to":"candidate"
                }),
            )
            .unwrap();
        let changes = task_changes(&journal, "task").unwrap();
        let recovery = changes.apply_recovery.unwrap();
        assert_eq!(recovery.state, "uncertain");
        assert!(recovery.reason.contains("incohérent"));
        assert!(recovery.action.contains("journal"));
        assert_eq!(recovery.checkpoint.as_deref(), Some("candidate"));
        assert!(changes.applied.is_none());
    }

    #[test]
    fn changes_exposes_an_unresolved_or_inconsistent_assembly() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        journal.append("desk-assembly", None, "task.created", serde_json::json!({
            "repo":dir.path().join("missing"), "base":"abc", "checkpointRef":"refs/termorcharness/checkpoints/desk-assembly"
        })).unwrap();
        assert!(task_changes(&journal, "desk-assembly")
            .unwrap()
            .assembly_recovery
            .is_none());
        let intent = journal
            .append(
                "desk-assembly",
                None,
                "plan.assembly_intent",
                serde_json::json!({"proposal":{"candidate":"abc"}}),
            )
            .unwrap();
        let recovery = task_changes(&journal, "desk-assembly")
            .unwrap()
            .assembly_recovery
            .unwrap();
        assert_eq!(recovery.state, "uncertain");
        assert_eq!(recovery.checkpoint.as_deref(), Some("abc"));
        journal
            .append(
                "desk-assembly",
                None,
                "plan.assembly_materialized",
                serde_json::json!({"intentSeq":intent.seq}),
            )
            .unwrap();
        assert!(task_changes(&journal, "desk-assembly")
            .unwrap()
            .assembly_recovery
            .is_none());
        journal
            .append(
                "desk-assembly",
                None,
                "plan.assembly_aborted",
                serde_json::json!({"intentSeq":intent.seq}),
            )
            .unwrap();
        assert!(task_changes(&journal, "desk-assembly")
            .unwrap()
            .assembly_recovery
            .is_some());
    }

    #[test]
    fn a_task_reads_its_diff_from_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "un\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "base"]);
        let base = termorcharness_git::read_history(repo, None, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        let created = serde_json::json!({ "repo": repo, "base": base, "checkpointRef": "refs/termorcharness/checkpoints/desk-t" });
        journal
            .append("desk-t", None, "task.created", created)
            .unwrap();
        assert!(task_changes(&journal, "desk-t").unwrap().files.is_empty());
        std::fs::write(repo.join("a.txt"), "deux\n").unwrap();
        run(&["commit", "-qam", "checkpoint"]);
        run(&[
            "update-ref",
            "refs/termorcharness/checkpoints/desk-t",
            "HEAD",
        ]);
        let changes = task_changes(&journal, "desk-t").unwrap();
        assert_eq!(changes.files.len(), 1);
        assert_eq!((changes.files[0].add, changes.files[0].del), (1, 1));
        assert_eq!(
            task_changes(&journal, "desk-unknown").unwrap().state,
            ChangesState::Starting
        );

        let gone = serde_json::json!({ "repo": repo.join("parti"), "base": base, "checkpointRef": "refs/termorcharness/checkpoints/desk-g" });
        journal
            .append("desk-g", None, "task.created", gone)
            .unwrap();
        // Said as such, never read as an empty diff.
        assert_eq!(
            task_changes(&journal, "desk-g").unwrap().state,
            ChangesState::FolderMissing
        );
        // A folder git refuses stays an error.
        let outside = tempfile::tempdir().unwrap();
        let refused = serde_json::json!({ "repo": outside.path(), "base": base, "checkpointRef": "refs/termorcharness/checkpoints/desk-r" });
        journal
            .append("desk-r", None, "task.created", refused)
            .unwrap();
        assert!(
            task_changes(&journal, "desk-r").is_err(),
            "not an empty diff"
        );
    }
}
