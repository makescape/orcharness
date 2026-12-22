//! Starts the kernel on first use and restarts it within a bounded budget.

use crate::state::{KernelState, Restored, Saved, SnapshotExclusions};
use crate::{
    Breach, ExecHandler, ExecOutcome, InterruptHandle, Kernel, KernelConfig, KernelError,
    LimitsReport, NetworkReport,
};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RESTART_WINDOW: Duration = Duration::from_secs(5 * 60);
pub(crate) const MAX_RESTARTS: usize = 3;

/// Starts the kernel on first use and restarts it after a crash, within budget.
pub struct KernelSupervisor {
    /// Settings used to start the current kernel or its next replacement.
    pub config: KernelConfig,
    kernel: Option<Kernel>,
    crashes: VecDeque<Instant>,
    lost: Option<(Option<Breach>, Option<String>)>,
    /// Shared with the UI; points to the live kernel's channel.
    interrupt: Arc<Mutex<Option<InterruptHandle>>>,
    /// The task kernel's snapshot ([`Self::keep_state`]); none for other kernels.
    state: Option<KernelState>,
}

/// Metadata returned when a task kernel successfully starts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelStart {
    /// Process identifier reported by the kernel.
    pub pid: u32,
    /// Python version reported by the kernel handshake.
    pub python: String,
    /// The interpreter as called: orcharness's environment (the task's own over it in
    /// full access), the machine's Python, or the user's.
    pub executable: String,
    /// True when an earlier kernel died: variables from previous cells are gone.
    pub state_lost: bool,
    /// The memory and CPU caps, and what holds them (DEV-ESC-87).
    pub limits: LimitsReport,
    /// The cap the earlier kernel was stopped for: not a crash, its restart
    /// does not count against the budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_for: Option<Breach>,
    /// For the model, when the earlier kernel was stopped between cells: no
    /// cell's result said so. Not journaled: `stoppedFor` is.
    #[serde(skip)]
    pub notice: Option<String>,
    /// What came back of the variables a snapshot kept, at the first start of a task
    /// kernel that had one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Restored>,
    /// The proxy and the closed ports of a kernel that has a network ([`KernelConfig::network`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkReport>,
}

impl KernelSupervisor {
    /// Creates a supervisor without starting the child yet.
    pub fn new(config: KernelConfig) -> Self {
        Self {
            config,
            kernel: None,
            crashes: VecDeque::new(),
            lost: None,
            interrupt: Arc::new(Mutex::new(None)),
            state: None,
        }
    }

    /// Makes this the kernel of a task whose variables outlive the harness: kept in
    /// `dir` at [`Self::save_state`], loaded by its first kernel. Not on Windows,
    /// where no file opens without following a link (`O_NOFOLLOW`): the exchange files
    /// in the kernel's folder could not be read safely.
    pub fn keep_state(&mut self, dir: PathBuf) {
        if cfg!(windows) {
            return;
        }
        self.state = Some(KernelState::new(dir));
    }

    /// Snapshot of the live kernel's variables, when a cell ran since the last one.
    /// `holds_secret` says whether the snapshot's bytes hold a secret value the
    /// harness knows: such a snapshot is not kept. `None`: nothing to save, or not a
    /// task kernel.
    pub fn save_state(&mut self, turn: u32, holds_secret: &dyn Fn(&[u8]) -> bool) -> Option<Saved> {
        let state = self.state.as_mut()?;
        if state.unavailable {
            return None;
        }
        match self.kernel.as_mut() {
            Some(kernel) if kernel.is_alive() => state
                .dirty
                .then(|| state.save(kernel, &self.config, turn, holds_secret)),
            // Died since its last cell, with its variables.
            Some(_) => {
                state.discard();
                None
            }
            None => None,
        }
    }

    /// Marks the exclusions reported by the last save as durably journaled.
    pub fn confirm_snapshot_exclusions(&mut self) {
        if let Some(state) = &mut self.state {
            state.confirm_exclusions();
        }
    }

    /// Restores exclusions from failed saves after the last successful save.
    /// They apply only to the same validated snapshot.
    pub fn recover_snapshot_exclusions(&mut self, exclusions: Vec<SnapshotExclusions>) {
        if let Some(state) = &mut self.state {
            state.recovered_exclusions = exclusions;
        }
    }

    /// Forgets the saved variables, when the harness drops the kernel's state on
    /// purpose (change of mode, restored checkpoint, rebase) or the task holds
    /// secrets. True when a snapshot was removed.
    pub fn discard_state(&mut self) -> bool {
        self.state.as_mut().is_some_and(KernelState::discard)
    }

