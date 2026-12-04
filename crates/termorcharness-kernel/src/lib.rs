//! Python kernel process: spawn inside the sandbox, fd 3/4 channel, execution
//! with timeout and interrupt, memory and CPU caps, supervision with a bounded
//! restart budget.

mod exec;
mod limits;
mod python;
pub mod python_env;
mod spawn;
mod state;
mod supervisor;

pub use limits::{default_memory, Breach, Cap, KernelLimits, LimitsReport};
pub use python::{find_python, locate_python, python_prefix, Located};
pub use spawn::is_engine_variable;
pub use state::{Refusal, Restored, Saved, STATE_LIMIT};
pub use supervisor::{Interrupter, KernelStart, KernelSupervisor};

use crate::supervisor::MAX_RESTARTS;
use serde::Serialize;
use serde_json::Value;
use std::io::PipeWriter;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use termorcharness_protocol::{FrameError, FromKernel, Stream};
pub use termorcharness_protocol::{KeptOutput, KeptStatus, SkipReason, StateSkip};
use termorcharness_sandbox::{SandboxError, SandboxProfile};

/// Roots the kernel may never read; shared with the engine profiles.
pub use termorcharness_sandbox::default_denied_roots;

pub const KERNEL_SOURCE: &str = include_str!("../kernel/termorcharness_kernel.py");

/// Under [`KernelConfig::scratch_dir`]: the cells' long outputs the kernel keeps.
pub const OUTPUTS_DIR: &str = "outputs";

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
    #[error("aucun interpréteur Python 3 trouvé (définir TERMORCHARNESS_PYTHON)")]
    NoPython,
}

#[derive(Debug, Clone)]
pub struct KernelConfig {
    pub python: PathBuf,
    /// Set when `python` is termorcharness's shared environment (DEV-ESC-95, 96): outside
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
    /// not: the protected paths of the policy, which only a card lets termorcharness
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
    /// (`termorcharness_sandbox::container_read_only_command`). Means nothing under any
    /// other backend; needs `read_only`.
    pub confined_in_container: bool,
    pub exec_timeout: Duration,
    pub interrupt_grace: Duration,
    pub startup_timeout: Duration,
    /// Memory of the kernel and its processes, CPU time of a cell (DEV-ESC-87).
    pub limits: KernelLimits,
    /// Optional `termorcharness` helpers, sent in the init frame: [`HELPER_SERVICE`] adds
    /// `termorcharness.service`. Empty: the `termorcharness` object every kernel always had.
    pub helpers: Vec<String>,
    /// A cell's long output is kept whole in [`OUTPUTS_DIR`], for a model that
    /// reads only its head and tail. Off where no model reads the result (a job).
    pub keep_outputs: bool,
}

