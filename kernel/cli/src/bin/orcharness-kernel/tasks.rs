//! `task restore` and `task fork`: a task back to one of its checkpoints, or a
//! new task started from one (DEV-ESC-48). `task rebase`: its change replayed on
//! the project's current commit (flag `changes.rebase`). No engine runs: the next turn of the
//! task, wherever it is reopened, reads what happened in its recap. `task publish`:
//! the task's change as one commit on a new branch pushed to `origin` (`changes.publish`).
use crate::cli::Options;
use crate::engines::require_sandbox;
use crate::runs::{harness, stamp, warn_transcripts};
use crate::term::{paint, BOLD, DIM};
use orcharness_kernel::harness::{Forked, PublishRequest, PullRequest};

fn lock_for_mutation(options: &Options) -> Result<std::fs::File, String> {
    let data = options.data_dir();
    orcharness_kernel_platform::private_dir(&data).map_err(|error| error.to_string())?;
    let lock = orcharness_kernel_host::daemon::local::lock(&data);
    orcharness_kernel_host::daemon::instance::try_hold(&lock)
        .map_err(|error| format!("{}: {error}", lock.display()))?
        .ok_or_else(|| {
            format!(
                "The orcharness daemon or another harness holds {}. Run this operation through the daemon or close the other harness first.",
                data.display()
            )
        })
}

pub fn delete(options: &Options, task: &str) -> Result<(), String> {
    orcharness_kernel_git::validate_task_id(task).map_err(|e| e.to_string())?;
    let _instance = lock_for_mutation(options)?;
    let harness = harness(options)?;
    let events = harness
        .journal()
        .task_events(task)
        .map_err(|e| e.to_string())?;
    let created = events
        .iter()
        .find(|event| event.kind == "task.created")
        .ok_or_else(|| format!("Task {task} is not in the journal."))?;
    if let Some(turn) = orcharness_kernel::harness::unfinished_turn(&events) {
        return Err(orcharness_kernel::harness::HarnessError::TurnRunning(turn).to_string());
    }
    let kept = harness
        .delete_task_and_copy(task)
        .map_err(|e| e.to_string())?;
    let worktree = if created.payload["inPlace"] == true {
        ""
    } else {
        "worktree, "
    };
    println!("Task {task} deleted with its data ({worktree}temporary files, checkpoints, transcript and journal).");
    if let Some(kept) = kept {
        println!("Its copy {} stays: {}.", kept.path.display(), kept.why);
    }
    Ok(())
}

pub fn restore(options: &Options, task: &str, checkpoint: &str) -> Result<(), String> {
    let _instance = lock_for_mutation(options)?;
    require_sandbox()?;
    let harness = harness(options)?;
    let restored = harness
        .restore_task(task, checkpoint)
        .map_err(|e| e.to_string())?;
    let target = match restored.turn {
        Some(0) => "to the task's start".to_owned(),
        Some(n) => format!("to the checkpoint of turn {n}"),
        None => format!("to checkpoint {}", restored.target),
    };
    println!(
        "{task} went back {target}: {} file(s) rewritten or removed.",
        restored.files.len()
    );
    println!(
        "{}",
        paint(
            DIM,
            &format!(
                "To undo: orcharness-kernel task restore {task} {}",
                restored.backup
            )
        )
    );
    warn_transcripts(&harness);
    Ok(())
}

