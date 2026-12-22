//! Boundaries of the Linux backend, with real processes: Python is the probe,
//! as in the kernel, and every refusal is checked against an allowed twin so
//! that a broken probe cannot pass for a sandbox.
#![cfg(target_os = "linux")]
use orcharness_kernel_sandbox::{
    command, default_denied_roots, SandboxProfile, Services, LANDLOCK,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[track_caller]
fn landlock_or_skip() -> bool {
    match orcharness_kernel_sandbox::testing::backend_or_skip() {
        // Without namespaces: `linux_fallback.rs` tests that mode.
        Some(LANDLOCK) if orcharness_kernel_sandbox::partial_reason().is_some() => {
            orcharness_kernel_sandbox::testing::skip(
                "tests the confinement with namespaces, fallback without them here",
            );
            false
        }
        Some(LANDLOCK) => true,
        Some(other) => {
            orcharness_kernel_sandbox::testing::skip(format_args!(
                "tests Landlock, backend here: {other}"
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
        git_protected: Vec::new(),
        windows_guard: false,
        linux_absent_guard: None,
        readable: Vec::new(),
        denied: default_denied_roots(),
        services,
        loopback_ports: Vec::new(),
        local: None,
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
    let tmp_probe = PathBuf::from(format!("/tmp/orcharness-linux-{}", std::process::id()));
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

/// A datagram Unix pair could `sendto` a socket named by a path (the journal's, a
/// daemon's) whatever the network namespace: refused under every profile, while a
/// connected stream pair, which reaches only its twin, stays.
#[test]
fn no_profile_reaches_a_unix_socket_through_a_datagram_pair() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    // A host daemon's datagram socket, even inside the writable folder.
    let journal = account.join("journal.sock");
    let host = std::os::unix::net::UnixDatagram::bind(&journal).unwrap();
    host.set_nonblocking(true).unwrap();
    let code = format!(
        "{TRY}def dgram(kind):\n    a, b = socket.socketpair(socket.AF_UNIX, kind)\n    \
         a.sendto(b'x', {journal:?})\n\
         def stream():\n    a, b = socket.socketpair()\n    a.sendall(b'x')\n    assert b.recv(1) == b'x'\n\
         print(attempt(lambda: dgram(socket.SOCK_DGRAM)), attempt(lambda: dgram(socket.SOCK_RAW)), \
         attempt(stream))",
        journal = journal.display().to_string(),
    );
    let python = python().unwrap();
    let mut profiles = vec![
        profile(&[&account], Services::None),
        orcharness_kernel_sandbox::EngineSandbox::default()
            .profile(&python, std::slice::from_ref(&account)),
        profile(&[&account], Services::Network),
    ];
    if orcharness_kernel_sandbox::loopback_status().is_ok() {
        let mut loopback = profiles[1].clone();
        loopback.services = Services::EngineLoopback;
        profiles.push(loopback);
    }
    for profile in &profiles {
        let answer = run_python(&code, profile, &account);
        assert_eq!(answer, "EPERM EPERM ok", "{:?}", profile.services);
    }
    assert!(
        host.recv(&mut [0u8; 8]).is_err(),
        "a datagram reached the host"
    );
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
    let engine = orcharness_kernel_sandbox::EngineSandbox::default()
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

/// Git run outside and inside the sandbox from the same environment: nothing of
/// this process's (an exported GIT_DIR would redirect the fixture), no system or
/// global config, an identity, and every directory safe (the user namespace may
/// show the files as another owner's).
fn git_env<'a>(command: &'a mut Command, home: &Path) -> &'a mut Command {
    command
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "safe.directory")
        .env("GIT_CONFIG_VALUE_0", "*")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
}

/// A git fixture for the `.git` rule (`git_protected`): the worktree `root`, the
/// kernel's `home`, and what the kernel only reads (a project's git directory).
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    readable: Vec<PathBuf>,
}

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        Self {
            _dir: dir,
            root,
            home,
            readable: Vec::new(),
        }
    }

    #[track_caller]
    fn git(&self, cwd: &Path, args: &[&str]) {
        let output = git_env(&mut Command::new("git"), &self.home)
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
    }

    /// A repository at the root with a commit and a hook: a folder worked in place.
    fn in_place() -> Self {
        let repo = Self::new();
        repo.git(&repo.root, &["init", "-q", "--template="]);
        std::fs::write(repo.root.join("a.txt"), "a").unwrap();
        repo.git(&repo.root, &["add", "a.txt"]);
        repo.git(&repo.root, &["commit", "-qm", "a"]);
        std::fs::create_dir_all(repo.root.join(".git/hooks")).unwrap();
        std::fs::write(repo.root.join(".git/hooks/existing"), "#!/bin/sh\n").unwrap();
        repo
    }

    /// A `.git` directory holding all four settings, not a repository git reads.
    fn settings() -> Self {
        let repo = Self::new();
        std::fs::create_dir_all(repo.root.join(".git/hooks")).unwrap();
        std::fs::write(repo.root.join(".git/hooks/existing"), "#!/bin/sh\n").unwrap();
        for name in ["config", "config.worktree", "commondir"] {
            std::fs::write(repo.root.join(".git").join(name), "x\n").unwrap();
        }
        repo
    }

    /// A task's linked worktree, its `.git` a file naming the project's git directory.
    fn linked() -> Self {
        let mut repo = Self::new();
        std::fs::remove_dir(&repo.root).unwrap();
        let project = repo.home.parent().unwrap().join("project");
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

    fn profile(&self, rule: bool) -> SandboxProfile {
        let mut profile = profile(&[&self.root, &self.home], Services::None);
        profile.readable = self.readable.clone();
        if rule {
            profile.git_protected = vec![self.root.clone()];
        }
        profile
    }

    /// `sh -c script` in the worktree under `profile`, `$ROOT` and `$SCRATCH` set.
    fn command(&self, profile: &SandboxProfile, script: &str) -> Command {
        let mut command = sandboxed(Path::new("/bin/sh"), &["-c", script], profile, &self.root);
        git_env(&mut command, &self.home)
            .env("ROOT", &self.root)
            .env("SCRATCH", &self.home);
        command
    }

    fn sh(&self, rule: bool, script: &str) -> Output {
        self.command(&self.profile(rule), script).output().unwrap()
    }

    /// The root in place, the kind of `.git`, its text when a file, and the four
    /// settings beneath it (their kind and text, hooks listed).
    fn guarded(&self) -> Vec<String> {
        let git = self.root.join(".git");
        let describe = |path: &Path| match std::fs::symlink_metadata(path) {
            Err(_) => "absent".to_owned(),
            Ok(m) if m.is_symlink() => format!("link {:?}", std::fs::read_link(path).unwrap()),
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

/// Landlock, and git on `PATH` for the fixtures; otherwise the test is skipped.
#[track_caller]
fn landlock_and_git_or_skip() -> bool {
    if !landlock_or_skip() {
        return false;
    }
    let git = Command::new("git").arg("--version").output();
    if !git.is_ok_and(|output| output.status.success()) {
        orcharness_kernel_sandbox::testing::skip("git missing from PATH");
        return false;
    }
    true
}

/// `script` refused under the `.git` rule, the guarded entries untouched, and run
/// whole on a fresh twin without the rule: a refusal the rule alone explains.
#[track_caller]
fn refused_by_the_rule(make: &dyn Fn() -> Repo, script: &str) {
    let repo = make();
    let before = repo.guarded();
    let output = repo.sh(true, script);
    assert!(
        !output.status.success(),
        "accepted under the rule: {script}"
    );
    assert_eq!(repo.guarded(), before, "{script}");
    let twin = make();
    let control = twin.sh(false, script);
    assert!(
        control.status.success(),
        "control without the rule: {script} {control:?}"
    );
}

#[track_caller]
fn allowed_under_the_rule(repo: &Repo, script: &str) {
    let output = repo.sh(true, script);
    assert!(
        output.status.success(),
        "under the rule: {script} {output:?}"
    );
}

/// The worktree's `.git` (`git_protected`), as Linux holds it: what exists at launch.
/// In place, the four settings are read-only and `.git` cannot be moved or removed
/// while a cell commits; in a linked worktree, the `.git` file cannot be rewritten
/// nor replaced. Each refusal has its twin without the rule. What is not covered
/// (absent at launch, links) is shown as such.
#[test]
fn the_worktrees_git_entry_and_settings_stay_read_only_while_commits_work() {
    if !landlock_and_git_or_skip() {
        return;
    }
    // In place: commits, branches and the rest of `.git` as before.
    let repo = Repo::in_place();
    // A remote to fetch from, written outside the sandbox: the repository itself.
    let path = repo.root.to_str().unwrap().to_owned();
    repo.git(&repo.root, &["remote", "add", "self", &path]);
    allowed_under_the_rule(
        &repo,
        "echo b > b.txt && git add b.txt && git commit -qm b && git branch side && \
         git checkout -q side && echo c > c.txt && git add c.txt && git commit -qm c && \
         git tag t && git log --oneline | wc -l | grep -q 3 && echo x > .git/description && \
         echo d > d.txt && git stash -q -u && git stash pop -q && git rebase -q t && git gc -q && \
         git fetch -q self && \
         rm -rf .git/objects/info && mkdir .git/objects/info",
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
        "ln .git/config x",
        // `.git` itself: neither moved away nor removed, so no other takes its name.
        "mv .git moved && mkdir .git",
        "rm -rf .git",
    ] {
        refused_by_the_rule(&Repo::in_place, script);
    }
    for script in [
        "echo /elsewhere > .git/commondir",
        "echo x >> .git/config.worktree",
        "rm .git/commondir",
    ] {
        refused_by_the_rule(&Repo::settings, script);
    }

    // A linked worktree: its `.git` a regular file.
    for script in [
        "echo 'gitdir: /elsewhere' > .git",
        "echo x >> .git",
        "echo t > t && mv t .git",
        "rm .git",
        "mv .git moved",
        "ln -sf /tmp .git",
    ] {
        refused_by_the_rule(&Repo::linked, script);
    }
    allowed_under_the_rule(&Repo::linked(), "echo ok > ok.txt && cat .git");

    // The root itself stays: its folder is not writable (Landlock), and it is a
    // mount point under a hidden root. Outside the sandbox the same move passes.
    let repo = Repo::in_place();
    assert!(!repo
        .sh(true, "cd / && mv \"$ROOT\" \"$SCRATCH/moved\"")
        .status
        .success());
    assert!(!repo
        .sh(true, "cd / && mv \"$ROOT\" \"$ROOT.moved\"")
        .status
        .success());
    let moved = repo.root.with_extension("moved");
    std::fs::rename(&repo.root, &moved).unwrap();
    std::fs::rename(&moved, &repo.root).unwrap();

    // Not covered, as documented: entries absent at launch stay creatable, and a
    // link is not held (git reads what it leads to, writable here).
    let plain = Repo::new();
    allowed_under_the_rule(&plain, "echo 'gitdir: /x' > .git");
    let repo = Repo::in_place();
    allowed_under_the_rule(&repo, "echo /elsewhere > .git/commondir");
    let linked = Repo::in_place();
    std::fs::rename(linked.root.join(".git/config"), linked.root.join("cfg")).unwrap();
    std::os::unix::fs::symlink("../cfg", linked.root.join(".git/config")).unwrap();
    allowed_under_the_rule(&linked, "git config core.x y && grep -q 'x = y' cfg");
}

/// The bind is made on the entry found at launch: a host that replaces it while
/// the kernel runs (`git config` renames a lock file over `.git/config`) leaves the
/// new file writable to the running cell, until the next launch binds it in turn.
/// The documented limit, measured here.
#[test]
fn a_git_entry_the_host_replaces_is_held_again_only_at_the_next_launch() {
    if !landlock_and_git_or_skip() {
        return;
    }
    let repo = Repo::in_place();
    let script = "if echo early >> .git/config; then exit 3; fi; echo > ready; i=0; \
                  while [ ! -e go ]; do sleep 0.1; i=$((i+1)); [ $i -gt 300 ] && exit 4; done; \
                  echo '[planted]' >> .git/config";
    let mut child = repo.command(&repo.profile(true), script).spawn().unwrap();
    let start = Instant::now();
    while !repo.root.join("ready").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the cell did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // On the host, as an IDE or the user would.
    repo.git(&repo.root, &["config", "user.host", "set"]);
    std::fs::write(repo.root.join("go"), "").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    let config = std::fs::read_to_string(repo.root.join(".git/config")).unwrap();
    assert!(
        config.contains("host = set") && config.contains("[planted]"),
        "{config}"
    );
    // The next launch holds the new file.
    assert!(!repo.sh(true, "echo again >> .git/config").status.success());
    assert!(repo.sh(false, "echo again >> .git/config").status.success());
}

/// The launcher decides on the entry it binds, not on what the parent saw: a launch
/// planned while `.git` was a file, started once it became a directory, binds the
/// directory's settings and keeps commits working (a read-only bind of the whole
/// directory would stop them); planned on a directory, started once it became a
/// link, binds nothing.
#[test]
fn the_launcher_holds_the_git_entry_it_opens_not_the_one_planned() {
    if !landlock_and_git_or_skip() {
        return;
    }
    let repo = Repo::in_place();
    let git = repo.root.join(".git");
    let real = repo.root.parent().unwrap().join("real-git");
    std::fs::rename(&git, &real).unwrap();
    std::fs::write(&git, format!("gitdir: {}\n", real.display())).unwrap();
    let profile = repo.profile(true);
    let mut commit = repo.command(
        &profile,
        "echo b > b.txt && git add b.txt && git commit -qm b && \
         if echo x >> .git/config; then exit 3; fi",
    );
    let mut refused = repo.command(&profile, "echo x >> .git/config");
    // Planned; the entry changes before the launch.
    std::fs::remove_file(&git).unwrap();
    std::fs::rename(&real, &git).unwrap();
    let output = commit.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!refused.output().unwrap().status.success());

    let mut free = repo.command(&profile, "echo x >> moved/config");
    std::fs::rename(&git, repo.root.join("moved")).unwrap();
    std::os::unix::fs::symlink("moved", &git).unwrap();
    let output = free.output().unwrap();
    assert!(output.status.success(), "{output:?}");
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

/// A caller that ignores SIGCHLD (inherited across its exec) changes nothing: the
/// launcher still waits for its init, and its egress helpers, by their own pids, and
/// the program gets SIGCHLD as the caller left it, ignored or not.
#[test]
fn an_ignored_sigchld_of_the_caller_changes_nothing() {
    use std::os::unix::process::CommandExt;
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    let python = python().unwrap();
    let engine = orcharness_kernel_sandbox::EngineSandbox::default()
        .profile(&python, std::slice::from_ref(&account));
    let mut profiles = vec![engine.clone()];
    if orcharness_kernel_sandbox::loopback_status().is_ok() {
        let mut loopback = engine;
        loopback.services = Services::EngineLoopback;
        loopback.loopback_ports = vec![9];
        profiles.push(loopback);
    }
    let code = "import signal\n\
        print('ignored' if signal.getsignal(signal.SIGCHLD) == signal.SIG_IGN else 'default')\n\
        raise SystemExit(3)";
    for profile in &profiles {
        for ignored in [true, false] {
            let mut launch = sandboxed(&python, &["-I", "-c", code], profile, &account);
            if ignored {
                // SAFETY: only a signal disposition set, between fork and exec.
                unsafe {
                    launch.pre_exec(|| {
                        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
                        Ok(())
                    });
                }
            }
            let output = launch.stderr(Stdio::piped()).output().unwrap();
            let seen = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            assert_eq!(
                (output.status.code(), seen.as_str()),
                (Some(3), if ignored { "ignored" } else { "default" }),
                "{:?}: {}",
                profile.services,
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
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

/// The processes still running whose command line holds `marker`: a launcher and
/// what it forks (the egress helper, the init, the forwarder keep its arguments).
fn launched_with(marker: &str) -> usize {
    let alive = |pid: &str| {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = stat.rsplit(')').next().unwrap_or_default().trim_start();
        !state.is_empty() && !state.starts_with('Z')
    };
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|pid| pid.bytes().all(|b| b.is_ascii_digit()))
        .filter(|pid| {
            let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&line).contains(marker) && alive(pid)
        })
        .count()
}

fn wait_for(what: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while !what() {
        if started.elapsed() > Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// An engine with a server of its own (`EngineLoopback`, OpenCode's `serve --port 0`):
/// in a network namespace of its own, it binds an ephemeral port and reaches it; of the
/// machine's local ports, only the forwarded one; through its proxy, never a local
/// address nor a port other than 443; still no Unix socket. Nothing of it outlives it.
#[test]
fn an_engine_with_a_loopback_server_reaches_only_its_own_namespace() {
    use std::io::Write;
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    if let Err(reason) = orcharness_kernel_sandbox::loopback_status() {
        orcharness_kernel_sandbox::testing::skip(reason);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    let hidden = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hidden_port = hidden.local_addr().unwrap().port();
    let forwarded = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let forwarded_port = forwarded.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = forwarded.accept().unwrap();
        stream.write_all(b"pong").unwrap();
    });
    let python = python().unwrap();
    let mut engine = orcharness_kernel_sandbox::EngineSandbox::default()
        .profile(&python, std::slice::from_ref(&account));
    engine.services = Services::EngineLoopback;
    engine.loopback_ports = vec![forwarded_port];
    let code = format!(
        "{TRY}def own():\n    server = socket.socket()\n    server.bind(('127.0.0.1', 0))\n    \
         server.listen(1)\n    client = socket.create_connection(server.getsockname(), 2)\n    \
         peer, _ = server.accept()\n    client.sendall(b'ping')\n    assert peer.recv(4) == b'ping'\n\
         def forwarded():\n    stream = socket.create_connection(('127.0.0.1', {forwarded_port}), 5)\n    \
         got = b''\n    while len(got) < 4:\n        chunk = stream.recv(4)\n        assert chunk\n        \
         got += chunk\n    assert got == b'pong'\n\
         def proxied(target):\n    port = int(os.environ['HTTPS_PROXY'].rsplit(':', 1)[1])\n    \
         stream = socket.create_connection(('127.0.0.1', port), 5)\n    \
         stream.sendall(('CONNECT ' + target + ' HTTP/1.1\\r\\nHost: ' + target + '\\r\\n\\r\\n').encode())\n    \
         return stream.recv(200).split(b' ')[1].decode()\n\
         print(attempt(own), attempt(lambda: socket.create_connection(('127.0.0.1', {hidden_port}), 2)), \
         attempt(forwarded), proxied('127.0.0.1:443'), proxied('localhost:443'), \
         proxied('[::ffff:127.0.0.1]:443'), proxied('example.com:80'), \
         attempt(lambda: socket.socket().bind(('127.0.0.1', 8080))), \
         attempt(lambda: socket.socket(socket.AF_UNIX)), os.environ['NO_PROXY'])"
    );
    let answer = run_python(&code, &engine, &account);
    assert_eq!(
        answer,
        "ok ECONNREFUSED ok 403 403 403 403 EACCES EPERM 127.0.0.1,localhost,::1"
    );
    server.join().unwrap();
    hidden.set_nonblocking(true).unwrap();
    assert!(hidden.accept().is_err(), "a connection reached the host");

    // The launcher, its egress helper, the init and the forwarder, while the program
    // runs; none once the launcher is killed.
    let marker = account.display().to_string();
    assert!(wait_for(|| launched_with(&marker) == 0));
    let mut child = sandboxed(
        &python,
        &["-I", "-c", "import time; time.sleep(30)"],
        &engine,
        &account,
    )
    .spawn()
    .unwrap();
    assert!(
        wait_for(|| launched_with(&marker) >= 4),
        "{}",
        launched_with(&marker)
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        wait_for(|| launched_with(&marker) == 0),
        "{} left",
        launched_with(&marker)
    );
}

/// The forwarded ports share nothing with the proxy: with every connection the proxy
/// lets wait taken (and more in its backlog), the forwarded model server still answers
/// at once, through the namespace's real listener.
#[test]
fn a_full_proxy_never_delays_a_forwarded_port() {
    use std::io::Write;
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    if let Err(reason) = orcharness_kernel_sandbox::loopback_status() {
        orcharness_kernel_sandbox::testing::skip(reason);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    let forwarded = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = forwarded.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in forwarded.incoming().flatten() {
            let _ = stream.write_all(b"pong");
        }
    });
    let python = python().unwrap();
    let mut engine = orcharness_kernel_sandbox::EngineSandbox::default()
        .profile(&python, std::slice::from_ref(&account));
    engine.services = Services::EngineLoopback;
    engine.loopback_ports = vec![port];
    // 64 connections that never finish their CONNECT fill the proxy; 16 more wait in
    // its backlog; one more is then not even read.
    let code = format!(
        "import os, socket, time\n\
         proxy = ('127.0.0.1', int(os.environ['HTTPS_PROXY'].rsplit(':', 1)[1]))\n\
         held = [socket.create_connection(proxy, 5) for _ in range(80)]\n\
         time.sleep(0.3)\n\
         late = socket.create_connection(proxy, 5)\n\
         late.sendall(b'GET / HTTP/1.1\\r\\n\\r\\n')\n\
         late.settimeout(0.3)\n\
         try:\n    full = late.recv(1) == b''\nexcept socket.timeout:\n    full = True\n\
         started = time.monotonic()\n\
         stream = socket.create_connection(('127.0.0.1', {port}), 5)\n\
         stream.settimeout(5)\n\
         got = b''\n\
         while len(got) < 4:\n    chunk = stream.recv(4)\n    if not chunk:\n        break\n    got += chunk\n\
         print(full, got.decode() or 'closed', time.monotonic() - started < 1)"
    );
    let answer = run_python(&code, &engine, &account);
    assert_eq!(answer, "True pong True");
}

/// A ^C sent to the caller's process group reaches the program, which may carry on:
/// its egress helper, out of that group, still serves it afterwards.
#[test]
fn an_interrupt_to_the_launchers_group_leaves_the_egress_helper_running() {
    use std::io::{BufRead, Write};
    use std::os::unix::process::CommandExt;
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    if let Err(reason) = orcharness_kernel_sandbox::loopback_status() {
        orcharness_kernel_sandbox::testing::skip(reason);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    let forwarded = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = forwarded.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = forwarded.accept().unwrap();
        stream.write_all(b"pong").unwrap();
    });
    let python = python().unwrap();
    let mut engine = orcharness_kernel_sandbox::EngineSandbox::default()
        .profile(&python, std::slice::from_ref(&account));
    engine.services = Services::EngineLoopback;
    engine.loopback_ports = vec![port];
    let code = format!(
        "import signal, socket, time\ngot = []\nsignal.signal(signal.SIGINT, lambda *a: got.append(1))\n\
         print('ready', flush=True)\nwhile not got:\n    time.sleep(0.05)\ntime.sleep(0.3)\n\
         try:\n    s = socket.create_connection(('127.0.0.1', {port}), 5)\n    \
         print(s.recv(4).decode() or 'closed', flush=True)\n\
         except OSError as e:\n    print(e, flush=True)"
    );
    let mut child = sandboxed(&python, &["-I", "-c", &code], &engine, &account)
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    // Its lines, read on a thread: a wait that never ends fails the test instead.
    let out = std::io::BufReader::new(child.stdout.take().unwrap());
    let (lines_tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                return;
            }
        }
    });
    let group = child.id() as libc::pid_t;
    let next = || lines.recv_timeout(Duration::from_secs(10)).ok();
    let ready = next();
    if ready.is_some() {
        // SAFETY: plain syscall on the group our own child leads.
        unsafe { libc::killpg(group, libc::SIGINT) };
    }
    let answer = next();
    if answer.as_deref() != Some("pong") {
        // SAFETY: plain syscall on the group our own child leads.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        let _ = child.wait();
        panic!("ready: {ready:?}, then: {answer:?}");
    }
    assert!(child.wait().unwrap().success());
    server.join().unwrap();
}

/// A launch whose setup fails after its egress helpers started (a protected path
/// that cannot be bound) still reaps both, the CONNECT lane's and the forwarded
/// ports' (one port forwarded): nothing is left for its parent's reaper.
#[test]
fn a_launch_that_fails_its_setup_reaps_its_egress_helper() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    if let Err(reason) = orcharness_kernel_sandbox::loopback_status() {
        orcharness_kernel_sandbox::testing::skip(reason);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    std::fs::create_dir_all(&account).unwrap();
    let python = python().unwrap();
    let mut engine = orcharness_kernel_sandbox::EngineSandbox::default()
        .profile(&python, std::slice::from_ref(&account));
    engine.services = Services::EngineLoopback;
    // Both lanes, so both helpers are forked before the failing mount.
    engine.loopback_ports = vec![9];
    let launch = sandboxed(&python, &["-I", "-c", "pass"], &engine, &account);
    let mut args: Vec<String> = launch
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let end = args.iter().position(|a| a == "--").unwrap();
    let missing = dir.path().join("missing").display().to_string();
    args.splice(end..end, ["--protect".to_owned(), missing]);
    let mut env = serde_json::Map::new();
    for (key, value) in launch.get_envs() {
        if let Some(value) = value {
            env.insert(
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned().into(),
            );
        }
    }
    let spec = serde_json::json!({
        "program": launch.get_program().to_string_lossy(),
        "args": args,
        "env": env,
    });
    // A subreaper of its own (checked, or the test fails): an orphaned helper would
    // come back to it as a child.
    let reaper = "import ctypes, json, os, subprocess, sys, time\n\
        libc = ctypes.CDLL(None, use_errno=True)\n\
        flag = ctypes.c_int(0)\n\
        if libc.prctl(36, 1, 0, 0, 0) != 0 or libc.prctl(37, ctypes.byref(flag), 0, 0, 0) != 0 \
        or flag.value != 1:\n    sys.exit('PR_SET_CHILD_SUBREAPER refused: %d' % ctypes.get_errno())\n\
        spec = json.loads(sys.argv[1])\n\
        env = dict(os.environ, **spec['env'])\n\
        run = subprocess.run([spec['program']] + spec['args'], env=env, \
        stderr=subprocess.PIPE, text=True)\n\
        time.sleep(0.5)\n\
        left = 0\n\
        while True:\n    try:\n        pid, _ = os.waitpid(-1, os.WNOHANG)\n    \
        except ChildProcessError:\n        break\n    if pid == 0:\n        left += 1\n        \
        break\n    left += 1\n\
        print(json.dumps({'code': run.returncode, 'left': left, 'stderr': run.stderr}))";
    let output = Command::new(&python)
        .args(["-I", "-c", reaper, &spec.to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // The launcher failed on the protected path, which it binds after forking the
    // helper (`run`): a failure before the fork would name something else.
    let stderr = answer["stderr"].as_str().unwrap();
    assert!(
        stderr.contains("protected path") && stderr.contains("missing"),
        "{stderr}"
    );
    assert_eq!(
        (answer["code"].as_i64(), answer["left"].as_i64()),
        (Some(125), Some(0)),
        "{stderr}"
    );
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

/// A fake home under the temporary folder (a hidden root), with a project, the task's
/// worktree beside it, and a secret store, a secret file and a store nested in a
/// readable folder.
struct FakeHome {
    home: PathBuf,
    worktree: PathBuf,
}

impl FakeHome {
    /// Filled in the child's `HOME` (`testing::run_with_home`): only the user's home may
    /// be read around the denied paths it holds.
    fn new(home: PathBuf) -> Self {
        let worktree = home.join("lab/task");
        for folder in [
            "lab/task",
            "lab/other",
            ".ssh",
            ".config/gh",
            ".config/tool",
        ] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        for (file, text) in [
            ("lab/other/README.md", "other project"),
            (".ssh/id_ed25519", "key"),
            (".config/gh/hosts.yml", "token"),
            (".config/tool/settings", "plain"),
            (".netrc", "password"),
        ] {
            std::fs::write(home.join(file), text).unwrap();
        }
        FakeHome { home, worktree }
    }

    /// The kernel's profile with this home readable and its secrets denied.
    fn profile(&self) -> SandboxProfile {
        let mut profile = profile(&[&self.worktree], Services::None);
        profile.readable = vec![self.home.clone()];
        // As a task's kernel: the home is no denied root, its secret stores are.
        profile.denied.retain(|root| root != &self.home);
        profile
            .denied
            .extend([".ssh", ".config/gh", ".netrc"].map(|s| self.home.join(s)));
        profile
    }
}

#[test]
fn a_readable_home_is_read_not_written_and_its_secret_stores_stay_unreadable() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let Some(home) = orcharness_kernel_sandbox::testing::child_home() else {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        orcharness_kernel_sandbox::testing::run_with_home(
            "a_readable_home_is_read_not_written_and_its_secret_stores_stay_unreadable",
            &root.join("home"),
        );
        return;
    };
    let fake = FakeHome::new(home);
    let home = fake.home.display().to_string();
    let code = format!(
        "{TRY}h = {home:?}\n\
         r = dict(\n\
         home=sorted(os.listdir(h)),\n\
         other=open(h + '/lab/other/README.md').read(),\n\
         tool=open(h + '/.config/tool/settings').read(),\n\
         write_other=attempt(lambda: open(h + '/lab/other/new.txt', 'w')),\n\
         write_home=attempt(lambda: open(h + '/new.txt', 'w')),\n\
         write_task=attempt(lambda: open('made.txt', 'w').write('ok')),\n\
         ssh_list=os.listdir(h + '/.ssh'),\n\
         ssh=attempt(lambda: open(h + '/.ssh/id_ed25519').read()),\n\
         gh=attempt(lambda: open(h + '/.config/gh/hosts.yml').read()),\n\
         netrc=attempt(lambda: open(h + '/.netrc').read()),\n\
         )\n\
         print(sorted(r.items()))",
    );
    let answer = run_python(&code, &fake.profile(), &fake.worktree);
    // With namespaces a denied folder is an empty tmpfs: no name in it; the denied file
    // is refused by Landlock.
    assert_eq!(
        answer,
        "[('gh', 'ENOENT'), ('home', ['.config', '.netrc', '.ssh', 'lab']), \
         ('netrc', 'EACCES'), ('other', 'other project'), ('ssh', 'ENOENT'), \
         ('ssh_list', []), ('tool', 'plain'), ('write_home', 'EACCES'), \
         ('write_other', 'EACCES'), ('write_task', 'ok')]"
    );
    assert!(!fake.home.join("lab/other/new.txt").exists());
    assert_eq!(
        std::fs::read_to_string(fake.worktree.join("made.txt")).unwrap(),
        "ok"
    );
}

/// A denied link is denied where it is named too: when a sign-in replaces it with a
/// regular file during the launch, the new file stays unreadable, while the rest of its
/// folder is read.
#[test]
fn a_hidden_link_replaced_by_a_file_during_the_launch_stays_unreadable() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let Some(home) = orcharness_kernel_sandbox::testing::child_home() else {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        orcharness_kernel_sandbox::testing::run_with_home(
            "a_hidden_link_replaced_by_a_file_during_the_launch_stays_unreadable",
            &root.join("home"),
        );
        return;
    };
    let fake = FakeHome::new(home);
    let codex = fake.home.join(".codex");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::create_dir_all(fake.home.join("tokens")).unwrap();
    std::fs::write(fake.home.join("tokens/codex.json"), "old token").unwrap();
    std::fs::write(codex.join("config.toml"), "plain").unwrap();
    std::os::unix::fs::symlink("../tokens/codex.json", codex.join("auth.json")).unwrap();
    let mut profile = fake.profile();
    profile.denied.push(codex.join("auth.json"));
    let code = format!(
        "{TRY}import time\nc = {codex:?}\n\
         config = open(c + '/config.toml').read()\n\
         print('ready', flush=True)\n\
         deadline = time.monotonic() + 20\n\
         while not os.path.exists('go') and time.monotonic() < deadline:\n    time.sleep(0.05)\n\
         assert os.path.exists('go'), 'the parent never replaced the protected link'\n\
         print(config, attempt(lambda: open(c + '/auth.json').read()))",
        codex = codex.display().to_string(),
    );
    let mut child = sandboxed(
        &python().unwrap(),
        &["-I", "-c", &code],
        &profile,
        &fake.worktree,
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    std::io::BufRead::read_line(&mut stdout, &mut ready).unwrap();
    assert_eq!(ready.trim(), "ready");
    // A sign-in that writes the file in place of the link, once the launch is made.
    std::fs::remove_file(codex.join("auth.json")).unwrap();
    std::fs::write(codex.join("auth.json"), "new token").unwrap();
    std::fs::write(fake.worktree.join("go"), "").unwrap();
    let mut answer = String::new();
    std::io::Read::read_to_string(&mut stdout, &mut answer).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        matches!(answer.trim(), "plain EACCES" | "plain ENOENT"),
        "{answer}"
    );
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
        Err(orcharness_kernel_sandbox::SandboxError::Unsupported(_))
    ));
}

/// A worktree, a scratch folder for the signals between a test and its program, and
/// the registry of `sandbox.linux_absent_guard`, outside both (no kernel reaches it).
struct Absent {
    _dir: tempfile::TempDir,
    worktree: PathBuf,
    scratch: PathBuf,
    registry: PathBuf,
}

impl Absent {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let registry = dir.path().join("data/scratch/.sandbox-placeholders");
        Self {
            _dir: dir,
            worktree,
            scratch,
            registry,
        }
    }

    /// The default policy's protected paths, none of them present; the guard on or off.
    fn profile(&self, guard: bool) -> SandboxProfile {
        let mut profile = profile(&[&self.worktree, &self.scratch], Services::None);
        profile.write_denied = [".env", ".github", "Cargo.lock", "bun.lock"]
            .map(|p| self.worktree.join(p))
            .into();
        profile.linux_absent_guard = guard.then(|| self.registry.clone());
        profile
    }

    /// `sh -c script` in the worktree, `$SCRATCH` set, started and not waited for.
    fn spawn(&self, guard: bool, script: &str) -> std::process::Child {
        sandboxed(
            Path::new("/bin/sh"),
            &["-c", script],
            &self.profile(guard),
            &self.worktree,
        )
        .env("SCRATCH", &self.scratch)
        .spawn()
        .unwrap()
    }

    #[track_caller]
    fn wait_for(&self, name: &str) {
        let start = Instant::now();
        while !self.scratch.join(name).exists() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the program did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn go(&self) {
        std::fs::write(self.scratch.join("go"), "").unwrap();
    }

    /// The registry's records, the lock aside.
    fn records(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.registry) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "lock")
            .collect();
        names.sort();
        names
    }

    /// Which of the protected paths exist in the worktree.
    fn present(&self) -> Vec<&'static str> {
        [".env", ".github", "Cargo.lock", "bun.lock"]
            .into_iter()
            .filter(|p| std::fs::symlink_metadata(self.worktree.join(p)).is_ok())
            .collect()
    }
}

