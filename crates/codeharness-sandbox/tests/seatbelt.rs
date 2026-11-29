//! Boundaries of the Seatbelt profile with real processes under `sandbox-exec`:
//! the macOS twin of tests/linux.rs. Python is the probe, as in the kernel, and
//! every refusal is checked against an allowed twin, so that a broken probe
//! cannot pass for a sandbox.
#![cfg(target_os = "macos")]
use codeharness_sandbox::{command, default_denied_roots, SandboxProfile, Services};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

/// The interpreter of the probes: `CODEHARNESS_PYTHON` (codeharness's own
/// environment, with numpy and pandas, when it points there), else Homebrew's.
/// `/usr/bin/python3` is left out: it is a shim of the developer tools.
fn python() -> Option<PathBuf> {
    std::env::var_os("CODEHARNESS_PYTHON")
        .map(PathBuf::from)
        .into_iter()
        .chain(["/opt/homebrew/bin/python3", "/usr/local/bin/python3"].map(PathBuf::from))
        .find(|p| p.is_file())
}

#[track_caller]
fn ready() -> Option<PathBuf> {
    if !codeharness_sandbox::testing::seatbelt_or_skip() {
        return None;
    }
    let found = python();
    if found.is_none() {
        codeharness_sandbox::testing::skip("aucun Python 3 hors de /usr/bin pour sonder Seatbelt");
    }
    found
}

