//! Keep active readers, terminal folder lookups and pending admissions out
//! of the interval between a final check and publication of its result.
use super::*;

#[derive(Default)]
pub(in crate::daemon) struct Registry {
    pub(super) permits: Vec<Permit>,
    writers: HashSet<String>,
    readers: HashMap<String, usize>,
}

impl Registry {
    pub(in crate::daemon) fn busy(&self) -> bool {
        !self.writers.is_empty()
    }
}

impl State {
    pub(in crate::daemon) fn check_reserved(&self, path: &Path) -> Result<(), String> {
        let overlaps = |folder: &Path| path.starts_with(folder) || folder.starts_with(path);
        if self.sessions.iter().any(|(id, task)| {
            (self.release.writers.contains(id) || suspended(task)) && overlaps(&task.folder)
        }) || self
            .aside
            .iter()
            .any(|s| s.suspended && s.folder.as_deref().is_some_and(overlaps))
        {
            return Err(refusal("reserved"));
        }
        Ok(())
    }
}

pub(in crate::daemon) struct Access<'a> {
    daemon: &'a Daemon,
    id: String,
    writer: bool,
}

impl Drop for Access<'_> {
    fn drop(&mut self) {
        let mut state = self.daemon.state.lock().unwrap();
        if self.writer {
            state.release.writers.remove(&self.id);
        } else if let Some(readers) = state.release.readers.get_mut(&self.id) {
            *readers -= 1;
            if *readers == 0 {
                state.release.readers.remove(&self.id);
            }
        }
        self.daemon.settled.notify_all();
    }
}

impl Daemon {
    /// These two readers take a directory instead of a task ID. A client
    /// can still have an old path after the session's copy was released.
    fn by_path(&self, folder: &Path) -> Result<Vec<Access<'_>>, String> {
        {
            let state = self.state.lock().unwrap();
            if !state.sessions.values().any(|task| task.managed.is_some())
                && !state.aside.iter().any(|s| s.suspended)
            {
                return Ok(Vec::new());
            }
            state.check_reserved(folder)?;
        }
        let canonical = folder.canonicalize().ok();
        let mut state = self.state.lock().unwrap();
        state.check_reserved(folder)?;
        if let Some(path) = &canonical {
            state.check_reserved(path)?;
        }
        let mut ids = Vec::new();
        for (id, task) in &state.sessions {
            if task.managed.is_some()
                && (folder.starts_with(&task.folder)
                    || canonical
                        .as_ref()
                        .is_some_and(|p| p.starts_with(&task.folder)))
            {
                check_identity(id, task, &self.data)?;
                ids.push(id.clone());
            }
        }
        Ok(ids
            .into_iter()
            .map(|id| {
                *state.release.readers.entry(id.clone()).or_default() += 1;
                Access {
                    daemon: self,
                    id,
                    writer: false,
                }
            })
            .collect())
    }

    pub(in crate::daemon) fn copy_access(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Vec<Access<'_>>, String> {
        if (method == "harness_catalog"
            || method == "harness_folder_kind" && params["managedWorktree"] == true)
            && let Some(path) = params["folder"].as_str().filter(|v| !v.is_empty())
        {
            return self.by_path(Path::new(path));
        }
        if !matches!(
            method,
            "harness_send"
                | "harness_resume"
                | "harness_delete"
                | "harness_close"
                | "harness_session_folder"
                | "harness_changes"
                | "harness_list_dir"
                | "harness_read_file"
                | "harness_turn_attachments"
                | orcharness_rpc::methods::TURN_CHANGES
                | orcharness_rpc::methods::SET_TURN_RETENTION
                | orcharness_rpc::methods::UNDO_CONVERSATION_TURN
                | orcharness_rpc::methods::REDO_CONVERSATION_TURN
                | SEND_FRESH
                | MANAGED_WORKTREE_CHECK
        ) {
            return Ok(Vec::new());
        }
        let Some(id) = params["taskId"].as_str() else {
            return Ok(Vec::new());
        };
        let mut state = self.state.lock().unwrap();
        let Some(task) = state.sessions.get(id).filter(|task| task.managed.is_some()) else {
            return Ok(Vec::new());
        };
        if state.release.writers.contains(id) {
            return Err(refusal(BUSY));
        }
        // Message retries must still be able to read an existing admission.
        // A new send checks this again inside begin, before any write.
        if !matches!(
            method,
            "harness_send" | "harness_resume" | SEND_FRESH | MANAGED_WORKTREE_CHECK
        ) {
            available(task).map_err(refusal)?;
        }
        *state.release.readers.entry(id.to_owned()).or_default() += 1;
        Ok(vec![Access {
            daemon: self,
            id: id.to_owned(),
            writer: false,
        }])
    }

    pub(in crate::daemon) fn exclusive(&self, id: &str) -> Result<Access<'_>, String> {
        let state = self.state.lock().unwrap();
        let (mut state, timeout) = self
            .settled
            .wait_timeout_while(state, Duration::from_secs(30), |state| {
                !state.shutdown
                    && (state.release.writers.contains(id)
                        || state.release.readers.contains_key(id))
            })
            .unwrap();
        if state.shutdown || timeout.timed_out() {
            return Err(refusal(BUSY));
        }
        state.release.writers.insert(id.to_owned());
        Ok(Access {
            daemon: self,
            id: id.to_owned(),
            writer: true,
        })
    }
}

pub(super) fn idle(state: &State, id: &str, task: &Session) -> Checked<()> {
    if state.shutdown
        || !matches!(task.state, "closed" | "idle")
        || state.making.keys().any(|key| state.is_making(key))
        || state.titles.get(id).is_some_and(title::Job::pending)
        || state
            .cards
            .values()
            .any(|pending| pending.card["taskId"] == id)
        || !task.copies_clear()
        || task.history.blocks_send()
    {
        return Err(BUSY);
    }
    if shared(state, id, task) {
        return Err("shared");
    }
    Ok(())
}