/// Waits for `go` in `$SCRATCH` after saying `ready` there, at most 30 s.
const READY_THEN_GO: &str = "echo > \"$SCRATCH/ready\"; i=0; while [ ! -e \"$SCRATCH/go\" ]; do \
                             sleep 0.05; i=$((i+1)); [ $i -gt 600 ] && exit 4; done; :";

/// `sandbox.linux_absent_guard`: a protected path absent at launch cannot be created,
/// written, renamed onto or linked onto, as a file or as a folder, while its folder stays
/// writable; each attempt passes on a fresh twin without the guard. After a normal end
/// nothing is left in the worktree, nor in the registry.
#[test]
fn under_the_absent_guard_an_absent_protected_path_cannot_be_created() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let attempts = [
        ("open(.env, w)", "open('.env', 'w').write('x')"),
        (
            "O_CREAT|O_EXCL",
            "os.close(os.open('.env', os.O_CREAT | os.O_WRONLY | os.O_EXCL))",
        ),
        (
            "rename",
            "open('t', 'w').write('t'); os.rename('t', '.env')",
        ),
        ("link", "open('t', 'w').write('t'); os.link('t', '.env')"),
        ("mkdir", "os.mkdir('.github')"),
        ("makedirs", "os.makedirs('.github/workflows')"),
        ("append", "open('Cargo.lock', 'a').write('x')"),
    ];
    let fixture = Absent::new();
    let code = format!(
        "{TRY}print(*[attempt(lambda: exec(c)) for c in {:?}])",
        attempts.map(|(_, code)| code)
    );
    let answer = run_python(&code, &fixture.profile(true), &fixture.worktree);
    assert_eq!(
        answer, "EROFS EEXIST EBUSY EEXIST EEXIST ENOTDIR EROFS",
        "{answer}"
    );
    // The folder stays writable for any other name.
    let others = format!(
        "{TRY}print(attempt(lambda: open('ok.txt', 'w').write('ok')), \
         attempt(lambda: open('.env.local', 'w').write('ok')), \
         attempt(lambda: os.rename('ok.txt', 'moved.txt')), attempt(lambda: os.mkdir('sub')))"
    );
    let answer = run_python(&others, &fixture.profile(true), &fixture.worktree);
    assert_eq!(answer, "ok ok ok ok", "{answer}");
    assert!(fixture.present().is_empty(), "{:?}", fixture.present());
    assert!(fixture.records().is_empty(), "{:?}", fixture.records());
    for (label, attempt) in attempts {
        let twin = Absent::new();
        let code = format!("{TRY}print(attempt(lambda: exec({attempt:?})))");
        let answer = run_python(&code, &twin.profile(false), &twin.worktree);
        assert_eq!(answer, "ok", "control without the flag: {label}");
    }
}

