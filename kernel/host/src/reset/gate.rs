//! Admission shared by every host of one canonical machine directory.
use orcharness_kernel_python::python_env::PreparationStop;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) const CLOSED: &str = "reset running: wait for its end, then restart orcharness";
pub(crate) const UPDATING: &str = "update running: admission paused for a moment";
/// How long an update waits for the host's own short work before it is refused.
const UPDATE_DRAIN: Duration = Duration::from_secs(5);
/// The background job of an engine's update, followed by the engine's id.
pub(crate) const ENGINE_UPDATE_JOB: &str = "orcharness-update-";
static MACHINES: LazyLock<Mutex<HashMap<PathBuf, Weak<Machine>>>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct State {
    closed: bool,
    updating: bool,
    deferred: HashMap<String, Box<dyn FnOnce() + Send>>,
    reset_active: bool,
    calls: usize,
    stop: bool,
    jobs: Vec<Job>,
    harnesses: Vec<Weak<orcharness_kernel_core::Harness>>,
    approvers: Vec<Weak<crate::approver::UiApprover>>,
    clients: usize,
}

struct Job {
    name: String,
    thread: JoinHandle<()>,
    python_stop: Option<PreparationStop>,
}

#[derive(Default)]
pub(crate) struct Machine {
    state: Mutex<State>,
    wake: Condvar,
    pub(crate) sessions: crate::workers::Sessions,
    process_lock: Mutex<Option<ProcessLock>>,
}

struct ProcessLock {
    file: std::fs::File,
    path: PathBuf,
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        // Unlink only our own inode, while the file is still locked.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(held), Ok(named)) = (self.file.metadata(), self.path.symlink_metadata()) {
                if (held.dev(), held.ino()) == (named.dev(), named.ino()) {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = (&self.file, &self.path);
    }
}

/// A dedicated daemon terminates all its threads together. In particular,
/// process::exit does not run the drop handlers of their host references.
pub(crate) fn release_on_exit() {
    let machines = MACHINES.lock().unwrap_or_else(|p| p.into_inner());
    for machine in machines.values().filter_map(Weak::upgrade) {
        machine
            .process_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }
}

pub(crate) struct Work(Arc<Machine>);
/// Held by a connection and every call it spawned, including after disconnect.
pub(crate) struct Client(Arc<Machine>);

pub(crate) struct Reservation {
    machine: Arc<Machine>,
    keep_closed: bool,
}

/// Holds ordinary admissions while a daemon stops or a desktop update checks and replaces the app.
pub struct UpdateReservation(Arc<Machine>);

pub(crate) fn machine(path: &Path) -> Arc<Machine> {
    let canonical = orcharness_kernel_platform::canonicalize(path)
        .or_else(|_| super::fs::original(path).map_err(std::io::Error::other))
        .unwrap_or_else(|_| path.to_owned());
    let path = canonical.as_path();
    let mut machines = MACHINES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(machine) = machines.get(path).and_then(Weak::upgrade) {
        return machine;
    }
    let machine = Arc::new(Machine::default());
    machines.insert(path.to_owned(), Arc::downgrade(&machine));
    machine
}