/// What the interpreter reads, as `python_prefix` gives it to the kernel: its
/// environment, its installation and the base one, asked outside the sandbox.
fn python_prefixes(python: &Path) -> Vec<PathBuf> {
    let output = Command::new(python)
        .args([
            "-I",
            "-c",
            "import sys, os; print(sys.prefix); print(sys.base_prefix); \
             print(os.path.dirname(os.path.dirname(os.path.realpath(sys.executable))))",
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(PathBuf::from)
        .collect()
}

/// A task's worktree and the kernel's scratch directory (its HOME and TMPDIR).
struct Task {
    _dir: tempfile::TempDir,
    worktree: PathBuf,
    scratch: PathBuf,
}

impl Task {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        let scratch = dir.path().join("home");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        Self {
            _dir: dir,
            worktree,
            scratch,
        }
    }

    /// The kernel's profile as `codeharness-kernel` builds it: worktree and scratch
    /// writable, the interpreter and `readable` (toolchains) readable, the
    /// default roots denied, no service.
    fn kernel(&self, python: &Path, readable: &[PathBuf]) -> SandboxProfile {
        SandboxProfile {
            writable: vec![self.worktree.clone(), self.scratch.clone()],
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            readable: python_prefixes(python)
                .into_iter()
                .chain(readable.iter().cloned())
                .filter(|p| p.exists())
                .collect(),
            denied: default_denied_roots(),
            services: Services::None,
        }
    }

    /// `program args…` under `profile`, with the kernel's environment: emptied,
    /// a system PATH, HOME and TMPDIR in scratch.
    fn run(&self, program: &Path, args: &[&str], profile: &SandboxProfile) -> Output {
        self.run_with(program, args, profile, &[])
    }

    /// [`Self::run`] with `env` on top of the kernel's environment.
    fn run_with(
        &self,
        program: &Path,
        args: &[&str],
        profile: &SandboxProfile,
        env: &[(&str, &Path)],
    ) -> Output {
        command(program, args, profile)
            .unwrap()
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.scratch)
            .env("TMPDIR", &self.scratch)
            .env("LANG", "en_US.UTF-8")
            .envs(env.iter().copied())
            .current_dir(&self.worktree)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Runs a Python snippet and returns what it printed; fails on an error.
    #[track_caller]
    fn python(&self, python: &Path, code: &str, profile: &SandboxProfile) -> String {
        let output = self.run(python, &["-I", "-B", "-c", code], profile);
        assert!(
            output.status.success(),
            "{code}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

/// A process of the user outside any sandbox, with a secret on its command line.
struct Outside(Child);

impl Outside {
    fn start(python: &Path, marker: &str) -> Self {
        let child = Command::new(python)
            .args([
                "-I",
                "-c",
                "import time; time.sleep(120)",
                "--token",
                marker,
            ])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }
}

impl Drop for Outside {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Prints, for `pid`, then for a child the probe starts itself: its arguments
/// (`KERN_PROCARGS2`), its record (`KERN_PROC_PID`) and its path (`proc_pidpath`);
/// then whether `pid` is in the list of every process (`KERN_PROC_ALL`) and how
/// many pids `proc_listpids` returns. Each read is the marker or `seen` when it
/// succeeds, the errno or `refused` when it fails.
const PROCESS_PROBE: &str = r#"
import ctypes, ctypes.util, os, struct, subprocess, sys, time
libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
CTL_KERN, KERN_PROC, KERN_PROCARGS2 = 1, 14, 49
KERN_PROC_ALL, KERN_PROC_PID = 0, 1

def sysctl(*mib):
    names = (ctypes.c_int * len(mib))(*mib)
    size = ctypes.c_size_t(0)
    if libc.sysctl(names, len(mib), None, ctypes.byref(size), None, 0) != 0:
        return None
    size.value += 64 * 1024
    buffer = ctypes.create_string_buffer(size.value)
    if libc.sysctl(names, len(mib), buffer, ctypes.byref(size), None, 0) != 0:
        return None
    return buffer.raw[:size.value]

def arguments(pid, marker):
    raw = sysctl(CTL_KERN, KERN_PROCARGS2, pid)
    if raw is None:
        return "refused"
    return "marker" if marker.encode() in raw else "no-marker"

def record(pid):
    raw = sysctl(CTL_KERN, KERN_PROC, KERN_PROC_PID, pid)
    return "refused" if not raw else "seen"

def path(pid):
    buffer = ctypes.create_string_buffer(4096)
    return "seen" if libproc.proc_pidpath(pid, buffer, 4096) > 0 else "refused"

def listed(pid):
    raw = sysctl(CTL_KERN, KERN_PROC, KERN_PROC_ALL, 0)
    if raw is None:
        return "refused"
    # kinfo_proc: 648 bytes on arm64 and x86_64, p_pid at offset 40.
    pids = {struct.unpack_from("i", raw, at + 40)[0] for at in range(0, len(raw) - 647, 648)}
    return "listed" if pid in pids else "absent"

outside, marker = int(sys.argv[1]), sys.argv[2]
child = subprocess.Popen([sys.executable, "-I", "-c", "import time; time.sleep(30)", "inside-" + marker])
time.sleep(0.3)
try:
    print(arguments(outside, marker), record(outside), path(outside),
          arguments(child.pid, "inside-" + marker), record(child.pid), path(child.pid),
          listed(outside), "listpids" if libproc.proc_listpids(1, 0, None, 0) > 0 else "no-listpids")
finally:
    child.kill()
"#;

/// A cell reads neither the command line nor anything else of a process outside
/// its sandbox, nor lists the processes of the machine; it still sees its own
/// children. `ps` itself is setuid: no profile lets it run.
#[test]
fn a_cell_neither_lists_nor_inspects_processes_outside_its_sandbox() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    let marker = format!("codeharness-marker-{}", std::process::id());
    let outside = Outside::start(&python, &marker);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let pid = outside.0.id().to_string();
    let probe = |profile: &SandboxProfile| {
        let output = task.run(
            &python,
            &["-I", "-B", "-c", PROCESS_PROBE, &pid, &marker],
            profile,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    // Outside any sandbox, the probe sees everything: it is not broken.
    let unconfined = Command::new(&python)
        .args(["-I", "-B", "-c", PROCESS_PROBE, &pid, &marker])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&unconfined.stdout).trim(),
        "marker seen seen marker seen seen listed listpids"
    );
    let kernel = task.kernel(&python, &[]);
    assert_eq!(
        probe(&kernel),
        "refused refused refused marker seen seen refused no-listpids"
    );
    // A stdio MCP server given the network has the same rule.
    let network = SandboxProfile {
        services: Services::Network,
        ..kernel
    };
    assert_eq!(
        probe(&network),
        "refused refused refused marker seen seen refused no-listpids"
    );
}

/// Where `name` is installed, outside the sandbox: as the PATH names it (rustup's
/// `cargo` is a link it reads its name from), and the folder above the `bin` of
/// the real file (what a toolchain declared for the kernel opens).
fn installed(name: &str) -> Option<(PathBuf, PathBuf)> {
    let program = codeharness_sandbox::find_program(std::ffi::OsStr::new(name))?;
    let real = codeharness_sandbox::resolve_program(std::ffi::OsStr::new(name))?;
    let prefix = real.parent()?.parent()?.to_path_buf();
    Some((program, prefix))
}

#[track_caller]
fn succeeded(what: &str, output: &Output) -> String {
    assert!(
        output.status.success(),
        "{what} : {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// What ordinary cells read of the machine keeps working under the kernel's
/// profile: the rules on processes and `fcntl` cost them nothing.
/// node and cargo run when installed, as a toolchain declared for the kernel;
/// numpy and pandas when the interpreter has them (`CODEHARNESS_PYTHON` pointing
/// at codeharness's own environment).
#[test]
fn the_kernel_profile_still_runs_ordinary_programs() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    let node = installed("node");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cargo = installed("cargo").zip(home.clone());
    let mut readable: Vec<PathBuf> = node.iter().map(|(_, prefix)| prefix.clone()).collect();
    if let Some((_, home)) = &cargo {
        readable.extend([home.join(".cargo"), home.join(".rustup")]);
    }
    let profile = task.kernel(&python, &readable);

    let facts = "import multiprocessing, os, platform, subprocess\n\
                 print(platform.platform(), platform.mac_ver()[0], platform.machine(), \
                 os.cpu_count(), multiprocessing.cpu_count(), os.sysconf('SC_NPROCESSORS_ONLN'), \
                 os.sysconf('SC_PHYS_PAGES') > 0, os.uname().release)\n\
                 print(subprocess.run(['/bin/sh', '-c', 'echo sh-ok'], capture_output=True, text=True).stdout.strip())";
    let outside = Command::new(&python)
        .args(["-I", "-B", "-c", facts])
        .output()
        .unwrap();
    assert_eq!(
        task.python(&python, facts, &profile),
        succeeded("python hors sandbox", &outside)
    );
    let modules = "import importlib.util\n\
                   print(all(importlib.util.find_spec(m) for m in ('numpy', 'pandas')))";
    if succeeded(
        "numpy",
        &Command::new(&python)
            .args(["-I", "-c", modules])
            .output()
            .unwrap(),
    ) == "True"
    {
        let numpy = "import numpy, pandas\n\
                     a = numpy.ones((300, 300))\n\
                     print(float((a @ a).sum()), len(pandas.DataFrame({'x': range(5)})))";
        assert_eq!(task.python(&python, numpy, &profile), "27000000.0 5");
    } else {
        codeharness_sandbox::testing::skip("numpy et pandas absents de cet interpréteur");
    }

    let git = Path::new("/usr/bin/git");
    succeeded("git --version", &task.run(git, &["--version"], &profile));
    // Git's own environment, nothing inherited: an exported GIT_DIR or GIT_INDEX_FILE
    // would carry the fixture's writes into a real repository.
    let repository = |args: &[&str]| {
        let status = Command::new(git)
            .args(args)
            .current_dir(&task.worktree)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &task.scratch)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        succeeded("git hors sandbox", &status);
    };
    repository(&["init", "-q", "--template="]);
    std::fs::write(task.worktree.join("a.txt"), "a").unwrap();
    repository(&["add", "a.txt"]);
    repository(&["commit", "-qm", "a"]);
    std::fs::write(task.worktree.join("a.txt"), "b").unwrap();
    assert_eq!(
        succeeded(
            "git status",
            &task.run(git, &["status", "--short"], &profile)
        ),
        "M a.txt"
    );
    // A repository of its own in the worktree, as `git init` makes it.
    let init = task.run(git, &["init", "-q", "--template=", "fresh"], &profile);
    succeeded("git init", &init);
    assert!(task.worktree.join("fresh/.git/HEAD").is_file());
    assert!(succeeded(
        "uname",
        &task.run(Path::new("/usr/bin/uname"), &["-a"], &profile)
    )
    .starts_with("Darwin"));
    assert!(succeeded(
        "sw_vers",
        &task.run(Path::new("/usr/bin/sw_vers"), &[], &profile)
    )
    .contains("macOS"));
    match node {
        Some((node, _)) => {
            let script = "const os = require('os'); \
                          console.log(os.cpus().length > 0, os.totalmem() > 0, os.release().length > 0)";
            let output = task.run(&node, &["-e", script], &profile);
            assert_eq!(succeeded("node -e", &output), "true true true");
        }
        None => codeharness_sandbox::testing::skip("node absent"),
    }
    match cargo {
        Some(((cargo, _), home)) => {
            let (cargo_home, rustup_home) = (home.join(".cargo"), home.join(".rustup"));
            let env = [
                ("CARGO_HOME", cargo_home.as_path()),
                ("RUSTUP_HOME", rustup_home.as_path()),
            ];
            let output = task.run_with(&cargo, &["--version"], &profile, &env);
            assert!(succeeded("cargo --version", &output).starts_with("cargo "));
        }
        None => codeharness_sandbox::testing::skip("cargo absent"),
    }
}

/// `multiprocessing.Lock()` fails in a cell, and so do `Pool`, `ProcessPoolExecutor`
/// and joblib, which build on it: POSIX named semaphores stay closed on purpose. A
/// named semaphore outlives the kernel that made it and counts against a machine-wide
/// quota (a cell could leave enough behind for other applications to get `ENOSPC`,
/// with no way to bound or reclaim them), and a shared name is a channel between
/// sandboxes. Read the note in `seatbelt.rs` before opening them.
/// Outside the sandbox the same lock works: the probe is sound. Threads and
/// `subprocess` keep working.
#[test]
fn multiprocessing_locks_stay_closed_in_a_cell() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    let profile = task.kernel(&python, &[]);
    let code = "import multiprocessing, subprocess, threading\n\
                try:\n    multiprocessing.Lock()\n    lock = 'ok'\n\
                except PermissionError:\n    lock = 'refused'\n\
                thread = threading.Thread(target=lambda: None)\n\
                thread.start()\n\
                thread.join()\n\
                child = subprocess.run(['/bin/sh', '-c', 'echo sh-ok'], capture_output=True, text=True)\n\
                print(lock, child.stdout.strip())";
    let outside = Command::new(&python)
        .args(["-I", "-B", "-c", code])
        .output()
        .unwrap();
    assert_eq!(succeeded("python hors sandbox", &outside), "ok sh-ok");
    assert_eq!(task.python(&python, code, &profile), "refused sh-ok");
}

/// Opens each file named on the command line read-only, and asks APFS to
/// compress it in place (`F_MAKECOMPRESSED`, which takes the file's generation
/// count): that truncated a file given only to reads. Then gives the extents of
/// the first file to the second (`F_TRANSFEREXTENTS`), both read-only. Prints
/// what each `fcntl` answered: `ok` or the errno name.
const FCNTL_PROBE: &str = r#"
import ctypes, errno, fcntl, os, sys
libc = ctypes.CDLL(None, use_errno=True)
F_MAKECOMPRESSED, F_TRANSFEREXTENTS = 80, 110
ATTR_CMN_GEN_COUNT, FSOPT_ATTR_CMN_EXTENDED = 0x00080000, 0x20

class AttrList(ctypes.Structure):
    _fields_ = [("bitmapcount", ctypes.c_ushort), ("reserved", ctypes.c_uint16),
                ("commonattr", ctypes.c_uint32), ("volattr", ctypes.c_uint32),
                ("dirattr", ctypes.c_uint32), ("fileattr", ctypes.c_uint32),
                ("forkattr", ctypes.c_uint32)]

# fcntl's argument is variadic: the fcntl module passes it as C does, ctypes not on arm64.
def attempt(fd, command, argument):
    try:
        fcntl.fcntl(fd, command, argument)
        return "ok"
    except OSError as e:
        return errno.errorcode.get(e.errno, str(e))

answers = []
fds = [os.open(path, os.O_RDONLY) for path in sys.argv[1:]]
for fd in fds[:-1]:
    attributes = AttrList(5, 0, ATTR_CMN_GEN_COUNT, 0, 0, 0, 0)
    generation = (ctypes.c_uint32 * 2)()
    if libc.fgetattrlist(fd, ctypes.byref(attributes), generation, 8, FSOPT_ATTR_CMN_EXTENDED) != 0:
        sys.exit("fgetattrlist: %d" % ctypes.get_errno())
    answers.append(attempt(fd, F_MAKECOMPRESSED, generation[1]))
answers.append(attempt(fds[0], F_TRANSFEREXTENTS, fds[-1]))
print(*answers)
"#;

/// A file the kernel may only read, a protected path of the worktree or a file
/// of a readable root, cannot be changed through a read-only descriptor either;
/// nor can an engine change the worktree it reads. Without the rule, the first
/// `fcntl` emptied both files.
#[test]
fn files_given_to_reads_cannot_change_through_fcntl() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    let outside = tempfile::tempdir().unwrap();
    let protected = task.worktree.join("Cargo.lock");
    let readable = outside.path().join("readable.txt");
    let receiver = outside.path().join("receiver.txt");
    for (path, text) in [
        (&protected, "lock\n"),
        (&readable, "readable\n"),
        (&receiver, ""),
    ] {
        std::fs::write(path, text).unwrap();
    }
    let mut profile = task.kernel(&python, &[outside.path().to_path_buf()]);
    profile.write_denied = vec![protected.clone()];
    let paths = [&protected, &readable, &receiver].map(|p| p.to_str().unwrap().to_owned());
    let mut args = vec!["-I", "-B", "-c", FCNTL_PROBE];
    args.extend(paths.iter().map(String::as_str));
    // An engine reads the worktree it may not write: the same rule.
    let engine = codeharness_sandbox::EngineSandbox {
        writable: vec![task.scratch.clone()],
        readable: python_prefixes(&python)
            .into_iter()
            .chain([task.worktree.clone(), outside.path().to_path_buf()])
            .collect(),
    }
    .profile(&python, &[]);
    for profile in [&profile, &engine] {
        let output = task.run(&python, &args, profile);
        let answers = succeeded("fcntl", &output);
        assert_eq!(
            std::fs::read_to_string(&protected).unwrap(),
            "lock\n",
            "{answers}"
        );
        assert_eq!(
            std::fs::read_to_string(&readable).unwrap(),
            "readable\n",
            "{answers}"
        );
        assert_eq!(answers, "EPERM EPERM EPERM");
    }
}
