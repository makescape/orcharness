//! Session commands. The harness owns the history and each live task's state.
use crate::install::HarnessKind;
use crate::tui::{export::Export, sessions::belongs};
use crate::{daemon::Daemon, endpoint, say, start_daemon, Options};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::Path;

pub mod wait;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    task_id: String,
    repo: Option<String>,
    title: Option<String>,
    state: Option<String>,
    updated_at_ms: Option<i64>,
    #[serde(default)]
    archived: bool,
}

#[derive(Deserialize)]
struct Snapshot {
    tasks: Vec<Row>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    id: String,
    folder: Option<String>,
    status: String,
    title: Option<String>,
    updated_at_ms: Option<i64>,
    archived: bool,
}

pub fn list(options: &Options) -> Result<(), String> {
    let folder = (!options.all && options.ssh.is_none())
        .then(std::env::current_dir)
        .transpose()
        .map_err(|error| trf!("current folder: {error}", "dossier courant : {error}"))?;
    let endpoint = endpoint(options)?;
    let daemon = endpoint.start(|_| {})?;
    let sessions = read_sessions(
        &daemon,
        endpoint.kind(),
        folder.as_deref(),
        options.archived,
    )?;
    let invalid = |error| trf!("session list: {error}", "liste des sessions : {error}");
    if options.json {
        say(serde_json::to_string(&sessions).map_err(invalid)?);
    } else {
        if sessions.is_empty() {
            // Not on standard output: a script reads no session there.
            eprintln!("{}", none(options));
        }
        for session in sessions {
            say(format_args!(
                "{}\t{}\t{}\t{}",
                session.id,
                session.status,
                session.folder.as_deref().unwrap_or_default(),
                session.title.as_deref().unwrap_or_default(),
            ));
        }
    }
    Ok(())
}

fn none(options: &Options) -> &'static str {
    match (options.all || options.ssh.is_some(), options.archived) {
        (true, true) => tr!("No session.", "Aucune session."),
        (true, false) => tr!(
            "No session. --archived shows the archived ones too.",
            "Aucune session. --archived montre aussi les archivées."
        ),
        (false, true) => tr!(
            "No session in this folder. --all shows those of every folder.",
            "Aucune session dans ce dossier. --all montre celles de tous les dossiers."
        ),
        (false, false) => tr!(
            "No session in this folder. --all shows those of every folder, --archived the archived ones too.",
            "Aucune session dans ce dossier. --all montre celles de tous les dossiers, --archived aussi les archivées."
        ),
    }
}

/// The first message of each task and the time of its last one: Bash keeps no list that says them.
type History = HashMap<String, (Option<String>, Option<i64>)>;

fn first_and_last(daemon: &Daemon) -> Result<History, String> {
    use crate::tui::sessions::JOURNAL_LIMIT;
    let mut found = History::new();
    let mut before = None;
    let invalid = || {
        tr!(
            "invalid Bash history page",
            "page d’historique Bash invalide"
        )
        .to_owned()
    };
    loop {
        let asked =
            json!({ "limit": JOURNAL_LIMIT, "kinds": ["turn.started"], "beforeSeq": before });
        let page = daemon.call("harness_journal", asked)?;
        let turns = page.as_array().ok_or_else(invalid)?;
        // Newest first across all pages.
        for turn in turns {
            let task = turn["taskId"].as_str().ok_or_else(invalid)?;
            let (first, last) = found.entry(task.to_owned()).or_default();
            *last = last.or(turn["tsMs"].as_i64());
            if let Some(message) = turn["payload"]["consigne"].as_str() {
                *first = Some(crate::tui::sessions::first_line(message));
            }
        }
        if turns.len() < JOURNAL_LIMIT as usize {
            return Ok(found);
        }
        let seq = turns
            .last()
            .and_then(|row| row["seq"].as_u64())
            .ok_or_else(invalid)?;
        if before.is_some_and(|cursor| seq >= cursor) {
            return Err(invalid());
        }
        before = Some(seq);
    }
}

