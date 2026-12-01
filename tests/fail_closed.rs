//! A refused sandbox starts nothing: no engine process, no worktree, on every
//! command that drives an engine. `TERMORCHARNESS_SANDBOX=none` refuses on every
//! platform; the fake engines record any start.
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
fn fake_engine(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    let script = format!(
        "#!/bin/sh\necho \"{name} $*\" >> '{}'\nexit 1\n",
        marker.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(windows)]
fn fake_engine(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    let path = dir.join(format!("{name}.cmd"));
    let script = format!(
        "@echo {name} %* >> \"{}\"\r\n@exit /b 1\r\n",
        marker.display()
    );
    std::fs::write(&path, script).unwrap();
    path
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_refused_sandbox_spawns_no_engine_and_creates_no_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let marker = dir.path().join("started.log");
    let codex = fake_engine(dir.path(), "codex", &marker);
    let claude = fake_engine(dir.path(), "claude", &marker);
    // A fake that cannot start would record nothing, and prove nothing.
    for engine in [&codex, &claude] {
        let _ = Command::new(engine).status().unwrap();
        assert!(marker.exists(), "{} did not start", engine.display());
        std::fs::remove_file(&marker).unwrap();
    }
    let data = dir.path().join("data");
    let r = repo.to_str().unwrap();
    let commands: &[&[&str]] = &[
        &["run", r, "hello"],
        &["run", r, "hello", "--in-place"],
        &["run", r, "hello", "--engine", "codex"],
        &["run", r, "hello", "--engine", "termorcharness-claude"],
        &["run", r, "hello", "--engine", "claude"],
        &["usecase", "secret"],
        &["usecase", "frontiere", "--engine", "codex"],
        &["bench", "secret", "frontiere"],
        &["login"],
        &["login", "--engine", "claude"],
        &["logout"],
        &["logout", "--engine", "claude"],
        &["status"],
    ];
    for args in commands {
        let output = Command::new(env!("CARGO_BIN_EXE_termorcharness"))
            .args(*args)
            .arg("--yes")
            .arg("--data")
            .arg(&data)
            .env("TERMORCHARNESS_SANDBOX", "none")
            .env("TERMORCHARNESS_CODEX", &codex)
            .env("TERMORCHARNESS_CLAUDE", &claude)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        assert!(
            !marker.exists(),
            "{args:?} started an engine: {}",
            std::fs::read_to_string(&marker).unwrap_or_default()
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if args[0] == "status" {
            // Diagnostic only: says the sandbox is missing, reads no account.
            assert!(output.status.success(), "{stderr}");
            assert!(stdout.contains("aucun moteur lancé"), "{stdout}");
        } else {
            assert!(!output.status.success(), "{args:?} succeeded");
            assert!(
                stderr.contains("TERMORCHARNESS_SANDBOX=none"),
                "{args:?}: {stderr}"
            );
        }
    }
    assert!(!data.join("worktrees").exists(), "a worktree was created");
    assert!(!data.join("scratch").exists(), "a scratch dir was created");
    assert_eq!(git(&repo, &["worktree", "list"]).lines().count(), 1);
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}
