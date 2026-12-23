//! `harness_delete`: what a session leaves is removed, and what belongs to the user is not.
//!
//! Its record goes last. A deletion that failed halfway, or that a crash cut, leaves a closed
//! session that can be deleted again; asked twice, it changes nothing.

use super::*;
use std::collections::BTreeSet;

impl Daemon {
    pub(super) fn delete(&self, params: &Value) -> Answer {
        let task = task_id(params)?;
        let state = self.state.lock().unwrap();
        if !state.sessions.contains_key(task) {
            return Ok(Value::Null);
        }
        let mut state = self.stopped(state, task)?;
        if (state.sessions.get(task)).is_some_and(|session| session.state == "running") {
            return Err("A new Bash turn started: stop it before deleting its session".into());
        }
        if let Some(title) = state.titles.get(task) {
            title.cancel();
        }
        let Some(mut session) = state.sessions.remove(task) else {
            return Ok(Value::Null);
        };
        // Its MCP servers stop with it: nobody waits for the answer.
        let _ = state.mcp.ask(json!({"op": "close", "session": task}));
        let homes: BTreeSet<PathBuf> = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".claude"))
            .into_iter()
            .chain(session.login.home.clone())
            .chain(state.sessions.values().filter_map(|s| s.login.home.clone()))
            .collect();
        // A large worktree takes time: the other sessions do not wait for it.
        drop(state);
        let removed = self.remove(&session, &homes);
        if let Err(error) = removed {
            session.state = "closed";
            let mut state = self.state.lock().unwrap();
            state.sessions.entry(task.to_owned()).or_insert(session);
            return Err(format!("Could not delete the Bash session: {error}"));
        }
        Ok(Value::Null)
    }

    fn remove(&self, session: &Session, homes: &BTreeSet<PathBuf>) -> Result<(), String> {
        let name = session.runs.file_name().ok_or("Missing session folder")?;
        forget_claude(session, homes).map_err(|error| error.to_string())?;
        if session.origin.as_os_str().is_empty() {
            // The folder made for a session without a project, by its own name: whatever the
            // record says, never another one.
            remove_dir(&self.data.join(SCRATCH).join(name))?;
        } else if session.base.is_some() {
            // Kept when it holds unfinished work: the session goes, that work does not.
            crate::changes::remove_worktree(&session.origin, &session.folder, name)?;
        }
        let _ = fs::remove_file(approval_socket(&session.runs, session.turns));
        remove_dir(&session.runs)
    }
}

/// Links are removed, not followed (Codex's sign-in is one).
pub(crate) fn remove_dir(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The conversations that Claude Code kept of the session, by the ids its own turns journaled.
/// Codex and Grok keep theirs in the session's folder.
fn forget_claude(session: &Session, homes: &BTreeSet<PathBuf>) -> std::io::Result<()> {
    let mut ids = BTreeSet::new();
    if session.engine == ENGINE {
        ids.insert(session.native_id.clone());
    }
    for turn in 1..=session.turns {
        read_progress(&session.runs.join(format!("{turn}.jsonl")), &mut 0, |row| {
            if row["role"] == "start"
                && row["backend"] == "claude"
                && let Some(id) = row["session_id"].as_str()
            {
                ids.insert(id.to_owned());
            }
        })?;
    }
    // A name of a file, never a path.
    ids.retain(|id| id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    for home in homes {
        let Ok(projects) = fs::read_dir(home.join("projects")) else {
            continue;
        };
        for project in projects.flatten() {
            if !project.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            for id in &ids {
                let kept = project.path().join(id);
                for gone in [
                    fs::remove_file(kept.with_extension("jsonl")),
                    fs::remove_dir_all(&kept),
                ] {
                    match gone {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            return Err(error);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    Ok(())
}
