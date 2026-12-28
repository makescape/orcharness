//! Python kernel process: spawn inside the sandbox, fd 3/4 channel, execution
//! with timeout and interrupt, memory and CPU caps, supervision with a bounded
//! restart budget.
#![deny(missing_docs)]

mod cell_commands;
mod exec;
mod home;
mod limits;
mod network;
mod python;
pub mod python_env;
mod spawn;
mod state;
mod supervisor;

pub use home::{DirectoryGrant, HomeAccess};
pub use limits::{default_memory, Breach, Cap, KernelLimits, LimitsReport};
pub use network::{KernelNetwork, NetworkReport, Pass, Proxy};
pub use python::{find_python, locate_python, python_prefix, Located};
pub use spawn::is_engine_variable;
pub use state::{
    Refusal, Restored, Saved, SnapshotExclusions, StateStorage, STATE_DIR, STATE_LIMIT,
};
pub use supervisor::{Interrupter, KernelStart, KernelSupervisor};

use crate::supervisor::MAX_RESTARTS;
pub use orcharness_kernel_frames::{AuditNames, SkipReason, StateSkip};
use orcharness_kernel_frames::{FrameError, FromKernel, Stream};
use orcharness_kernel_sandbox::{SandboxError, SandboxProfile};
use serde::Serialize;
use serde_json::Value;
use std::io::PipeWriter;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Roots the kernel may never read; shared with the engine profiles.
pub use orcharness_kernel_sandbox::default_denied_roots;

/// Python kernel program embedded in the binary and installed when a kernel starts.
pub const KERNEL_SOURCE: &str = include_str!("../kernel/orcharness_kernel_python.py");
/// The Python output limit allows its truncation marker after the last byte.
pub const CELL_OUTPUT_LIMIT: usize = 1024 * 1024 + "\n[output truncated at 1 MiB]\n".len();
/// Marks output dropped by the host.
pub const HOST_OUTPUT_TRUNCATION: &str = "\n[output truncated by the harness]\n";

