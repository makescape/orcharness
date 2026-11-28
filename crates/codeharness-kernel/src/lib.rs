//! Python kernel process: spawn inside the sandbox, fd 3/4 channel, execution
//! with timeout and interrupt, memory and CPU caps, supervision with a bounded
//! restart budget.

mod exec;
mod limits;
mod python;
pub mod python_env;
mod spawn;
mod supervisor;

pub use limits::{default_memory, Breach, Cap, KernelLimits, LimitsReport};
pub use python::{find_python, locate_python, python_prefix, Located};
pub use spawn::is_engine_variable;
pub use supervisor::{Interrupter, KernelStart, KernelSupervisor};

use crate::supervisor::MAX_RESTARTS;
use codeharness_protocol::{FrameError, FromKernel, Stream};
use codeharness_sandbox::{SandboxError, SandboxProfile};
use serde::Serialize;
use serde_json::Value;
use std::io::PipeWriter;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Roots the kernel may never read; shared with the engine profiles.
pub use codeharness_sandbox::default_denied_roots;

pub const KERNEL_SOURCE: &str = include_str!("../kernel/codeharness_kernel.py");

#[derive(Debug, thiserror::Error)]
pub enum KernelError {
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("démarrage du kernel : {0}")]
    Spawn(std::io::Error),
    #[error("le kernel ne s'est pas annoncé : {0}")]
    Handshake(String),
    #[error("canal du kernel : {0}")]
    Channel(#[from] FrameError),
    #[error("{MAX_RESTARTS} plantages du kernel en 5 min : relance suspendue")]
    CrashLoop,
    #[error("aucun interpréteur Python 3 trouvé (définir CODEHARNESS_PYTHON)")]
    NoPython,
}

#[derive(Debug, Clone)]
pub struct KernelConfig {
    pub python: PathBuf,
    /// Set when `python` is codeharness's shared environment (DEV-ESC-95, 96): outside
    /// the sandbox the kernel runs the task's own environment over it instead,
    /// inside it starts with the environment's matplotlib font cache.
    pub python_env: Option<python_env::TaskEnv>,
    pub task_id: String,
    pub worktree: PathBuf,
    /// Holds the kernel script; read-only for the kernel.
    pub runtime_dir: PathBuf,
    /// HOME and TMPDIR of the kernel; writable.
    pub scratch_dir: PathBuf,
    /// Never readable from the kernel (see `default_denied_roots`).
    pub denied_roots: Vec<PathBuf>,
    /// Readable even under a denied root (the task repository's git directory).
    pub readable_roots: Vec<PathBuf>,
    /// Paths of the worktree the kernel reads but never writes, existing or
    /// not: the protected paths of the policy, which only a card lets codeharness
    /// write. Mean nothing outside the sandbox.
    pub write_denied: Vec<PathBuf>,
    /// Toolchain `bin` directories (php, node…) installed under a denied root:
    /// readable, and put on the kernel PATH after the interpreter's own.
    pub tool_dirs: Vec<PathBuf>,
    /// False only for a task in full access: the kernel keeps the user's rights.
    pub sandboxed: bool,
    /// Plan mode and sub-agents: the worktree is readable, only the scratch
    /// directory is writable. Means nothing outside the sandbox.
    pub read_only: bool,
    /// An auxiliary session's read-only kernel (reviewer, compaction summary):
    /// in the bench container, where no other child is confined, it runs
    /// confined read-only by Landlock without namespaces, or is refused
    /// (`codeharness_sandbox::container_read_only_command`). Means nothing under any
    /// other backend; needs `read_only`.
    pub confined_in_container: bool,
    pub exec_timeout: Duration,
    pub interrupt_grace: Duration,
    pub startup_timeout: Duration,
    /// Memory of the kernel and its processes, CPU time of a cell (DEV-ESC-87).
    pub limits: KernelLimits,
    /// Optional `codeharness` helpers, sent in the init frame: [`HELPER_SERVICE`] adds
    /// `codeharness.service`. Empty: the `codeharness` object every kernel always had.
    pub helpers: Vec<String>,
}

/// `codeharness.service(...)`, the secret broker's helper (flag `secrets.broker`).
pub const HELPER_SERVICE: &str = "service";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Error,
    Interrupted,
    /// Interrupt ignored past the grace period: the kernel was killed.
    TimedOut,
    /// The kernel died during the cell; its Python state is lost.
    Crashed,
    /// Over the kernel's memory cap: an allocation failed, or the kernel was stopped.
    MemoryLimit,
    /// Over a cell's CPU time: interrupted, or the kernel stopped if it ignored it.
    CpuLimit,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecOutcome {
    pub status: Outcome,
    pub value: Option<String>,
    pub error: Option<String>,
    pub duration_ms: u64,
    /// The cap gone over, for `memory_limit` and `cpu_limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Breach>,
}

/// Callbacks of one execution; host calls block the cell until they return.
pub trait ExecHandler {
    fn on_output(&mut self, stream: Stream, text: &str);
    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String>;

    /// A long-lived host call returns no reply if the kernel is interrupted or gone.
    fn on_interruptible_host_call(
        &mut self,
        method: &str,
        params: &Value,
        _interrupted: &dyn Fn() -> bool,
    ) -> Option<Result<Value, String>> {
        Some(self.on_host_call(method, params))
    }

    /// A stopped execution may kill its kernel without waiting for Python to unwind.
    fn cancelled(&self) -> bool {
        false
    }

    /// How long until [`Self::on_wake`] when no frame comes first: output the
    /// handler keeps back for a moment. `None`: nothing waits.
    fn wake_in(&self) -> Option<Duration> {
        None
    }

    fn on_wake(&mut self) {}
}