fn read_sessions(
    daemon: &Daemon,
    kind: HarnessKind,
    folder: Option<&Path>,
    include_archived: bool,
) -> Result<Vec<Session>, String> {
    let invalid = |error| trf!("session list: {error}", "liste des sessions : {error}");
    let durable = if kind == HarnessKind::Kernel {
        let rows = daemon.call(
            "harness_sessions",
            json!({ "includeArchived": include_archived }),
        )?;
        Some(serde_json::from_value::<Vec<Row>>(rows).map_err(invalid)?)
    } else {
        None
    };
    let snapshot = daemon.call("subscribe", json!({ "includeArchived": include_archived }))?;
    let Snapshot { mut tasks } = serde_json::from_value(snapshot).map_err(invalid)?;
    let mut states = HashMap::new();
    let rows = match durable {
        Some(rows) => {
            // The Kernel snapshot is live only. Closed sessions come from the durable list.
            states.extend(
                tasks
                    .into_iter()
                    .filter_map(|row| Some((row.task_id, row.state?))),
            );
            rows
        }
        None => {
            let mut said = first_and_last(daemon)?;
            for task in &mut tasks {
                let (first, last) = said.remove(&task.task_id).unwrap_or_default();
                task.title = task.title.take().or(first);
                task.updated_at_ms = task.updated_at_ms.or(last);
            }
            // Bash restores its saved sessions into the snapshot, in no particular order.
            tasks.sort_by(|a, b| {
                let newest = b.updated_at_ms.cmp(&a.updated_at_ms);
                newest.then_with(|| a.task_id.cmp(&b.task_id))
            });
            tasks
        }
    };
    let mut listed = Vec::new();
    for row in rows {
        if let Some(folder) = folder {
            let Some(repo) = row.repo.as_deref().map(Path::new) else {
                continue;
            };
            if !belongs(repo, folder) {
                // Only a hint to avoid a journal read per ordinary session. The
                // listing has no copy metadata, so creation must confirm the owner.
                if kind != HarnessKind::Kernel
                    || !repo
                        .ancestors()
                        .any(|path| path.extension().is_some_and(|ext| ext == "worktrees"))
                {
                    continue;
                }
                let created = require_session(daemon, &row.task_id)?;
                let payload = &created["payload"];
                if payload["repo"].as_str().map(Path::new) != Some(repo)
                    || !crate::tui::sessions::copy_source(payload)
                        .is_some_and(|source| belongs(&source, folder))
                {
                    continue;
                }
            }
        }
        listed.push(Session {
            status: states
                .remove(&row.task_id)
                .or(row.state)
                .unwrap_or_else(|| "closed".into()),
            id: row.task_id,
            folder: row.repo,
            title: row.title,
            updated_at_ms: row.updated_at_ms,
            archived: row.archived,
        });
    }
    Ok(listed)
}

pub fn delete(options: &Options, id: &str) -> Result<(), String> {
    let endpoint = endpoint(options)?;
    let kind = endpoint.kind();
    let daemon = endpoint.start(|_| {})?;
    if kind == HarnessKind::Bash {
        require_preservation(&daemon.call("harness_status", Value::Null)?)?;
    }
    let created = require_session(&daemon, id)?;
    if !options.yes {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return Err(tr!(
                "sessions delete needs confirmation in a terminal or --yes",
                "sessions delete demande une confirmation dans un terminal ou --yes"
            )
            .to_owned());
        }
        let question = deletion_asked(id, kind, &created["payload"]);
        crate::confirmation_prompt(std::io::stderr().lock(), &question)?;
        let mut answer = String::new();
        stdin.read_line(&mut answer).map_err(|error| {
            trf!(
                "could not read confirmation: {error}",
                "impossible de lire la confirmation : {error}"
            )
        })?;
        if !matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "o" | "oui"
        ) {
            eprintln!("{}", tr!("Nothing was deleted.", "Rien n’a été supprimé."));
            return Ok(());
        }
    }
    // The RPC only takes an ID. Check again immediately before sending it.
    check_creation(id, &created, &require_session(&daemon, id)?)?;
    let left = daemon.call("harness_delete", json!({ "taskId": id }))?;
    for path in kept_copies(&left) {
        eprintln!(
            "{}",
            trf!("Worktree kept: {path}", "Worktree conservé : {path}")
        );
    }
    say(trf!("Session {id} deleted.", "Session {id} supprimée."));
    Ok(())
}

fn require_preservation(status: &Value) -> Result<(), String> {
    if status["deleteProtocol"].as_u64() >= Some(2) && status["keptCopiesProtocol"] == 1 {
        return Ok(());
    }
    Err(tr!(
        "Bash deletion requires deleteProtocol 2 and keptCopiesProtocol 1 to preserve and list retained worktrees. Update and restart the daemon.",
        "La suppression sous Bash exige deleteProtocol 2 et keptCopiesProtocol 1 pour préserver et lister les worktrees conservés. Mets le daemon à jour et redémarre-le."
    )
    .to_owned())
}

fn check_creation(id: &str, observed: &Value, current: &Value) -> Result<(), String> {
    if ["seq", "tsMs"]
        .iter()
        .all(|&field| observed[field].as_i64() > Some(0) && observed[field] == current[field])
    {
        return Ok(());
    }
    Err(trf!(
        "cannot confirm the identity of session {id}. Nothing was deleted.",
        "impossible de confirmer l’identité de la session {id}. Rien n’a été supprimé."
    ))
}

/// What goes with the session `created` says: a worktree of the Kernel's own data folder, as earlier
/// versions made them, goes with what it holds; one beside the project stays when its work is
/// nowhere else.
fn deletion_asked(id: &str, kind: HarnessKind, created: &Value) -> String {
    if created["repo"] == "" {
        return trf!(
            "Permanently delete {id}, its transcript and all files in its projectless session folder? [y/N]",
            "Supprimer définitivement {id}, sa transcription et tous les fichiers de son dossier de session sans projet ? [o/N]"
        );
    }
    match kind == HarnessKind::Kernel && created["inPlace"] != true {
        true => trf!(
            "Permanently delete {id}, its transcript, its worktree and uncommitted changes? [y/N]",
            "Supprimer définitivement {id}, sa transcription, son worktree et ses changements non commités ? [o/N]"
        ),
        false => trf!(
            "Permanently delete {id} and its transcript? A session without a project loses all its files. A project worktree goes too, unless it holds work kept nowhere else. [y/N]",
            "Supprimer définitivement {id} et sa transcription ? Une session sans projet perd tous ses fichiers. Le worktree d’un projet part aussi, sauf s’il contient un travail gardé nulle part ailleurs. [o/N]"
        ),
    }
}

