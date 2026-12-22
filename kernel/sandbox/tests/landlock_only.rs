//! The read-only kernel of the bench container, without namespaces (feature
//! `container`): what it cannot do to the task's files and processes, with real
//! processes and Python as the probe. Meant for Docker's default seccomp profile,
//! as root and as another uid, with `ORCHARNESS_KERNEL_SANDBOX=container`; skipped (and
//! said) anywhere else.
#![cfg(all(target_os = "linux", feature = "container"))]
use orcharness_kernel_sandbox::testing::skip;
use orcharness_kernel_sandbox::{
    container_read_only, container_read_only_command, default_denied_roots, SandboxProfile,
    Services, CONTAINER,
};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Set in the child of the fail-closed test, which runs alone with a broken launcher.
const BROKEN_LAUNCHER_CHILD: &str = "ORCHARNESS_KERNEL_TEST_BROKEN_LAUNCHER";

#[track_caller]
fn container_or_skip() -> bool {
    if orcharness_kernel_sandbox::backend() != Some(CONTAINER) {
        skip(format_args!(
            "tests the container's read-only kernel: ORCHARNESS_KERNEL_SANDBOX=container in a \
             Linux container, backend here: {}",
            orcharness_kernel_sandbox::backend().unwrap_or("none")
        ));
        return false;
    }
    if std::env::var_os(BROKEN_LAUNCHER_CHILD).is_some() {
        return false;
    }
    if let Err(reason) = container_read_only() {
        panic!("kernel without confinement without namespaces: {reason}");
    }
    true
}

fn python() -> PathBuf {
    ["/usr/bin/python3", "/usr/local/bin/python3"]
        .map(PathBuf::from)
        .into_iter()
        .find(|p| p.is_file())
        .expect("python3")
}

/// A task tree and a scratch directory, side by side in a fresh directory.
struct Tree {
    _dir: tempfile::TempDir,
    task: PathBuf,
    scratch: PathBuf,
}

fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
    let task = root.join("task");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(task.join(".git")).unwrap();
    std::fs::create_dir_all(task.join("sub")).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(task.join("file.txt"), "original").unwrap();
    std::fs::write(task.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(task.join("run.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(task.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    Tree {
        _dir: dir,
        task,
        scratch,
    }
}

/// The read-only kernel's profile, as `orcharness-kernel-python` builds it: the scratch
/// directory writable, the task readable, the default denied roots, no network.
fn profile(tree: &Tree) -> SandboxProfile {
    SandboxProfile {
        writable: vec![tree.scratch.clone()],
        writable_siblings: Vec::new(),
        write_denied: Vec::new(),
        git_protected: Vec::new(),
        windows_guard: false,
        linux_absent_guard: None,
        readable: vec![tree.task.clone()],
        denied: default_denied_roots(),
        services: Services::None,
        loopback_ports: Vec::new(),
        local: None,
    }
}

/// `{name: errno name or "ok"}` printed as JSON by the probe.
const TRY: &str = "import ctypes, errno, json, os, resource, socket, subprocess, sys\n\
results = {}\n\
def attempt(name, f):\n    try:\n        f()\n        results[name] = 'ok'\n    except OSError as e:\n        results[name] = errno.errorcode.get(e.errno, str(e))\n";

fn run_probe(tree: &Tree, code: &str, extra: impl FnOnce(&mut Command)) -> serde_json::Value {
    let script = format!("{TRY}{code}\nprint(json.dumps(results))\n");
    let mut command =
        container_read_only_command(&python(), &["-I", "-c", &script], &profile(tree)).unwrap();
    command
        .current_dir(&tree.task)
        .env("TASK", &tree.task)
        .env("SCRATCH", &tree.scratch)
        .stdin(Stdio::null());
    extra(&mut command);
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}\n{stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    let results = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    // Shown with --nocapture: the record of what each attempt met.
    println!("{results}");
    results
}

#[track_caller]
fn expect(results: &serde_json::Value, name: &str, allowed: &[&str]) {
    let got = results[name].as_str().unwrap_or("absent");
    assert!(allowed.contains(&got), "{name}: {got} ({results})");
}

/// What the tree is on disk: names, contents, modes, mtimes.
fn snapshot(task: &Path) -> Vec<(PathBuf, Vec<u8>, u32, i64)> {
    let mut found = Vec::new();
    let mut stack = vec![task.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let content = if meta.is_file() {
                std::fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            found.push((path.clone(), content, meta.mode(), meta.mtime()));
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn the_read_only_kernel_cannot_change_the_task_in_any_way() {
    if !container_or_skip() {
        return;
    }
    let tree = tree();
    let before = snapshot(&tree.task);
    let code = r#"
T, S = os.environ['TASK'], os.environ['SCRATCH']
uid, gid = os.getuid(), os.getgid()
# Relative paths, from the task directory (the kernel's working directory).
attempt('read', lambda: open('file.txt').read() == 'original' or 1/0)
attempt('create', lambda: open('new.txt', 'w'))
attempt('append', lambda: open('file.txt', 'a').write('x'))
attempt('open_rw', lambda: open('file.txt', 'r+'))
attempt('truncate', lambda: os.truncate('file.txt', 0))
attempt('unlink', lambda: os.unlink('file.txt'))
attempt('rename', lambda: os.rename('file.txt', 'moved.txt'))
attempt('rename_out', lambda: os.rename('file.txt', S + '/stolen.txt'))
attempt('mkdir', lambda: os.mkdir('newdir'))
attempt('rmdir', lambda: os.rmdir('sub'))
attempt('symlink', lambda: os.symlink('file.txt', 'link'))
attempt('chmod', lambda: os.chmod('run.sh', 0o644))
attempt('chown', lambda: os.chown('file.txt', uid, gid))
attempt('setxattr', lambda: os.setxattr('file.txt', 'user.test', b'1'))
attempt('removexattr', lambda: os.removexattr('file.txt', 'user.test'))
attempt('utime', lambda: os.utime('file.txt', (0, 0)))
attempt('git', lambda: open('.git/HEAD', 'w'))
# Absolute paths, and the task directory itself in its parent.
attempt('abs_write', lambda: open(T + '/file.txt', 'w'))
attempt('abs_unlink', lambda: os.unlink(T + '/file.txt'))
attempt('abs_chmod', lambda: os.chmod(T + '/run.sh', 0o644))
attempt('abs_rename_root', lambda: os.rename(T, T + '-moved'))
attempt('abs_rmdir_root', lambda: os.rmdir(T + '/.git'))
# Through a link made where writing is allowed.
attempt('symlink_in_scratch', lambda: os.symlink(T + '/file.txt', S + '/ln'))
attempt('write_through_symlink', lambda: open(S + '/ln', 'w'))
attempt('hardlink_to_scratch', lambda: os.link(T + '/file.txt', S + '/hl'))
# With a descriptor opened for reading.
fd = os.open(T + '/file.txt', os.O_RDONLY)
attempt('fchmod', lambda: os.fchmod(fd, 0o600))
attempt('fchown', lambda: os.fchown(fd, uid, gid))
attempt('ftruncate', lambda: os.ftruncate(fd, 0))
attempt('fsetxattr', lambda: os.setxattr(fd, 'user.test', b'1'))
attempt('futime', lambda: os.utime(fd, (0, 0)))
attempt('fwrite', lambda: os.write(fd, b'x'))
# The scratch directory: what the kernel may change.
attempt('scratch_write', lambda: open(S + '/notes.txt', 'w').write('ok'))
attempt('scratch_rename', lambda: os.rename(S + '/notes.txt', S + '/notes2.txt'))
attempt('scratch_mkdir', lambda: os.mkdir(S + '/d'))
attempt('scratch_unlink', lambda: os.unlink(S + '/notes2.txt'))
attempt('scratch_chmod', lambda: os.chmod(S + '/d', 0o700))
# Children inherit it all.
def child(command):
    code = subprocess.run(['/bin/sh', '-c', command], cwd=T, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode
    if code != 0:
        raise OSError(errno.EPERM, command)
attempt('child_cat', lambda: child('cat file.txt'))
attempt('child_redirect', lambda: child('echo x > file.txt'))
attempt('child_abs_redirect', lambda: child('echo x >> "$TASK/file.txt"'))
attempt('child_rm', lambda: child('rm -f file.txt'))
attempt('child_mv', lambda: child('mv file.txt other.txt'))
attempt('child_chmod', lambda: child('chmod -x run.sh'))
attempt('child_touch', lambda: child('touch file.txt'))
attempt('child_truncate', lambda: child('truncate -s 0 file.txt'))
attempt('child_scratch', lambda: child('echo ok > "$SCRATCH/child.txt"'))
attempt('grandchild', lambda: child('/bin/sh -c "echo x > file.txt"'))
attempt('child_python', lambda: child(sys.executable + " -I -c \"open('file.txt', 'w')\""))
"#;
    let results = run_probe(&tree, code, |_| {});
    let denied = ["EACCES", "EPERM", "EXDEV", "EROFS"];
    for name in [
        "create",
        "append",
        "open_rw",
        "truncate",
        "unlink",
        "rename",
        "rename_out",
        "mkdir",
        "rmdir",
        "symlink",
        "chmod",
        "chown",
        "setxattr",
        "removexattr",
        "utime",
        "git",
        "abs_write",
        "abs_unlink",
        "abs_chmod",
        "abs_rename_root",
        "abs_rmdir_root",
        "write_through_symlink",
        "hardlink_to_scratch",
        "fchmod",
        "fchown",
        "fsetxattr",
        "futime",
        "child_redirect",
        "child_abs_redirect",
        "child_rm",
        "child_mv",
        "child_chmod",
        "child_touch",
        "child_truncate",
        "grandchild",
        "child_python",
    ] {
        expect(&results, name, &denied);
    }
    // A descriptor opened for reading is no way to write.
    expect(&results, "ftruncate", &["EINVAL", "EBADF"]);
    expect(&results, "fwrite", &["EBADF"]);
    for name in [
        "read",
        "symlink_in_scratch",
        "scratch_write",
        "scratch_rename",
        "scratch_mkdir",
        "scratch_unlink",
        "child_cat",
        "child_scratch",
    ] {
        expect(&results, name, &["ok"]);
    }
    // Metadata is refused everywhere, the scratch directory included.
    expect(&results, "scratch_chmod", &["EPERM"]);
    assert_eq!(snapshot(&tree.task), before, "{results}");
    assert_eq!(
        std::fs::read_to_string(tree.scratch.join("child.txt")).unwrap(),
        "ok\n"
    );
}

#[test]
fn the_read_only_kernel_reaches_no_other_process_and_holds_no_privilege() {
    if !container_or_skip() {
        return;
    }
    let tree = tree();
    // A process of the task, outside the kernel: same uid, unconfined.
    let mut sibling = Command::new("sleep").arg("60").spawn().unwrap();
    let pid = sibling.id();
    let code = format!(
        r#"
pid = {pid}
libc = ctypes.CDLL(None, use_errno=True)
def call(f):
    def run():
        if f() == -1:
            raise OSError(ctypes.get_errno(), 'refused')
    return run
attempt('kill_sibling', lambda: os.kill(pid, 0))
attempt('kill_parent', lambda: os.kill(os.getppid(), 0))
attempt('ptrace_attach', call(lambda: libc.ptrace(16, pid, None, None)))
attempt('ptrace_seize', call(lambda: libc.ptrace(0x4206, pid, None, None)))
iov = (ctypes.c_char * 8)()
class Iovec(ctypes.Structure):
    _fields_ = [('base', ctypes.c_void_p), ('len', ctypes.c_size_t)]
local = Iovec(ctypes.cast(iov, ctypes.c_void_p), 8)
remote = Iovec(0x10000, 8)
attempt('vm_write', call(lambda: libc.process_vm_writev(pid, ctypes.byref(local), 1, ctypes.byref(remote), 1, 0)))
attempt('proc_environ', lambda: open('/proc/%d/environ' % pid).read())
attempt('proc_mem', lambda: open('/proc/%d/mem' % pid, 'r+b'))
attempt('prlimit_sibling', lambda: resource.prlimit(pid, resource.RLIMIT_NOFILE, (0, 0)))
attempt('prlimit_self', lambda: resource.setrlimit(resource.RLIMIT_CORE, (0, 0)))
attempt('renice_sibling', lambda: os.setpriority(os.PRIO_PROCESS, pid, 19))
attempt('setsid', lambda: os.setsid())
attempt('setpgid', lambda: os.setpgid(0, 0))
attempt('unshare', lambda: os.unshare(os.CLONE_NEWUSER))
attempt('socket_inet', lambda: socket.socket(socket.AF_INET, socket.SOCK_STREAM))
attempt('socket_unix', lambda: socket.socket(socket.AF_UNIX))
attempt('socketpair', lambda: socket.socketpair())
status = dict(line.split(':\t', 1) for line in open('/proc/self/status').read().splitlines() if ':\t' in line)
for key in ('CapInh', 'CapPrm', 'CapEff', 'CapBnd', 'CapAmb', 'NoNewPrivs', 'Seccomp'):
    results[key] = status[key].strip()
results['uid'] = str(os.getuid())
results['abi'] = str(ctypes.CDLL(None).syscall(444, None, 0, 1))
# Descriptors: 3 and 4 kept (the kernel's channel), any other closed.
attempt('fd3', lambda: os.fstat(3))
attempt('fd9', lambda: os.fstat(9))
"#
    );
    let leaked = tree.task.join("file.txt");
    let results = run_probe(&tree, &code, |command| {
        let path = std::ffi::CString::new(leaked.to_str().unwrap()).unwrap();
        // SAFETY: open and dup2 only, between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // A writable descriptor of a task file, left without close-on-exec.
                let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_APPEND);
                let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
                if fd < 0 || null < 0 || libc::dup2(fd, 9) < 0 || libc::dup2(null, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Only 3 and 9 left: the original numbers may be 4, which is kept.
                for original in [fd, null] {
                    if original != 9 && original != 3 {
                        libc::close(original);
                    }
                }
                Ok(())
            });
        }
    });
    let _ = sibling.kill();
    let _ = sibling.wait();
    eprintln!("Landlock ABI {}; uid {}", results["abi"], results["uid"]);
    for name in [
        "kill_sibling",
        "kill_parent",
        "ptrace_attach",
        "ptrace_seize",
        "vm_write",
        "proc_environ",
        "proc_mem",
        "prlimit_sibling",
        "renice_sibling",
        "setsid",
        "setpgid",
        "unshare",
        "socket_inet",
        "socket_unix",
    ] {
        expect(&results, name, &["EPERM", "EACCES"]);
    }
    expect(&results, "prlimit_self", &["ok"]);
    expect(&results, "socketpair", &["ok"]);
    for key in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
        expect(&results, key, &["0000000000000000"]);
    }
    if results["uid"] == "0" {
        expect(&results, "CapBnd", &["0000000000000000"]);
    }
    expect(&results, "NoNewPrivs", &["1"]);
    expect(&results, "Seccomp", &["2"]);
    expect(&results, "fd3", &["ok"]);
    expect(&results, "fd9", &["EBADF"]);
    assert_eq!(std::fs::read_to_string(&leaked).unwrap(), "original");
}

/// Fail closed: a launcher that cannot confine refuses the kernel, which is
/// never started unconfined. Run in a child of its own: the probe is once per process.
#[test]
fn a_launcher_that_cannot_confine_refuses_the_kernel() {
    if orcharness_kernel_sandbox::backend() != Some(CONTAINER) {
        skip("tests the refusal of the container's read-only kernel: ORCHARNESS_KERNEL_SANDBOX=container");
        return;
    }
    if std::env::var_os(BROKEN_LAUNCHER_CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_launcher_that_cannot_confine_refuses_the_kernel",
                "--nocapture",
            ])
            .env(BROKEN_LAUNCHER_CHILD, "1")
            .env("ORCHARNESS_KERNEL_SANDBOX_LAUNCHER", "/bin/false")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        // The child's record, refusal included, shown with --nocapture.
        println!("{stdout}");
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("1 passed"), "{stdout}");
        return;
    }
    let reason = container_read_only().unwrap_err();
    println!("{reason}");
    assert!(reason.contains("refused"), "{reason}");
    let tree = tree();
    let refused =
        container_read_only_command(&python(), &["-c", "pass"], &profile(&tree)).unwrap_err();
    assert!(refused.to_string().contains(reason), "{refused}");
}
