//! Windows: the launcher's job holds the memory cap (`JOB_OBJECT_LIMIT_JOB_MEMORY`:
//! an allocation beyond fails, Python raises `MemoryError`, the kernel lives
//! on); its accounting gives the CPU time of every process it ever held.

use super::{Meter, Usage};
use std::sync::atomic::{AtomicU64, Ordering};
use termorcharness_sandbox::appcontainer::JobUsage;

/// A name no other process uses: this process's id and a counter.
pub(crate) fn job_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "termorcharness-kernel-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

pub(crate) struct JobMeter {
    job: JobUsage,
}

impl JobMeter {
    pub(crate) fn new(job: JobUsage) -> Self {
        Self { job }
    }
}

impl Meter for JobMeter {
    fn sample(&mut self) -> Usage {
        Usage {
            memory: None,
            cpu: self.job.cpu(),
        }
    }

    fn holds_memory(&self) -> bool {
        true
    }

    fn peak_memory(&mut self) -> Option<u64> {
        self.job.peak_memory()
    }

    /// Also what lets the job die: while this handle is open, the launcher's
    /// death alone no longer closes it.
    fn kill(&self) {
        self.job.terminate();
    }
}
