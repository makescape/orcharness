//! Memory and CPU caps of a kernel (DEV-ESC-87): the kernel and every process
//! it starts together, whatever the mode, sub-agents and workers included.
//!
//! - Memory is held by the system where it can: a Windows job (allocations
//!   beyond fail), a delegated Linux cgroup v2 (its OOM killer stops the
//!   kernel). Elsewhere (macOS, where `RLIMIT_AS` and `RLIMIT_DATA` cannot be
//!   set below the virtual size of any process, a Linux without delegation)
//!   a watcher samples the processes every [`TICK`] during a cell (every
//!   [`TICK_IDLE`] between cells) and stops the kernel beyond the cap: it may
//!   overshoot by what a cell allocates in one tick.
//! - CPU time is counted per cell, from its start, over the same processes,
//!   every core included: beyond, the cell is interrupted, then the kernel
//!   stopped if it ignores the interrupt, as with the wall-clock limit.
//!
//! Detail and measurements: `docs/agents/kernel-limits.md`.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod watch;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(crate) use macos::group_members;
pub(crate) use watch::Watch;

use serde::Serialize;
use std::time::Duration;

/// How often the watcher samples the kernel's processes during a cell.
pub(crate) const TICK: Duration = Duration::from_millis(25);
/// And between cells, when only a process a cell left running may grow.
pub(crate) const TICK_IDLE: Duration = Duration::from_millis(250);
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// CPU time a cell may use by default, in multiples of its wall-clock limit:
/// four cores busy for the whole of it.
const CPU_PER_WALL: u32 = 4;

/// The caps of one kernel; `None` is no cap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KernelLimits {
    /// Bytes the kernel and the processes it started may hold together.
    pub memory: Option<u64>,
    /// CPU time one cell may use, every process and core of the kernel together.
    pub cell_cpu: Option<Duration>,
}

/// A cap as chosen by the driver: this machine's default, none, or a value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Cap<T> {
    /// Apply the standard limit for this environment.
    #[default]
    Default,
    /// Disable this configurable limit.
    Off,
    /// Use the supplied explicit limit.
    Set(T),
}

impl<T> Cap<T> {
    /// Converts an explicit limit's value, preserving the default and off choices.
    pub fn map<U>(self, convert: impl FnOnce(T) -> U) -> Cap<U> {
        match self {
            Self::Default => Cap::Default,
            Self::Off => Cap::Off,
            Self::Set(value) => Cap::Set(convert(value)),
        }
    }

    fn or(self, default: Option<T>) -> Option<T> {
        match self {
            Self::Default => default,
            Self::Off => None,
            Self::Set(value) => Some(value),
        }
    }
}

impl KernelLimits {
    /// Memory and cell CPU limits both disabled.
    pub const NONE: Self = Self {
        memory: None,
        cell_cpu: None,
    };

    /// What a kernel gets: half the machine's memory between 2 and 32 GiB, and
    /// [`CPU_PER_WALL`] times `exec_timeout` of CPU time per cell. In a
    /// container made for the run (`unwrapped`), no default cap: the container
    /// holds the run's resources, and the bench must not change.
    pub fn resolve(
        memory: Cap<u64>,
        cell_cpu: Cap<Duration>,
        exec_timeout: Duration,
        container: bool,
    ) -> Self {
        let defaults = !container;
        Self {
            memory: memory.or(defaults.then(default_memory)),
            cell_cpu: cell_cpu.or(defaults.then(|| exec_timeout * CPU_PER_WALL)),
        }
    }

    /// Whether both configurable limits are disabled.
    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    /// For `task.created`: the caps as resolved, before any kernel runs.
    pub fn journal(&self) -> serde_json::Value {
        serde_json::json!({
            "memoryBytes": self.memory,
            "cellCpuMs": self.cell_cpu.map(|cpu| cpu.as_millis() as u64),
        })
    }
}

/// Half the machine's memory, at least 2 GiB, at most 32 GiB; 4 GiB when the
/// system does not say.
pub fn default_memory() -> u64 {
    orcharness_kernel_platform::physical_memory()
        .map_or(4 * GIB, |total| (total / 2).clamp(2 * GIB, 32 * GIB))
}

