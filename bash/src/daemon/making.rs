//! Sessions being made (`harness_start`): Git may take long to make the worktree of a large
//! repository. That happens on a thread of the start, out of the lock of the sessions, so that
//! nobody else waits for it.
//!
//! The task is held from the moment its start is read (`reserve`) until its answer has left: what is
//! asked of that session meanwhile waits for it, in the order a client may count on, and finds it
//! there. Three calls do not wait: `harness_changes` says that it starts, `harness_delete` and the
//! end of the daemon give up what is being made.

use super::*;

/// One of them, by its task.
#[derive(Default)]
pub(super) struct Making {
    /// The session's folder in the data, once it is known.
    pub(super) name: String,
    /// Ends the Git that makes its worktree.
    given_up: Arc<AtomicBool>,
    deleted: bool,
    /// The conversation it goes on in (`import`), its own from then on.
    pub(super) import: Option<import::Key>,
    /// Its session is there, or will not be: its answer leaves.
    over: bool,
}

impl State {
    pub(super) fn is_making(&self, task: &str) -> bool {
        self.making.get(task).is_some_and(|making| !making.over)
    }

    /// A start is under way, or a turn.
    pub(super) fn at_work(&self) -> bool {
        self.release.busy()
            || self.making.values().any(|making| !making.over)
            || (self.sessions.values()).any(|session| session.state == "running")
    }
}

/// What a first message has ready before its session is there.
pub(super) struct Made {
    /// The session's folder in the data, and its engine's first thread.
    pub(super) name: String,
    pub(super) folder: PathBuf,
    pub(super) folder_identity: Option<String>,
    pub(super) managed: Option<Value>,
    /// The project; empty without one.
    pub(super) origin: PathBuf,
    /// The commit of its own worktree.
    pub(super) base: Option<String>,
    pub(super) start: Option<Start>,
    pub(super) created: u64,
    pub(super) roots: Vec<roots::Root>,
}

/// The files of a session that did not start: what was made of it, by its name.
pub(super) struct Unmade {
    pub(super) name: String,
    /// The project whose worktree was asked for.
    project: Option<PathBuf>,
    /// Once the managed checkout may exist, keep its key and never enter
    /// ordinary worktree cleanup, even after an interrupted start.
    managed_started: bool,
}

impl Daemon {
    /// Holds `task` for its start. `false`: another start holds it, or the session is there.
    /// `wait`: until that other one is over.
    pub(super) fn reserve(&self, task: &str, wait: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if wait {
            state = self.made(state, task);
        }
        if state.sessions.contains_key(task) || state.making.contains_key(task) {
            return false;
        }
        let made = Making::default();
        // The daemon ends: nothing is made any more.
        made.given_up.store(state.shutdown, Ordering::Release);
        state.making.insert(task.to_owned(), made);
        true
    }

    /// Its start is over, whatever came of it. Before its answer: the client that reads it finds
    /// the session as it is.
    pub(super) fn over(&self, task: &str) {
        if let Some(making) = self.state.lock().unwrap().making.get_mut(task) {
            making.over = true;
        }
    }

    /// After its answer: those that waited for it are answered next.
    pub(super) fn release(&self, task: &str) {
        self.state.lock().unwrap().making.remove(task);
        self.settled.notify_all();
    }

