//! `task restore` and `task fork`: a task back to one of its checkpoints, or a
//! new task started from one (DEV-ESC-48). `task rebase`: its change replayed on
//! the project's current commit (flag `changes.rebase`). No engine runs: the next turn of the
//! task, wherever it is reopened, reads what happened in its recap. `task publish`:
//! the task's change as one commit on a new branch pushed to `origin` (`changes.publish`).
use crate::cli::Options;
use crate::engines::require_sandbox;
use crate::runs::{harness, stamp, warn_transcripts};
use crate::term::{paint, BOLD, DIM};
use termorcharness::harness::{Forked, PublishRequest, PullRequest};

pub fn delete(options: &Options, task: &str) -> Result<(), String> {
    termorcharness_git::validate_task_id(task).map_err(|e| e.to_string())?;
    let harness = harness(options)?;
    let events = harness
        .journal()
        .task_events(task)
        .map_err(|e| e.to_string())?;
    let created = events
        .iter()
        .find(|event| event.kind == "task.created")
        .ok_or_else(|| format!("La tâche {task} est absente du journal."))?;
    if let Some(turn) = termorcharness::harness::unfinished_turn(&events) {
        return Err(termorcharness::harness::HarnessError::TurnRunning(turn).to_string());
    }
    harness.delete_task(task).map_err(|e| e.to_string())?;
    let worktree = if created.payload["inPlace"] == true {
        ""
    } else {
        "worktree, "
    };
    println!("Tâche {task} supprimée avec ses données ({worktree}fichiers temporaires, checkpoints, transcription et journal).");
    Ok(())
}

pub fn restore(options: &Options, task: &str, checkpoint: &str) -> Result<(), String> {
    require_sandbox()?;
    let harness = harness(options)?;
    let restored = harness
        .restore_task(task, checkpoint)
        .map_err(|e| e.to_string())?;
    let target = match restored.turn {
        Some(0) => "au départ de la tâche".to_owned(),
        Some(n) => format!("au checkpoint du tour {n}"),
        None => format!("au checkpoint {}", restored.target),
    };
    println!(
        "{task} est revenue {target} : {} fichier(s) réécrit(s) ou retiré(s).",
        restored.files.len()
    );
    println!(
        "{}",
        paint(
            DIM,
            &format!(
                "Pour annuler : termorcharness task restore {task} {}",
                restored.backup
            )
        )
    );
    warn_transcripts(&harness);
    Ok(())
}

pub fn rebase(options: &Options, task: &str) -> Result<(), String> {
    require_sandbox()?;
    let harness = harness(options)?;
    let rebased = harness
        .rebase_task(task, options.with_conflicts)
        .map_err(|e| e.to_string())?;
    let short = |commit: &str| commit.get(..12).unwrap_or(commit).to_owned();
    println!(
        "{task} part maintenant du commit {} du projet (avant : {}) : {} fichier(s) réécrit(s) \
         ou retiré(s), {} changement(s) à appliquer.",
        short(&rebased.new_base),
        short(&rebased.old_base),
        rebased.files.len(),
        rebased.changes.len()
    );
    if !rebased.conflicts.is_empty() {
        println!(
            "Conflits posés dans le dossier de la tâche, à résoudre par un tour avant d'appliquer : {}",
            rebased.conflicts.join(", ")
        );
    }
    if !rebased.project_dirty.is_empty() {
        println!(
            "Le projet a des changements non commités ({} fichier(s)) : « Appliquer » refusera ceux \
             qu'il touche.",
            rebased.project_dirty.len()
        );
    }
    println!(
        "{}",
        paint(
            DIM,
            &format!(
                "Pour annuler : termorcharness task restore {task} {}",
                rebased.backup
            )
        )
    );
    warn_transcripts(&harness);
    Ok(())
}

pub fn fork(options: &Options, source: &str, checkpoint: &str) -> Result<(), String> {
    require_sandbox()?;
    let harness = harness(options)?;
    let id = format!("fork-{}", stamp());
    let Forked { task, .. } = harness
        .fork_task(source, checkpoint, &id)
        .map_err(|e| e.to_string())?;
    let path = task.worktree.path.clone();
    harness.close_task(task).map_err(|e| e.to_string())?;
    println!("Tâche {id}, partie de {source} : {}", path.display());
    warn_transcripts(&harness);
    Ok(())
}

/// `task publish`: the human's decision. A tainted task is refused unless
/// `--allow-tainted` says the diff was read; a secret file or a known secret
/// value in the change is refused whatever is passed.
pub fn publish(options: &Options, task: &str) -> Result<(), String> {
    let harness = harness(options)?;
    if options.allow_tainted {
        println!(
            "{}",
            paint(
                BOLD,
                "--allow-tainted : si la tâche est contaminée, elle est publiée quand même et le \
                 journal le garde. Les fichiers et valeurs secrets restent refusés."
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
        "{task} publiée : branche {} sur {} (commit {}, {} fichier(s)).",
        published.branch,
        published.remote,
        &published.commit[..published.commit.len().min(12)],
        published.files.len()
    );
    match &published.pull_request {
        Some(PullRequest::Draft { url }) => println!("Pull request en brouillon : {url}"),
        Some(PullRequest::Compare { url }) => println!("Ouvre la pull request : {url}"),
        None => println!("Hébergeur inconnu : ouvre la pull request depuis sa page."),
    }
    let scan = &published.secret_scan;
    if scan.already_published_count > 0 {
        println!(
            "{} fichier(s) modifié(s) portaient déjà une valeur secrète connue à leur départ, déjà sur \
             origin ({}{}) : publiés, rien de nouveau n’y est lisible.",
            scan.already_published_count,
            scan.already_published
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
            if scan.already_published_count > 10 {
                ", …"
            } else {
                ""
            }
        );
    }
    if scan.unscanned_count > 0 || scan.walk_cut {
        let mut said = String::from("Recherche de valeurs secrètes incomplète : ");
        if scan.unscanned_count > 0 {
            said.push_str(&format!(
                "{} fichier(s) non lus en entier ({}{}). ",
                scan.unscanned_count,
                scan.unscanned
                    .iter()
                    .take(10)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                if scan.unscanned_count > 10 {
                    ", …"
                } else {
                    ""
                }
            ));
        }
        if scan.walk_cut {
            said.push_str(
                "Des fichiers secrets trop profonds ou trop nombreux n’ont pas été lus. ",
            );
        }
        said.push_str("Relis ces fichiers avant de fusionner.");
        println!("{}", paint(BOLD, &said));
    }
    if published.allowed_tainted {
        println!("Tâche contaminée publiée sur ta décision (--allow-tainted), notée au journal.");
    }
    if let Some(error) = &published.pull_request_error {
        println!(
            "{}",
            paint(DIM, &format!("gh n’a pas ouvert de brouillon : {error}"))
        );
    }
    Ok(())
}