impl Machine {
    pub(crate) fn client(self: &Arc<Self>) -> Result<Client, String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.reset_active {
            return Err(CLOSED.into());
        }
        state.clients += 1;
        Ok(Client(Arc::clone(self)))
    }

    fn refuse_clients(&self, state: &State, caller: Option<&Client>) -> Result<(), String> {
        let initiating =
            usize::from(caller.is_some_and(|client| std::ptr::eq(self, client.0.as_ref())));
        let others = state.clients.saturating_sub(initiating)
            + state
                .harnesses
                .iter()
                .filter(|host| host.strong_count() > 0)
                .count()
                .saturating_sub(1);
        if others > 0 {
            return Err(format!("reset refused: {others} other client(s) connected; close the other windows and processes, then try again"));
        }
        Ok(())
    }

    pub(crate) fn reserve_reset(
        self: &Arc<Self>,
        caller: Option<&Client>,
    ) -> Result<Reservation, String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed || state.updating {
            return Err("a reset is already running: wait, then restart orcharness".into());
        }
        self.refuse_clients(&state, caller)?;
        state.closed = true;
        state.reset_active = true;
        Ok(Reservation {
            machine: Arc::clone(self),
            keep_closed: false,
        })
    }

    pub(crate) fn has_hosts(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .harnesses
            .iter()
            .any(|host| host.strong_count() > 0)
    }
    /// Another process cannot be joined here: record host lifetimes so reset
    /// refuses rather than moving data beneath a live external writer.
    pub(crate) fn attach(&self, data: &Path) -> Result<(), String> {
        // Windows never resets (`reset::supported`): no host lock beside the data directory.
        if cfg!(windows) {
            return Ok(());
        }
        let mut held = self.process_lock.lock().unwrap_or_else(|p| p.into_inner());
        if held.is_none() {
            let path =
                super::fs::sibling(data, &format!(".reset-host-{}.lock", std::process::id()));
            let file = orcharness_kernel_platform::private_file(
                std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true),
            )
            .open(&path);
            // A parent that cannot be written: the host opens all the same, without
            // the lock, and a reset is refused (`attached`).
            let file = match file {
                Ok(file) => file,
                Err(error) => {
                    eprintln!("[orcharness] host lock not created, reset unavailable: {error}");
                    return Ok(());
                }
            };
            file.try_lock().map_err(|e| e.to_string())?;
            *held = Some(ProcessLock { file, path });
            #[cfg(unix)]
            super::remove_stale_host_locks(data);
        }
        Ok(())
    }

    /// This process holds its host lock: a reset can tell it apart from others.
    pub(crate) fn attached(&self) -> bool {
        self.process_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }
    pub(crate) fn register(
        self: &Arc<Self>,
        harness: &Arc<orcharness_kernel_core::Harness>,
        approver: &Arc<crate::approver::UiApprover>,
    ) {
        let machine = Arc::downgrade(self);
        harness.schedule_python_env_rebuilds(move |rebuild| {
            machine
                .upgrade()
                .ok_or(CLOSED)?
                .spawn("python-env", move |_| rebuild())
        });
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.harnesses.push(Arc::downgrade(harness));
        state.approvers.push(Arc::downgrade(approver));
    }

    pub(crate) fn deny(&self, id: &str) {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for approver in state.approvers.iter().filter_map(Weak::upgrade) {
            approver.deny_task(id, "factory reset of this machine");
        }
    }

    pub(crate) fn close_journals(&self) -> Result<(), String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for harness in state.harnesses.iter().filter_map(Weak::upgrade) {
            harness.journal().close().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub(crate) fn enter(self: &Arc<Self>) -> Result<Work, String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.updating {
            return Err(UPDATING.into());
        }
        if state.closed {
            return Err(CLOSED.into());
        }
        state.calls += 1;
        Ok(Work(Arc::clone(self)))
    }

    pub(crate) fn reserve(self: &Arc<Self>) -> Result<Reservation, String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed || state.updating {
            return Err("a reset is already running: wait, then restart orcharness".into());
        }
        state.closed = true;
        state.reset_active = true;
        Ok(Reservation {
            machine: Arc::clone(self),
            keep_closed: false,
        })
    }

    /// The reservation of an update or a shutdown: refused while an engine installer or
    /// the Python environment works in the background, whose result would be lost.
    pub(crate) fn reserve_update(self: &Arc<Self>) -> Result<UpdateReservation, String> {
        self.reserve_update_within(UPDATE_DRAIN)
    }

    /// [`Self::reserve_update`], waiting at most `wait` for the host's own short work to
    /// let go: a turn that just ended still checks its wakes (`mail::Postman`, after its
    /// task went idle), and an update asked then is not refused for it. A call still
    /// running after `wait` refuses it, as before.
    pub(crate) fn reserve_update_within(
        self: &Arc<Self>,
        wait: Duration,
    ) -> Result<UpdateReservation, String> {
        self.reserve_stop_within(wait, true)
    }

    /// The reservation of a daemon's stop: a plain stop (`for_update` false) does not
    /// wait for the Python environment, which `stop_python` cancels instead.
    pub(crate) fn reserve_stop(
        self: &Arc<Self>,
        for_update: bool,
    ) -> Result<UpdateReservation, String> {
        self.reserve_stop_within(UPDATE_DRAIN, for_update)
    }

    fn reserve_stop_within(
        self: &Arc<Self>,
        wait: Duration,
        for_update: bool,
    ) -> Result<UpdateReservation, String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (mut state, _) = self
            .wake
            .wait_timeout_while(state, wait, |s| s.calls > 0 && !s.closed && !s.updating)
            .unwrap_or_else(|p| p.into_inner());
        if state.closed || state.updating || state.calls > 0 {
            return Err(if for_update {
                "operations are still running: try the update again"
            } else {
                "operations are still running: try the server stop again"
            }
            .into());
        }
        if for_update
            && state
                .jobs
                .iter()
                .any(|job| job.python_stop.is_some() && !job.thread.is_finished())
        {
            return Err(
                "the Python environment is being prepared: the update waits for its end".into(),
            );
        }
        if state
            .jobs
            .iter()
            .any(|job| job.name.starts_with(ENGINE_UPDATE_JOB) && !job.thread.is_finished())
        {
            return Err("an engine is updating: try again once its update is done".into());
        }
        state.updating = true;
        Ok(UpdateReservation(Arc::clone(self)))
    }

    /// Stores one wakeup per key while reserved; otherwise the caller must retry now.
    pub(crate) fn defer_update(&self, key: String, wake: impl FnOnce() + Send + 'static) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.updating {
            return false;
        }
        state.deferred.insert(key, Box::new(wake));
        true
    }

    /// The sibling operation lock already excludes concurrent reset attempts.
    /// A failed journal close/phase write or quarantine/purge can continue without
    /// reopening journals or admitting ordinary work.
    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).closed
    }

    pub(crate) fn continue_closed(
        self: &Arc<Self>,
        caller: Option<&Client>,
    ) -> Result<Reservation, String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        self.refuse_clients(&state, caller)?;
        if !state.closed || state.reset_active || state.calls > 0 || !state.jobs.is_empty() {
            return Err("reset resume refused: restart orcharness".into());
        }
        state.reset_active = true;
        Ok(Reservation {
            machine: Arc::clone(self),
            keep_closed: true,
        })
    }

    pub(crate) fn drain(&self, deadline: Instant) -> Result<(), String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (state, _) = self
            .wake
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(Instant::now()),
                |s| s.calls > 0,
            )
            .unwrap_or_else(|p| p.into_inner());
        if state.calls > 0 {
            return Err(format!(
                "reset abandoned: {} calls did not finish; try again",
                state.calls
            ));
        }
        Ok(())
    }

    /// Registers before releasing admission: reset cannot miss a newly spawned job.
    pub(crate) fn spawn(
        self: &Arc<Self>,
        name: &str,
        run: impl FnOnce(Arc<Self>) + Send + 'static,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.updating {
            return Err(UPDATING.into());
        }
        if state.closed {
            return Err(CLOSED.into());
        }
        let machine = Arc::clone(self);
        let python_stop = (name == "python-env").then(PreparationStop::default);
        let stop = python_stop.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || match stop {
                Some(stop) => stop.run(|| run(machine)),
                None => run(machine),
            })
            .map_err(|e| format!("{name} not started: {e}"))?;
        state.jobs.push(Job {
            name: name.into(),
            thread,
            python_stop,
        });
        Ok(())
    }

    /// Called with shutdown reserved, so no new preparation can be admitted.
    pub(crate) fn stop_python(&self, deadline: Instant) -> Result<(), String> {
        {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            for stop in state.jobs.iter().filter_map(|job| job.python_stop.as_ref()) {
                stop.cancel();
            }
        }
        loop {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if !state
                .jobs
                .iter()
                .any(|job| job.python_stop.is_some() && !job.thread.is_finished())
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("server stop abandoned: Python preparation still running".into());
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Interruptible sleep, also used by the catalog runner.
    pub(crate) fn wait(&self, duration: Duration) -> bool {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (state, _) = self
            .wake
            .wait_timeout_while(state, duration, |s| !s.stop)
            .unwrap_or_else(|p| p.into_inner());
        state.stop
    }

    pub(crate) fn stop(&self) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).stop = true;
        self.wake.notify_all();
    }

    pub(crate) fn join(&self, deadline: Instant) -> Result<(), String> {
        loop {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let mut panicked = Vec::new();
            let mut index = 0;
            while index < state.jobs.len() {
                if state.jobs[index].thread.is_finished() {
                    let Job { name, thread, .. } = state.jobs.swap_remove(index);
                    if thread.join().is_err() {
                        panicked.push(name);
                    }
                } else {
                    index += 1;
                }
            }
            if !panicked.is_empty() {
                return Err(format!("background jobs failed: {}", panicked.join(", ")));
            }
            if state.jobs.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "reset abandoned: jobs not stopped: {}; try again",
                    state
                        .jobs
                        .iter()
                        .map(|job| job.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Reservation {
    pub(crate) fn keep_closed(&mut self) {
        self.keep_closed = true;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut state = self.machine.state.lock().unwrap_or_else(|p| p.into_inner());
        state.reset_active = false;
        if !self.keep_closed {
            state.closed = false;
        }
        self.machine.wake.notify_all();
    }
}

impl Drop for UpdateReservation {
    fn drop(&mut self) {
        let deferred = {
            let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
            state.updating = false;
            std::mem::take(&mut state.deferred)
        };
        for wake in deferred.into_values() {
            wake();
        }
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|p| p.into_inner()).calls -= 1;
        self.0.wake.notify_all();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clients -= 1;
        self.0.wake.notify_all();
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(unix)]
    #[test]
    fn a_session_rebuild_blocks_update_after_session_admission_ends() {
        use orcharness_kernel_core::harness::PythonSource;
        use orcharness_kernel_python::{locate_python, python_env, Located};

        let Some(Located::Machine(base)) = locate_python() else {
            eprintln!("test skipped: no machine Python");
            return;
        };
        let probe = python_env::probe(&base).unwrap();
        if probe.implementation != "cpython"
            || probe.in_venv
            || probe
                .minor
                .split_once('.')
                .and_then(|(major, minor)| {
                    Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
                })
                .is_none_or(|version| version < python_env::MIN_MINOR)
        {
            eprintln!("test skipped: machine Python cannot prepare a managed environment");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let broken =
            python_env::root(&data).join(python_env::fingerprint(&probe, python_env::LOCK));
        std::fs::create_dir_all(&broken).unwrap();
        let lock = std::fs::File::create(broken.parent().unwrap().join(".install.lock")).unwrap();
        lock.lock().unwrap();

        let host = crate::HarnessHost::open(data);
        let ready = host.ready_ref().unwrap();
        let session_open = ready.reset.enter().unwrap();
        assert_eq!(
            ready.harness.kernel_python().unwrap().source,
            PythonSource::Machine
        );
        drop(session_open);
        let error = ready.reset.reserve_update().err().unwrap();
        assert!(error.contains("Python"), "{error}");

        // Keep the lock held so the regression test never downloads wheels.
        let shutdown = ready.reset.reserve_stop(false).unwrap();
        ready
            .reset
            .stop_python(Instant::now() + Duration::from_secs(2))
            .unwrap();
        drop(shutdown);
        assert!(ready.reset.reserve_update().is_ok());
    }

    /// With `kernel.python_env` off no preparation job exists, so it can never hold a
    /// shutdown back (the job used to start and only then return Skipped).
    #[test]
    fn disabled_python_preparation_registers_no_background_job() {
        use orcharness_kernel_core::flags::{write_file, Flag};

        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir(&data).unwrap();
        write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
        let host = crate::HarnessHost::open(data);
        let ready = host.ready_ref().unwrap();
        assert!(!ready.flags.on(Flag::PythonEnv));

        host.prepare_python_env_in_background();

        let state = ready.reset.state.lock().unwrap();
        assert!(!state.jobs.iter().any(|job| job.name == "python-env"));
    }

    #[test]
    fn update_reservation_refuses_active_calls_and_replays_deferred_wake_once() {
        let machine = Arc::new(Machine::default());
        let active = machine.enter().unwrap();
        assert!(machine.reserve_update_within(Duration::ZERO).is_err());
        drop(active);
        let reservation = machine.reserve_update().unwrap();
        assert_eq!(machine.enter().err().as_deref(), Some(UPDATING));
        assert!(machine.reserve().is_err());
        let called = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let observed = Arc::clone(&called);
            let can_enter = Arc::clone(&machine);
            assert!(machine.defer_update("mail:a".into(), move || {
                let _work = can_enter.enter().unwrap();
                observed.fetch_add(1, Ordering::SeqCst);
            }));
        }
        assert_eq!(called.load(Ordering::SeqCst), 0);
        drop(reservation);
        assert_eq!(called.load(Ordering::SeqCst), 1);
        assert!(!machine.defer_update("mail:a".into(), || panic!("must retry synchronously")));
    }

    #[test]
    fn update_reservation_refuses_background_jobs_until_released() {
        let machine = Arc::new(Machine::default());
        let reservation = machine.reserve_update().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        let refused = machine.spawn("python-env", move |_| {
            sent.send(()).unwrap();
        });
        assert_eq!(refused.err().as_deref(), Some(UPDATING));
        assert!(received.try_recv().is_err());
        drop(reservation);
        let (sent, received) = std::sync::mpsc::channel();
        machine
            .spawn("python-env", move |_| {
                sent.send(()).unwrap();
            })
            .unwrap();
        received.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn update_reservation_waits_for_python_environment_preparation() {
        let machine = Arc::new(Machine::default());
        let (entered, running) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        machine
            .spawn("python-env", move |_| {
                entered.send(()).unwrap();
                wait.recv().unwrap();
            })
            .unwrap();
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(machine.reserve_update().err().unwrap().contains("Python"));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if machine.reserve_update().is_ok() {
                return;
            }
            std::thread::yield_now();
        }
        panic!("finished Python preparation did not release the update");
    }

    /// An engine's installer running in the background holds an update or a shutdown
    /// off until it ends: the host would lose its result.
    #[test]
    fn update_reservation_waits_for_an_engine_update() {
        let machine = Arc::new(Machine::default());
        let (entered, running) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        machine
            .spawn(&format!("{ENGINE_UPDATE_JOB}codex"), move |_| {
                entered.send(()).unwrap();
                wait.recv().unwrap();
            })
            .unwrap();
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(machine.reserve_update().err().unwrap().contains("engine"));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if machine.reserve_update().is_ok() {
                return;
            }
            std::thread::yield_now();
        }
        panic!("finished engine update did not release the update");
    }

    /// An update asked while the host's own short work runs (a turn that just ended
    /// checking its wakes) waits for it to let go instead of being refused.
    #[test]
    fn an_update_waits_for_short_work_to_let_go() {
        let machine = Arc::new(Machine::default());
        let work = machine.enter().unwrap();
        let ending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(work);
        });
        assert!(machine.reserve_update().is_ok());
        ending.join().unwrap();
    }
}