/// A launcher killed (`kill -9`) cannot clean up: its placeholders stay, empty, in the
/// worktree. The next launch with the guard removes them before making its own, and a
/// normal end of that one leaves nothing.
#[test]
fn a_killed_launchers_placeholders_are_removed_by_the_next_launch() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let fixture = Absent::new();
    let mut child = fixture.spawn(true, READY_THEN_GO);
    fixture.wait_for("ready");
    assert_eq!(
        fixture.present(),
        [".env", ".github", "Cargo.lock", "bun.lock"]
    );
    assert_eq!(std::fs::read(fixture.worktree.join(".env")).unwrap(), b"");
    child.kill().unwrap();
    child.wait().unwrap();
    // Left behind: what a user sees after a crash, until the next launch.
    assert_eq!(fixture.present().len(), 4);
    assert_eq!(fixture.records().len(), 1, "{:?}", fixture.records());
    let answer = run_python(
        &format!("{TRY}print(attempt(lambda: open('.env', 'w')), os.path.getsize('.env'))"),
        &fixture.profile(true),
        &fixture.worktree,
    );
    assert_eq!(answer, "EROFS 0");
    assert!(fixture.present().is_empty(), "{:?}", fixture.present());
    assert!(fixture.records().is_empty(), "{:?}", fixture.records());
}