    /// Waits for the start of `task`, if one is under way.
    pub(super) fn made<'a>(
        &self,
        state: MutexGuard<'a, State>,
        task: &str,
    ) -> MutexGuard<'a, State> {
        let making = |state: &mut State| state.making.contains_key(task);
        self.settled.wait_while(state, making).unwrap()
    }

    /// The same for its deletion, which gives up what is being made.
    pub(super) fn unmade<'a>(
        &self,
        mut state: MutexGuard<'a, State>,
        task: &str,
    ) -> MutexGuard<'a, State> {
        if let Some(making) = state.making.get_mut(task) {
            making.deleted = true;
            making.given_up.store(true, Ordering::Release);
        }
        self.made(state, task)
    }

    /// Makes the folder of the session `id`, which `reserve` holds. `unmade`: what to take back
    /// if it does not start, once any of it is there. `Ok(None)`: `sent` was admitted already.
    pub(super) fn make(
        &self,
        id: &str,
        sent: &Message<'_>,
        unmade: &mut Option<Unmade>,
        guard: Option<orcharness_rpc::session::ManagedWorktreeGuard>,
    ) -> Result<Option<Made>, String> {
        if self.state.lock().unwrap().sessions.contains_key(id) {
            return Err("Bash session already exists".into());
        }
        let params = sent.params;
        let project = match &params["repo"] {
            Value::Null => None,
            Value::String(path) if path.trim().is_empty() => None,
            Value::String(path) => {
                // Reject the reserved name itself before following even its
                // first replaced component. Check again before admission.
                self.state.lock().unwrap().check_reserved(Path::new(path))?;
                let origin = fs::canonicalize(path).map_err(|error| error.to_string())?;
                self.state.lock().unwrap().check_reserved(&origin)?;
                validate_project(&origin, &self.data)?;
                Some(origin)
            }
            _ => return Err("Expected a project folder".into()),
        };
        let separate = params["placement"] == "worktree";
        if project.is_none() && separate {
            return Err("Bash worktree placement needs a Git repository".into());
        }
        let roots = roots::asked(params, sent.mode, project.as_deref(), &self.data)?;
        // Read by the runner, said here where the client gets the reason; before anything is
        // kept or made, so that a refused start can be tried again.
        crate::rules::user(sent.engine.as_deref().unwrap_or(ENGINE))?;
        let name = os::uuid().map_err(|error| error.to_string())?;
        let name = name.trim().to_owned();
        let plan = if let Some(guard) = guard {
            let stop = self
                .state
                .lock()
                .unwrap()
                .making
                .get(id)
                .map(|m| Arc::clone(&m.given_up))
                .ok_or("Unknown Bash start")?;
            let origin = project
                .as_deref()
                .ok_or_else(|| managed::refusal("noRepository"))?;
            if let Some(login) = Login::asked(params, sent.engine.as_deref().unwrap_or(ENGINE))? {
                login.check_home()?;
            }
            Some(managed::Plan::prepare(origin, guard, stop).map_err(managed::refusal)?)
        } else {
            None
        };
        let mut state = self.state.lock().unwrap();
        // Asked again: the same message may have come on another connection meanwhile.
        if state.started(sent.asked.as_ref())? {
            return Ok(None);
        }
        if let Some(why) = Self::given_up(&state, id) {
            return Err(why.into());
        }
        // Every check that needs nothing made has passed, and nothing is there yet.
        if let Some(origin) = project.as_deref() {
            state.check_reserved(origin)?;
        }
        if let Some(asked) = &sent.asked {
            state.starts.admit(asked, id, &name)?;
        }
        state.sequence += 1;
        let created = state.sequence;
        let making = state.making.get_mut(id).ok_or("Unknown Bash start")?;
        making.name.clone_from(&name);
        let given_up = Arc::clone(&making.given_up);
        drop(state);
        *unmade = Some(Unmade {
            name: name.clone(),
            project: project.clone().filter(|_| separate && plan.is_none()),
            managed_started: false,
        });
        let runs = self.data.join(&name);
        os::private_dir(&mut DirBuilder::new())
            .create(&runs)
            .and_then(|()| match sent.asked.is_some() {
                true => os::sync_dir(&self.data),
                false => Ok(()),
            })
            .map_err(|error| error.to_string())?;
        let now = now_millis();
        let mut managed = None;
        let (folder, base, start) = match (&project, plan) {
            (None, _) => (scratch(&self.data, &name)?, None, None),
            (Some(_), Some(plan)) => {
                let started = &mut unmade.as_mut().expect("unmade session").managed_started;
                let (folder, base, receipt) = plan
                    .create(id, &name, created, started)
                    .map_err(managed::refusal)?;
                managed = Some(receipt);
                let start = Start::at(&base, now);
                (folder, Some(base), Some(start))
            }
            (Some(origin), None) if separate => {
                let path = origin.to_string_lossy();
                fs::write(runs.join(PLACING), &*path).map_err(|error| error.to_string())?;
                let (folder, base) = crate::changes::worktree(origin, &name, &given_up)?;
                let start = Start::at(&base, now);
                (folder, Some(base), Some(start))
            }
            (Some(origin), None) => (origin.clone(), None, Start::of(origin, now)),
        };
        Ok(Some(Made {
            name,
            folder_identity: files::fingerprint(&folder),
            managed,
            folder,
            origin: project.unwrap_or_default(),
            base,
            start,
            created,
            roots,
        }))
    }

    /// Why the session `id`, made, does not start any more.
    pub(super) fn given_up(state: &State, id: &str) -> Option<&'static str> {
        if state.making.get(id).is_some_and(|making| making.deleted) {
            return Some("the session was deleted before its first turn");
        }
        state.shutdown.then_some(ENDING)
    }

    /// Takes back a session that did not start: nothing of it stays, and its key is free, unless
    /// it was given up. What the client reads.
    pub(super) fn undo(&self, id: &str, unmade: &Unmade, error: String) -> String {
        let name = &unmade.name;
        self.state.lock().unwrap().sessions.remove(id);
        // A large worktree takes time: the other sessions do not wait for it.
        let undone = match &unmade.project {
            Some(project) => crate::changes::forget_worktree(project, name),
            None => remove_dir(&self.data.join(SCRATCH).join(name)),
        };
        if let Err(left) = undone.and_then(|()| remove_dir(&self.data.join(name))) {
            eprintln!("a session that did not start left files: {left}");
        }
        let mut state = self.state.lock().unwrap();
        let given_up = Self::given_up(&state, id);
        let deleted = state.making.get(id).is_some_and(|making| making.deleted);
        let kept = match given_up {
            None if unmade.managed_started => state.starts.cut(name),
            None => state.starts.withdraw(name),
            Some(_) if deleted => state.starts.retire(name, true),
            Some(_) => state.starts.cut(name),
        };
        let error = given_up.map_or(error, str::to_owned);
        let error = if unmade.managed_started {
            format!("{error}. Any managed worktree created was kept. Check start admission.")
        } else {
            error
        };
        match kept {
            Ok(()) => error,
            Err(why) => format!("{error} (its idempotency key stays used: {why})"),
        }
    }

    /// The end of the daemon: what is being made is given up.
    pub(super) fn stop_making(state: &State) {
        for making in state.making.values() {
            making.given_up.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Between its answer and the end of its hold, a start is no work any more: the client that
    /// read the answer may end the daemon, or read the changes of its session.
    #[test]
    fn a_start_that_is_answered_is_not_under_way() {
        let daemon = Daemon {
            org: Default::default(),
            data: PathBuf::new(),
            state: Mutex::default(),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        };
        assert!(daemon.reserve("t", false) && !daemon.reserve("t", false));
        let seen = |task| {
            let state = daemon.state.lock().unwrap();
            (state.is_making(task), state.at_work())
        };
        assert_eq!((seen("t"), seen("u")), ((true, true), (false, true)));
        daemon.over("t");
        assert_eq!(seen("t"), (false, false));
        // What waited for it still does, until its answer has left.
        assert!(!daemon.reserve("t", false));
        std::thread::scope(|scope| {
            let next = scope.spawn(|| daemon.reserve("t", true));
            daemon.release("t");
            assert!(next.join().unwrap());
        });
        assert_eq!(seen("t"), (true, true));
    }
}
