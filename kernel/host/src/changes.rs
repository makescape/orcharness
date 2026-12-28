//! What a task changed: the diff between its base commit and its latest
//! checkpoint, read from the user's repository. The worktree and the
//! checkout are never touched; git runs without external diff or textconv.
use orcharness_kernel_core::harness::{last_applied, pending_apply};
use orcharness_kernel_git::GitError;
use orcharness_kernel_store::journal::Journal;
use std::path::Path;

fn apply_recovery(repo: &Path, event: &orcharness_kernel_store::journal::Event) -> ApplyRecovery {
    let observed = serde_json::from_value::<orcharness_kernel_git::ApplyImages>(
        event.payload["images"].clone(),
    )
    .ok()
    .and_then(|images| {
        let from = event.payload["from"].as_str()?;
        let to = event.payload["to"].as_str()?;
        orcharness_kernel_git::validate_apply_images(repo, from, to, &images).ok()?;
        let after =
            orcharness_kernel_git::matches_apply_image(repo, &images.after, &images.paths).ok()?;
        let before =
            orcharness_kernel_git::matches_apply_image(repo, &images.before, &images.paths).ok()?;
        Some((before, after))
    });
    let (state, reason, action) = match observed {
        Some((_, true)) => (
            "after",
            "The files match the expected result of the interrupted apply.",
            "Ask for the apply again to record its receipt.",
        ),
        Some((true, false)) => (
            "before",
            "The files match the state before the interrupted apply.",
            "Ask for the apply again to reconcile and go on.",
        ),
        _ => (
            "uncertain",
            "The result of the interrupted apply cannot be determined.",
            "Check the project files and resolve the differences before trying again.",
        ),
    };
    ApplyRecovery {
        state: state.into(),
        reason: reason.into(),
        action: action.into(),
        checkpoint: event.payload["to"].as_str().map(str::to_owned),
    }
}

/// Lines kept for the whole diff; the file list stays complete beyond it. A whole project in
/// one task is about 5,000 lines with its lockfile: the limit is for what nobody reads.
pub(crate) const MAX_LINES: usize = 20_000;