/// A placeholder someone filled meanwhile is theirs: never removed, with its content,
/// neither at the end of the launch that made it nor by the next launch after a kill.
#[test]
fn a_placeholder_filled_meanwhile_is_left_with_its_content() {
    if !landlock_or_skip() || python().is_none() {
        return;
    }
    let fixture = Absent::new();
    let mut child = fixture.spawn(true, READY_THEN_GO);
    fixture.wait_for("ready");
    // On the host, as the user or a tool would.
    std::fs::write(fixture.worktree.join(".env"), "USER=1\n").unwrap();
    fixture.go();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        std::fs::read_to_string(fixture.worktree.join(".env")).unwrap(),
        "USER=1\n"
    );
    assert_eq!(fixture.present(), [".env"]);
    assert!(fixture.records().is_empty());

    std::fs::remove_file(fixture.scratch.join("ready")).unwrap();
    std::fs::remove_file(fixture.scratch.join("go")).unwrap();
    let mut child = fixture.spawn(true, READY_THEN_GO);
    fixture.wait_for("ready");
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::write(fixture.worktree.join("Cargo.lock"), "lock\n").unwrap();
    // The next launch removes the empty leftovers only, and holds the filled one.
    let answer = run_python(
        &format!("{TRY}print(attempt(lambda: open('Cargo.lock', 'a').write('x')))"),
        &fixture.profile(true),
        &fixture.worktree,
    );
    assert_eq!(answer, "EROFS");
    assert_eq!(fixture.present(), [".env", "Cargo.lock"]);
    assert_eq!(
        std::fs::read_to_string(fixture.worktree.join("Cargo.lock")).unwrap(),
        "lock\n"
    );
    assert!(fixture.records().is_empty());
}