/// The worktrees a deleted session leaves, by the answer of `harness_delete`: all of them
/// (`keptCopies`, Bash), else the one it names (`keptCopy`, the Kernel).
pub(crate) fn kept_copies(left: &Value) -> Vec<&str> {
    match left["keptCopies"].as_array() {
        Some(copies) => copies
            .iter()
            .filter_map(|copy| copy["path"].as_str())
            .collect(),
        None => left["keptCopy"]["path"].as_str().into_iter().collect(),
    }
}

pub fn archive(options: &Options, id: &str, archived: bool) -> Result<(), String> {
    let daemon = start_for_mutation(options)?;
    require_session(&daemon, id)?;
    set_archived(&daemon, id, archived)?;
    say(if archived {
        trf!("Session {id} archived.", "Session {id} archivée.")
    } else {
        trf!("Session {id} unarchived.", "Session {id} désarchivée.")
    });
    Ok(())
}

fn start_for_mutation(options: &Options) -> Result<Daemon, String> {
    let endpoint = endpoint(options)?;
    if endpoint.kind() == HarnessKind::Bash {
        return Err(tr!(
            "archiving sessions requires the Kernel harness",
            "l’archivage des sessions exige le harness Kernel"
        )
        .to_owned());
    }
    endpoint.start(|_| {})
}

pub(crate) fn set_archived(daemon: &Daemon, id: &str, archived: bool) -> Result<(), String> {
    daemon.call(
        "harness_session_archive_set",
        json!({ "taskId": id, "archived": archived }),
    )?;
    Ok(())
}

/// Why the session could not be read; Bash refuses one it does not have.
fn session_error(id: &str, error: String) -> String {
    match error.contains("Unknown Bash session") {
        true => trf!("unknown session: {id}", "session inconnue : {id}"),
        false => trf!("session {id}: {error}", "session {id} : {error}"),
    }
}

fn require_session(daemon: &Daemon, id: &str) -> Result<Value, String> {
    // The Kernel returns no creation entry for an unknown session.
    let created = daemon
        .call(
            "harness_journal",
            json!({ "taskId": id, "kind": "task.created", "limit": 1 }),
        )
        .map_err(|error| session_error(id, error))?;
    match created.as_array().map(Vec::as_slice) {
        Some([event]) if event["kind"] == "task.created" && event["taskId"] == id => {
            Ok(event.clone())
        }
        Some([]) => Err(trf!("unknown session: {id}", "session inconnue : {id}")),
        _ => Err(trf!(
            "invalid journal for session {id}",
            "journal invalide pour la session {id}"
        )),
    }
}

pub fn export(options: &Options, id: &str, path: Option<&Path>) -> Result<(), String> {
    if path.is_some() && options.output.is_some() {
        return Err(tr!(
            "give the export path once, as a path or with --output",
            "indique une seule fois le chemin d’export, directement ou avec --output"
        )
        .to_owned());
    }
    let path = path.or(options.output.as_deref());
    if path.is_none()
        && (id.is_empty()
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
    {
        return Err(trf!(
            "session ID {id:?} cannot be used as a filename; give a path with --output",
            "l’identifiant {id:?} ne peut pas servir de nom de fichier. Indique un chemin avec --output"
        ));
    }
    let folder = std::env::current_dir()
        .map_err(|error| trf!("current folder: {error}", "dossier courant : {error}"))?;
    let daemon = start_daemon(options)?;
    let export = Export::new(id, &folder, path, options.json, options.force);
    write_transcript(&daemon, id, &export)?;
    say(export.path.display());
    Ok(())
}

fn write_transcript(daemon: &Daemon, id: &str, export: &Export) -> Result<(), String> {
    let read_error = |error| session_error(id, error);
    let entries = daemon
        .call("harness_transcript", json!({ "taskId": id }))
        .map_err(read_error)?;
    let Some(transcript) = entries.as_array() else {
        return Err(trf!(
            "invalid transcript for session {id}",
            "transcription invalide pour la session {id}"
        ));
    };
    if transcript.is_empty() {
        // The Kernel returns an empty transcript both for a session with no turns and
        // for an unknown ID. Look for its creation without resuming it.
        require_session(daemon, id)?;
    }
    let path = export.path.display();
    export.write(&entries).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            trf!(
                "{path} already exists. Use --force to overwrite it.",
                "{path} existe déjà. Utilise --force pour le remplacer."
            )
        } else {
            trf!(
                "Could not write {path}: {error}",
                "Impossible d’écrire {path} : {error}"
            )
        }
    })
}

#[cfg(all(test, unix))]
mod tests;