pub use orcharness_rpc::changes::{ApplyRecovery, Changes, ChangesState, DiffLine, FileChange};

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
    let mut hunk = None;
    let mut kept = 0usize;
    let mut truncated = false;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            hunk = None;
            // `a/<path> b/<path>`: the separator also occurs in valid paths. Renames
            // supply their destination separately, in `rename to` below.
            let path = rest
                .strip_prefix("a/")
                .and_then(|names| {
                    let middle = names.len().checked_sub(3)? / 2;
                    let name = names.get(..middle)?;
                    (names[middle..].strip_prefix(" b/") == Some(name)).then_some(name)
                })
                .unwrap_or_else(|| rest.split_once(" b/").map_or(rest, |(_, name)| name))
                .to_string();
            files.push(FileChange {
                path,
                old_path: None,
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
        } else if let Some(from) = line.strip_prefix("rename from ") {
            // This text-only parser cannot decode a quoted name reliably.
            // Session reads replace both names from the raw Git record below.
            file.old_path = (!from.starts_with('"')).then(|| from.to_owned());
        } else if let Some(to) = line.strip_prefix("rename to ") {
            file.status = "R".into();
            file.path = to.to_string();
        } else if line.starts_with("Binary files ") {
            file.binary = true;
        } else if line.starts_with("@@") {
            hunk = hunk_start(line);
        } else if let Some((a, b)) = &mut hunk {
            // Inside a hunk, `--- ` and `+++ ` are ordinary changes, not file headers.
            let Some(kind) = line.chars().next().filter(|c| matches!(c, ' ' | '+' | '-')) else {
                continue;
            };
            let text = line[1..].to_string();
            let (left, right) = match kind {
                '+' => {
                    file.add += 1;
                    *b += 1;
                    (None, Some(*b - 1))
                }
                '-' => {
                    file.del += 1;
                    *a += 1;
                    (Some(*a - 1), None)
                }
                _ => {
                    *a += 1;
                    *b += 1;
                    (Some(*a - 1), Some(*b - 1))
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

/// The patch's paths can be quoted, contain " b/" or even carry literal newlines.
/// Only the NUL-delimited names from the very same Git command are authoritative.
fn history_diff(bytes: &[u8]) -> Result<(Vec<FileChange>, bool), String> {
    if bytes.is_empty() {
        return Ok((Vec::new(), false));
    }
    let bad = || "Git did not identify every file of the session diff".to_owned();
    let split = bytes
        .windows(2)
        .position(|pair| pair == [0, 0])
        .ok_or_else(bad)?;
    let mut fields = bytes[..split].split(|b| *b == 0);
    let patch = std::str::from_utf8(&bytes[split + 2..]).map_err(|_| bad())?;
    let (files, mut truncated) = parse(patch, MAX_LINES);
    let mut files = files.into_iter();
    let mut result = Vec::new();
    let visible = |path: &str, renamed: bool| {
        // A single name comes from a NUL-delimited field. Both ends of a
        // rename must also be suitable for use as a review anchor.
        !path
            .chars()
            .any(|c| c.is_control() && (renamed || !matches!(c, '\n' | '\r' | '\t')))
            && path.split('/').all(|name| {
                !matches!(name, "" | "." | "..")
                    && !name.eq_ignore_ascii_case(".git")
                    && !name.eq_ignore_ascii_case(".orcharness-attachments")
                    && !name.eq_ignore_ascii_case(".termorcharness-attachments")
            })
            && orcharness_kernel_core::taint::secret_location(path).is_none()
    };
    while let Some(header) = fields.next() {
        let code = header
            .strip_prefix(b":")
            .and_then(|h| h.rsplit(|c| *c == b' ').next())
            .and_then(|status| status.first())
            .ok_or_else(bad)?;
        let mut name = || std::str::from_utf8(fields.next().ok_or_else(bad)?).map_err(|_| bad());
        let old = (*code == b'R').then(&mut name).transpose()?;
        let path = name()?;
        // A mode change between a link and an ordinary file has two patch headers.
        for _ in 0..if *code == b'T' { 2 } else { 1 } {
            let mut file = files.next().ok_or_else(bad)?;
            if old.is_some() != (file.status == "R") {
                return Err(bad());
            }
            if !visible(path, old.is_some())
                || old.is_some_and(|old| !visible(old, true) || old == path)
            {
                truncated = true;
                continue;
            }
            file.path = path.into();
            file.old_path = old.map(str::to_owned);
            result.push(file);
        }
    }
    if files.next().is_some() {
        return Err(bad());
    }
    Ok((result, truncated))
}

/// `Changes` lives in `orcharness_rpc`: its empty constructor is a function of its own here.
fn empty(state: ChangesState, repo: String, base: String, applied: Option<String>) -> Changes {
    Changes {
        state,
        repo,
        base,
        checkpoint: None,
        applied,
        apply_recovery: None,
        files: Vec::new(),
        truncated: false,
        roots: None,
    }
}

/// Reads the current worktree changes for a task located through its journal.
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
            .ok_or_else(|| format!("task.created without {key}"))
    };
    let (repo, reference) = (field("repo")?, field("checkpointRef")?);
    field("base")?;
    // `task.created.base`, unless a rebase moved it since.
    let base = orcharness_kernel_core::harness::task_base(&events).unwrap_or_default();
    let applied = last_applied(&events).map(str::to_owned);
    let recovery = match pending_apply(&events) {
        Ok(Some(event)) => Some(apply_recovery(Path::new(&repo), event)),
        Ok(None) => None,
        Err(reason) => Some(ApplyRecovery {
            state: "uncertain".into(),
            reason: reason.into(),
            action: "Check the journal before any new apply.".into(),
            checkpoint: events
                .iter()
                .rev()
                .find(|event| event.kind == "task.apply_intent")
                .and_then(|event| event.payload["to"].as_str())
                .map(str::to_owned),
        }),
    };
    // git would fail on it at every read: `cannot change to …`.
    if matches!(std::fs::metadata(&repo), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        let mut changes = empty(ChangesState::FolderMissing, repo, base, applied);
        changes.apply_recovery = recovery;
        return Ok(changes);
    }
    // A task without a worktree has its history in orcharness's data, not in its folder.
    let git_dir = created.payload["gitDir"].as_str().map(Path::new);
    let read = |args: &[&str]| orcharness_kernel_git::read_history(Path::new(&repo), git_dir, args);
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
        return Ok(changes);
    };
    let diff = orcharness_kernel_git::read_history_bytes(
        Path::new(&repo),
        git_dir,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--submodule=short",
            "--ignore-submodules=dirty",
            "--find-renames",
            "--patch-with-raw",
            "-z",
            &base,
            &commit,
            "--",
        ],
    )
    .map_err(|e| e.to_string())?;
    let (files, truncated) = history_diff(&diff)?;
    Ok(Changes {
        state: ChangesState::Ready,
        repo,
        base,
        checkpoint,
        applied,
        apply_recovery: recovery,
        files,
        truncated,
        roots: None,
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
    fn file_markers_inside_a_hunk_are_counted_as_code() {
        let diff = format!(
            "diff --git a/long.txt b/long.txt\n--- a/long.txt\n+++ b/long.txt\n@@ -1 +1,6000 @@\n--- old\n{}",
            "+++ new\n".repeat(6_000)
        );
        let (files, truncated) = parse(&diff, 5_000);
        assert!(truncated);
        let file = &files[0];
        assert_eq!((file.add, file.del, file.lines.len()), (6_000, 1, 5_000));
        assert_eq!(file.lines[0].text, "-- old");
        assert_eq!(file.lines[1].text, "++ new");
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
    fn dev_ins_257_a_single_name_is_delimited_by_nul_not_whitespace() {
        let diff = |path: &str| {
            let raw = format!(
                ":000000 100644 000 111 A\0{path}\0\0diff --git a/source b/target\nnew file mode 100644\n--- /dev/null\n+++ b/target\n@@ -0,0 +1 @@\n+ok\n"
            );
            history_diff(raw.as_bytes()).unwrap()
        };
        let path = "dossier/été\nretour\rligne\t2.txt";
        let (files, partial) = diff(path);
        assert!(!partial);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, path);
        assert_eq!(files[0].add, 1);
        for secret in [".env", ".ssh/key\n1", "a/.git/x\n", "../file", "a\u{1b}b"] {
            assert_eq!(diff(secret), (vec![], true));
        }
    }

    #[test]
    fn dev_ins_88_private_or_ambiguous_origins_cannot_be_attributed() {
        let diff = |old: &str, new: &str| {
            let raw = format!(
                ":100644 100644 111 111 R100\0{old}\0{new}\0\0diff --git a/source b/target\nrename from source\nrename to target\n"
            );
            history_diff(raw.as_bytes()).unwrap()
        };
        let (files, partial) = diff("before", "after");
        assert!(!partial);
        assert_eq!(files[0].old_path.as_deref(), Some("before"));
        assert_eq!(files[0].path, "after");
        assert!(files[0].lines.is_empty());
        for secret in [
            ".env",
            ".git/config",
            ".orcharness-attachments/lot/image",
            "../file",
            "/outside",
            "bad\nname",
        ] {
            assert_eq!(diff(secret, "after"), (vec![], true));
            assert_eq!(diff("before", secret), (vec![], true));
        }
        assert!(history_diff(b":100644 100644 111 111 R100\0source\0\0").is_err());
        assert!(history_diff(b":100644 100644 111 111 R100\0\xff\0target\0\0diff --git a/src b/target\nrename to target\n").is_err());
    }

    #[test]
    fn dev_ins_88_git_reports_the_source_of_a_renamed_and_edited_file() {
        let project = tempfile::tempdir().unwrap();
        let repo = project.path().join("project");
        std::fs::create_dir(&repo).unwrap();
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let old = "calculs b/été \"A\".py";
        let new = "tarifs printemps.py";
        run(&["init", "-q"]);
        std::fs::create_dir(repo.join("calculs b")).unwrap();
        let text = (1..=81).map(|i| format!("line {i}\n")).collect::<String>();
        std::fs::write(repo.join(old), &text).unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "base"]);
        let base = run(&["rev-parse", "HEAD"]);
        std::fs::remove_file(repo.join(old)).unwrap();
        std::fs::write(repo.join(new), text.replace("line 3\n", "new line\n")).unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "rename"]);
        let journal = Journal::open(project.path().join("journal.sqlite3")).unwrap();
        journal
            .append(
                "desk-f",
                None,
                "task.created",
                serde_json::json!({"repo":repo, "base":base, "checkpointRef":"HEAD"}),
            )
            .unwrap();
        let changes = task_changes(&journal, "desk-f").unwrap();
        assert_eq!(changes.files.len(), 1);
        let file = &changes.files[0];
        assert_eq!(file.path, new);
        assert_eq!(file.status, "R");
        assert_eq!(serde_json::to_value(file).unwrap()["oldPath"], old);
        assert_eq!((file.add, file.del), (1, 1));
        assert!(file.lines.iter().any(|l| l.a == Some(3) && l.b.is_none()));
    }

    #[test]
    fn a_nested_repository_keeps_its_name_and_only_its_commit() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let run = |cwd: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(cwd)
                .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        run(root, &["init", "-q"]);
        run(root, &["commit", "-qm", "base", "--allow-empty"]);
        let base = run(root, &["rev-parse", "HEAD"]);
        // The name itself contains the separator between the two paths of a patch.
        let name = "lib b/dépôt à part";
        let nested = root.join(name);
        std::fs::create_dir_all(&nested).unwrap();
        run(&nested, &["init", "-q"]);
        std::fs::write(nested.join("inside.txt"), "nested content\n").unwrap();
        run(&nested, &["add", "."]);
        run(&nested, &["commit", "-qm", "nested"]);
        let point = run(&nested, &["rev-parse", "HEAD"]);
        run(root, &["add", name]);
        run(root, &["commit", "-qm", "checkpoint"]);
        run(root, &["config", "diff.submodule", "diff"]);
        let journal = Journal::open(root.join("journal.sqlite3")).unwrap();
        journal
            .append(
                "t",
                None,
                "task.created",
                serde_json::json!({"repo": root, "base": base, "checkpointRef": "HEAD"}),
            )
            .unwrap();
        for prefix in ["false", "true"] {
            run(root, &["config", "diff.noprefix", prefix]);
            let changes = task_changes(&journal, "t").unwrap();
            assert_eq!(changes.files.len(), 1);
            let file = &changes.files[0];
            assert_eq!(file.path, name);
            assert_eq!(file.lines.len(), 1);
            assert_eq!(file.lines[0].text, format!("Subproject commit {point}"));
        }
    }

    #[test]
    fn a_folder_task_reads_its_diff_from_orcharness_kernel_s_repository() {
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
        let reference = "refs/orcharness/checkpoints/desk-f";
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

        let gone = dir.path().join("deleted");
        journal
            .append(
                "desk-gone",
                None,
                "task.created",
                serde_json::json!({ "repo": gone, "base": "abc", "checkpointRef": "refs/orcharness/checkpoints/desk-gone" }),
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
        let worktree = orcharness_kernel_git::Worktree::create(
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
        let images = orcharness_kernel_git::prepare_apply(&repo, &worktree.base, &to).unwrap();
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
            "repo":dir.path().join("missing"), "base":"base", "checkpointRef":"refs/orcharness/checkpoints/task"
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
        assert!(recovery.reason.contains("inconsistent"));
        assert!(recovery.action.contains("journal"));
        assert_eq!(recovery.checkpoint.as_deref(), Some("candidate"));
        assert!(changes.applied.is_none());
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
        let base = orcharness_kernel_git::read_history(repo, None, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        let created = serde_json::json!({ "repo": repo, "base": base, "checkpointRef": "refs/orcharness/checkpoints/desk-t" });
        journal
            .append("desk-t", None, "task.created", created)
            .unwrap();
        assert!(task_changes(&journal, "desk-t").unwrap().files.is_empty());
        std::fs::write(repo.join("a.txt"), "deux\n").unwrap();
        run(&["commit", "-qam", "checkpoint"]);
        run(&["update-ref", "refs/orcharness/checkpoints/desk-t", "HEAD"]);
        let changes = task_changes(&journal, "desk-t").unwrap();
        assert_eq!(changes.files.len(), 1);
        assert_eq!((changes.files[0].add, changes.files[0].del), (1, 1));
        assert_eq!(
            task_changes(&journal, "desk-unknown").unwrap().state,
            ChangesState::Starting
        );

        let gone = serde_json::json!({ "repo": repo.join("gone"), "base": base, "checkpointRef": "refs/orcharness/checkpoints/desk-g" });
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
        let refused = serde_json::json!({ "repo": outside.path(), "base": base, "checkpointRef": "refs/orcharness/checkpoints/desk-r" });
        journal
            .append("desk-r", None, "task.created", refused)
            .unwrap();
        assert!(
            task_changes(&journal, "desk-r").is_err(),
            "not an empty diff"
        );
    }
}