/// Failure to prepare, start or communicate with a task kernel.
#[derive(Debug, thiserror::Error)]
pub enum KernelError {
    /// The requested sandbox could not grant a safe launch.
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    /// Creating the command, runtime files, pipes or child process failed.
    #[error("kernel start: {0}")]
    Spawn(std::io::Error),
    /// The kernel failed the startup handshake.
    #[error("the kernel did not announce itself: {0}")]
    Handshake(String),
    /// The kernel failed to send its startup frame before the deadline.
    #[error("the kernel did not announce itself: start timed out")]
    StartupTimeout,
    /// A framed message could not be read, written or decoded.
    #[error("kernel channel: {0}")]
    Channel(#[from] FrameError),
    /// Too many recent crashes suspended automatic restarts.
    #[error("{MAX_RESTARTS} kernel crashes in 5 min: restart suspended")]
    CrashLoop,
    /// No suitable Python 3 interpreter was located.
    #[error("no Python 3 interpreter found (set ORCHARNESS_KERNEL_PYTHON)")]
    NoPython,
}

/// Task kernel launch, confinement and execution settings.
#[derive(Debug, Clone)]
pub struct KernelConfig {
    /// Python executable selected for the task before any per-task environment overlay.
    pub python: PathBuf,
    /// Set when `python` is orcharness's shared environment (DEV-ESC-95, 96): outside
    /// the sandbox the kernel runs the task's own environment over it instead,
    /// inside it starts with the environment's matplotlib font cache.
    pub python_env: Option<python_env::TaskEnv>,
    /// Task identifier sent in the kernel handshake.
    pub task_id: String,
    /// Task checkout and initial working directory of the kernel.
    pub worktree: PathBuf,
    /// Operator-selected folders with the task's mode and no checkpoint coverage.
    pub extra_directories: Vec<DirectoryGrant>,
    /// Holds the kernel script; read-only for the kernel.
    pub runtime_dir: PathBuf,
    /// HOME and TMPDIR of the kernel; writable.
    pub scratch_dir: PathBuf,
    /// Never readable from the kernel (see `default_denied_roots`).
    pub denied_roots: Vec<PathBuf>,
    /// Readable even under a denied root (the task repository's git directory).
    pub readable_roots: Vec<PathBuf>,
    /// The user's home, readable to a sandboxed kernel but for the `denied_roots`
    /// beneath it (Linux, issue #179), and its `HOME`: what writes under `HOME` by
    /// default (caches, matplotlib, git's global settings) is pointed at the scratch
    /// directory instead. Checked at each launch ([`HomeAccess::check`]): when it
    /// fails, the home is denied for that launch. `None`: `HOME` is the scratch directory.
    pub home: Option<HomeAccess>,
    /// Paths of the worktree the kernel reads but never writes, existing or
    /// not: the protected paths of the policy, which only a card lets orcharness
    /// write. Mean nothing outside the sandbox.
    pub write_denied: Vec<PathBuf>,
    /// The worktree's `.git` entry and the settings beneath it are never written
    /// (`SandboxProfile::git_protected`): the policy's `.git` rule. Means nothing
    /// outside the sandbox.
    pub git_protected: bool,
    /// Experimental flag `sandbox.windows_guard` (`SandboxProfile::windows_guard`): on
    /// Windows, the AppContainer holds `git_protected` too. Never executed there; means
    /// nothing on any other platform.
    pub windows_guard: bool,
    /// Experimental flag `sandbox.linux_absent_guard`, off (`None`): the folder of the
    /// data directory where, on Linux, the launcher records the placeholders it makes for
    /// the protected paths absent at launch (`SandboxProfile::linux_absent_guard`). Means
    /// nothing on any other platform, nor outside the sandbox.
    pub linux_absent_guard: Option<PathBuf>,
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
    /// (`orcharness_kernel_sandbox::container_read_only_command`). Means nothing under any
    /// other backend; needs `read_only`.
    pub confined_in_container: bool,
    /// Wall-clock duration allowed for a cell before the interrupt begins.
    pub exec_timeout: Duration,
    /// Time the kernel has to unwind after an interrupt before it is stopped.
    pub interrupt_grace: Duration,
    /// Longest time the host waits for the kernel's startup handshake.
    pub startup_timeout: Duration,
    /// Memory of the kernel and its processes, CPU time of a cell (DEV-ESC-87).
    pub limits: KernelLimits,
    /// Optional `orcharness` helpers, sent in the init frame: [`HELPER_SERVICE`] adds
    /// `orcharness.service`. Empty: the `orcharness` object every kernel always had.
    pub helpers: Vec<String>,
    /// The host-owned directory for retained output, read-only to a confined task kernel.
    pub retained_outputs: Option<PathBuf>,
    /// Its own local servers and the host's proxy, for a confined kernel that writes, on
    /// macOS; means nothing for any other.
    pub network: Option<KernelNetwork>,
    /// Where package managers keep what they download, writable, shared by the kernel and
    /// the background commands of its task: each has its own HOME, and pnpm refuses a
    /// `node_modules` made from another store. Used with `network` only.
    pub package_cache: Option<PathBuf>,
    /// The readable folders of the user's login shell before the system's (macOS,
    /// `user_path`); off, the system's PATH alone (a benchmark run).
    pub login_path: bool,
    /// The name and email of the user's commits, given to git in a confined kernel on
    /// macOS, which does not read the user's own settings.
    pub git_identity: Option<(String, String)>,
    /// What the kernel's audit hook reports: each file marked secret its Python process
    /// opens, and each command it spawns that names one ([`ExecHandler::on_audit`]).
    /// `None`: nothing is observed (a benchmark run, a background command's kernel).
    pub audit: Option<AuditNames>,
}

/// The host methods of the kernel's audit hook (`audit.open`, `audit.spawn`), handled by
/// [`ExecHandler::on_audit`] and never by the cell's own calls.
pub const AUDIT_PREFIX: &str = "audit.";

/// `orcharness.service(...)`, the secret broker's helper (flag `secrets.broker`).
pub const HELPER_SERVICE: &str = "service";

/// How a kernel cell ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The cell ran successfully.
    Ok,
    /// The cell raised an exception or returned an execution error.
    Error,
    /// The cell ended in response to an interrupt.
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

/// Execution result and optional limit or termination diagnostics.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecOutcome {
    /// Outcome of the cell, independent of whether it produced a value.
    pub status: Outcome,
    /// Representation of the last expression, when one produced a value.
    pub value: Option<String>,
    /// Diagnostic returned to the caller when execution failed.
    pub error: Option<String>,
    /// Elapsed time reported for the cell, in milliseconds.
    pub duration_ms: u64,
    /// The cap gone over, for `memory_limit` and `cpu_limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Breach>,
    /// Why a kernel that did not end its cell after the interrupt was killed: for the
    /// journal, never shown to the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub killed: Option<KillDiagnostic>,
}