/// How the caps of a started kernel are held, for `kernel.started`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitsReport {
    /// Configured combined memory limit, in bytes.
    pub memory_bytes: Option<u64>,
    /// Configured per-cell CPU time limit, in milliseconds.
    pub cell_cpu_ms: Option<u64>,
    /// `job` (Windows job object), `cgroup` (Linux cgroup v2) or `watch`
    /// (sampled every 25 ms during a cell, the kernel stopped beyond); `None`
    /// without caps.
    pub held_by: Option<&'static str>,
    /// Upper bound on Linux tasks (threads and processes), when configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_tasks: Option<u64>,
    /// Per-kernel cgroup or the real user's Linux process limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_held_by: Option<&'static str>,
    /// Upper bound on the size of any file written by the kernel on Linux.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_bytes: Option<u64>,
    /// Why a stronger means was not taken, or why a cap is not held: never silent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A cap a kernel went over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Breach {
    /// Kernel or child allocation hit the memory limit.
    #[serde(rename_all = "camelCase")]
    Memory {
        /// Configured memory ceiling in bytes.
        limit_bytes: u64,
        /// Memory observed at or after the refusal, in bytes.
        used_bytes: u64,
    },
    /// The current cell reached its CPU time budget.
    #[serde(rename_all = "camelCase")]
    Cpu {
        /// Configured cell CPU time ceiling in milliseconds.
        limit_ms: u64,
        /// CPU time measured across the cell's processes, in milliseconds.
        used_ms: u64,
    },
}

/// Whether the cell's processes survived the breach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum After {
    /// The cell failed (an allocation refused, an interrupt), the kernel lives on.
    Kept,
    /// The kernel was stopped during the cell.
    Stopped,
    /// The kernel was stopped before the cell, which did not run.
    StoppedBefore,
    /// The kernel was stopped between two cells; the next one runs on a new kernel.
    Between,
}

const LOSS: &str = "Variables and imports of earlier cells are gone.";
const LESS_MEMORY: &str = "Use less memory at once: read large files in chunks (`chunksize=` and \
     `usecols=` in pandas), use smaller dtypes, try the approach on a sample first, and `del` \
     large objects you no longer need.";
const LESS_CPU: &str = "Split the work into smaller cells, use fewer parallel processes or \
     threads, or try the approach on a sample first.";

fn mib(bytes: u64) -> u64 {
    bytes.div_ceil(MIB)
}

fn seconds(ms: u64) -> String {
    format!("{:.1}", ms as f64 / 1000.0)
}

impl Breach {
    /// What the model reads: which cap, its value, what happened, how to fit.
    /// Model-facing, so in English.
    pub(crate) fn message(&self, after: After) -> String {
        match (self, after) {
            (Self::Memory { limit_bytes, .. }, After::Kept) => format!(
                "Memory limit reached: an allocation failed because the kernel and the \
                 processes it started may hold at most {} MiB together. The kernel kept its \
                 state. {LESS_MEMORY}",
                mib(*limit_bytes)
            ),
            (
                Self::Memory {
                    limit_bytes,
                    used_bytes,
                },
                After::Between,
            ) => format!(
                "Memory limit reached after the previous cell: a process it left running made \
                 the kernel and its processes hold {} MiB, over the {} MiB they may hold \
                 together, so the kernel was stopped. This cell ran on a new kernel: variables \
                 and imports of earlier cells are gone. {LESS_MEMORY}",
                mib(*used_bytes),
                mib(*limit_bytes)
            ),
            (
                Self::Memory {
                    limit_bytes,
                    used_bytes,
                },
                after,
            ) => format!(
                "Memory limit reached: the kernel and the processes it started held {} MiB, \
                 over the {} MiB they may hold together, so the kernel was stopped{}. {LOSS} \
                 {LESS_MEMORY}",
                mib(*used_bytes),
                mib(*limit_bytes),
                if after == After::StoppedBefore {
                    " before this cell ran (a process an earlier cell left running kept \
                     growing): this cell did not run"
                } else {
                    ""
                }
            ),
            (Self::Cpu { limit_ms, used_ms }, after) => format!(
                "CPU time limit reached: the cell used {} s of CPU time, every process and core \
                 of the kernel counted, over the {} s a cell may use, so it was interrupted{} \
                 {LESS_CPU}",
                seconds(*used_ms),
                seconds(*limit_ms),
                if after == After::Kept {
                    ". The kernel kept its state.".to_owned()
                } else {
                    format!(" and, as it ignored the interrupt, the kernel was stopped. {LOSS}")
                }
            ),
        }
    }
}