/// `termorcharness.service(...)`, the secret broker's helper (flag `secrets.broker`).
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
    /// The whole output, kept by the kernel when it was long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_output: Option<KeptOutput>,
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
    pub interrupt_raised: bool,
    pub stderr_tail: String,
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
    use termorcharness_protocol::{MAX_FRAME_BYTES, MAX_IMAGE_BYTES, MAX_IMAGE_EDGE};

    /// The kernel shrinks an image to the limits the harness checks again.
    #[test]
    fn the_kernel_script_holds_the_limits_of_the_protocol() {
        assert!(KERNEL_SOURCE.contains(&format!("\nMAX_IMAGE_EDGE = {MAX_IMAGE_EDGE}\n")));
        assert_eq!(MAX_IMAGE_BYTES, 2 * 1024 * 1024);
        assert!(KERNEL_SOURCE.contains("\nMAX_IMAGE_BYTES = 2 * 1024 * 1024\n"));
        assert_eq!(MAX_FRAME_BYTES, 8 * 1024 * 1024);
        assert!(KERNEL_SOURCE.contains("\nMAX_FRAME = 8 * 1024 * 1024\n"));
    }

    /// The kernel keeps a cut output in its own directory, opened without following
    /// a link and out of the worktree, as a `.part` until the harness settles it,
    /// within a total per task; abandoned and failed files go.
    #[cfg(unix)]
    #[test]
    fn kept_outputs_stay_out_of_the_worktree_and_within_their_limits() {
        let python = super::find_python().expect("Python 3 required for kernel regressions");
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(python)
            .args([
                "-I",
                "-B",
                "-c",
                r#"
import errno, os, sys

sys.path.insert(0, sys.argv[1])
import termorcharness_kernel
from termorcharness_kernel import _KeptOutput

base = os.path.realpath(sys.argv[2])
worktree = os.path.join(base, "wt")
home = os.path.join(base, "home")
os.makedirs(worktree)
os.makedirs(home)
folder = os.path.join(home, "outputs")

def run(kept, *chunks, keep=True):
    kept.start()
    for chunk in chunks:
        kept.write(chunk)
    report = kept.finish()
    if report and report["status"] == "pending":
        kept.settle(report["number"], keep)
    return report

kept = _KeptOutput(folder, worktree, keep_from=10, task_limit=300)
# Up to keep_from, nothing is written.
assert run(kept, b"short") is None and not os.path.exists(folder)
first = run(kept, b"a" * 30, b"b" * 30)
assert first == dict(bytes=60, removed=0, status="pending", number=1), first
assert os.listdir(folder) == ["1.txt"], os.listdir(folder)
assert open(os.path.join(folder, "1.txt"), "rb").read() == b"a" * 30 + b"b" * 30
# Until the harness says so, the file is only a `.part`; refused, it goes.
kept.start()
kept.write(b"s" * 40)
report = kept.finish()
assert report["number"] == 2 and sorted(os.listdir(folder)) == ["1.txt", "2.part"], os.listdir(folder)
kept.settle(2, False)
assert os.listdir(folder) == ["1.txt"]
# A `.part` never settled (a cell whose result the harness dropped) goes at the next cell.
kept.start()
kept.write(b"u" * 40)
assert kept.finish()["number"] == 2
kept.start()
assert os.listdir(folder) == ["1.txt"], os.listdir(folder)
kept.finish()
assert run(kept, b"c" * 100)["number"] == 2
assert run(kept, b"d" * 80)["number"] == 3
# An abandoned `.part` (a killed kernel) is deleted by the eviction, uncounted.
open(os.path.join(folder, "1.part"), "wb").write(b"z" * 500)
# 60 + 100 + 80 + 90 > 300: the oldest kept file goes.
fourth = run(kept, b"e" * 90)
assert fourth["removed"] == 1 and fourth["number"] == 4, fourth
assert sorted(os.listdir(folder)) == ["2.txt", "3.txt", "4.txt"], os.listdir(folder)
# A failed write deletes the partial file and still evicts.
real_write = termorcharness_kernel.os.write
def full(fd, data):
    raise OSError(errno.ENOSPC, "No space left on device")
kept.start()
kept.write(b"f" * 5)
termorcharness_kernel.os.write = full
try:
    kept.write(b"f" * 200)
finally:
    termorcharness_kernel.os.write = real_write
open(os.path.join(folder, "1.txt"), "wb").write(b"y" * 400)
failed = kept.finish()
assert failed["status"] == "failed" and "number" not in failed, failed
assert failed["removed"] >= 1, failed
assert not [n for n in os.listdir(folder) if n.endswith(".part")], os.listdir(folder)
# At start, a kernel deletes the `.part` files a killed one left.
open(os.path.join(folder, "7.part"), "wb").write(b"x")
_KeptOutput(folder, worktree).sweep()
assert "7.part" not in os.listdir(folder)

# A collision between the listing and the open: O_EXCL refuses the planted link.
class Blind(_KeptOutput):
    def _entries(self):
        return []
other = os.path.join(home, "other")
os.mkdir(other)
target = os.path.join(base, "elsewhere")
os.symlink(target, os.path.join(other, "1.part"))
blind = Blind(other, worktree, keep_from=10)
report = run(blind, b"g" * 20)
assert report["number"] == 2, report
assert not os.path.exists(target)
assert open(os.path.join(other, "2.txt"), "rb").read() == b"g" * 20

# The directory a link to the worktree, or inside it: nothing kept, nothing written there.
linked = os.path.join(home, "linked")
os.symlink(worktree, linked)
assert run(_KeptOutput(linked, worktree, keep_from=10), b"h" * 20) == dict(bytes=20, removed=0, status="unsafe")
inside = os.path.join(worktree, "outputs")
assert run(_KeptOutput(inside, worktree, keep_from=10), b"h" * 20)["status"] == "unsafe"
assert os.listdir(worktree) == [], os.listdir(worktree)
# The worktree inside the directory (a task in place under scratch): refused too.
assert run(_KeptOutput(base, worktree, keep_from=10), b"h" * 20)["status"] == "unsafe"
# Moved into the worktree while the cell writes: refused, its file deleted there.
moving = os.path.join(home, "moving")
mover = _KeptOutput(moving, worktree, keep_from=10)
mover.start()
mover.write(b"i" * 20)
os.rename(moving, os.path.join(worktree, "moved"))
mover.write(b"i" * 20)
assert mover.finish()["status"] == "unsafe"
assert os.listdir(os.path.join(worktree, "moved")) == []
# A folder it cannot create: the cell still runs, the report says so.
open(os.path.join(base, "file"), "w").close()
assert run(_KeptOutput(os.path.join(base, "file", "outputs"), worktree, keep_from=10), b"j" * 20)["status"] == "unsafe"
"#,
                concat!(env!("CARGO_MANIFEST_DIR"), "/kernel"),
                dir.path().to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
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
from termorcharness_kernel import _seed_font_cache

root = sys.argv[2]
source = os.path.join(root, 'env', 'fontlist-v1.json')
os.makedirs(os.path.dirname(source))
open(source, 'w').write('{"fonts": 1}')
os.chmod(source, 0o400)

def seed(config):
    os.environ.update(TERMORCHARNESS_FONT_CACHE=source, MPLCONFIGDIR=config)
    _seed_font_cache()
    assert 'TERMORCHARNESS_FONT_CACHE' not in os.environ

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
from termorcharness_kernel import STATE_MAGIC, _restore, _snapshot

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

ns = {'__name__': '__main__', 'termorcharness': object(), '_': 1, 'x': 41, 'lock': threading.Lock(),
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
import errno, termorcharness_kernel
real_fdopen = termorcharness_kernel.os.fdopen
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
termorcharness_kernel.os.fdopen = lambda *args: FullDisk(real_fdopen(*args))
try:
    _snapshot({'path': path, 'limit': 1 << 20, 'budget_ms': 60000}, {'x': 1, 'full': b'F' * 5000})
except OSError as error:
    assert error.errno == errno.ENOSPC, error
else:
    raise AssertionError('a snapshot that lost a value to a full disk succeeded')
finally:
    termorcharness_kernel.os.fdopen = real_fdopen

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
from termorcharness_kernel import WebPage, _fetch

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