/// What the harness knew of a cell it killed: whether the kernel raised the interrupt in
/// it (`KeyboardInterrupt`, marked on the kernel's stderr as it is raised), and the end
/// of that stderr. Not raised: the cell's thread never came back to Python, as in a long
/// C call (a `re` match that backtracks) that holds the interpreter. Raised: the cell
/// caught or lost it (a `KeyboardInterrupt` raised in a `__del__` is only printed).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KillDiagnostic {
    /// Whether Python reported delivering the interrupt to the cell.
    pub interrupt_raised: bool,
    /// Retained diagnostic tail from the kernel's standard error.
    pub stderr_tail: String,
}

/// Callbacks of one execution; host calls block the cell until they return.
pub trait ExecHandler {
    /// Handles the next chunk of standard output or standard error from the cell.
    fn on_output(&mut self, stream: Stream, text: &str);
    /// Report once that the host truncated a stream at its byte limit.
    fn on_output_truncated(&mut self) {
        self.on_output(Stream::Stderr, HOST_OUTPUT_TRUNCATION);
    }
    /// Handles a kernel request to invoke a host helper and returns its reply.
    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String>;

    /// What the kernel's audit hook saw ([`KernelConfig::audit`]): `audit.open`, a file
    /// marked secret opened (`path`, absolute; `read`, `write`), or `audit.spawn`, a command
    /// whose arguments may name one (`args`, `cwd`). Answered before the kernel goes on,
    /// so what it taints counts for any exit after it; never a host call of the cell's.
    fn on_audit(&mut self, _method: &str, _params: &Value) {}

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

    /// A stop during preparation skips this cell without killing the kernel.
    /// Checked once under the frame writer lock, before sending the cell.
    fn skip_cell(&self) -> bool {
        false
    }

    /// How long until [`Self::on_wake`] when no frame comes first: output the
    /// handler keeps back for a moment. `None`: nothing waits.
    fn wake_in(&self) -> Option<Duration> {
        None
    }

    /// Called when the handler's requested wake time expires before another frame arrives.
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

/// A running Python process and the host side of its framed protocol.
pub struct Kernel {
    child: Child,
    writer: Arc<Mutex<PipeWriter>>,
    events: spawn::Events,
    stderr_tail: Arc<Mutex<String>>,
    current: Arc<AtomicU64>,
    interrupted: Arc<AtomicU64>,
    open: Arc<AtomicBool>,
    profile: SandboxProfile,
    next_exec: u64,
    alive: bool,
    /// `None` without caps.
    watch: Option<limits::Watch>,
    /// `None` until it is ready.
    commands: Option<cell_commands::CellCommands>,
    /// The last cell the harness itself interrupted, for its time or its CPU.
    overran: u64,
    /// When the last cell ended, on the clock of [`cell_commands::now`].
    cell_ended: u64,
    /// How the caps are held, for `kernel.started`.
    limits: LimitsReport,
    /// The cap this kernel was stopped for: its restart is not a crash.
    stopped_for: Option<Breach>,
    /// Python version reported at startup.
    pub python_version: String,
    /// Its network ([`KernelConfig::network`]), given back when it ends.
    network: Option<network::Access>,
    /// The interpreter started: `KernelConfig::python`, or the task's own
    /// environment over it in full access.
    pub executable: PathBuf,
    /// Process identifier reported by the running kernel.
    pub pid: u32,
}

#[cfg(test)]
mod tests {
    use super::KERNEL_SOURCE;
    use orcharness_kernel_frames::{MAX_FRAME_BYTES, MAX_IMAGE_BYTES, MAX_IMAGE_EDGE};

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
from orcharness_kernel_python import _seed_font_cache

root = sys.argv[2]
source = os.path.join(root, 'env', 'fontlist-v1.json')
os.makedirs(os.path.dirname(source))
open(source, 'w').write('{"fonts": 1}')
os.chmod(source, 0o400)

def seed(config):
    os.environ.update(ORCHARNESS_KERNEL_FONT_CACHE=source, MPLCONFIGDIR=config)
    _seed_font_cache()
    assert 'ORCHARNESS_KERNEL_FONT_CACHE' not in os.environ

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