/// Two launches on one worktree (a kernel and a background job's): the second finds the
/// first's placeholders and holds them as existing; the end of the first keeps them for
/// the second, and the end of the second removes them.
#[test]
fn the_end_of_one_launch_keeps_the_placeholders_another_holds() {
    if !landlock_or_skip() {
        return;
    }
    let fixture = Absent::new();
    let mut first = fixture.spawn(true, READY_THEN_GO);
    fixture.wait_for("ready");
    let second_script = "echo > \"$SCRATCH/second\"; i=0; while [ ! -e \"$SCRATCH/again\" ]; do \
                         sleep 0.05; i=$((i+1)); [ $i -gt 600 ] && exit 4; done; \
                         if echo x > .env; then exit 3; fi; :";
    let mut second = fixture.spawn(true, second_script);
    fixture.wait_for("second");
    fixture.go();
    assert!(first.wait().unwrap().success());
    assert_eq!(fixture.present().len(), 4, "{:?}", fixture.present());
    std::fs::write(fixture.scratch.join("again"), "").unwrap();
    let status = second.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(fixture.present().is_empty(), "{:?}", fixture.present());
    assert!(fixture.records().is_empty(), "{:?}", fixture.records());
}

/// Known defect, documented: a placeholder removed on the host (`rm`, `git clean`,
/// `git stash -u`) takes its mount with it in the running sandbox, which can then create
/// the path. Linux detaches a mount whose file another namespace unlinks (since 3.18).
#[test]
fn known_defect_a_placeholder_removed_on_the_host_lifts_the_protection() {
    if !landlock_or_skip() {
        return;
    }
    let fixture = Absent::new();
    let script =
        format!("if echo early > .env; then exit 3; fi; {READY_THEN_GO}; echo planted > .env");
    let mut child = fixture.spawn(true, &script);
    fixture.wait_for("ready");
    std::fs::remove_file(fixture.worktree.join(".env")).unwrap();
    fixture.go();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    // Not the placeholder any more: left as the cell wrote it.
    assert_eq!(
        std::fs::read_to_string(fixture.worktree.join(".env")).unwrap(),
        "planted\n"
    );
}