/// What a watcher reads of the kernel's processes at one instant.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Usage {
    /// Resident memory of every process; `None` when not measured.
    pub(crate) memory: Option<u64>,
    /// CPU time of every process, including the children they waited for.
    pub(crate) cpu: Option<Duration>,
}

/// One platform's view of a kernel's processes.
pub(crate) trait Meter: Send {
    fn sample(&mut self) -> Usage;
    /// The system holds the memory cap itself: the watcher never stops the
    /// kernel for its memory.
    fn holds_memory(&self) -> bool {
        false
    }
    /// The system stopped the kernel for its memory cap (a cgroup's OOM killer).
    fn stopped_for_memory(&mut self) -> bool {
        false
    }
    /// The most memory the processes held at once, when the system kept it.
    fn peak_memory(&mut self) -> Option<u64> {
        None
    }
    /// Kills every process of the kernel at once, where the system can.
    fn kill(&self);
}

/// What the kernel's caps need before its process starts: on Linux a cgroup
/// it is moved into before its first instruction, on Windows the job's name.
pub(crate) struct Setup {
    pub(crate) limits: KernelLimits,
    #[cfg(target_os = "linux")]
    pub(crate) cgroup: Option<linux::Cgroup>,
    #[cfg(target_os = "linux")]
    cap_linux_resources: bool,
    /// The process cap held by `RLIMIT_NPROC`, read once so that the launch, its
    /// diagnostic and the journal agree; unused while a cgroup holds the tasks.
    #[cfg(target_os = "linux")]
    uid_cap: u64,
    #[cfg(windows)]
    pub(crate) job: String,
    pub(crate) note: Option<String>,
}

