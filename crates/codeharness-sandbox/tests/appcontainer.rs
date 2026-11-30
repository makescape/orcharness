//! Boundaries of the Windows backend, with real processes. PowerShell is the
//! probe because `cmd` also fails on any path whose parents it cannot read,
//! which would pass for a refusal.
#![cfg(windows)]
use codeharness_sandbox::{command, set_home, unconfined_command, SandboxProfile, Services};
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
        readable: readable.iter().map(|p| p.to_path_buf()).collect(),
        denied: Vec::new(),
        services,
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
    std::fs::write(shared.join("read.txt"), "lisible").unwrap();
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
    assert!(out.contains("read=lisible"), "{out}");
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
    // The user, and codeharness writing after a card, keep their rights.
    std::fs::write(task.join("Cargo.lock"), "user").unwrap();
    std::fs::write(task.join(".github").join("new.yml"), "user").unwrap();
}

/// `tempfile` puts `layout` under the profile, whose parents stay out of reach.
#[test]
fn git_works_in_a_folder_whose_parents_are_out_of_reach() {
    let Some(git) = codeharness_sandbox::resolve_program("git".as_ref()) else {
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
    let home = codeharness_platform::home_dir().unwrap();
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
    panic!("le sous-processus n'a jamais démarré");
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
#[ignore = "réseau réel"]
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