enum Event {
    Frame(FromKernel),
    Closed(Option<String>),
    /// From the watcher: a cap gone over while cell `exec_id` ran (0: none).
    Limit {
        exec_id: u64,
        breach: Breach,
    },
}

/// Lets another thread (the UI) interrupt the running cell.
#[derive(Clone)]
pub struct InterruptHandle {
    writer: Arc<Mutex<PipeWriter>>,
    current: Arc<AtomicU64>,
    interrupted: Arc<AtomicU64>,
    /// False once the kernel's pipe closed: the process is gone, whenever it died.
    open: Arc<AtomicBool>,
}

pub struct Kernel {
    child: Child,
    writer: Arc<Mutex<PipeWriter>>,
    events: Receiver<Event>,
    stderr_tail: Arc<Mutex<String>>,
    current: Arc<AtomicU64>,
    interrupted: Arc<AtomicU64>,
    open: Arc<AtomicBool>,
    profile: SandboxProfile,
    next_exec: u64,
    alive: bool,
    /// `None` without caps.
    watch: Option<limits::Watch>,
    /// How the caps are held, for `kernel.started`.
    limits: LimitsReport,
    /// The cap this kernel was stopped for: its restart is not a crash.
    stopped_for: Option<Breach>,
    pub python_version: String,
    /// The interpreter started: `KernelConfig::python`, or the task's own
    /// environment over it in full access.
    pub executable: PathBuf,
    pub pid: u32,
}

#[cfg(test)]
mod tests {
    use super::KERNEL_SOURCE;
    use codeharness_protocol::{MAX_FRAME_BYTES, MAX_IMAGE_BYTES, MAX_IMAGE_EDGE};

    /// The kernel shrinks an image to the limits the harness checks again.
    #[test]
    fn the_kernel_script_holds_the_limits_of_the_protocol() {
        assert!(KERNEL_SOURCE.contains(&format!("\nMAX_IMAGE_EDGE = {MAX_IMAGE_EDGE}\n")));
        assert_eq!(MAX_IMAGE_BYTES, 2 * 1024 * 1024);
        assert!(KERNEL_SOURCE.contains("\nMAX_IMAGE_BYTES = 2 * 1024 * 1024\n"));
        assert_eq!(MAX_FRAME_BYTES, 8 * 1024 * 1024);
        assert!(KERNEL_SOURCE.contains("\nMAX_FRAME = 8 * 1024 * 1024\n"));
    }

    /// The kernel, not the host, copies matplotlib's font cache into its own folder:
    /// whole, never over the task's own, and a planted link is left alone.
    #[cfg(unix)]
    #[test]
    fn the_kernel_copies_the_font_cache_itself_and_keeps_what_is_there() {
        let python = super::find_python().expect("Python 3 required for kernel regressions");
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(python)
            .args([
                "-I",
                "-B",
                "-c",
                r#"
import os, sys

sys.path.insert(0, sys.argv[1])
from codeharness_kernel import _seed_font_cache

root = sys.argv[2]
source = os.path.join(root, 'env', 'fontlist-v1.json')
os.makedirs(os.path.dirname(source))
open(source, 'w').write('{"fonts": 1}')
os.chmod(source, 0o400)

def seed(config):
    os.environ.update(CODEHARNESS_FONT_CACHE=source, MPLCONFIGDIR=config)
    _seed_font_cache()
    assert 'CODEHARNESS_FONT_CACHE' not in os.environ

config = os.path.join(root, 'home', '.matplotlib')
seed(config)
copied = os.path.join(config, 'fontlist-v1.json')
assert open(copied).read() == '{"fonts": 1}' and os.listdir(config) == ['fontlist-v1.json']
assert os.stat(copied).st_mode & 0o200, 'matplotlib writes it again'
# The task's own is kept.
open(copied, 'w').write('{"own": 1}')
seed(config)
assert open(copied).read() == '{"own": 1}'
# A link planted in its place is not written through.
outside = os.path.join(root, 'outside.json')
planted = os.path.join(root, 'planted')
os.makedirs(planted)
os.symlink(outside, os.path.join(planted, 'fontlist-v1.json'))
seed(planted)
assert not os.path.exists(outside)
# No cache named, or no folder: nothing happens.
os.environ.pop('MPLCONFIGDIR')
_seed_font_cache()
"#,
                concat!(env!("CARGO_MANIFEST_DIR"), "/kernel"),
                &dir.path().to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn fetched_web_pages_have_named_fields_and_print_untrusted_text() {
        let python = super::find_python().expect("Python 3 required for kernel regressions");
        let output = std::process::Command::new(python)
            .args([
                "-I",
                "-B",
                "-c",
                r#"
import sys

sys.path.insert(0, sys.argv[1])
from codeharness_kernel import WebPage, _fetch

reply = dict(note='Untrusted content.', status=200, url='https://example.test/',
             content_type='text/plain', text='Page body' * 1000, truncated=True)

class Host:
    def call(self, method, **params):
        assert method == 'web.fetch'
        assert params == dict(url=reply['url'], max_chars=3000)
        return reply

page = _fetch(Host(), reply['url'], max_chars=3000)
assert isinstance(page, WebPage) and isinstance(page, dict)
assert page == reply and list(page) == list(reply)
for key, value in reply.items():
    assert getattr(page, key) == page[key] == value
assert page.text[:9] == 'Page body'
assert str(page) == reply['note'] + '\n' + reply['text']
assert repr(page).startswith(reply['note'] + '\nWebPage(')
assert 'Page body' not in repr(page) and len(repr(page)) < 100
"#,
                concat!(env!("CARGO_MANIFEST_DIR"), "/kernel"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