    /// The kernel's own half of a snapshot: values pickled one by one, skipped with a
    /// closed reason, loaded back; a file whose bytes do not hash to what the harness
    /// said is refused before anything in it is unpickled, and deleted.
    #[cfg(unix)]
    #[test]
    fn the_kernel_loads_a_snapshot_only_when_its_hash_matches() {
        let python = super::find_python().expect("Python 3 required for kernel regressions");
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(python)
            .args([
                "-I",
                "-B",
                "-c",
                r#"
import hashlib, os, pickle, sys, threading, types

sys.path.insert(0, sys.argv[1])
from orcharness_kernel_python import STATE_MAGIC, _restore, _snapshot

root = sys.argv[2]
path = os.path.join(root, 'exchange')

def cell_function():
    pass

class Counted:
    """Pickled only when asked: a value whose size is known is not."""
    pickled = 0
    nbytes = 5000
    def __reduce__(self):
        Counted.pickled += 1
        return (int, ())

ns = {'__name__': '__main__', 'orcharness': object(), '_': 1, 'x': 41, 'lock': threading.Lock(),
      'cell_function': cell_function, 'big': b'0' * 2000, 'array': Counted(), 'os': os,
      'y': 'kept', 'grows': [[bytes([i]) * 300 for i in range(4)]]}
cell_function.__module__ = '__main__'
saved = _snapshot({'path': path, 'limit': 1000}, ns)
assert saved['saved'] == ['os', 'x', 'y'], saved
assert saved['skipped'] == [{'name': 'lock', 'reason': 'unpicklable'},
                            {'name': 'cell_function', 'reason': 'defined_in_cell'},
                            {'name': 'big', 'reason': 'too_large'},
                            {'name': 'array', 'reason': 'too_large'},
                            {'name': 'grows', 'reason': 'too_large'}], saved
# Over the cap by its size alone: never pickled. Over it while pickling (`grows` nests its
# bytes one level deeper than the size hint looks): the record is cut off, and the file
# never grew past the cap.
assert Counted.pickled == 0
data = open(path, 'rb').read()
assert data.startswith(STATE_MAGIC) and len(data) <= 1000 and b'grows' not in data
assert saved['sha256'] == hashlib.sha256(data).hexdigest() and saved['bytes'] == len(data)

fresh = {}
assert _restore({'path': path, 'sha256': saved['sha256'], 'limit': len(data)}, fresh) == \
    {'restored': ['os', 'x', 'y'], 'failed': []}
assert fresh == {'os': os, 'x': 41, 'y': 'kept'} and not os.path.exists(path)

# A value whose loader raises SystemExit is reported, and other values come back.
class Exiting:
    def __reduce__(self):
        return (sys.exit, ('could not load fixture',))
long_name = 'long_' + 'x' * 90
ns = {'first': 41, 'exits': Exiting(), long_name: 42, 'last': 43}
saved = _snapshot({'path': path, 'limit': 1000}, ns)
fresh = {}
restored = _restore({'path': path, 'sha256': saved['sha256'], 'limit': 1000}, fresh)
assert restored == {'restored': ['first', 'last', long_name[:64] + '…'],
                    'failed': [{'name': 'exits', 'reason': 'load_failed'}]}, restored
assert fresh == {'first': 41, long_name: 42, 'last': 43}

# A value that writes a file when unpickled, behind a hash that is not its own.
marker = os.path.join(root, 'ran')
class Planted:
    def __reduce__(self):
        return (open, (marker, 'w'))
blob = pickle.dumps(Planted())
planted = STATE_MAGIC + b'v' + (1).to_bytes(2, 'little') + b'x' + len(blob).to_bytes(8, 'little') + blob
open(path, 'wb').write(planted)
assert _restore({'path': path, 'sha256': saved['sha256'], 'limit': 1 << 20}, fresh) == {'refused': True}
assert not os.path.exists(marker) and not os.path.exists(path)
# A damaged frame refuses the whole file before any record loads.
open(path, 'wb').write(planted + b'v' + (9).to_bytes(2, 'little'))
digest = hashlib.sha256(open(path, 'rb').read()).hexdigest()
try:
    _restore({'path': path, 'sha256': digest, 'limit': 1 << 20}, fresh)
except ValueError:
    pass
else:
    raise AssertionError('a damaged snapshot was loaded')
assert not os.path.exists(marker)

def roundtrip(ns, limit=1 << 20):
    saved = _snapshot({'path': path, 'limit': limit, 'budget_ms': 60000}, ns)
    fresh = {}
    if saved.get('saved'):
        size = os.path.getsize(path)
        assert _restore({'path': path, 'sha256': saved['sha256'], 'limit': size}, fresh)['failed'] == []
    return saved, fresh

# Protocol 5 hands a large buffer over as a PickleBuffer, which has no len().
saved, fresh = roundtrip({'buffer': pickle.PickleBuffer(bytearray(b'b' * 100 * 1024))})
assert saved['saved'] == ['buffer'] and saved['skipped'] == [], saved
assert bytes(fresh['buffer']) == b'b' * 100 * 1024

# A copying library's object of no cheap size, alone or in a dict, is never reduced.
class Module:
    reduced = 0
    def __reduce__(self):
        Module.reduced += 1
        return (dict, ())
Module.__module__ = 'torch.nn.modules.module'
# A subclass defined outside torch (transformers' BertModel) keeps torch's reducer.
class Bert(Module):
    pass
Bert.__module__ = 'transformers.models.bert.modeling_bert'
class Sized(Counted):
    nbytes = 600
saved, _ = roundtrip({'model': Module(), 'state_dict': {'w': Module()}, 'bert': Bert(),
                      'parts': {0: Sized(), 1: Sized()}}, limit=1000)
assert saved['skipped'] == [{'name': 'model', 'reason': 'size_unknown'},
                            {'name': 'state_dict', 'reason': 'size_unknown'},
                            {'name': 'bert', 'reason': 'size_unknown'},
                            {'name': 'parts', 'reason': 'too_large'}], saved
assert Module.reduced == 0 and Counted.pickled == 0

# A tensor view is as large as its storage, which torch saves whole; torch already loaded.
torch = types.ModuleType('torch')
class Storage:
    def nbytes(self):
        return 4000
class Tensor:
    reduced = 0
    nbytes = 8
    def untyped_storage(self):
        return Storage()
    def __reduce__(self):
        Tensor.reduced += 1
        return (int, ())
Tensor.__module__ = torch.__name__
torch.Tensor = Tensor
sys.modules['torch'] = torch
saved, _ = roundtrip({'row': Tensor()}, limit=1000)
del sys.modules['torch']
assert saved['skipped'] == [{'name': 'row', 'reason': 'too_large'}], saved
assert Tensor.reduced == 0

# Past the harness's time, the same namespace is not tried again; a name bound anew is.
ns = {'x': 1}
first = _snapshot({'path': path, 'limit': 1 << 20, 'budget_ms': -1}, ns)
assert 'failed' not in first, first
assert _snapshot({'path': path, 'limit': 1 << 20, 'budget_ms': 60000}, ns) == {'failed': True, 'slow': True}
ns['x'] = 2
assert 'failed' not in _snapshot({'path': path, 'limit': 1 << 20, 'budget_ms': 60000}, ns)
# A snapshot that fails on its file is not a slow one: the next is tried.
try:
    _snapshot({'path': os.path.join(root, 'missing', 'x'), 'limit': 1 << 20, 'budget_ms': 60000}, ns)
except OSError:
    pass
else:
    raise AssertionError('a snapshot wrote into a missing folder')
assert 'failed' not in _snapshot({'path': path, 'limit': 1 << 20, 'budget_ms': 60000}, ns)
# The disk refuses a value's bytes (ENOSPC): the snapshot fails, the value is not called
# unpicklable in a snapshot that would replace the previous one.
import errno, orcharness_kernel_python
real_fdopen = orcharness_kernel_python.os.fdopen
class FullDisk:
    def __init__(self, file):
        self.file = file
    def __getattr__(self, name):
        return getattr(self.file, name)
    def __enter__(self):
        return self
    def __exit__(self, *exc):
        return self.file.__exit__(*exc)
    def write(self, chunk):
        if b'F' * 100 in bytes(memoryview(chunk)):
            raise OSError(errno.ENOSPC, 'No space left on device')
        return self.file.write(chunk)
orcharness_kernel_python.os.fdopen = lambda *args: FullDisk(real_fdopen(*args))
try:
    _snapshot({'path': path, 'limit': 1 << 20, 'budget_ms': 60000}, {'x': 1, 'full': b'F' * 5000})
except OSError as error:
    assert error.errno == errno.ENOSPC, error
else:
    raise AssertionError('a snapshot that lost a value to a full disk succeeded')
finally:
    orcharness_kernel_python.os.fdopen = real_fdopen

try:
    import numpy, pandas
except ImportError:
    print('pandas absent: DataFrame case not run')
else:
    frame = pandas.DataFrame({'a': numpy.arange(100_000), 'b': numpy.ones(100_000)})
    saved, fresh = roundtrip({'frame': frame}, limit=64 << 20)
    assert saved['saved'] == ['frame'], saved
    assert fresh['frame'].equals(frame)
    print('pandas', pandas.__version__, 'DataFrame restored')
"#,
                concat!(env!("CARGO_MANIFEST_DIR"), "/kernel"),
                &dir.path().to_string_lossy(),
            ])
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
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
from orcharness_kernel_python import WebPage, _fetch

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
