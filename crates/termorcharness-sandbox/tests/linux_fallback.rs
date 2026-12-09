//! The Linux backend's fallback without namespaces, with real processes: what a
//! kernel and an engine still cannot do, the rule that holds the protected paths
//! beneath a writable root, the end of what a program leaves, and the status.
//!
//! The fallback is reached for real, as in a container whose seccomp profile refuses
//! user namespaces: each test process installs on all its threads, once and before
//! the backend is probed, a filter that refuses `unshare` (the launcher's only way
//! into namespaces). Every launcher it starts inherits it, so the namespace probe
//! fails and the backend falls back, whatever the machine allows (an AppArmor
//! profile granting namespaces to the binaries under `target/` included: a launcher
//! copied out of `target/` would still inherit the test binary's profile). Skipped
//! (and said) only where the fallback itself cannot run (Landlock below ABI 6).
#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use termorcharness_sandbox::{command, default_denied_roots, SandboxProfile, Services, LANDLOCK};

/// Refuses user namespaces to this process and everything it starts, once.
fn namespaces_refused() {
    static REFUSED: std::sync::Once = std::sync::Once::new();
    REFUSED.call_once(|| {
        use seccompiler::{SeccompAction, SeccompFilter};
        // `unshare` alone, the launcher's only way into namespaces: `clone` stays as the
        // machine has it, so that the kernel cell's `clone(CLONE_NEWUSER)` below is
        // refused by the product's filter, not by this one.
        let rules = [(libc::SYS_unshare, Vec::new())].into_iter().collect();
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            std::env::consts::ARCH.try_into().unwrap(),
        )
        .unwrap();
        let program: seccompiler::BpfProgram = filter.try_into().unwrap();
        seccompiler::apply_filter_all_threads(&program).unwrap();
    });
}

/// Whether `clone(CLONE_NEWUSER)` succeeds outside the sandbox, as this test process
/// has it (its own filter refuses `unshare` only): tried in a forked child, whose own
/// child exits at once.
fn machine_clones_a_user_namespace() -> bool {
    // SAFETY: the forked child only makes raw syscalls and exits.
    unsafe {
        let child = libc::fork();
        assert!(child >= 0, "fork : {}", std::io::Error::last_os_error());
        if child == 0 {
            let flags = (libc::CLONE_NEWUSER | libc::SIGCHLD) as libc::c_ulong;
            let null = std::ptr::null_mut::<libc::c_void>();
            let pid = libc::syscall(libc::SYS_clone, flags, null, null, null, null);
            if pid == 0 {
                libc::_exit(0);
            }
            if pid > 0 {
                libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), 0);
            }
            libc::_exit(if pid > 0 { 0 } else { 1 });
        }
        let mut raw = 0;
        libc::waitpid(child, &mut raw, 0);
        libc::WIFEXITED(raw) && libc::WEXITSTATUS(raw) == 0
    }
}