impl Setup {
    pub(crate) fn prepare(limits: KernelLimits, _cap_linux_resources: bool) -> Self {
        #[cfg(target_os = "linux")]
        {
            let (cgroup, note) = match limits.is_none() && !_cap_linux_resources {
                true => (None, None),
                false => match linux::Cgroup::create(limits.memory, _cap_linux_resources) {
                    Ok((cgroup, note)) => (Some(cgroup), note),
                    Err(reason) => (None, Some(reason)),
                },
            };
            let held = cgroup.as_ref().is_some_and(|group| group.holds_tasks);
            let uid_cap = match _cap_linux_resources && !held {
                true => linux::uid_cap(),
                false => linux::UID_TASKS,
            };
            Self {
                limits,
                cgroup,
                cap_linux_resources: _cap_linux_resources,
                uid_cap,
                note,
            }
        }
        #[cfg(windows)]
        {
            Self {
                limits,
                job: windows::job_name(),
                note: None,
            }
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        Self { limits, note: None }
    }

    /// The same caps without a cgroup, when moving the kernel into it failed.
    #[cfg(target_os = "linux")]
    pub(crate) fn without_cgroup(mut self, reason: String) -> Self {
        self.cgroup = None;
        self.uid_cap = linux::uid_cap();
        self.note = Some(reason);
        self
    }

    /// What `pre_exec` writes `0` into, to move the child into its cgroup.
    #[cfg(target_os = "linux")]
    pub(crate) fn cgroup_procs(&self) -> Option<std::ffi::CString> {
        self.cgroup.as_ref().map(linux::Cgroup::procs)
    }

    #[cfg(target_os = "linux")]
    fn process_cap(&self) -> Option<(&'static str, u64)> {
        if !self.cap_linux_resources {
            None
        } else if self.cgroup.as_ref().is_some_and(|group| group.holds_tasks) {
            Some(("cgroup", linux::CGROUP_TASKS))
        } else {
            Some(("uid", self.uid_cap))
        }
    }

    /// The launcher can fail to fork before Python can explain an EAGAIN.
    pub(crate) fn launch_diagnostic(&self, detail: String) -> String {
        #[cfg(target_os = "linux")]
        if detail.contains(&format!("(os error {})", libc::EAGAIN))
            || detail.ends_with(": Resource temporarily unavailable")
            || detail.ends_with("RuntimeError: can't start new thread")
        {
            if let Some((scope, maximum)) = self.process_cap() {
                let limit = if scope == "uid" {
                    "RLIMIT_NPROC shared by all processes and threads of the real user"
                } else {
                    "pids.max for this kernel's cgroup"
                };
                return format!(
                    "{detail}. The launcher may have reached {limit} (at most {maximum} tasks). \
                     Reduce concurrent processes or threads."
                );
            }
        }
        detail
    }

    /// Hands what the launch needs to the command (Windows: the job's caps).
    pub(crate) fn apply(&self, command: &mut std::process::Command) {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            const SCOPE: &str = "ORCHARNESS_KERNEL_PROCESS_LIMIT_SCOPE";
            if let Some((scope, maximum)) = self.process_cap() {
                let uid_cap = (scope == "uid").then_some(maximum);
                command
                    .env(SCOPE, scope)
                    .env("ORCHARNESS_KERNEL_PROCESS_LIMIT_TASKS", maximum.to_string());
                // SAFETY: this callback only calls async-signal-safe libc functions.
                unsafe { command.pre_exec(move || linux::set_child_limits(uid_cap)) };
            } else {
                command.env_remove(SCOPE);
            }
        }
        #[cfg(windows)]
        if !self.limits.is_none() {
            orcharness_kernel_sandbox::appcontainer::limit_job(
                command,
                &self.job,
                self.limits.memory,
            );
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = command;
    }

    /// Starts watching the kernel whose first process is `pid` (its process
    /// group on Unix); `None` without caps.
    pub(crate) fn watch(
        self,
        pid: u32,
        events: std::sync::mpsc::Sender<crate::Event>,
    ) -> (Option<Watch>, LimitsReport) {
        let limits = self.limits;
        let mut report = LimitsReport {
            memory_bytes: limits.memory,
            cell_cpu_ms: limits.cell_cpu.map(|cpu| cpu.as_millis() as u64),
            held_by: None,
            note: self.note.clone(),
            ..LimitsReport::default()
        };
        #[cfg(target_os = "linux")]
        let owns_cgroup = self.cgroup.is_some();
        #[cfg(not(target_os = "linux"))]
        let owns_cgroup = false;
        #[cfg(target_os = "linux")]
        if let Some((holder, maximum)) = self.process_cap() {
            report.process_tasks = Some(maximum);
            report.process_held_by = Some(holder);
            report.file_bytes = Some(linux::FILE_BYTES);
        }
        if limits.is_none() && !owns_cgroup {
            return (None, report);
        }
        let (meter, held_by): (Box<dyn Meter>, &'static str) = match self.meter(pid) {
            Ok(found) => found,
            Err(reason) => {
                report.note = Some(reason);
                return (None, report);
            }
        };
        match Watch::start(meter, limits, events) {
            Ok(watch) => {
                report.held_by = Some(held_by);
                (Some(watch), report)
            }
            Err(error) => {
                report.note = Some(format!("caps not held: watching failed ({error})"));
                (None, report)
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn meter(self, pid: u32) -> Result<(Box<dyn Meter>, &'static str), String> {
        Ok((Box::new(macos::GroupMeter::new(pid)), "watch"))
    }

    #[cfg(target_os = "linux")]
    fn meter(self, pid: u32) -> Result<(Box<dyn Meter>, &'static str), String> {
        Ok(match self.cgroup {
            Some(cgroup) => (
                Box::new(linux::CgroupMeter::new(
                    cgroup,
                    pid,
                    self.limits.memory.is_some(),
                )),
                "cgroup",
            ),
            None => (Box::new(linux::TreeMeter::new(pid)), "watch"),
        })
    }

    #[cfg(windows)]
    fn meter(self, _pid: u32) -> Result<(Box<dyn Meter>, &'static str), String> {
        let job =
            orcharness_kernel_sandbox::appcontainer::JobUsage::open(&self.job).map_err(|e| {
                format!("kernel job not found ({e}): CPU time not counted, memory held by the job")
            })?;
        Ok((Box::new(windows::JobMeter::new(job)), "job"))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn meter(self, _pid: u32) -> Result<(Box<dyn Meter>, &'static str), String> {
        Err("kernel caps not held on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fork_refused_before_python_starts_names_the_shared_cap_only_when_applied() {
        let mut setup = Setup::prepare(KernelLimits::NONE, false);
        for reason in [
            format!("fork: {}", std::io::Error::from_raw_os_error(libc::EAGAIN)),
            "bwrap: Creating new namespace failed: Resource temporarily unavailable".into(),
            "RuntimeError: can't start new thread".into(),
        ] {
            setup.cap_linux_resources = false;
            assert_eq!(setup.launch_diagnostic(reason.clone()), reason);
            setup.cap_linux_resources = true;
            let detail = setup.launch_diagnostic(reason.clone());
            assert!(detail.starts_with(&reason));
            assert!(detail.contains("RLIMIT_NPROC shared"));
            assert!(detail.contains(&linux::UID_TASKS.to_string()));
        }
        let other = format!("exec: {}", std::io::Error::from_raw_os_error(libc::ENOENT));
        assert_eq!(setup.launch_diagnostic(other.clone()), other);
    }

    #[test]
    fn the_defaults_fit_the_machine_and_a_container_gets_none() {
        let limits =
            KernelLimits::resolve(Cap::Default, Cap::Default, Duration::from_secs(60), false);
        let memory = limits.memory.unwrap();
        assert!((2 * GIB..=32 * GIB).contains(&memory), "{memory}");
        assert_eq!(limits.cell_cpu, Some(Duration::from_secs(240)));
        let container =
            KernelLimits::resolve(Cap::Default, Cap::Default, Duration::from_secs(60), true);
        assert!(container.is_none());
        // A value given is kept even in a container; `Off` lifts a default.
        let chosen =
            KernelLimits::resolve(Cap::Set(256 * MIB), Cap::Off, Duration::from_secs(60), true);
        assert_eq!(chosen.memory, Some(256 * MIB));
        assert_eq!(chosen.cell_cpu, None);
    }

    #[test]
    fn the_model_is_told_which_cap_its_value_and_how_to_fit() {
        let memory = Breach::Memory {
            limit_bytes: 256 * MIB,
            used_bytes: 300 * MIB,
        };
        let stopped = memory.message(After::Stopped);
        assert!(
            stopped.contains("300 MiB") && stopped.contains("256 MiB"),
            "{stopped}"
        );
        assert!(
            stopped.contains("chunksize=") && stopped.contains("are gone"),
            "{stopped}"
        );
        assert!(memory.message(After::StoppedBefore).contains("did not run"));
        assert!(memory
            .message(After::Between)
            .contains("ran on a new kernel"));
        assert!(memory.message(After::Kept).contains("kept its state"));
        let cpu = Breach::Cpu {
            limit_ms: 1000,
            used_ms: 1250,
        };
        let kept = cpu.message(After::Kept);
        assert!(kept.contains("1.2 s") || kept.contains("1.3 s"), "{kept}");
        assert!(
            kept.contains("1.0 s") && kept.contains("kept its state"),
            "{kept}"
        );
        assert!(cpu.message(After::Stopped).contains("are gone"));
        for after in [
            After::Kept,
            After::Stopped,
            After::StoppedBefore,
            After::Between,
        ] {
            for text in [memory.message(after), cpu.message(after)] {
                let lower = text.to_lowercase();
                assert!(
                    !lower.contains("orcharness") && !lower.contains("sandbox"),
                    "{text}"
                );
            }
        }
    }
}