    /// Interrupts whichever cell is running, from any thread.
    pub fn interrupter(&self) -> Interrupter {
        Interrupter(Arc::clone(&self.interrupt))
    }

    /// Whether a kernel is live, with the variables of its cells.
    pub fn is_running(&self) -> bool {
        self.kernel.as_ref().is_some_and(Kernel::is_alive)
    }

    /// Returns `Some` when a kernel had to be (re)started for this call.
    pub fn ensure_started(&mut self) -> Result<Option<KernelStart>, KernelError> {
        if self.is_running() {
            return Ok(None);
        }
        let now = Instant::now();
        if let Some(previous) = self.kernel.take() {
            // Its variables are gone: so is their snapshot.
            if let Some(state) = self.state.as_mut().filter(|state| !state.unavailable) {
                state.discard();
            }
            let stopped_for = previous.stopped_for();
            self.lost = Some((stopped_for, previous.unreported()));
            if stopped_for.is_none() {
                self.crashes.push_back(now);
            }
        }
        while self
            .crashes
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RESTART_WINDOW)
        {
            self.crashes.pop_front();
        }
        if self.crashes.len() >= MAX_RESTARTS {
            return Err(KernelError::CrashLoop);
        }
        let mut kernel = Kernel::spawn(&self.config)?;
        let mut restored = None;
        if let Some(state) = self.state.as_mut().filter(|state| state.restore) {
            state.restore = false;
            restored = state.restore_into(&mut kernel, &self.config);
            if !kernel.is_alive() {
                kernel = Kernel::spawn(&self.config)?;
            }
        }
        let state_lost = self.lost.is_some();
        let (stopped_for, notice) = self.lost.take().unwrap_or_default();
        let start = KernelStart {
            pid: kernel.pid,
            python: kernel.python_version.clone(),
            executable: kernel.executable.display().to_string(),
            state_lost,
            limits: kernel.limits().clone(),
            stopped_for,
            notice,
            state: restored,
            network: kernel.network(),
        };
        if let Ok(mut slot) = self.interrupt.lock() {
            *slot = Some(kernel.interrupt_handle());
        }
        self.kernel = Some(kernel);
        Ok(Some(start))
    }

    /// Runs one cell on the started kernel and marks managed state as changed.
    pub fn exec(
        &mut self,
        code: &str,
        handler: &mut dyn ExecHandler,
    ) -> Result<ExecOutcome, KernelError> {
        let kernel = self
            .kernel
            .as_mut()
            // Not `is_alive`: a kernel its watcher stopped since `ensure_started`
            // still answers, with the cap, that this cell did not run.
            .filter(|k| k.started())
            .ok_or_else(|| {
                KernelError::Handshake("kernel not started: call ensure_started".into())
            })?;
        if let Some(state) = &mut self.state {
            state.dirty = true;
        }
        kernel.exec(code, &self.config, handler)
    }

    /// Shuts down the current kernel and invalidates its shared interrupt target.
    pub fn shutdown(&mut self) {
        if let Ok(mut slot) = self.interrupt.lock() {
            *slot = None;
        }
        if let Some(kernel) = self.kernel.take() {
            kernel.shutdown();
        }
    }

    /// Kill the job kernel and its process group even if its cell returned normally.
    pub fn terminate(&mut self) {
        if let Ok(mut slot) = self.interrupt.lock() {
            *slot = None;
        }
        if let Some(mut kernel) = self.kernel.take() {
            kernel.kill();
        }
    }
}

impl Drop for KernelSupervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Interrupt control that follows the supervisor's current kernel across restarts.
#[derive(Clone)]
pub struct Interrupter(Arc<Mutex<Option<InterruptHandle>>>);

impl Interrupter {
    /// Requests interruption of the current cell, returning false if no request can be sent.
    pub fn interrupt(&self) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .is_some_and(|handle| handle.interrupt())
    }

    /// True while a cell runs in the kernel: what [`Interrupter::interrupt`] can reach.
    pub fn cell_running(&self) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .is_some_and(|handle| {
                handle.open.load(Ordering::SeqCst) && handle.current.load(Ordering::SeqCst) != 0
            })
    }

    /// True while a kernel process runs: none before the first cell, none after
    /// a crash, even between two cells.
    pub fn kernel_alive(&self) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .is_some_and(|handle| handle.open.load(Ordering::SeqCst))
    }
}