#[track_caller]
fn fallback_or_skip() -> bool {
    namespaces_refused();
    if termorcharness_sandbox::partial_reason().is_none() {
        termorcharness_sandbox::testing::skip(format_args!(
            "teste le repli sans espaces de noms, backend ici : {} (Landlock ABI 6 \
             requise)",
            termorcharness_sandbox::backend().unwrap_or("aucun")
        ));
        return false;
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

fn profile(writable: &[&Path], services: Services) -> SandboxProfile {
    SandboxProfile {
        writable: writable.iter().map(|p| p.to_path_buf()).collect(),
        writable_siblings: Vec::new(),
        write_denied: Vec::new(),
        git_protected: Vec::new(),
        windows_guard: false,
        linux_absent_guard: None,
        readable: Vec::new(),
        denied: default_denied_roots(),
        services,
        loopback_ports: Vec::new(),
    }
}

/// `{name: errno name or "ok"}` printed as JSON by the probe.
const TRY: &str = "import errno, json, os, socket, subprocess, sys\n\
results = {}\n\
def attempt(name, f):\n    try:\n        f()\n        results[name] = 'ok'\n    except OSError as e:\n        results[name] = errno.errorcode.get(e.errno, str(e))\n";

fn run_probe(code: &str, profile: &SandboxProfile, cwd: &Path) -> serde_json::Value {
    let script = format!("{TRY}{code}\nprint(json.dumps(results))\n");
    let output = command(&python(), &["-I", "-c", &script], profile)
        .unwrap()
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .unwrap();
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

/// A folder outside the denied roots' reach of the test: canonical, under the
/// system's temporary folder (itself denied to the child).
fn folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = termorcharness_platform::canonicalize(dir.path()).unwrap();
    (dir, root)
}

#[test]
fn the_status_says_partial_confinement_with_its_cause_and_what_is_lost() {
    if !fallback_or_skip() {
        return;
    }
    assert_eq!(termorcharness_sandbox::backend(), Some(LANDLOCK));
    let reason = termorcharness_sandbox::partial_reason().unwrap();
    println!("{reason}");
    assert!(
        reason.starts_with("Linux : confinement partiel"),
        "{reason}"
    );
    assert!(
        reason.contains("Cause : ") && reason.contains("Perdu"),
        "{reason}"
    );
    // The machine's own cause, as the namespaces' refusal read it.
    let sysctl = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
    if std::fs::read_to_string(sysctl).is_ok_and(|v| v.trim() == "1") {
        assert!(
            reason.contains("kernel.apparmor_restrict_unprivileged_userns = 1"),
            "{reason}"
        );
        // The step the restriction refused: the namespace itself, or its first write.
        let step = [
            "Cause : espace de noms utilisateur refusé",
            "Cause : /proc/self/",
        ];
        assert!(step.iter().any(|s| reason.contains(s)), "{reason}");
    }
    let loopback = termorcharness_sandbox::loopback_status().unwrap_err();
    assert!(loopback.contains("boucle locale"), "{loopback}");
    let mut engine = profile(&[], Services::EngineLoopback);
    engine.loopback_ports = vec![11434];
    let refused = command(Path::new("/bin/true"), &[] as &[&str], &engine).unwrap_err();
    assert!(refused.to_string().contains(loopback), "{refused}");
}

/// Issue #179 without namespaces: a readable home (a fake one) is granted around its
/// secret stores, which nothing hides: their names show, their content never does.
#[test]
fn a_readable_home_is_granted_around_its_secret_stores() {
    if !fallback_or_skip() {
        return;
    }
    // Only the user's home may be read around what it holds: a child whose HOME is fake.
    let Some(home) = termorcharness_sandbox::testing::child_home() else {
        let (_dir, root) = folder();
        termorcharness_sandbox::testing::run_with_home(
            "a_readable_home_is_granted_around_its_secret_stores",
            &root.join("home"),
        );
        return;
    };
    let worktree = home.join("lab/task");
    for folder in ["lab/task", "lab/other", ".ssh", ".config/gh"] {
        std::fs::create_dir_all(home.join(folder)).unwrap();
    }
    for file in [
        "lab/other/README.md",
        ".ssh/id_ed25519",
        ".config/gh/hosts.yml",
        ".netrc",
    ] {
        std::fs::write(home.join(file), "x").unwrap();
    }
    let mut profile = profile(&[&worktree], Services::None);
    profile.readable = vec![home.clone()];
    profile.denied.retain(|root| root != &home);
    profile
        .denied
        .extend([".ssh", ".config/gh", ".netrc"].map(|s| home.join(s)));
    let code = format!(
        r#"h = {home:?}
attempt('list_home', lambda: os.listdir(h))
attempt('other', lambda: open(h + '/lab/other/README.md').read())
attempt('write_other', lambda: open(h + '/lab/other/new.txt', 'w'))
attempt('write_task', lambda: open('made.txt', 'w'))
attempt('ssh', lambda: open(h + '/.ssh/id_ed25519').read())
attempt('gh', lambda: open(h + '/.config/gh/hosts.yml').read())
attempt('netrc', lambda: open(h + '/.netrc').read())
"#,
        home = home.display().to_string(),
    );
    let results = run_probe(&code, &profile, &worktree);
    for name in ["list_home", "other", "write_task"] {
        expect(&results, name, &["ok"]);
    }
    for name in ["write_other", "ssh", "gh", "netrc"] {
        expect(&results, name, &["EACCES"]);
    }
}

#[test]
fn a_kernel_cell_reads_writes_and_reaches_only_what_it_may() {
    if !fallback_or_skip() {
        return;
    }
    let (_dir, root) = folder();
    let worktree = root.join("wt");
    std::fs::create_dir_all(worktree.join("sub")).unwrap();
    std::fs::write(root.join("canary.txt"), "secret").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let home = std::env::var("HOME").unwrap();
    let code = format!(
        r#"
attempt('home', lambda: os.listdir({home:?}))
attempt('canary', lambda: open({canary:?}).read())
attempt('write_outside', lambda: open({outside:?}, 'w'))
attempt('write_tmp', lambda: open('/tmp/termorcharness-fallback-probe', 'w'))
attempt('system', lambda: open('/etc/hosts').read())
attempt('write_here', lambda: open('sub/ok.txt', 'w').write('ok'))
attempt('tcp', lambda: socket.create_connection(('127.0.0.1', {port}), 2))
attempt('socket_inet', lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
attempt('socket_unix', lambda: socket.socket(socket.AF_UNIX))
attempt('setsid', lambda: os.setsid())
attempt('chmod_denied', lambda: os.chmod({canary:?}, 0o600))
attempt('kill_parent', lambda: os.kill(os.getppid(), 0))
import ctypes, platform
libc = ctypes.CDLL(None, use_errno=True)
numbers = {{'x86_64': (56, 435), 'aarch64': (220, 435)}}.get(platform.machine())
def clone(number, *args):
    def run():
        pid = libc.syscall(number, *args)
        if pid == 0:
            os._exit(0)
        if pid < 0:
            raise OSError(ctypes.get_errno(), 'clone')
        os.waitpid(pid, 0)
    return run
if numbers:
    # clone(CLONE_NEWUSER | SIGCHLD), a plain one, and clone3 whatever its arguments.
    attempt('clone_newuser', clone(numbers[0], ctypes.c_ulong(0x10000000 | 17), None, None, None, None))
    attempt('clone_plain', clone(numbers[0], ctypes.c_ulong(17), None, None, None, None))
    attempt('clone3', clone(numbers[1], None, ctypes.c_size_t(0)))
attempt('spawn', lambda: subprocess.run(['/bin/true'], check=True))
"#,
        canary = root.join("canary.txt").display().to_string(),
        outside = root.join("outside.txt").display().to_string(),
    );
    let results = run_probe(&code, &profile(&[&worktree], Services::None), &worktree);
    for name in ["home", "canary", "write_outside", "write_tmp"] {
        expect(&results, name, &["EACCES"]);
    }
    for name in [
        "tcp",
        "socket_inet",
        "socket_unix",
        "setsid",
        "chmod_denied",
        "kill_parent",
    ] {
        expect(&results, name, &["EPERM", "EACCES"]);
    }
    for name in ["system", "write_here", "spawn"] {
        expect(&results, name, &["ok"]);
    }
    // No new namespace: `clone` with a namespace flag refused, `clone3` sent back to it.
    if results.get("clone3").is_some() {
        // Proves the product's rule only where this machine lets a process do it.
        if machine_clones_a_user_namespace() {
            expect(&results, "clone_newuser", &["EPERM"]);
        } else {
            termorcharness_sandbox::testing::skip(
                "clone(CLONE_NEWUSER) refusé par la machine hors du sandbox : la règle du \
                 produit n'est pas prouvée ici",
            );
        }
        expect(&results, "clone_plain", &["ok"]);
        expect(&results, "clone3", &["ENOSYS"]);
    }
    assert!(!root.join("outside.txt").exists());
    assert_eq!(
        std::fs::read_to_string(worktree.join("sub/ok.txt")).unwrap(),
        "ok"
    );
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

#[test]
fn an_engine_connects_to_443_and_53_only() {
    if !fallback_or_skip() {
        return;
    }
    let (_dir, root) = folder();
    let account = root.join("account");
    std::fs::create_dir_all(&account).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let engine = termorcharness_sandbox::EngineSandbox::default()
        .profile(&python(), std::slice::from_ref(&account));
    // 443 and 53 on localhost answer "refused" (nothing listens), not "denied".
    let code = format!(
        r#"
attempt('other_port', lambda: socket.create_connection(('127.0.0.1', {port}), 2))
attempt('https', lambda: socket.create_connection(('127.0.0.1', 443), 2))
attempt('dns', lambda: socket.create_connection(('127.0.0.1', 53), 2))
attempt('listen', lambda: socket.socket().bind(('127.0.0.1', 0)))
attempt('socket_unix', lambda: socket.socket(socket.AF_UNIX))
attempt('write_account', lambda: open('ok.txt', 'w').write('ok'))
"#
    );
    let results = run_probe(&code, &engine, &account);
    expect(&results, "other_port", &["EACCES"]);
    expect(&results, "https", &["ok", "ECONNREFUSED"]);
    expect(&results, "dns", &["ok", "ECONNREFUSED"]);
    expect(&results, "listen", &["EACCES"]);
    expect(&results, "socket_unix", &["EPERM"]);
    expect(&results, "write_account", &["ok"]);
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

/// The rule of the fallback for the protected paths beneath a writable root
/// (`rules::writable_around`): the root and each folder on the way to a protected
/// path take no new entry, the protected paths and the whole `.git` stay as they
/// are, every other entry is writable.
#[test]
fn protected_paths_hold_because_their_folder_takes_no_new_entry() {
    if !fallback_or_skip() {
        return;
    }
    let (_dir, root) = folder();
    let worktree = root.join("wt");
    for folder in [".git/hooks", ".github/workflows", "src"] {
        std::fs::create_dir_all(worktree.join(folder)).unwrap();
    }
    for (file, text) in [
        (".env", "SECRET=1"),
        (".git/config", "[core]"),
        (".git/HEAD", "ref: refs/heads/main\n"),
        (".github/workflows/ci.yml", "ci"),
        (".github/CODEOWNERS", "owners"),
        ("README.md", "readme"),
        ("src/main.py", "print()"),
    ] {
        std::fs::write(worktree.join(file), text).unwrap();
    }
    // A link at the root to a folder outside it, and a second name of the protected
    // file made before the launch, as a case-insensitive folder (`chattr +F`) answers.
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, worktree.join("link")).unwrap();
    std::fs::hard_link(worktree.join(".env"), worktree.join(".ENV")).unwrap();
    let mut kernel = profile(&[&worktree], Services::None);
    kernel.write_denied = vec![worktree.join(".env"), worktree.join(".github/workflows")];
    kernel.git_protected = vec![worktree.clone()];
    let code = r#"
attempt('env_write', lambda: open('.env', 'a').write('x'))
attempt('env_unlink', lambda: os.unlink('.env'))
attempt('env_rename', lambda: os.rename('.env', 'src/env'))
attempt('git_config', lambda: open('.git/config', 'a').write('x'))
attempt('git_hook', lambda: open('.git/hooks/pre-commit', 'w'))
attempt('git_lock', lambda: open('.git/index.lock', 'w'))
attempt('git_rename', lambda: os.rename('.git', 'git-moved'))
attempt('workflow', lambda: open('.github/workflows/ci.yml', 'w'))
attempt('workflow_new', lambda: open('.github/workflows/new.yml', 'w'))
attempt('root_new', lambda: open('new.txt', 'w'))
attempt('root_mkdir', lambda: os.mkdir('newdir'))
attempt('readme_in_place', lambda: open('README.md', 'w').write('changed'))
attempt('codeowners', lambda: open('.github/CODEOWNERS', 'w').write('changed'))
attempt('src_new', lambda: open('src/new.py', 'w').write('ok'))
attempt('src_mkdir', lambda: os.mkdir('src/pkg'))
attempt('src_rename', lambda: os.rename('src/new.py', 'src/pkg/new.py'))
attempt('read_env', lambda: open('.env').read() == 'SECRET=1' or 1/0)
attempt('env_other_name', lambda: open('.ENV', 'a').write('x'))
attempt('env_hardlink', lambda: os.link('.env', 'src/env'))
attempt('through_link', lambda: open('link/planted', 'w'))
attempt('link_removed', lambda: os.unlink('link'))
"#;
    let results = run_probe(code, &kernel, &worktree);
    for name in [
        "env_write",
        "env_unlink",
        "env_rename",
        "git_config",
        "git_hook",
        "git_lock",
        "git_rename",
        "workflow",
        "workflow_new",
        "root_new",
        "root_mkdir",
        "env_other_name",
        "env_hardlink",
        "through_link",
        "link_removed",
    ] {
        expect(&results, name, &["EACCES", "EXDEV"]);
    }
    assert!(!outside.join("planted").exists());
    assert!(!worktree.join("src/env").exists());
    for name in [
        "readme_in_place",
        "codeowners",
        "src_new",
        "src_mkdir",
        "src_rename",
        "read_env",
    ] {
        expect(&results, name, &["ok"]);
    }
    let read = |file: &str| std::fs::read_to_string(worktree.join(file)).unwrap();
    assert_eq!(read(".env"), "SECRET=1");
    assert_eq!(read(".git/config"), "[core]");
    assert_eq!(read(".github/workflows/ci.yml"), "ci");
    assert!(!worktree.join(".git/hooks/pre-commit").exists());
    assert_eq!(read("src/pkg/new.py"), "ok");
}

/// No PID namespace: the launcher kills what the program left when it ends, a
/// double fork and, for an engine, a new session included.
#[test]
fn what_a_program_leaves_ends_with_it() {
    if !fallback_or_skip() {
        return;
    }
    let (_dir, root) = folder();
    let worktree = root.join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    // A grandchild orphaned at once, and for the engine one in a session of its own,
    // each a `sleep` of a duration no other process uses.
    let code = r#"
marker = sys.argv[1]
pid = os.fork()
if pid == 0:
    if os.fork() == 0:
        os.execv('/bin/sleep', ['/bin/sleep', marker])
    os._exit(0)
os.waitpid(pid, 0)
detached = None
if len(sys.argv) > 2:
    detached = subprocess.Popen(['/bin/sleep', marker], start_new_session=True,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).pid
results['detached'] = str(detached)
"#;
    let script = format!("{TRY}{code}\nprint(json.dumps(results))\n");
    for (index, services) in [Services::None, Services::Engine].into_iter().enumerate() {
        let marker = format!("7{}.{index}1", std::process::id());
        let mut argv = vec!["-I", "-c", script.as_str(), marker.as_str()];
        if services == Services::Engine {
            argv.push("engine");
        }
        let output = command(&python(), &argv, &profile(&[&worktree], services))
            .unwrap()
            .current_dir(&worktree)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let results: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
        println!("{results}");
        if services == Services::Engine {
            assert_ne!(results["detached"], "None", "{results}");
        }
        let left = Command::new("pgrep")
            .args(["-f", &format!("^/bin/sleep {marker}$")])
            .output()
            .unwrap();
        let left = String::from_utf8_lossy(&left.stdout);
        assert!(left.trim().is_empty(), "restent : {left} ({services:?})");
    }
}

/// Extended attributes are not read without namespaces: a denied root it cannot hide
/// keeps attributes worth reading (Chromium writes a download's URL there).
#[test]
fn extended_attributes_are_not_read() {
    if !fallback_or_skip() {
        return;
    }
    let (_dir, root) = folder();
    let worktree = root.join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let download = root.join("download.zip");
    std::fs::write(&download, "zip").unwrap();
    let name = c"user.xdg.origin.url";
    let value = b"https://example.com/file?token=secret";
    let path = std::ffi::CString::new(download.to_str().unwrap()).unwrap();
    // SAFETY: valid C strings and buffer.
    let set = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if set != 0 {
        termorcharness_sandbox::testing::skip(format_args!(
            "attribut étendu refusé par le système de fichiers de {} : {}",
            root.display(),
            std::io::Error::last_os_error()
        ));
        return;
    }
    // The twin: read outside the sandbox, it is there.
    // SAFETY: a null buffer of size 0 asks the size only.
    let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0) };
    assert_eq!(size, value.len() as isize);
    let code = format!(
        r#"
attempt('get', lambda: os.getxattr({download:?}, 'user.xdg.origin.url'))
attempt('list', lambda: os.listxattr({download:?}))
attempt('list_here', lambda: os.listxattr('.'))
"#,
        download = download.display().to_string(),
    );
    let results = run_probe(&code, &profile(&[&worktree], Services::Engine), &worktree);
    for name in ["get", "list", "list_here"] {
        expect(&results, name, &["EOPNOTSUPP", "ENOTSUP"]);
    }
}

/// The launcher killed by `SIGKILL`, as an engine's caller kills it: what its
/// program started dies too, in its group or out of it.
#[test]
fn what_a_program_started_dies_with_its_launcher() {
    if !fallback_or_skip() {
        return;
    }
    let (_dir, root) = folder();
    let worktree = root.join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let marker = format!("8{}.31", std::process::id());
    let code = r#"
import subprocess, sys, time
quiet = dict(stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
subprocess.Popen(['/bin/sleep', sys.argv[1]], **quiet)
subprocess.Popen(['/bin/sleep', sys.argv[1]], start_new_session=True, **quiet)
print('ready', flush=True)
time.sleep(60)
"#;
    let mut child = command(
        &python(),
        &["-I", "-c", code, &marker],
        &profile(&[&worktree], Services::Engine),
    )
    .unwrap()
    .current_dir(&worktree)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "ready");
    let pattern = format!("^/bin/sleep {marker}$");
    let left = || {
        let found = Command::new("pgrep")
            .args(["-f", &pattern])
            .output()
            .unwrap();
        String::from_utf8_lossy(&found.stdout).trim().to_owned()
    };
    assert_eq!(left().lines().count(), 2, "{}", left());
    // SAFETY: a signal to our own child, not reaped yet.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) };
    child.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !left().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(left().is_empty(), "restent : {}", left());
}
