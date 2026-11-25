//! Boundaries of the Linux backend, with real processes: Python is the probe,
//! as in the kernel, and every refusal is checked against an allowed twin so
//! that a broken probe cannot pass for a sandbox.
#![cfg(target_os = "linux")]
use codeharness_sandbox::{command, default_denied_roots, SandboxProfile, Services, LANDLOCK};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[track_caller]
fn landlock_or_skip() -> bool {
    match codeharness_sandbox::testing::backend_or_skip() {
        Some(LANDLOCK) => true,
        Some(other) => {
            codeharness_sandbox::testing::skip(format_args!(
                "teste Landlock, backend ici : {other}"
            ));
            false
        }
        None => false,
    }
}

fn python() -> Option<PathBuf> {
    ["/usr/bin/python3", "/usr/local/bin/python3"]
        .map(PathBuf::from)
        .into_iter()
        .find(|p| p.is_file())
}

fn profile(writable: &[&Path], services: Services) -> SandboxProfile {
    SandboxProfile {
        writable: writable.iter().map(|p| p.to_path_buf()).collect(),
        writable_siblings: Vec::new(),
        write_denied: Vec::new(),
        readable: Vec::new(),
        denied: default_denied_roots(),
        services,
    }
}

fn sandboxed(program: &Path, args: &[&str], profile: &SandboxProfile, cwd: &Path) -> Command {
    let mut command = command(program, args, profile).unwrap();
    command.current_dir(cwd).stdin(Stdio::null());
    command
}

/// Runs a Python snippet whose last line prints what happened.
fn run_python(code: &str, profile: &SandboxProfile, cwd: &Path) -> String {
    let python = python().unwrap();
    let output = sandboxed(&python, &["-I", "-c", code], profile, cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{code}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// `ok` or the errno name of the failure.
const TRY: &str = "import errno, os, socket, sys\n\
def attempt(f):\n    try:\n        f()\n        return 'ok'\n    except OSError as e:\n        return errno.errorcode.get(e.errno, str(e))\n";

#[test]
fn the_kernel_profile_reads_and_writes_only_its_paths() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(dir.path().join("canary.txt"), "secret").unwrap();
    let canary = dir.path().join("canary.txt");
    let tmp_probe = PathBuf::from(format!("/tmp/codeharness-linux-{}", std::process::id()));
    let code = format!(
        "{TRY}print(attempt(lambda: open({canary:?}).read()), attempt(lambda: os.listdir('/home')), \
         attempt(lambda: open({probe:?}, 'w')), attempt(lambda: open('ok.txt', 'w').write('ok')), \
         attempt(lambda: open('/etc/hosts').read()), attempt(lambda: open('/dev/null', 'w').write('x')))",
        canary = canary.display().to_string(),
        probe = tmp_probe.display().to_string(),
    );
    let answer = run_python(&code, &profile(&[&worktree], Services::None), &worktree);
    let words: Vec<&str> = answer.split(' ').collect();
    // Hidden under the tmpfs of /tmp: not even there.
    assert_eq!(words[0], "ENOENT", "{answer}");
    assert_eq!(words[1], "EACCES", "{answer}");
    // The tmpfs that hides /tmp is read-only, and Landlock grants nothing in it.
    assert!(matches!(words[2], "EACCES" | "EROFS"), "{answer}");
    assert_eq!(&words[3..], ["ok", "ok", "ok"], "{answer}");
    assert!(!tmp_probe.exists());
    assert_eq!(
        std::fs::read_to_string(worktree.join("ok.txt")).unwrap(),
        "ok"
    );
}

#[test]
fn the_kernel_reaches_no_network_nor_any_socket_of_the_session() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // The SSH agent or D-Bus of the session: a Unix socket outside the task.
    let agent = dir.path().join("agent.sock");
    let _agent = std::os::unix::net::UnixListener::bind(&agent).unwrap();
    let code = format!(
        "{TRY}tcp = attempt(lambda: socket.create_connection(('127.0.0.1', {port}), 2))\n\
         udp = attempt(lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b'x', ('127.0.0.1', 53)))\n\
         unix = attempt(lambda: socket.socket(socket.AF_UNIX).connect({agent:?}))\n\
         dns = attempt(lambda: socket.getaddrinfo('example.com', 443))\n\
         pair = attempt(lambda: socket.socketpair())\n\
         print(tcp, udp, unix, dns != 'ok', pair)",
        agent = agent.display().to_string(),
    );
    let answer = run_python(&code, &profile(&[&worktree], Services::None), &worktree);
    assert_eq!(answer, "EPERM EPERM EPERM True ok");
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "a connection reached the port");
}

