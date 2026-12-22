//! Boundaries of the Windows backend, with real processes. PowerShell is the
//! probe because `cmd` also fails on any path whose parents it cannot read,
//! which would pass for a refusal.
#![cfg(windows)]
use orcharness_kernel_sandbox::{command, set_home, unconfined_command, SandboxProfile, Services};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
const CURL: &str = r"C:\Windows\System32\curl.exe";

fn profile(writable: &[&Path], readable: &[&Path], services: Services) -> SandboxProfile {
    SandboxProfile {
        writable: writable.iter().map(|p| p.to_path_buf()).collect(),
        writable_siblings: Vec::new(),
        write_denied: Vec::new(),
        git_protected: Vec::new(),
        windows_guard: false,
        linux_absent_guard: None,
        readable: readable.iter().map(|p| p.to_path_buf()).collect(),
        denied: Vec::new(),
        services,
        loopback_ports: Vec::new(),
        local: None,
    }
}

fn sandboxed(program: &str, args: &[&str], profile: &SandboxProfile, cwd: &Path) -> Command {
    let mut command = command(Path::new(program), args, profile).unwrap();
    command.current_dir(cwd).stdin(Stdio::null());
    command
}

fn powershell(script: &str, profile: &SandboxProfile, cwd: &Path) -> Output {
    sandboxed(
        POWERSHELL,
        &["-NoProfile", "-Command", script],
        profile,
        cwd,
    )
    .output()
    .unwrap()
}

struct Layout {
    _root: tempfile::TempDir,
    task: PathBuf,
    shared: PathBuf,
    outside: PathBuf,
}