/// Known defect, documented: while the kernel runs, the placeholders are files of the
/// worktree like any other. `git status` lists them, and `git add -A`, what a turn's
/// checkpoint runs, records them as new empty files, `.github` as a file.
#[test]
fn known_defect_git_sees_the_placeholders_while_the_kernel_runs() {
    if !landlock_and_git_or_skip() {
        return;
    }
    let fixture = Absent::new();
    let git = |args: &[&str]| {
        let output = git_env(&mut Command::new("git"), &fixture.scratch)
            .args(args)
            .current_dir(&fixture.worktree)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    git(&["init", "-q", "--template="]);
    std::fs::write(fixture.worktree.join("a.txt"), "a").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-qm", "a"]);
    let mut child = fixture.spawn(true, READY_THEN_GO);
    fixture.wait_for("ready");
    let status = git(&["status", "--porcelain", "--untracked-files=all"]);
    for name in [".env", ".github", "Cargo.lock", "bun.lock"] {
        assert!(status.contains(&format!("?? {name}\n")), "{status}");
    }
    git(&["add", "-A"]);
    let staged = git(&["diff", "--cached", "--name-only"]);
    assert_eq!(staged, ".env\n.github\nCargo.lock\nbun.lock\n");
    git(&["reset", "-q"]);
    fixture.go();
    assert!(child.wait().unwrap().success());
    assert_eq!(git(&["status", "--porcelain", "--untracked-files=all"]), "");
}