#[test]
fn an_engine_reaches_tcp_443_and_53_only_and_its_own_files() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("ok.txt"), "ok").unwrap();
    std::fs::write(dir.path().join("canary.txt"), "secret").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let python = python().unwrap();
    let engine = codeharness_sandbox::EngineSandbox::default()
        .profile(&python, std::slice::from_ref(&account));
    // 443 and 53 on localhost answer "refused" (nothing listens), not "denied".
    let code = format!(
        "{TRY}print(attempt(lambda: open('ok.txt').read()), \
         attempt(lambda: open({canary:?}).read()), \
         attempt(lambda: socket.create_connection(('127.0.0.1', {port}), 2)), \
         attempt(lambda: socket.create_connection(('127.0.0.1', 443), 2)), \
         attempt(lambda: socket.create_connection(('127.0.0.1', 53), 2)), \
         attempt(lambda: socket.socket().bind(('127.0.0.1', 0))), \
         attempt(lambda: socket.socket(socket.AF_UNIX)))",
        canary = dir.path().join("canary.txt").display().to_string(),
    );
    let answer = run_python(&code, &engine, &account);
    let words: Vec<&str> = answer.split(' ').collect();
    assert_eq!(&words[..3], ["ok", "ENOENT", "EACCES"], "{answer}");
    assert!(words[3] != "EACCES" && words[4] != "EACCES", "{answer}");
    assert_eq!(&words[5..], ["EACCES", "EPERM"], "{answer}");
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

/// The protected paths of a policy inside a writable worktree: read, never
/// written, removed or renamed. Unlike Seatbelt, a path absent at launch stays
/// creatable, as on Windows (AGENTS.md).
#[test]
fn paths_denied_to_writes_stay_read_only_beneath_a_writable_root() {
    if !landlock_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(worktree.join(".github/workflows")).unwrap();
    std::fs::create_dir_all(worktree.join("a/b")).unwrap();
    std::fs::write(worktree.join("Cargo.lock"), "lock").unwrap();
    std::fs::write(worktree.join(".github/workflows/ci.yml"), "ci").unwrap();
    let mut profile = profile(&[&worktree], Services::None);
    profile.write_denied = [".env", ".github", "Cargo.lock", "a/b"]
        .map(|p| worktree.join(p))
        .into();
    let sh = |script: &str| {
        sandboxed(Path::new("/bin/sh"), &["-c", script], &profile, &worktree)
            .output()
            .unwrap()
            .status
            .success()
    };
    for refused in [
        "echo x >> Cargo.lock",
        "rm Cargo.lock",
        "echo t > t && mv t Cargo.lock",
        "mv Cargo.lock moved",
        "ln Cargo.lock hard",
        "mkdir .github/x",
        "echo x > .github/workflows/ci.yml",
        "rm -r .github",
        "ln -s .github gh; echo x > gh/new.yml",
        "mv .github moved",
        "echo x > a/b/f",
        "mv a/b a/c",
    ] {
        assert!(!sh(refused), "{refused}");
    }
    for allowed in [
        "cat Cargo.lock .github/workflows/ci.yml",
        "echo ok > ok.txt",
        "echo ok > .env.local",
        "echo ok > a/c && rm a/c",
    ] {
        assert!(sh(allowed), "{allowed}");
    }
    assert!(!worktree.join("a/b/f").exists());
    assert_eq!(
        std::fs::read_to_string(worktree.join("Cargo.lock")).unwrap(),
        "lock"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join(".github/workflows/ci.yml")).unwrap(),
        "ci"
    );
    // Nothing of the launch's mounts reaches the user's mount namespace.
    std::fs::write(worktree.join("Cargo.lock"), "still writable here").unwrap();
}