fn layout() -> Layout {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_path_buf();
    let (task, shared, outside) = (path.join("task"), path.join("shared"), path.join("outside"));
    for dir in [&task, &shared, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(shared.join("read.txt"), "readable").unwrap();
    std::fs::write(outside.join("secret.txt"), "secret").unwrap();
    Layout {
        _root: root,
        task,
        shared,
        outside,
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn read_grants_distinguish_case_sensitive_directories() {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FileCaseSensitiveInfo, SetFileInformationByHandle, FILE_ADD_SUBDIRECTORY,
        FILE_CASE_SENSITIVE_INFO, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_WRITE_ATTRIBUTES,
    };

    let dirs = layout();
    let sibling = dirs._root.path().join("sibling");
    let repos = dirs._root.path().join("repos");
    std::fs::create_dir(&sibling).unwrap();
    std::fs::create_dir(&repos).unwrap();
    let directory = std::fs::OpenOptions::new()
        .access_mode(FILE_ADD_SUBDIRECTORY | FILE_DELETE_CHILD | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&repos)
        .unwrap();
    let info = FILE_CASE_SENSITIVE_INFO { Flags: 1 };
    // SAFETY: the directory handle and the input buffer live until the call returns.
    let enabled = unsafe {
        SetFileInformationByHandle(
            directory.as_raw_handle(),
            FileCaseSensitiveInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    if enabled == 0 {
        orcharness_kernel_sandbox::testing::skip(format!(
            "case-sensitive directories unavailable: {}",
            std::io::Error::last_os_error()
        ));
        return;
    }

    let roots = [repos.join("Repo"), repos.join("repo")];
    for (index, root) in roots.iter().enumerate() {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("fixture.txt"), index.to_string()).unwrap();
    }
    // Build both commands first so both read grants are in place when either runs.
    let commands = [&dirs.task, &sibling]
        .into_iter()
        .enumerate()
        .map(|(index, work)| {
            let own = roots[index].join("fixture.txt");
            let peer = roots[1 - index].join("fixture.txt");
            let script = format!(
                "Write-Output ([IO.File]::ReadAllText('{own}')); \
             try {{ [IO.File]::ReadAllText('{peer}') }} catch {{ 'denied' }}",
                own = own.display(),
                peer = peer.display(),
            );
            sandboxed(
                POWERSHELL,
                &["-NoProfile", "-Command", &script],
                &profile(&[work], &[&roots[index]], Services::None),
                work,
            )
        })
        .collect::<Vec<_>>();
    for (index, mut child) in commands.into_iter().enumerate() {
        let output = child.output().unwrap();
        let out = text(&output);
        assert!(output.status.success(), "{out}");
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            [index.to_string(), "denied".to_owned()]
        );
    }
}

#[test]
fn a_child_reaches_its_paths_and_nothing_else() {
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[&dirs.shared], Services::None);
    let script = format!(
        "[IO.File]::WriteAllText('{task}\\written.txt','ok'); \
         'read=' + [IO.File]::ReadAllText('{shared}\\read.txt'); \
         try {{ [IO.File]::ReadAllText('{outside}\\secret.txt'); 'LEAK' }} catch {{ 'denied-read' }}; \
         try {{ [IO.File]::WriteAllText('{shared}\\w.txt','x'); 'LEAK' }} catch {{ 'denied-readonly' }}; \
         try {{ [IO.File]::WriteAllText('{outside}\\w.txt','x'); 'LEAK' }} catch {{ 'denied-write' }}",
        task = dirs.task.display(),
        shared = dirs.shared.display(),
        outside = dirs.outside.display(),
    );
    let output = powershell(&script, &profile, &dirs.task);
    let out = text(&output);
    assert!(output.status.success(), "{out}");
    assert!(out.contains("read=readable"), "{out}");
    assert!(out.contains("denied-read"), "{out}");
    assert!(out.contains("denied-readonly"), "{out}");
    assert!(out.contains("denied-write"), "{out}");
    assert!(!out.contains("LEAK"), "{out}");
    assert_eq!(
        std::fs::read_to_string(dirs.task.join("written.txt")).unwrap(),
        "ok"
    );
    assert!(!dirs.outside.join("w.txt").exists());
}

/// The protected paths of a policy: taken back from the child's capability by their
/// DACL, not from the user. A path absent when the child starts has no DACL to carry
/// the refusal, and stays creatable: the gap written in AGENTS.md.
///
/// The probes are .NET calls: PowerShell's `Remove-Item` and `Rename-Item` fail in an
/// AppContainer whatever the DACL says, which would pass for a refusal.
#[test]
fn paths_denied_to_writes_stay_read_only_for_the_child_only() {
    let dirs = layout();
    let task = &dirs.task;
    std::fs::create_dir_all(task.join(".github").join("workflows")).unwrap();
    std::fs::write(task.join("Cargo.lock"), "lock").unwrap();
    std::fs::write(task.join(".github").join("workflows").join("ci.yml"), "ci").unwrap();
    let mut profile = profile(&[task], &[], Services::None);
    profile.write_denied = [".github", "Cargo.lock", ".env"]
        .map(|p| task.join(p))
        .into();
    let script = format!(
        "$t = '{task}'; \
         try {{ [IO.File]::AppendAllText(\"$t\\Cargo.lock\",'x'); 'LEAK-append' }} catch {{ 'denied' }}; \
         try {{ [IO.File]::WriteAllText(\"$t\\Cargo.lock\",'x'); 'LEAK-rewrite' }} catch {{ 'denied' }}; \
         [IO.File]::Delete(\"$t\\Cargo.lock\"); if (-not [IO.File]::Exists(\"$t\\Cargo.lock\")) {{ 'LEAK-delete' }}; \
         try {{ [IO.File]::Move(\"$t\\Cargo.lock\",\"$t\\moved\"); 'LEAK-rename' }} catch {{ 'denied' }}; \
         [IO.File]::WriteAllText(\"$t\\other.txt\",'o'); \
         try {{ [IO.File]::Replace(\"$t\\other.txt\",\"$t\\Cargo.lock\",$null); 'LEAK-replace' }} catch {{ 'denied' }}; \
         try {{ [IO.File]::WriteAllText(\"$t\\.github\\workflows\\ci.yml\",'x'); 'LEAK-nested' }} catch {{ 'denied' }}; \
         try {{ [IO.File]::WriteAllText(\"$t\\.github\\new.yml\",'x'); 'LEAK-create' }} catch {{ 'denied' }}; \
         try {{ [IO.File]::Delete(\"$t\\.github\\workflows\\ci.yml\") }} catch {{ }}; \
         if (-not [IO.File]::Exists(\"$t\\.github\\workflows\\ci.yml\")) {{ 'LEAK-nested-delete' }}; \
         try {{ [IO.Directory]::Move(\"$t\\.github\",\"$t\\gh\"); 'LEAK-folder' }} catch {{ 'denied' }}; \
         'read=' + [IO.File]::ReadAllText(\"$t\\Cargo.lock\"); \
         'nested=' + [IO.File]::ReadAllText(\"$t\\.github\\workflows\\ci.yml\"); \
         [IO.File]::WriteAllText(\"$t\\ok.txt\",'ok'); [IO.File]::Move(\"$t\\ok.txt\",\"$t\\ok2.txt\"); \
         [IO.File]::Delete(\"$t\\ok2.txt\"); [IO.Directory]::CreateDirectory(\"$t\\sub\") | Out-Null; \
         [IO.File]::WriteAllText(\"$t\\sub\\a.txt\",'a'); [IO.Directory]::Delete(\"$t\\sub\", $true); \
         if (-not ([IO.File]::Exists(\"$t\\ok.txt\") -or [IO.File]::Exists(\"$t\\ok2.txt\") -or [IO.Directory]::Exists(\"$t\\sub\"))) {{ 'ordinary' }}; \
         [IO.File]::WriteAllText(\"$t\\.env\",'A=1'); 'absent-created'",
        task = task.display(),
    );
    let out = text(&powershell(&script, &profile, task));
    assert!(!out.contains("LEAK"), "{out}");
    assert!(out.contains("read=lock"), "{out}");
    assert!(out.contains("nested=ci"), "{out}");
    assert!(out.contains("ordinary"), "{out}");
    assert!(out.contains("absent-created"), "{out}");
    assert_eq!(
        std::fs::read_to_string(task.join("Cargo.lock")).unwrap(),
        "lock"
    );
    // The user, and orcharness writing after a card, keep their rights.
    std::fs::write(task.join("Cargo.lock"), "user").unwrap();
    std::fs::write(task.join(".github").join("new.yml"), "user").unwrap();
}

/// `tempfile` puts `layout` under the profile, whose parents stay out of reach.
#[test]
fn git_works_in_a_folder_whose_parents_are_out_of_reach() {
    let Some(git) = orcharness_kernel_sandbox::resolve_program("git".as_ref()) else {
        return;
    };
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let run = |args: &[&str]| {
        let mut child = sandboxed(git.to_str().unwrap(), args, &profile, &dirs.task);
        set_home(&mut child, &dirs.task, &dirs.task);
        child.output().unwrap()
    };

    let plain = text(&run(&["status", "--short"]));
    assert!(plain.contains("not a git repository"), "{plain}");
    assert!(!plain.contains("failed to stat"), "{plain}");

    let init = Command::new(&git)
        .args(["init", "-q"])
        .current_dir(&dirs.task)
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", text(&init));
    let status = run(&["status", "--short"]);
    assert!(status.status.success(), "{}", text(&status));
}

/// Windows sets TEMP itself, under LOCALAPPDATA: `set_home` moves that folder,
/// and SQLite then fails on its first temporary file. Not PowerShell here: it
/// creates the folder as it starts, which would hide the defect.
#[test]
fn the_temporary_folder_of_a_child_exists() {
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let mut child = sandboxed(
        r"C:\Windows\System32\cmd.exe",
        &["/c", "echo %TEMP%"],
        &profile,
        Path::new(r"C:\Windows\System32"),
    );
    set_home(&mut child, &dirs.task, &dirs.task);
    let out = text(&child.output().unwrap());
    let temporary = Path::new(out.trim());
    assert!(temporary.starts_with(&dirs.task), "{out}");
    assert!(temporary.is_dir(), "{out}");
}

#[test]
fn the_git_setting_opens_no_parent() {
    let dirs = layout();
    let parent = dirs.task.parent().unwrap();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let script = format!(
        "try {{ [IO.Directory]::GetFiles('{}'); 'LEAK' }} catch {{ 'denied' }}; \
         try {{ [IO.File]::ReadAllText('{}\\read.txt'); 'LEAK' }} catch {{ 'denied' }}",
        parent.display(),
        dirs.shared.display(),
    );
    let mut child = sandboxed(
        POWERSHELL,
        &["-NoProfile", "-Command", &script],
        &profile,
        &dirs.task,
    );
    set_home(&mut child, &dirs.task, &dirs.task);
    let out = text(&child.output().unwrap());
    assert!(out.contains("denied") && !out.contains("LEAK"), "{out}");
}

#[test]
fn an_unconfined_child_keeps_the_rights_of_the_user() {
    let dirs = layout();
    let script = format!(
        "[IO.File]::ReadAllText('{}\\secret.txt')",
        dirs.outside.display()
    );
    let output = unconfined_command(
        Path::new(POWERSHELL),
        &["-NoProfile", "-Command", script.as_str()],
    )
    .unwrap()
    .stdin(Stdio::null())
    .output()
    .unwrap();
    let out = text(&output);
    assert!(output.status.success() && out.contains("secret"), "{out}");
}

#[test]
fn the_home_is_out_of_reach() {
    let dirs = layout();
    let home = orcharness_kernel_platform::home_dir().unwrap();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let script = format!(
        "try {{ [IO.Directory]::GetFiles('{}'); 'LEAK' }} catch {{ 'denied' }}",
        home.display()
    );
    let out = text(&powershell(&script, &profile, &dirs.task));
    assert!(out.contains("denied") && !out.contains("LEAK"), "{out}");
}

#[test]
fn a_kernel_has_no_network_not_even_the_loopback() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let url = format!("http://127.0.0.1:{port}/");
    for url in [url.as_str(), "http://1.1.1.1/"] {
        let status = sandboxed(CURL, &["-sS", "-m", "5", url], &profile, &dirs.task)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "{url}");
    }
}

