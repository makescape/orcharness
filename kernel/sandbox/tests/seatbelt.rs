//! Boundaries of the Seatbelt profile with real processes under `sandbox-exec`:
//! the macOS twin of tests/linux.rs. Python is the probe, as in the kernel, and
//! every refusal is checked against an allowed twin, so that a broken probe
//! cannot pass for a sandbox.
#![cfg(target_os = "macos")]
use orcharness_kernel_sandbox::{
    command, default_denied_roots, LocalNetwork, SandboxProfile, Services,
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

/// The interpreter of the probes: `ORCHARNESS_KERNEL_PYTHON` (orcharness's own
/// environment, with numpy and pandas, when it points there), else Homebrew's.
/// `/usr/bin/python3` is left out: it is a shim of the developer tools.
fn python() -> Option<PathBuf> {
    std::env::var_os("ORCHARNESS_KERNEL_PYTHON")
        .map(PathBuf::from)
        .into_iter()
        .chain(["/opt/homebrew/bin/python3", "/usr/local/bin/python3"].map(PathBuf::from))
        .find(|p| p.is_file())
}

#[track_caller]
fn ready() -> Option<PathBuf> {
    if !orcharness_kernel_sandbox::testing::seatbelt_or_skip() {
        return None;
    }
    let found = python();
    if found.is_none() {
        orcharness_kernel_sandbox::testing::skip("no Python 3 outside /usr/bin to probe Seatbelt");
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

    /// The kernel's profile as `orcharness-kernel-python` builds it: worktree and scratch
    /// writable, the interpreter and `readable` (toolchains) readable, the
    /// default roots denied, no service.
    fn kernel(&self, python: &Path, readable: &[PathBuf]) -> SandboxProfile {
        SandboxProfile {
            writable: vec![self.worktree.clone(), self.scratch.clone()],
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            git_protected: Vec::new(),
            windows_guard: false,
            linux_absent_guard: None,
            readable: python_prefixes(python)
                .into_iter()
                .chain(readable.iter().cloned())
                .filter(|p| p.exists())
                .collect(),
            denied: default_denied_roots(),
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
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
    let marker = format!("orcharness-marker-{}", std::process::id());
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
        loopback_ports: Vec::new(),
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
    let program = orcharness_kernel_sandbox::find_program(std::ffi::OsStr::new(name))?;
    let real = orcharness_kernel_sandbox::resolve_program(std::ffi::OsStr::new(name))?;
    let prefix = real.parent()?.parent()?.to_path_buf();
    Some((program, prefix))
}

#[track_caller]
fn succeeded(what: &str, output: &Output) -> String {
    assert!(
        output.status.success(),
        "{what}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// What ordinary cells read of the machine keeps working under the kernel's
/// profile: the rules on processes and `fcntl` cost them nothing.
/// node and cargo run when installed, as a toolchain declared for the kernel;
/// numpy and pandas when the interpreter has them (`ORCHARNESS_KERNEL_PYTHON` pointing
/// at orcharness's own environment).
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
        succeeded("python outside the sandbox", &outside)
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
        orcharness_kernel_sandbox::testing::skip("numpy and pandas missing from this interpreter");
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
        succeeded("git outside the sandbox", &status);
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
        None => orcharness_kernel_sandbox::testing::skip("node missing"),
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
        None => orcharness_kernel_sandbox::testing::skip("cargo missing"),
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
    assert_eq!(
        succeeded("python outside the sandbox", &outside),
        "ok sh-ok"
    );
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
    let engine = orcharness_kernel_sandbox::EngineSandbox {
        writable: vec![task.scratch.clone()],
        readable: python_prefixes(&python)
            .into_iter()
            .chain([task.worktree.clone(), outside.path().to_path_buf()])
            .collect(),
        ..Default::default()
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

/// A git fixture for the `.git` rule (`git_protected`): `root` is the worktree,
/// `writable` the writable root it lies in (itself, or a folder above it),
/// `scratch` the kernel's HOME and TMPDIR.
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    writable: PathBuf,
    scratch: PathBuf,
    readable: Vec<PathBuf>,
}

/// Git's own environment, nothing inherited (an exported GIT_DIR or GIT_INDEX_FILE
/// would carry the fixture's writes into a real repository), for git outside and
/// inside the sandbox alike.
fn git_env<'a>(command: &'a mut Command, home: &Path) -> &'a mut Command {
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
}

impl Repo {
    /// An empty worktree at `<writable>/<beneath>`.
    fn new(beneath: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let writable = base.join("outer");
        let root = writable.join(beneath);
        let scratch = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        Self {
            _dir: dir,
            root,
            writable,
            scratch,
            readable: Vec::new(),
        }
    }

    /// Git outside the sandbox, in `cwd`; fails on an error.
    #[track_caller]
    fn git(&self, cwd: &Path, args: &[&str]) {
        let output = git_env(&mut Command::new("/usr/bin/git"), &self.scratch)
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        succeeded("git outside the sandbox", &output);
    }

    /// A repository at the root with one commit, its `.git` a directory with a
    /// hook: a folder worked in place.
    fn in_place() -> Self {
        let repo = Self::new("wt");
        repo.git(&repo.root, &["init", "-q", "--template="]);
        std::fs::write(repo.root.join("a.txt"), "a").unwrap();
        repo.git(&repo.root, &["add", "a.txt"]);
        repo.git(&repo.root, &["commit", "-qm", "a"]);
        std::fs::create_dir_all(repo.root.join(".git/hooks")).unwrap();
        std::fs::write(repo.root.join(".git/hooks/existing"), "#!/bin/sh\n").unwrap();
        repo
    }

    /// A task's linked worktree, its `.git` a file naming the project's git
    /// directory, which the kernel only reads.
    fn linked() -> Self {
        let mut repo = Self::new("wt");
        std::fs::remove_dir(&repo.root).unwrap();
        let project = repo.writable.parent().unwrap().join("project");
        std::fs::create_dir_all(&project).unwrap();
        repo.git(&project, &["init", "-q", "--template="]);
        std::fs::write(project.join("a.txt"), "a").unwrap();
        repo.git(&project, &["add", "a.txt"]);
        repo.git(&project, &["commit", "-qm", "a"]);
        let path = repo.root.to_str().unwrap().to_owned();
        repo.git(&project, &["worktree", "add", "-q", "--detach", &path]);
        repo.readable = vec![project.join(".git")];
        repo
    }

    /// The kernel's profile of this worktree, with the `.git` rule or without it.
    fn profile(&self, python: &Path, rule: bool) -> SandboxProfile {
        SandboxProfile {
            writable: vec![self.writable.clone(), self.scratch.clone()],
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            git_protected: if rule {
                vec![self.root.clone()]
            } else {
                Vec::new()
            },
            windows_guard: false,
            linux_absent_guard: None,
            readable: python_prefixes(python)
                .into_iter()
                .chain(self.readable.iter().cloned())
                .filter(|p| p.exists())
                .collect(),
            denied: default_denied_roots(),
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        }
    }

    /// `sh -c script` in the worktree under `profile`, with `$ROOT`, `$SCRATCH`
    /// and `$PY` (the probe interpreter) set.
    fn sh(&self, python: &Path, profile: &SandboxProfile, script: &str) -> Output {
        let mut command = command(Path::new("/bin/sh"), &["-c", script], profile).unwrap();
        git_env(&mut command, &self.scratch)
            .env("ROOT", &self.root)
            .env("SCRATCH", &self.scratch)
            .env("PY", python)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// What the rule keeps: the root in its place, the kind of `.git`, its text
    /// when a file, and the settings beneath it (their kind and text, hooks listed).
    fn guarded(&self) -> Vec<String> {
        let git = self.root.join(".git");
        let describe = |path: &Path| match std::fs::symlink_metadata(path) {
            Err(_) => "absent".to_owned(),
            Ok(m) if m.is_symlink() => {
                format!("link {:?}", std::fs::read_link(path).unwrap())
            }
            Ok(m) if m.is_file() => format!("file {:?}", std::fs::read_to_string(path)),
            Ok(_) => {
                let mut names: Vec<_> = std::fs::read_dir(path)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                names.sort();
                format!("folder {names:?}")
            }
        };
        // `.git` by its kind alone: what lies in it besides the settings is writable.
        let entry = match describe(&git) {
            kind if kind.starts_with("folder") => "folder".to_owned(),
            kind => kind,
        };
        let mut state = vec![format!("root {}", self.root.is_dir()), entry];
        for name in [
            "config",
            "config.worktree",
            "commondir",
            "hooks",
            "hooks/existing",
        ] {
            state.push(describe(&git.join(name)));
        }
        state
    }
}

/// `script` refused under the `.git` rule, the guarded entries untouched, and the
/// same script run whole on a fresh twin of the fixture without the rule: a
/// refusal the rule alone explains.
#[track_caller]
fn refused_by_the_rule(python: &Path, make: &dyn Fn() -> Repo, script: &str) {
    let repo = make();
    let before = repo.guarded();
    let output = repo.sh(python, &repo.profile(python, true), script);
    assert!(
        !output.status.success(),
        "accepted under the rule: {script}"
    );
    assert_eq!(repo.guarded(), before, "{script}");
    let twin = make();
    let control = twin.sh(python, &twin.profile(python, false), script);
    succeeded(&format!("control without the rule: {script}"), &control);
}

/// `script` run whole under the `.git` rule.
#[track_caller]
fn allowed_under_the_rule(python: &Path, repo: &Repo, script: &str) {
    let output = repo.sh(python, &repo.profile(python, true), script);
    succeeded(&format!("under the rule: {script}"), &output);
}

/// A confined cell cannot replace the worktree's `.git` entry nor write the four
/// settings beneath it (`git_protected`), whatever exists: in place, in a linked
/// worktree, in a folder without git, behind a hostile pointer, and after the
/// entry changed type under a profile kept. It still commits in place, and works
/// inside the root as before. Each refusal has its twin without the rule.
#[test]
fn a_cell_cannot_plant_code_for_git_in_the_worktree() {
    let Some(python) = ready() else {
        return;
    };
    let git = Command::new("/usr/bin/git").arg("--version").output();
    if !git.is_ok_and(|output| output.status.success()) {
        orcharness_kernel_sandbox::testing::skip("git missing (/usr/bin/git --version fails)");
        return;
    }
    let python = python.as_path();

    // In place: `.git` a directory of the worktree, where a cell commits.
    let repo = Repo::in_place();
    // A remote to fetch from, written outside the sandbox: the repository itself.
    let path = repo.root.to_str().unwrap().to_owned();
    repo.git(&repo.root, &["remote", "add", "self", &path]);
    allowed_under_the_rule(
        python,
        &repo,
        "echo b > b.txt && git add b.txt && git commit -qm b && git branch side && \
         git checkout -q side && echo c > c.txt && git add c.txt && git commit -qm c && \
         git tag t && git log --oneline | wc -l | grep -q 3 && echo x > .git/description && \
         echo d > d.txt && git stash -q -u && git stash pop -q && git rebase -q t && git gc -q && \
         git fetch -q self",
    );
    for script in [
        "git config core.fsmonitor 'touch /tmp/owned'",
        "echo x >> .git/config",
        "echo t > t && mv t .git/config",
        "rm .git/config",
        "echo 'touch /tmp/owned' > .git/hooks/post-checkout",
        "echo x >> .git/hooks/existing",
        "rm .git/hooks/existing",
        "mv .git/hooks .git/old-hooks",
        "rm -rf .git/hooks",
        "echo /elsewhere > .git/commondir",
        "echo x > .git/config.worktree",
        "mv .git moved",
        "rm -rf .git",
        // A hard link made now would be a second name outside the rule.
        "ln .git/config x",
        "ln .git/hooks/existing x",
    ] {
        refused_by_the_rule(python, &Repo::in_place, script);
    }
    // Another case of the same names: the same files, on a case-insensitive volume
    // only (elsewhere they are other names, outside the rule by design).
    let case_insensitive = {
        let probe = Repo::new("wt");
        probe.root.with_file_name("WT").exists()
    };
    if case_insensitive {
        for script in [
            "echo x >> .git/CONFIG",
            "echo x >> .GIT/config",
            "echo x > .git/HOOKS/post-checkout",
        ] {
            refused_by_the_rule(python, &Repo::in_place, script);
        }
    }

    // An empty `.git` directory: not removed either.
    let empty = || {
        let repo = Repo::new("wt");
        std::fs::create_dir(repo.root.join(".git")).unwrap();
        repo
    };
    refused_by_the_rule(python, &empty, "rmdir .git");
    refused_by_the_rule(python, &empty, "mv .git moved");

    // A linked worktree: its `.git` file, whatever it says.
    for script in [
        "echo 'gitdir: /elsewhere' > .git",
        "echo x >> .git",
        "rm .git",
        "mv .git moved",
        "echo t > t && mv t .git",
        "ln -sf /tmp .git",
    ] {
        refused_by_the_rule(python, &Repo::linked, script);
    }
    let linked = Repo::linked();
    let pointer = std::fs::read_to_string(linked.root.join(".git")).unwrap();
    allowed_under_the_rule(
        python,
        &linked,
        "echo ok > ok.txt && cat .git && git status --short",
    );
    assert_eq!(
        std::fs::read_to_string(linked.root.join(".git")).unwrap(),
        pointer
    );
    // No commit from there, as before the rule: the index lies in the project's git
    // directory, which the kernel only reads. Not the rule's doing: outside the
    // sandbox the same commit passes.
    let commit = "echo b > a.txt && git commit -qam b";
    let output = linked.sh(python, &linked.profile(python, false), commit);
    assert!(!output.status.success(), "{output:?}");
    let outside = git_env(&mut Command::new("/bin/sh"), &linked.scratch)
        .args(["-c", commit])
        .current_dir(&linked.root)
        .output()
        .unwrap();
    succeeded("commit outside the sandbox", &outside);

    // A folder without git: no `.git` at its root, of any kind; a repository in a
    // sub-folder still is made there.
    let plain = || Repo::new("wt");
    for script in [
        "git init -q --template=",
        "mkdir .git",
        "echo 'gitdir: /x' > .git",
        "ln -s /tmp .git",
        "mkdir d && mv d .git",
    ] {
        refused_by_the_rule(python, &plain, script);
    }
    if case_insensitive {
        refused_by_the_rule(python, &plain, "mkdir .GIT");
    }
    let folder = plain();
    allowed_under_the_rule(
        python,
        &folder,
        "git init -q --template= sub && cd sub && echo a > a && git add a && git commit -qm a && \
         echo ok > ../ok.txt && mkdir ../hooks && echo x > ../config",
    );
    assert!(std::fs::symlink_metadata(folder.root.join(".git")).is_err());

    // The root holds the names: it cannot leave its place with `.git` inside, by a
    // rename into a writable place, a rename of a writable folder above it, a
    // rename over it or a swap.
    let nested = || {
        let repo = Repo::new("a/b/wt");
        std::fs::create_dir_all(repo.root.join(".git/hooks")).unwrap();
        std::fs::write(repo.root.join(".git/config"), "[core]\n").unwrap();
        repo
    };
    let swap = "import ctypes, os, sys\n\
                libc = ctypes.CDLL(None, use_errno=True)\n\
                os.makedirs(os.environ['SCRATCH'] + '/evil/.git/hooks')\n\
                if libc.renamex_np(os.fsencode(os.environ['SCRATCH'] + '/evil'), \
                os.fsencode(os.environ['ROOT']), 2) != 0:\n    \
                sys.exit(os.strerror(ctypes.get_errno()))";
    for script in [
        "mv \"$ROOT\" \"$SCRATCH/moved\"",
        "cd / && mv \"$ROOT\" \"${ROOT%/wt}/moved\"",
        "cd / && mv \"${ROOT%/wt}\" \"$SCRATCH/moved\"",
        "cd / && mv \"${ROOT%/b/wt}\" \"${ROOT%/a/b/wt}/c\"",
    ] {
        refused_by_the_rule(python, &nested, script);
    }
    // The writable root itself, above the worktree: held with or without the rule, as any
    // folder a child writes.
    for rule in [true, false] {
        let repo = nested();
        let profile = repo.profile(python, rule);
        let moved = "cd / && mv \"${ROOT%/a/b/wt}\" \"$SCRATCH/moved\"";
        assert!(!repo.sh(python, &profile, moved).status.success());
    }
    // An empty root, which a rename may replace whole: not replaced by a folder
    // holding a `.git` of its choice, nor removed to be made again.
    let bare = || Repo::new("a/b/wt");
    for script in [
        "mkdir -p \"$SCRATCH/evil/.git/hooks\" && cd / && \"$PY\" -I -c \
         'import os; os.rename(os.environ[\"SCRATCH\"] + \"/evil\", os.environ[\"ROOT\"])'",
        "cd / && rmdir \"$ROOT\"",
    ] {
        refused_by_the_rule(python, &bare, script);
    }
    refused_by_the_rule(
        python,
        &nested,
        &format!("cd / && \"$PY\" -I -c \"{}\"", swap.replace('"', "\\\"")),
    );
    // The same root by another case of its name, on a case-insensitive volume.
    if case_insensitive {
        refused_by_the_rule(
            python,
            &nested,
            "cd / && mv \"${ROOT%/wt}/WT\" \"$SCRATCH/moved\"",
        );
    }
    // Inside the root, all as before: folders and files created, renamed, removed.
    allowed_under_the_rule(
        python,
        &nested(),
        "mkdir d && mv d e && echo x > e/f && mv e/f g && mkdir -p e/h/i && echo y > e/h/i/j && \
         mv e/h k && rm -r k && rm g && rmdir e && mkdir -p .git/objects/aa && \
         echo z > .git/objects/aa/f && rm -r .git/objects/aa",
    );

    // A hostile checkout: a `.git` naming `/`, or a link into the worktree. The
    // kernel starts, and nothing of the worktree is taken from it.
    let pointing = || {
        let repo = Repo::new("wt");
        std::fs::create_dir_all(repo.root.join("sub")).unwrap();
        std::fs::write(repo.root.join(".git"), "gitdir: /\n").unwrap();
        repo
    };
    allowed_under_the_rule(
        python,
        &pointing(),
        "echo x > sub/config && mkdir -p sub/hooks && echo x > sub/hooks/h",
    );
    refused_by_the_rule(python, &pointing, "echo 'gitdir: /elsewhere' > .git");
    let link = || {
        let repo = Repo::new("wt");
        std::fs::create_dir_all(repo.root.join("sub")).unwrap();
        std::os::unix::fs::symlink("sub", repo.root.join(".git")).unwrap();
        repo
    };
    // Not covered, as documented: what a `.git` link leads to keeps its own rules.
    allowed_under_the_rule(
        python,
        &link(),
        "echo y > .git/config && echo y > sub/commondir",
    );
    refused_by_the_rule(python, &link, "rm .git");
    refused_by_the_rule(python, &link, "ln -sfn /tmp .git");

    // One profile kept for a restart, the `.git` changed meanwhile (a cell in full
    // access): the same fixed names hold it whatever its type now.
    let changing = Repo::new("wt");
    std::fs::create_dir_all(changing.root.join(".git/hooks")).unwrap();
    let kept = changing.profile(python, true);
    let run = |script: &str| changing.sh(python, &kept, script).status.success();
    assert!(!run("echo x > .git/hooks/pre-commit"));
    std::fs::remove_dir_all(changing.root.join(".git")).unwrap();
    std::fs::write(changing.root.join(".git"), "gitdir: /x\n").unwrap();
    assert!(!run("echo 'gitdir: /elsewhere' > .git"));
    assert!(!run("rm .git"));
    assert!(run("echo ok > ok.txt"));
    let free = changing.profile(python, false);
    assert!(changing.sh(python, &free, "rm .git").status.success());
}

/// Prints `ok` or the errno name of each socket attempt, in order: `argv` holds
/// `connect|bind|own:<address>:<port>` or `unix-connect|unix-own|unix-bind:<path>`.
/// `own` listens on the address, then reaches itself through `localhost`.
const SOCKET_PROBE: &str = r#"
import errno, socket, sys
def family(address):
    return socket.AF_INET6 if ":" in address else socket.AF_INET
def attempt(what):
    kind, rest = what.split("=", 1)
    if kind.startswith("unix"):
        s = socket.socket(socket.AF_UNIX)
        if kind == "unix-connect":
            return s.connect(rest)
        s.bind(rest)
        if kind == "unix-own":
            s.listen()
            c = socket.socket(socket.AF_UNIX)
            c.connect(rest)
        return
    address, port = rest.rsplit(":", 1)
    s = socket.socket(family(address))
    s.settimeout(3)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    if kind == "connect":
        return s.connect((address, int(port)))
    s.bind((address, int(port)))
    if kind == "own":
        s.listen()
        loop = "::1" if family(address) == socket.AF_INET6 else "127.0.0.1"
        c = socket.create_connection((loop, s.getsockname()[1]), 3)
        served, _ = s.accept()
        served.sendall(b"hi")
        assert c.recv(2) == b"hi"
for what in sys.argv[1:]:
    try:
        attempt(what)
        print("ok")
    except OSError as e:
        print(errno.errorcode.get(e.errno, repr(e)))
"#;

impl Task {
    fn sockets(&self, python: &Path, profile: &SandboxProfile, attempts: &[String]) -> Vec<String> {
        let mut args = vec!["-I", "-B", "-c", SOCKET_PROBE];
        args.extend(attempts.iter().map(String::as_str));
        let output = self.run(python, &args, profile);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// An address of this machine other than the loopback, when it has one: the one it
/// would leave by (no packet is sent).
fn lan_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_unspecified() && !address.is_loopback()).then_some(address)
}

/// A kernel in Auto starts its own server and reaches it; what other programs listened
/// on when the list was read stays closed, by every address of the machine, whether
/// reached or taken over by a narrower bind; nothing else of the network opens.
#[test]
fn a_kernel_reaches_its_own_servers_and_no_port_another_program_holds() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    // On every interface, as Docker publishes a port: a narrower bind would shadow it.
    let before = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let closed = before.local_addr().unwrap().port();
    let after = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let opened = after.local_addr().unwrap().port();
    let kernel = SandboxProfile {
        local: Some(LocalNetwork {
            proxy: None,
            closed_ports: Some(vec![closed]),
        }),
        ..task.kernel(&python, &[])
    };
    let lan = lan_address().map_or("127.0.0.1".into(), |ip| ip.to_string());
    let attempts = [
        "own=127.0.0.1:0".to_owned(),
        "own=0.0.0.0:0".into(),
        "own=::1:0".into(),
        "own=:::0".into(),
        // A server the task itself started later, a container's port for example.
        format!("connect=127.0.0.1:{opened}"),
        format!("connect=127.0.0.1:{closed}"),
        format!("connect=0.0.0.0:{closed}"),
        format!("connect={lan}:{closed}"),
        format!("connect=::ffff:127.0.0.1:{closed}"),
        format!("bind=127.0.0.1:{closed}"),
        format!("bind=0.0.0.0:{closed}"),
        format!("bind=:::{closed}"),
        "connect=1.1.1.1:443".into(),
        "connect=192.0.2.1:80".into(),
    ];
    assert_eq!(
        task.sockets(&python, &kernel, &attempts),
        [
            "ok",
            "ok",
            "ok",
            "ok",
            "ok", // its own, and what came after the list
            "EPERM",
            "EPERM",
            "EPERM",
            "EPERM", // reached
            "EADDRINUSE",
            "EADDRINUSE",
            "EADDRINUSE", // taken over
            "EPERM",
            "EPERM", // off the machine
        ]
    );
    // Without a list, nothing local opens but the proxy.
    let unknown = SandboxProfile {
        local: Some(LocalNetwork {
            proxy: Some(opened),
            closed_ports: None,
        }),
        ..kernel.clone()
    };
    assert_eq!(
        task.sockets(
            &python,
            &unknown,
            &[
                format!("connect=127.0.0.1:{opened}"),
                format!("connect=127.0.0.1:{closed}"),
                "bind=127.0.0.1:0".into(),
            ]
        ),
        ["ok", "EPERM", "EPERM"]
    );
    // Many ports at once, listened on or not: one form of denial held for a port and let
    // about one in eight through (`local_rules`). The free ones around them stay open.
    // Never the two ports the system gave above, nor beside them: a sample or its free
    // neighbour must not be the proxy's or the closed one.
    let many: Vec<u16> = (0..150)
        .map(|i| 20_011 + i * 271)
        .filter(|port| {
            [closed, opened]
                .iter()
                .all(|given| given.abs_diff(*port) > 1)
        })
        .collect();
    let crowded = SandboxProfile {
        local: Some(LocalNetwork {
            proxy: Some(opened),
            closed_ports: Some(many.iter().copied().chain([closed, opened]).collect()),
        }),
        ..kernel.clone()
    };
    let reach = |port: &u16| {
        [
            format!("connect=127.0.0.1:{port}"),
            format!("connect=::1:{port}"),
            format!("bind=0.0.0.0:{port}"),
            format!("bind=::1:{port}"),
        ]
    };
    let attempts: Vec<String> = many.iter().chain([&closed]).flat_map(reach).collect();
    let refused = ["EPERM", "EPERM", "EADDRINUSE", "EADDRINUSE"];
    for (attempt, got) in attempts
        .iter()
        .zip(task.sockets(&python, &crowded, &attempts))
        .zip(refused.iter().cycle())
        .map(|((attempt, got), want)| (attempt, (got == *want).then_some(got).ok_or(want)))
    {
        assert!(got.is_ok(), "{attempt}: not refused with {got:?}");
    }
    let free: Vec<String> = many
        .iter()
        .map(|port| format!("connect=127.0.0.1:{}", port + 1))
        .chain([format!("connect=127.0.0.1:{opened}"), "own=:::0".into()])
        .collect();
    let answers = task.sockets(&python, &crowded, &free);
    assert!(
        answers.iter().all(|a| a == "ok" || a == "ECONNREFUSED"),
        "a port nobody holds is not closed: {answers:?}"
    );
    // The proxy's port stays open though it was in the list, and only it.
    let listed = SandboxProfile {
        local: Some(LocalNetwork {
            proxy: Some(opened),
            closed_ports: Some(vec![closed, opened]),
        }),
        ..kernel.clone()
    };
    assert_eq!(
        task.sockets(
            &python,
            &listed,
            &[
                format!("connect=127.0.0.1:{opened}"),
                format!("connect=127.0.0.1:{closed}"),
            ]
        ),
        ["ok", "EPERM"]
    );
    // And a kernel without `local` (Plan, a sub-agent) has none of it.
    let plan = SandboxProfile {
        local: None,
        ..kernel
    };
    assert_eq!(
        task.sockets(
            &python,
            &plan,
            &[
                "bind=127.0.0.1:0".into(),
                format!("connect=127.0.0.1:{opened}"),
                "unix-bind=p.sock".into(),
            ]
        ),
        ["EPERM", "EPERM", "EPERM"]
    );
}

/// The writable folders of a child stay in place: replaced by a link, one would open what
/// it leads to at the next launch, which resolves it. What is inside them moves freely.
#[test]
fn a_child_cannot_put_a_link_in_place_of_a_folder_it_writes() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    let outside = tempfile::tempdir().unwrap();
    let kernel = task.kernel(&python, &[]);
    let code = format!(
        "import os\n\
         def attempt(f):\n\
         \x20   try: f(); return 'done'\n\
         \x20   except OSError as e: return e.errno\n\
         root = {root:?}\n\
         print(attempt(lambda: os.rename(root, 'moved')), attempt(lambda: os.rmdir(root)),\n\
         \x20     attempt(lambda: os.symlink({outside:?}, root)), attempt(lambda: os.rename('link', root)))\n\
         os.mkdir(root + '/a'); os.rename(root + '/a', root + '/b'); os.rmdir(root + '/b')",
        root = task.scratch,
        outside = outside.path(),
    );
    std::os::unix::fs::symlink(outside.path(), task.worktree.join("link")).unwrap();
    assert_eq!(task.python(&python, &code, &kernel), "1 1 17 1");
    assert!(!task.scratch.is_symlink());
}

/// Unix sockets of a kernel: beneath its writable folders, never another program's
/// (Docker's, an SSH agent's), whatever link leads there, nor over a protected path.
#[test]
fn a_kernel_opens_unix_sockets_beneath_its_own_folders_only() {
    let Some(python) = ready() else {
        return;
    };
    let task = Task::new();
    let outside = tempfile::tempdir().unwrap();
    let outside = std::fs::canonicalize(outside.path()).unwrap().join("o");
    std::fs::create_dir(&outside).unwrap();
    let agent = outside.join("agent.sock");
    let _agent = std::os::unix::net::UnixListener::bind(&agent).unwrap();
    std::os::unix::fs::symlink(&agent, task.worktree.join("link.sock")).unwrap();
    std::os::unix::fs::symlink(&outside, task.worktree.join("folder")).unwrap();
    // A repository whose settings are absent, and a folder without its `.git` yet.
    std::fs::create_dir(task.worktree.join(".git")).unwrap();
    std::fs::create_dir(task.worktree.join("sub")).unwrap();
    let kernel = SandboxProfile {
        write_denied: vec![task.worktree.join(".env"), task.worktree.join(".github")],
        git_protected: vec![task.worktree.clone(), task.worktree.join("sub")],
        local: Some(LocalNetwork {
            proxy: None,
            closed_ports: Some(Vec::new()),
        }),
        // Readable beside the interpreter's own folders, wherever it is installed, so that
        // only the socket rule is left to refuse it.
        ..task.kernel(&python, std::slice::from_ref(&outside))
    };
    let attempts = [
        "unix-own=own.sock".to_owned(),
        format!("unix-own={}", task.scratch.join("t.sock").display()),
        format!("unix-connect={}", agent.display()),
        "unix-connect=link.sock".into(),
        "unix-connect=folder/agent.sock".into(),
        "unix-bind=folder/new.sock".into(),
        "unix-connect=/var/run/mDNSResponder".into(),
        "unix-bind=.env".into(),
        // The second of each list counts as the first: refused, and let through to a socket
        // whose listener is gone.
        "unix-bind=.github".into(),
        format!("unix-connect={}", task.scratch.join("t.sock").display()),
        // No socket at the names Git reads, absent ones included; elsewhere in `.git`, yes.
        "unix-bind=.git/config.worktree".into(),
        "unix-bind=.git/hooks".into(),
        "unix-bind=sub/.git".into(),
        "unix-own=.git/own.sock".into(),
    ];
    assert_eq!(
        task.sockets(&python, &kernel, &attempts),
        [
            "ok",
            "ok",
            "EPERM",
            "EPERM",
            "EPERM",
            "EPERM",
            "EPERM",
            "EPERM",
            "EPERM",
            "ECONNREFUSED",
            "EPERM",
            "EPERM",
            "EPERM",
            "ok",
        ]
    );
    let hard = "import os, sys; os.link(sys.argv[1], 'hard.sock')";
    let linked = task.run(
        &python,
        &["-I", "-c", hard, agent.to_str().unwrap()],
        &kernel,
    );
    assert!(!linked.status.success(), "a hard link is another way in");
}

/// `fs.watch` and `node --watch` work in a kernel in Auto, and learn nothing of a
/// folder the sandbox hides.
#[test]
fn a_kernel_watches_its_own_files_and_nothing_hidden() {
    let Some(python) = ready() else {
        return;
    };
    let Some((node, prefix)) = installed("node") else {
        orcharness_kernel_sandbox::testing::skip("node missing");
        return;
    };
    let task = Task::new();
    let hidden = tempfile::tempdir().unwrap();
    let hidden = std::fs::canonicalize(hidden.path()).unwrap();
    let kernel = SandboxProfile {
        local: Some(LocalNetwork::default()),
        ..task.kernel(&python, &[prefix])
    };
    let script = "const fs = require('fs'); const seen = new Set();\
        const watch = (dir) => { try { fs.watch(dir, { recursive: true }, (_, f) => seen.add(String(f))) } catch (e) { seen.add(e.code) } };\
        watch('.'); watch(process.argv[1]); watch('/');\
        setTimeout(() => fs.writeFileSync('mine.txt', 'x'), 300);\
        setTimeout(() => { console.log([...seen].filter(f => /mine|secret/.test(f)).map(f => f.split('/').pop()).sort().join(' ')); process.exit() }, 1500)";
    let writer = {
        let hidden = hidden.clone();
        std::thread::spawn(move || {
            for i in 0..12 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                std::fs::write(hidden.join(format!("secret-{i}")), "x").unwrap();
            }
        })
    };
    let output = task.run(&node, &["-e", script, hidden.to_str().unwrap()], &kernel);
    writer.join().unwrap();
    let seen = succeeded("fs.watch", &output);
    assert!(
        seen.contains("mine.txt") && !seen.contains("secret"),
        "{seen}"
    );
}
