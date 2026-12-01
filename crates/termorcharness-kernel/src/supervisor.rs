//! Starts the kernel on first use and restarts it within a bounded budget.

use crate::{
    Breach, ExecHandler, ExecOutcome, InterruptHandle, Kernel, KernelConfig, KernelError,
    LimitsReport,
};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use termorcharness_protocol::ToKernel;

const RESTART_WINDOW: Duration = Duration::from_secs(5 * 60);
pub(crate) const MAX_RESTARTS: usize = 3;

/// Starts the kernel on first use and restarts it after a crash, within budget.
pub struct KernelSupervisor {
    pub config: KernelConfig,
    kernel: Option<Kernel>,
    crashes: VecDeque<Instant>,
    lost: Option<(Option<Breach>, Option<String>)>,
    /// Shared with the UI; points to the live kernel's channel.
    interrupt: Arc<Mutex<Option<InterruptHandle>>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelStart {
    pub pid: u32,
    pub python: String,
    /// The interpreter as called: termorcharness's environment (the task's own over it in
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
    /// How many JSON variables kept from the earlier kernel were set in this one before
    /// its first cell. A count: their names may be data.
    #[serde(skip_serializing_if = "is_zero")]
    pub restored: usize,
    /// For the model, when the earlier kernel was stopped between cells: no
    /// cell's result said so. Not journaled: `stoppedFor` is.
    #[serde(skip)]
    pub notice: Option<String>,
}

impl KernelSupervisor {
    pub fn new(config: KernelConfig) -> Self {
        Self {
            config,
            kernel: None,
            crashes: VecDeque::new(),
            lost: None,
            interrupt: Arc::new(Mutex::new(None)),
        }
    }

    /// Interrupts whichever cell is running, from any thread.
    pub fn interrupter(&self) -> Interrupter {
        Interrupter(Arc::clone(&self.interrupt))
    }

    /// Returns `Some` when a kernel had to be (re)started for this call.
    pub fn ensure_started(&mut self) -> Result<Option<KernelStart>, KernelError> {
        self.ensure_started_with(Default::default)
    }

    /// [`Self::ensure_started`]; a kernel started now gets the JSON variables `restore`
    /// returns, called only then.
    pub fn ensure_started_with(
        &mut self,
        restore: impl FnOnce() -> serde_json::Map<String, serde_json::Value>,
    ) -> Result<Option<KernelStart>, KernelError> {
        if self.kernel.as_ref().is_some_and(Kernel::is_alive) {
            return Ok(None);
        }
        let now = Instant::now();
        if let Some(previous) = self.kernel.take() {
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
        let variables = restore();
        let restored = variables.len();
        let kernel = Kernel::spawn_with(&self.config, variables)?;
        let state_lost = self.lost.is_some();
        let (stopped_for, notice) = self.lost.take().unwrap_or_default();
        let start = KernelStart {
            pid: kernel.pid,
            python: kernel.python_version.clone(),
            executable: kernel.executable.display().to_string(),
            state_lost,
            limits: kernel.limits().clone(),
            stopped_for,
            restored,
            notice,
        };
        if let Ok(mut slot) = self.interrupt.lock() {
            *slot = Some(kernel.interrupt_handle());
        }
        self.kernel = Some(kernel);
        Ok(Some(start))
    }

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
                KernelError::Handshake("kernel non démarré : appeler ensure_started".into())
            })?;
        kernel.exec(code, &self.config, handler)
    }

    /// Settles a `pending` kept output of the last cell: renamed into place, or
    /// deleted, by the kernel itself. Gone kernel: nothing to settle (the next one
    /// deletes the `.part` when it starts). False when the word could not be sent.
    pub fn settle_kept_output(&mut self, number: u64, keep: bool) -> bool {
        self.kernel
            .as_mut()
            .filter(|k| k.is_alive())
            .is_some_and(|kernel| kernel.send(&ToKernel::KeepOutput { number, keep }).is_ok())
    }

    /// Where the kernel keeps a pending output once settled with `keep`.
    pub fn kept_output_path(&self, number: u64) -> std::path::PathBuf {
        self.config
            .scratch_dir
            .join(crate::OUTPUTS_DIR)
            .join(format!("{number}.txt"))
    }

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

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Clone)]
pub struct Interrupter(Arc<Mutex<Option<InterruptHandle>>>);

impl Interrupter {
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