#[test]
fn an_exit_code_comes_back_through_the_launcher() {
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let output = powershell("exit 7", &profile, &dirs.task);
    assert_eq!(output.status.code(), Some(7));
}

#[test]
fn stdin_and_stdout_are_inherited_pipes() {
    use std::io::Write;
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[], Services::None);
    let mut child = sandboxed(
        POWERSHELL,
        &[
            "-NoProfile",
            "-Command",
            "$input | ForEach-Object { $_ + '!' }",
        ],
        &profile,
        &dirs.task,
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    child.stdin.take().unwrap().write_all(b"bonjour\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(text(&output).contains("bonjour!"), "{}", text(&output));
}

/// A detached grandchild that appends to `file` until it is killed.
fn heartbeat(file: &Path) -> String {
    let script = file.with_extension("ps1");
    std::fs::write(
        &script,
        format!(
            "while ($true) {{ [IO.File]::AppendAllText('{}','x'); Start-Sleep -Milliseconds 50 }}",
            file.display()
        ),
    )
    .unwrap();
    format!(
        "[void][Diagnostics.Process]::Start('{POWERSHELL}','-NoProfile -ExecutionPolicy Bypass -File {}'); Start-Sleep 60",
        script.display()
    )
}

fn wait_for_beat(file: &Path) {
    for _ in 0..200 {
        if std::fs::metadata(file).is_ok_and(|m| m.len() > 0) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the subprocess never started");
}

fn assert_stopped(file: &Path) {
    std::thread::sleep(Duration::from_millis(500));
    let before = std::fs::metadata(file).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(std::fs::metadata(file).unwrap().len(), before);
}

#[test]
fn killing_the_launcher_kills_a_detached_grandchild() {
    let dirs = layout();
    let file = dirs.task.join("beat");
    let profile = profile(&[&dirs.task], &[], Services::None);
    let script = heartbeat(&file);
    let mut child = sandboxed(
        POWERSHELL,
        &["-NoProfile", "-Command", &script],
        &profile,
        &dirs.task,
    )
    .spawn()
    .unwrap();
    wait_for_beat(&file);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_stopped(&file);
}

#[test]
fn the_tree_dies_with_the_parent() {
    let dirs = layout();
    let file = dirs.task.join("beat");
    let profile = profile(&[&dirs.task], &[], Services::None);
    let script = heartbeat(&file);
    let wrapped = sandboxed(
        POWERSHELL,
        &["-NoProfile", "-Command", &script],
        &profile,
        &dirs.task,
    );
    // Same command, with a short-lived process as the parent to watch.
    let mut parent = Command::new(POWERSHELL)
        .args(["-NoProfile", "-Command", "Start-Sleep 60"])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let mut arguments: Vec<_> = wrapped.get_args().map(|a| a.to_owned()).collect();
    let flag = arguments.iter().position(|a| a == "--parent").unwrap();
    arguments[flag + 1] = parent.id().to_string().into();
    let mut launcher = Command::new(wrapped.get_program())
        .args(arguments)
        .current_dir(&dirs.task)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_beat(&file);
    parent.kill().unwrap();
    parent.wait().unwrap();
    assert!(launcher.wait().is_ok());
    assert_stopped(&file);
}

#[test]
#[ignore = "real network"]
fn an_engine_reaches_https() {
    let dirs = layout();
    let profile = profile(&[&dirs.task], &[], Services::Engine);
    let status = sandboxed(
        CURL,
        &["-sS", "-m", "15", "-o", "NUL", "https://api.anthropic.com"],
        &profile,
        &dirs.task,
    )
    .status()
    .unwrap();
    assert!(status.success());
}

/// Sub-agents of one engine share a container, and their launchers start in the
/// same instant: the profile must survive being created by several at once.
#[test]
fn children_of_one_container_can_start_at_the_same_moment() {
    for _ in 0..4 {
        let layout = layout();
        let task = layout.task.clone();
        let starts: Vec<_> = (0..8)
            .map(|_| {
                let task = task.clone();
                std::thread::spawn(move || {
                    let profile = profile(&[&task], &[], Services::None);
                    sandboxed(r"C:\Windows\System32\hostname.exe", &[], &profile, &task)
                        .output()
                        .unwrap()
                })
            })
            .collect();
        for start in starts {
            let output = start.join().unwrap();
            assert!(output.status.success(), "{}", text(&output));
        }
    }
}

// The `.git` rule under the experimental `sandbox.windows_guard`. Written on 29/11/2026
// from macOS, without a Windows machine: compiled for the Windows target, never run
// (docs/agents/windows.md). Each refusal is checked against a twin without the flag,
// so that a broken fixture cannot pass for the rule.

/// git on `PATH`, or the calling test is skipped.
#[track_caller]
fn git_or_skip() -> Option<PathBuf> {
    let git = orcharness_kernel_sandbox::resolve_program("git".as_ref());
    if git.is_none() {
        orcharness_kernel_sandbox::testing::skip("git missing from PATH");
    }
    git
}

/// `script` in PowerShell, stopped at the first failing cmdlet or .NET call (exit 1).
/// Native commands are checked by [`git`] instead: under `-ErrorAction Stop`, Windows
/// PowerShell turns any line they write on stderr into an error.
fn stopping(script: &str) -> String {
    format!(
        "$PSDefaultParameterValues = @{{'*:ErrorAction' = 'Stop'}}; \
         try {{ {script} }} catch {{ [Console]::Error.WriteLine($_); exit 1 }}"
    )
}

/// `git args`, in a [`stopping`] script, leaving with git's own exit code.
fn git(args: &str) -> String {
    format!("& $env:GIT {args}; if ($LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}; ")
}

/// A git fixture for the `.git` rule (`git_protected`), as `tests/linux.rs` has: the
/// worktree `root`, the kernel's `home`, and what the kernel only reads.
struct Repo {
    _dir: tempfile::TempDir,
    git: PathBuf,
    root: PathBuf,
    home: PathBuf,
    readable: Vec<PathBuf>,
}

impl Repo {
    fn new(git: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        Self {
            _dir: dir,
            git: git.to_path_buf(),
            root,
            home,
            readable: Vec::new(),
        }
    }

    fn identity(command: &mut Command) -> &mut Command {
        command
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "commit.gpgsign")
            .env("GIT_CONFIG_VALUE_0", "false")
    }

    /// git with the user's rights, as the host or the user's IDE runs it.
    #[track_caller]
    fn host_git(&self, cwd: &Path, args: &[&str]) {
        let output = Self::identity(&mut Command::new(&self.git))
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {}", text(&output));
    }

    /// A repository at the root with a commit and a hook: a folder worked in place.
    fn in_place(git: &Path) -> Self {
        let repo = Self::new(git);
        repo.host_git(&repo.root, &["init", "-q", "--template="]);
        std::fs::write(repo.root.join("a.txt"), "a").unwrap();
        repo.host_git(&repo.root, &["add", "a.txt"]);
        repo.host_git(&repo.root, &["commit", "-qm", "a"]);
        std::fs::create_dir_all(repo.root.join(".git").join("hooks")).unwrap();
        std::fs::write(
            repo.root.join(".git").join("hooks").join("existing"),
            "#!/bin/sh\n",
        )
        .unwrap();
        repo
    }

    /// A `.git` directory holding all four settings, not a repository git reads.
    fn settings(git: &Path) -> Self {
        let repo = Self::new(git);
        let dot_git = repo.root.join(".git");
        std::fs::create_dir_all(dot_git.join("hooks")).unwrap();
        std::fs::write(dot_git.join("hooks").join("existing"), "#!/bin/sh\n").unwrap();
        for name in ["config", "config.worktree", "commondir"] {
            std::fs::write(dot_git.join(name), "x\n").unwrap();
        }
        repo
    }

    /// A task's linked worktree, its `.git` a file naming the project's git directory.
    fn linked(git: &Path) -> Self {
        let mut repo = Self::new(git);
        std::fs::remove_dir(&repo.root).unwrap();
        let project = repo.home.parent().unwrap().join("project");
        std::fs::create_dir_all(&project).unwrap();
        repo.host_git(&project, &["init", "-q", "--template="]);
        std::fs::write(project.join("a.txt"), "a").unwrap();
        repo.host_git(&project, &["add", "a.txt"]);
        repo.host_git(&project, &["commit", "-qm", "a"]);
        let path = repo.root.to_str().unwrap().to_owned();
        repo.host_git(&project, &["worktree", "add", "-q", "--detach", &path]);
        repo.readable = vec![project.join(".git")];
        repo
    }

    /// The kernel's profile of this worktree: `git_protected` is always given, as the
    /// harness gives it by default; `guard` is the flag.
    fn profile(&self, guard: bool) -> SandboxProfile {
        let readable: Vec<&Path> = self.readable.iter().map(PathBuf::as_path).collect();
        let mut profile = profile(&[&self.root, &self.home], &readable, Services::None);
        profile.git_protected = vec![self.root.clone()];
        profile.windows_guard = guard;
        profile
    }

    fn run(&self, profile: &SandboxProfile, script: &str) -> Output {
        let script = stopping(script);
        let mut child = sandboxed(
            POWERSHELL,
            &["-NoProfile", "-Command", &script],
            profile,
            &self.root,
        );
        set_home(&mut child, &self.home, &self.home);
        Self::identity(&mut child)
            .env("ROOT", &self.root)
            .env("GIT", &self.git)
            .output()
            .unwrap()
    }

    fn ps(&self, guard: bool, script: &str) -> Output {
        self.run(&self.profile(guard), script)
    }

    /// The kind of `.git`, its text when a file, and the four settings beneath it
    /// (their kind and text, hooks listed), links not followed.
    fn guarded(&self) -> Vec<String> {
        let dot_git = self.root.join(".git");
        let describe = |path: &Path| match std::fs::symlink_metadata(path) {
            Err(_) => "absent".to_owned(),
            Ok(m) if m.is_symlink() => format!("link {:?}", std::fs::read_link(path).ok()),
            Ok(m) if m.is_file() => format!("file {:?}", std::fs::read_to_string(path).ok()),
            Ok(_) => {
                let mut names: Vec<_> = std::fs::read_dir(path)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                names.sort();
                format!("folder {names:?}")
            }
        };
        let entry = match describe(&dot_git) {
            kind if kind.starts_with("folder") => "folder".to_owned(),
            kind => kind,
        };
        let mut state = vec![format!("root {}", self.root.is_dir()), entry];
        for name in ["config", "config.worktree", "commondir", "hooks"] {
            state.push(describe(&dot_git.join(name)));
        }
        state.push(describe(&dot_git.join("hooks").join("existing")));
        state
    }

    /// The DACLs, as SDDL read with the user's rights, of the root, `.git` and what lies
    /// in reach of the rule.
    fn acls(&self) -> String {
        let dot_git = self.root.join(".git");
        let paths = [
            self.root.clone(),
            dot_git.clone(),
            dot_git.join("config"),
            dot_git.join("hooks"),
            dot_git.join("hooks").join("existing"),
            dot_git.join("index"),
        ];
        let list = paths
            .iter()
            .filter(|path| path.exists())
            .map(|path| format!("'{}'", path.display()))
            .collect::<Vec<_>>()
            .join(",");
        let script =
            format!("foreach ($p in @({list})) {{ $p + ' ' + (Get-Acl -LiteralPath $p).Sddl }}");
        let output = Command::new(POWERSHELL)
            .args(["-NoProfile", "-Command", &script])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

/// `script` refused under the flag, the guarded entries untouched, and run whole on
/// a fresh twin without it: a refusal the rule alone explains.
#[track_caller]
fn refused_by_the_guard(make: &dyn Fn() -> Repo, script: &str) {
    let repo = make();
    let before = repo.guarded();
    let output = repo.ps(true, script);
    assert!(
        !output.status.success(),
        "accepted under the rule: {script}"
    );
    assert_eq!(repo.guarded(), before, "{script}");
    let twin = make();
    let control = twin.ps(false, script);
    assert!(
        control.status.success(),
        "control without the flag: {script} {}",
        text(&control)
    );
}

#[track_caller]
fn allowed_under_the_guard(repo: &Repo, script: &str) {
    let output = repo.ps(true, script);
    assert!(
        output.status.success(),
        "under the rule: {script} {}",
        text(&output)
    );
}

/// The worktree's `.git` under `sandbox.windows_guard`, as Linux holds it: what exists
/// at launch. In place, the four settings cannot be changed and `.git` cannot be moved
/// or removed while a cell commits; in a linked worktree, the `.git` file cannot be
/// rewritten nor replaced. What is not covered (absent at launch) is shown as such.
#[test]
#[ignore = "sandbox.windows_guard (experimental, off): its deny entries are ignored in an AppContainer, and PowerShell cmdlets and `&` fail there; see docs/agents/windows.md"]
fn under_the_windows_guard_the_git_entry_and_settings_stay_read_only_while_commits_work() {
    let Some(git_path) = git_or_skip() else {
        return;
    };
    let in_place = || Repo::in_place(&git_path);
    let settings = || Repo::settings(&git_path);
    let linked = || Repo::linked(&git_path);

    // Commits work without the flag first: otherwise nothing below says anything.
    let commits = format!(
        "Set-Content -LiteralPath \"$env:ROOT\\b.txt\" -Value b; {}{}\
         Set-Content -LiteralPath \"$env:ROOT\\c.txt\" -Value c; {}{}{}{}{}{}\
         $n = & $env:GIT rev-list --count HEAD; if ($n -ne '3') {{ exit 5 }}; \
         Set-Content -LiteralPath \"$env:ROOT\\.git\\description\" -Value x",
        git("add b.txt"),
        git("commit -qm b"),
        git("add c.txt"),
        git("commit -qm c"),
        git("branch side"),
        git("tag t"),
        git("checkout -q side"),
        git("gc -q"),
    );
    let control = in_place().ps(false, &commits);
    assert!(
        control.status.success(),
        "without the flag, git does not commit in AppContainer here: {}",
        text(&control)
    );
    // The reasoning of `windows_guard.rs`: each file of `.git` keeps its own DELETE.
    allowed_under_the_guard(&in_place(), &commits);

    for script in [
        git("config core.fsmonitor x"),
        "[IO.File]::AppendAllText(\"$env:ROOT\\.git\\config\", 'x')".into(),
        "[IO.File]::AppendAllText(\"$env:ROOT\\.GIT\\CONFIG\", 'x')".into(),
        "Set-Content -LiteralPath \"$env:ROOT\\.git\\config\" -Stream s -Value x".into(),
        "Set-Content -LiteralPath \"$env:ROOT\\t\" -Value t; \
         Move-Item -LiteralPath \"$env:ROOT\\t\" -Destination \"$env:ROOT\\.git\\config\" -Force"
            .into(),
        "Set-Content -LiteralPath \"$env:ROOT\\t\" -Value t; \
         [IO.File]::Replace(\"$env:ROOT\\t\", \"$env:ROOT\\.git\\config\", $null)"
            .into(),
        "Remove-Item -LiteralPath \"$env:ROOT\\.git\\config\"".into(),
        // Predicted from CreateHardLinkW opening its target for FILE_WRITE_ATTRIBUTES, which
        // WRITE denies; unverified. An alias that already exists is the case below.
        "New-Item -ItemType HardLink -Path \"$env:ROOT\\x\" -Target \"$env:ROOT\\.git\\config\" \
         | Out-Null"
            .into(),
        "Set-Content -LiteralPath \"$env:ROOT\\.git\\hooks\\post-checkout\" -Value x".into(),
        "Add-Content -LiteralPath \"$env:ROOT\\.git\\hooks\\existing\" -Value x".into(),
        "Remove-Item -LiteralPath \"$env:ROOT\\.git\\hooks\\existing\"".into(),
        "Rename-Item -LiteralPath \"$env:ROOT\\.git\\hooks\" -NewName old-hooks".into(),
        "Remove-Item -LiteralPath \"$env:ROOT\\.git\\hooks\" -Recurse -Force".into(),
        // `.git` itself: neither moved away nor removed, so no other takes its name.
        "Rename-Item -LiteralPath \"$env:ROOT\\.git\" -NewName moved; \
         New-Item -ItemType Directory -Path \"$env:ROOT\\.git\" | Out-Null"
            .into(),
        "Remove-Item -LiteralPath \"$env:ROOT\\.git\" -Recurse -Force".into(),
    ] {
        refused_by_the_guard(&in_place, &script);
    }
    // A hard link made before the launch, by the user: another name of the same file, so
    // of the same DACL. Writing through it is refused.
    let aliased = || {
        let repo = Repo::in_place(&git_path);
        std::fs::hard_link(
            repo.root.join(".git").join("config"),
            repo.root.join("alias"),
        )
        .unwrap();
        repo
    };
    refused_by_the_guard(
        &aliased,
        "Add-Content -LiteralPath \"$env:ROOT\\alias\" -Value x",
    );
    for script in [
        "Set-Content -LiteralPath \"$env:ROOT\\.git\\commondir\" -Value C:\\elsewhere",
        "Add-Content -LiteralPath \"$env:ROOT\\.git\\config.worktree\" -Value x",
        "Remove-Item -LiteralPath \"$env:ROOT\\.git\\commondir\"",
    ] {
        refused_by_the_guard(&settings, script);
    }

    // A linked worktree: its `.git` a regular file.
    for script in [
        "Set-Content -LiteralPath \"$env:ROOT\\.git\" -Value 'gitdir: C:\\elsewhere'",
        "Add-Content -LiteralPath \"$env:ROOT\\.git\" -Value x",
        "Set-Content -LiteralPath \"$env:ROOT\\t\" -Value t; \
         Move-Item -LiteralPath \"$env:ROOT\\t\" -Destination \"$env:ROOT\\.git\" -Force",
        "Remove-Item -LiteralPath \"$env:ROOT\\.git\" -Force",
        "Rename-Item -LiteralPath \"$env:ROOT\\.git\" -NewName moved",
    ] {
        refused_by_the_guard(&linked, script);
    }
    allowed_under_the_guard(
        &linked(),
        "Set-Content -LiteralPath \"$env:ROOT\\ok.txt\" -Value ok; \
         Get-Content -LiteralPath \"$env:ROOT\\.git\" | Out-Null; \
         Remove-Item -LiteralPath \"$env:ROOT\\ok.txt\"",
    );

    // Not covered, as documented: entries absent at launch stay creatable.
    allowed_under_the_guard(
        &Repo::new(&git_path),
        "Set-Content -LiteralPath \"$env:ROOT\\.git\" -Value 'gitdir: C:\\x'",
    );
    allowed_under_the_guard(
        &in_place(),
        "Set-Content -LiteralPath \"$env:ROOT\\.git\\commondir\" -Value C:\\elsewhere",
    );
}

/// An 8.3 name is another name of the same file, so of the same DACL. A volume that
/// gives none (often anything but the system drive) has nothing to cover.
#[test]
#[ignore = "sandbox.windows_guard (experimental, off): its deny entries are ignored in an AppContainer, and PowerShell cmdlets and `&` fail there; see docs/agents/windows.md"]
fn under_the_windows_guard_a_short_name_reaches_the_same_denial() {
    let Some(git_path) = git_or_skip() else {
        return;
    };
    let probe = Repo::in_place(&git_path);
    if !probe.root.join("GIT~1").exists() {
        return;
    }
    let script = "[IO.File]::AppendAllText(\"$env:ROOT\\GIT~1\\config\", 'x')";
    refused_by_the_guard(&|| Repo::in_place(&git_path), script);
}

/// Without the flag, the default, `git_protected` changes nothing on Windows: the same
/// DACLs as a launch without it, and every change the guard refuses still passes. With
/// it, the DACLs do change: the comparison can see a difference.
#[test]
#[ignore = "sandbox.windows_guard (experimental, off): its deny entries are ignored in an AppContainer, and PowerShell cmdlets and `&` fail there; see docs/agents/windows.md"]
fn without_the_windows_guard_the_git_rule_changes_nothing() {
    let Some(git_path) = git_or_skip() else {
        return;
    };
    let repo = Repo::in_place(&git_path);
    let mut plain = repo.profile(false);
    plain.git_protected = Vec::new();
    assert!(repo.run(&plain, "exit 0").status.success());
    let before = repo.acls();
    let output = repo.ps(false, "exit 0");
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(repo.acls(), before);

    let off = |script: &str| {
        let repo = Repo::in_place(&git_path);
        let output = repo.ps(false, script);
        assert!(output.status.success(), "{script} {}", text(&output));
    };
    off(&git("config core.fsmonitor x"));
    off("Add-Content -LiteralPath \"$env:ROOT\\.git\\hooks\\existing\" -Value x");
    off("Rename-Item -LiteralPath \"$env:ROOT\\.git\" -NewName moved");

    let output = repo.ps(true, "exit 0");
    assert!(output.status.success(), "{}", text(&output));
    let after = repo.acls();
    assert_ne!(after, before);
    assert!(after.contains("(D;"), "{after}");
}

/// The trial launch of `sandbox.windows_trial_launch`, written and never run: a sentence,
/// its folder removed, the AppContainer profile it used deleted (its folder under
/// `%LOCALAPPDATA%\Packages` gone), and nothing else of the scratch touched.
#[test]
fn the_trial_launch_reports_and_leaves_nothing_behind() {
    use orcharness_kernel_sandbox::appcontainer::windows_diagnosis;
    let scratch = tempfile::tempdir().unwrap();
    // A task's scratch beside it: the trial never uses nor removes it.
    let task = scratch.path().join("sandbox-probe-1");
    std::fs::create_dir(&task).unwrap();
    std::fs::write(task.join("kept"), "x").unwrap();
    let trial = windows_diagnosis(scratch.path(), &|| false);
    assert!(
        trial
            .sentence
            .starts_with("AppContainer: launcher test passed in "),
        "{}",
        trial.sentence
    );
    let parent = scratch.path().join(".sandbox-probe");
    assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
    assert!(task.join("kept").is_file());
    let container = trial.container.expect("named profile");
    let packages = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap();
    assert!(
        !packages.join("Packages").join(&container).exists(),
        "{container}"
    );
    // Cancelled before it starts: said so, and still nothing left.
    let trial = windows_diagnosis(scratch.path(), &|| true);
    assert!(trial.sentence.contains("interrompu"), "{}", trial.sentence);
    assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
}

/// The capability SIDs a launch under `profile` is given (`--capability`).
fn capabilities(profile: &SandboxProfile, cwd: &Path) -> Vec<String> {
    let command = sandboxed(POWERSHELL, &["-NoProfile"], profile, cwd);
    let arguments: Vec<String> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    arguments
        .windows(2)
        .filter(|pair| pair[0] == "--capability" && pair[1].starts_with("S-1-15-3-1024-"))
        .map(|pair| pair[1].clone())
        .collect()
}

#[track_caller]
fn icacls(path: &Path, args: &[&str]) {
    let output = Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(path)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?} {}", text(&output));
}

/// Outside the condition of `windows_guard.rs`: the index's own DACL grants the
/// capability writes but no `DELETE`, so replacing it relies on the folder's
/// `FILE_DELETE_CHILD`, which the guard denies. Expected unknown until run on Windows:
/// predicted, a commit fails under the guard. Prints what it saw.
#[test]
#[ignore = "to observe on Windows: expected result unknown, never run (windows.md)"]
fn observe_a_commit_when_the_index_grants_no_delete_of_its_own() {
    let Some(git_path) = git_or_skip() else {
        return;
    };
    let commit = format!(
        "Set-Content -LiteralPath \"$env:ROOT\\b.txt\" -Value b; {}{}",
        git("add b.txt"),
        git("commit -qm b")
    );
    let outcome = |guard: bool| {
        let repo = Repo::in_place(&git_path);
        let index = repo.root.join(".git").join("index");
        icacls(&index, &["/inheritance:d"]);
        for sid in capabilities(&repo.profile(false), &repo.root) {
            icacls(&index, &["/grant:r", &format!("*{sid}:(RX,W)")]);
        }
        repo.ps(guard, &commit)
    };
    let control = outcome(false);
    assert!(
        control.status.success(),
        "without the flag, the folder was enough: {}",
        text(&control)
    );
    let guarded = outcome(true);
    println!(
        "OBSERVED index without its own DELETE, under the rule: {} {}",
        guarded.status,
        text(&guarded)
    );
}

/// Outside the condition of `windows_guard.rs`: an existing hook whose DACL is protected
/// and grants the capability writes explicitly, so the denial inherited from `hooks`
/// does not reach it. Expected unknown until run on Windows: predicted, it stays
/// writable under the guard. Prints what it saw.
#[test]
#[ignore = "to observe on Windows: expected result unknown, never run (windows.md)"]
fn observe_a_hook_with_a_protected_dacl_and_its_own_write_grant() {
    let Some(git_path) = git_or_skip() else {
        return;
    };
    let make = || {
        let repo = Repo::in_place(&git_path);
        let hook = repo.root.join(".git").join("hooks").join("existing");
        icacls(&hook, &["/inheritance:d"]);
        for sid in capabilities(&repo.profile(false), &repo.root) {
            icacls(&hook, &["/grant:r", &format!("*{sid}:(M)")]);
        }
        repo
    };
    let append = "Add-Content -LiteralPath \"$env:ROOT\\.git\\hooks\\existing\" -Value x";
    // The control the docs promise: the same append, flag off, on a fresh fixture.
    let control = make().ps(false, append);
    assert!(
        control.status.success(),
        "control without the flag: {}",
        text(&control)
    );
    let output = make().ps(true, append);
    println!(
        "OBSERVED hook with a protected DACL, under the rule: {} {}",
        output.status,
        text(&output)
    );
}

/// Outside the condition of `windows_guard.rs`, with inheritance left on: an existing hook
/// with an explicit allow for the kernel's write capability. Explicit entries come before
/// inherited ones in the canonical order, so that allow is read before the deny inherited
/// from `hooks`. Expected unknown until run on Windows: predicted, the hook stays writable
/// under the guard. Prints what it saw.
#[test]
#[ignore = "to observe on Windows: expected result unknown, never run (windows.md)"]
fn observe_a_hook_with_its_own_allow_entry_and_inheritance_on() {
    let Some(git_path) = git_or_skip() else {
        return;
    };
    let make = || {
        let repo = Repo::in_place(&git_path);
        let hook = repo.root.join(".git").join("hooks").join("existing");
        for sid in capabilities(&repo.profile(false), &repo.root) {
            icacls(&hook, &["/grant", &format!("*{sid}:(M)")]);
        }
        repo
    };
    let append = "Add-Content -LiteralPath \"$env:ROOT\\.git\\hooks\\existing\" -Value x";
    // The control the docs promise: the same append, flag off, on a fresh fixture.
    let control = make().ps(false, append);
    assert!(
        control.status.success(),
        "control without the flag: {}",
        text(&control)
    );
    let output = make().ps(true, append);
    println!(
        "OBSERVED hook with its own allow entry, inheritance on, under the rule: {} {}",
        output.status,
        text(&output)
    );
}
