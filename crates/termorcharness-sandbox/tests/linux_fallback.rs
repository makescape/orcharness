//! The Linux backend's fallback without namespaces, with real processes: what a
//! kernel and an engine still cannot do, the rule that holds the protected paths
//! beneath a writable root, the end of what a program leaves, and the status.
//!
//! Runs only where user namespaces are refused (`partial_reason`), skipped (and
//! said) elsewhere. On a machine whose AppArmor profile grants them to the test
//! binaries under `target/`, copy this test binary and the launcher beside it to a
//! folder outside `target/` and run it there:
//!
//! ```sh
//! cargo test -p termorcharness-sandbox --test linux_fallback --no-run
//! dir=$(mktemp -d)
//! cp target/debug/termorcharness-sandbox-launch "$dir/"
//! cp "$(ls -t target/debug/deps/linux_fallback-* | grep -v '\.d$' | head -1)" "$dir/linux_fallback"
//! "$dir/linux_fallback" --test-threads 1
//! ```
#![cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use termorcharness_sandbox::{command, default_denied_roots, SandboxProfile, Services, LANDLOCK};

#[track_caller]
fn fallback_or_skip() -> bool {
    if termorcharness_sandbox::partial_reason().is_none() {
        termorcharness_sandbox::testing::skip(format_args!(
            "teste le repli sans espaces de noms, backend ici : {} (lancer ce binaire hors de \
             target/, voir l'en-tête du fichier)",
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
    for name in ["system", "write_here"] {
        expect(&results, name, &["ok"]);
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
    ] {
        expect(&results, name, &["EACCES", "EXDEV"]);
    }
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
        os.execv('/bin/sleep', ['sleep', marker])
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
            .args(["-f", "-x", &format!("sleep {marker}")])
            .output()
            .unwrap();
        let left = String::from_utf8_lossy(&left.stdout);
        assert!(left.trim().is_empty(), "restent : {left} ({services:?})");
    }
}