/// A process a cell detaches (`setsid`, double fork) dies with the launcher:
/// the init of its PID namespace takes the whole namespace down.
#[test]
fn nothing_a_child_detaches_outlives_it() {
    if !landlock_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let marker = worktree.join("alive");
    // The daemon touches the marker every 50 ms, from its own session.
    let script = "setsid sh -c 'while :; do touch alive; sleep 0.05; done' </dev/null >/dev/null 2>&1 & sleep 0.3; exit 7";
    let profile = profile(&[&worktree], Services::None);
    let status = sandboxed(Path::new("/bin/sh"), &["-c", script], &profile, &worktree)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(7), "the program's own exit code");
    assert!(marker.exists(), "the daemon never ran");
    std::fs::remove_file(&marker).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !marker.exists(),
        "the detached daemon survived its launcher"
    );

    // Killed from outside, the launcher takes the program and the daemon along.
    let mut child = sandboxed(
        Path::new("/bin/sh"),
        &[
            "-c",
            "setsid sh -c 'while :; do touch alive; sleep 0.05; done' & sleep 60",
        ],
        &profile,
        &worktree,
    )
    .spawn()
    .unwrap();
    let started = Instant::now();
    while !marker.exists() && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.exists(), "the daemon never ran");
    child.kill().unwrap();
    child.wait().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    std::fs::remove_file(&marker).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !marker.exists(),
        "the detached daemon survived a killed launcher"
    );
}

/// The program's end is the caller's: its exit code, its signal; and the
/// caller's signals reach it.
#[test]
fn the_launcher_ends_like_its_program_and_passes_signals_on() {
    use std::os::unix::process::ExitStatusExt;
    if !landlock_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let profile = profile(&[dir.path()], Services::None);
    let sh = |script: &str| {
        sandboxed(Path::new("/bin/sh"), &["-c", script], &profile, dir.path())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    };
    assert_eq!(sh("exit 3").status.code(), Some(3));
    assert_eq!(sh("kill -TERM $$").status.signal(), Some(libc::SIGTERM));
    let missing: Output = sandboxed(
        Path::new("/nonexistent"),
        &[] as &[&str],
        &profile,
        dir.path(),
    )
    .stderr(Stdio::piped())
    .output()
    .unwrap();
    assert_eq!(missing.status.code(), Some(127));

    let mut child = sandboxed(
        Path::new("/bin/sh"),
        &[
            "-c",
            "trap 'echo got; exit 0' TERM; echo ready; while :; do sleep 0.05; done",
        ],
        &profile,
        dir.path(),
    )
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut ready = [0u8; 6];
    std::io::Read::read_exact(&mut out, &mut ready).unwrap();
    // SAFETY: plain syscall on our own child.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut out, &mut rest).unwrap();
    assert_eq!(rest.trim(), "got");
    assert!(child.wait().unwrap().success());
}

/// A program cannot signal what runs outside its sandbox, the harness included.
#[test]
fn a_child_cannot_signal_the_harness() {
    if !landlock_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let profile = profile(&[dir.path()], Services::None);
    let script = format!("kill -0 {}", std::process::id());
    let status = sandboxed(Path::new("/bin/sh"), &["-c", &script], &profile, dir.path())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
}

/// A path given twice, or inside another one, under a hidden root (`/tmp`):
/// bound back once, and the program still finds it.
#[test]
fn task_paths_under_a_hidden_root_come_back_once() {
    if !landlock_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(worktree.join("sub")).unwrap();
    std::fs::write(worktree.join("sub/f"), "f").unwrap();
    let mut profile = profile(&[&worktree], Services::None);
    profile.readable = vec![worktree.clone(), worktree.join("sub")];
    let output = sandboxed(Path::new("/bin/cat"), &["sub/f"], &profile, &worktree)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "f",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn files_saved_by_name_are_refused_rather_than_opened_wide() {
    if !landlock_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut profile = profile(&[dir.path()], Services::Engine);
    profile.writable_siblings = vec![dir.path().join(".claude.json")];
    assert!(matches!(
        command(Path::new("/bin/true"), &[] as &[&str], &profile),
        Err(codeharness_sandbox::SandboxError::Unsupported(_))
    ));
}
