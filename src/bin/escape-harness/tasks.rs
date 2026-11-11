//! `task restore` and `task fork`: a task back to one of its checkpoints, or a
//! new task started from one (DEV-ESC-48). No engine runs: the next turn of the
//! task, wherever it is reopened, reads what happened in its recap.
use crate::cli::Options;
use crate::engines::require_sandbox;
use crate::runs::{harness, stamp, warn_transcripts};
use crate::term::{paint, DIM};
use escape_harness::harness::Forked;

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
                "Pour annuler : escape-harness task restore {task} {}",
                restored.backup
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