pub fn rebase(options: &Options, task: &str) -> Result<(), String> {
    let _instance = lock_for_mutation(options)?;
    require_sandbox()?;
    let harness = harness(options)?;
    let rebased = harness
        .rebase_task(task, options.with_conflicts)
        .map_err(|e| e.to_string())?;
    let short = |commit: &str| commit.get(..12).unwrap_or(commit).to_owned();
    println!(
        "{task} now starts from the project's commit {} (before: {}): {} file(s) rewritten \
         or removed, {} change(s) to apply.",
        short(&rebased.new_base),
        short(&rebased.old_base),
        rebased.files.len(),
        rebased.changes.len()
    );
    if !rebased.conflicts.is_empty() {
        println!(
            "Conflicts written in the task's folder, for a turn to resolve before applying: {}",
            rebased.conflicts.join(", ")
        );
    }
    if !rebased.project_dirty.is_empty() {
        println!(
            "The project has uncommitted changes ({} file(s)): \"Apply\" will refuse those \
             it touches.",
            rebased.project_dirty.len()
        );
    }
    println!(
        "{}",
        paint(
            DIM,
            &format!(
                "To undo: orcharness-kernel task restore {task} {}",
                rebased.backup
            )
        )
    );
    warn_transcripts(&harness);
    Ok(())
}

pub fn fork(options: &Options, source: &str, checkpoint: &str) -> Result<(), String> {
    let _instance = lock_for_mutation(options)?;
    require_sandbox()?;
    let harness = harness(options)?;
    let id = format!("fork-{}", stamp());
    let Forked { task, .. } = harness
        .fork_task(source, checkpoint, &id)
        .map_err(|e| e.to_string())?;
    let path = task.worktree.path.clone();
    harness.close_task(task).map_err(|e| e.to_string())?;
    println!("Task {id}, started from {source}: {}", path.display());
    warn_transcripts(&harness);
    Ok(())
}

/// `task publish`: the human's decision. A tainted task is refused unless
/// `--allow-tainted` says the diff was read; a secret file or a known secret
/// value in the change is refused whatever is passed.
pub fn publish(options: &Options, task: &str) -> Result<(), String> {
    let _instance = lock_for_mutation(options)?;
    let harness = harness(options)?;
    if options.allow_tainted {
        println!(
            "{}",
            paint(
                BOLD,
                "--allow-tainted: if the task is tainted, it is published anyway and the \
                 journal keeps it. Secret files and values stay refused."
            )
        );
    }
    let request = PublishRequest {
        branch: options.branch.clone(),
        message: options.message.clone(),
        title: None,
        allow_tainted: options.allow_tainted,
    };
    let published = harness
        .publish_changes(task, &request)
        .map_err(|e| e.to_string())?;
    println!(
        "{task} published: branch {} on {} (commit {}, {} file(s)).",
        published.branch,
        published.remote,
        &published.commit[..published.commit.len().min(12)],
        published.files.len()
    );
    match &published.pull_request {
        Some(PullRequest::Draft { url }) => println!("Draft pull request: {url}"),
        Some(PullRequest::Compare { url }) => println!("Open the pull request: {url}"),
        None => println!("Unknown host: open the pull request from its page."),
    }
    let scan = &published.secret_scan;
    if scan.already_published_count > 0 {
        println!(
            "{} modified file(s) already held a known secret value at their start, already on \
             origin ({}{}): published, nothing new is readable in them.",
            scan.already_published_count,
            scan.already_published
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
            if scan.already_published_count > 10 {
                ", ..."
            } else {
                ""
            }
        );
    }
    if scan.unscanned_count > 0 || scan.walk_cut {
        let mut said = String::from("Search for secret values incomplete: ");
        if scan.unscanned_count > 0 {
            said.push_str(&format!(
                "{} file(s) not read whole ({}{}). ",
                scan.unscanned_count,
                scan.unscanned
                    .iter()
                    .take(10)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                if scan.unscanned_count > 10 {
                    ", ..."
                } else {
                    ""
                }
            ));
        }
        if scan.walk_cut {
            said.push_str("Secret files too deep or too many were not read. ");
        }
        said.push_str("Read these files again before merging.");
        println!("{}", paint(BOLD, &said));
    }
    if published.allowed_tainted {
        println!(
            "Tainted task published on your decision (--allow-tainted), noted in the journal."
        );
    }
    if let Some(error) = &published.pull_request_error {
        println!(
            "{}",
            paint(DIM, &format!("gh did not open a draft: {error}"))
        );
    }
    Ok(())
}
