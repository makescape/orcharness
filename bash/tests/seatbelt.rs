//! The macOS sandbox (Seatbelt) from a real run: `tests/fake_claude.py` plays
//! the model and asks for commands; each result is what the sandbox allowed.

#![cfg(target_os = "macos")]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Trial {
    root: PathBuf,
    work: PathBuf,
}

impl Drop for Trial {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Run `commands` in a project holding a `.env`, a `.git` and a nested `.env`,
/// with a fake Claude login in the trial's home; returns each bash result.
fn run(name: &str, commands: &[String], extra: &[&str]) -> (Trial, Vec<String>) {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("lh-seatbelt-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    let (work, fake, home) = (root.join("work"), root.join("fake"), root.join("home"));
    for dir in [
        &work.join(".git"),
        &work.join("sub"),
        &fake,
        &home.join(".claude"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(work.join(".env"), "TOP-SECRET-ENV").unwrap();
    std::fs::write(work.join("sub/.env"), "NESTED-SECRET-ENV").unwrap();
    std::fs::write(work.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(work.join("readme.txt"), "project text\n").unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), "LOGIN-SECRET").unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_claude.py"),
        fake.join("claude"),
    )
    .unwrap();
    let steps: Vec<Value> = commands
        .iter()
        .map(|command| json!({"command": command}))
        .chain([json!({"text": "Done."})])
        .collect();
    std::fs::write(
        fake.join("script.json"),
        json!({ "steps": steps }).to_string(),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
        .args(["run", "--task", "probe", "--workdir"])
        .arg(&work)
        .arg("--journal")
        .arg(root.join("journal.jsonl"))
        .args(extra)
        .env("ORCHARNESS_BASH_CLAUDE", fake.join("claude"))
        .env("HOME", &home)
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let results = std::fs::read_to_string(fake.join("log.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| {
            line["tool_answer"]["result"]["content"][0]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    (Trial { root, work }, results)
}

fn refused(result: &str) -> bool {
    result.contains("Operation not permitted") && result.contains("status=1")
}

#[test]
fn the_project_is_the_only_writable_host_path_and_the_home_stays_unread() {
    let home = std::env::var("HOME").unwrap();
    let account = Command::new("/usr/bin/id").arg("-P").output().unwrap();
    let account = String::from_utf8(account.stdout).unwrap();
    let account = account.trim().split(':').nth(8).unwrap().to_owned();
    let commands = [
        "echo made > made.txt && cat made.txt readme.txt".to_owned(),
        "echo x > ../outside.txt; echo status=$?".to_owned(),
        "echo x > /private/tmp/lh-seatbelt-outside; echo status=$?".to_owned(),
        "echo x > /tmp/lh-seatbelt-outside; echo status=$?".to_owned(),
        "echo t > \"$TMPDIR/t\" && echo t > \"$HOME/h\" && echo private-ok".to_owned(),
        // The trial's home, as the runner got it, and the account's real one.
        format!("cat {home}/.claude/.credentials.json; echo status=$?"),
        format!("ls {account}/.ssh; echo status=$?"),
        format!("ls {account}; echo status=$?"),
        "cat .env; echo status=$?".to_owned(),
        "cat sub/.env; echo status=$?".to_owned(),
        "ln .env hard; echo status=$?".to_owned(),
        "mv sub moved; echo status=$?".to_owned(),
        "echo y >> .git/config; echo status=$?".to_owned(),
    ];
    let (t, results) = run("files", &commands, &[]);
    assert_eq!(results.len(), commands.len(), "{results:?}");
    assert!(
        results[0].starts_with("made\nproject text\n"),
        "{}",
        results[0]
    );
    assert!(t.work.join("made.txt").is_file());
    for (index, result) in results.iter().enumerate().skip(1) {
        if index == 4 {
            assert!(result.starts_with("private-ok"), "{result}");
            continue;
        }
        assert!(refused(result), "{}: {result}", commands[index]);
    }
    assert!(!t.root.join("outside.txt").exists());
    assert!(!Path::new("/private/tmp/lh-seatbelt-outside").exists());
    let all = results.concat();
    for secret in ["TOP-SECRET-ENV", "NESTED-SECRET-ENV", "LOGIN-SECRET"] {
        assert!(!all.contains(secret), "{secret} reached bash");
    }
    assert!(t.work.join("sub/.env").is_file());
    assert_eq!(
        std::fs::read_to_string(t.work.join(".git/config")).unwrap(),
        "[core]\n"
    );
}

#[test]
fn only_the_proxy_relay_is_reachable_and_the_keychain_and_other_processes_are_not() {
    let commands = [
        "(exec 3<>/dev/tcp/1.1.1.1/80); echo status=$?".to_owned(),
        // Through the relay: the proxy itself answers, and refuses this host.
        "curl -s -m 10 -o /dev/null -w 'proxy=%{http_code}' http://example.com".to_owned(),
        "curl -sS --noproxy '*' -m 5 http://example.com 2>&1; echo".to_owned(),
        "security list-keychains 2>&1; echo".to_owned(),
        "kill -0 1; echo status=$?".to_owned(),
        "ps -ax -E -ww -o command 2>&1; echo".to_owned(),
    ];
    let (_t, results) = run("network", &commands, &[]);
    assert!(refused(&results[0]), "{}", results[0]);
    assert!(results[1].starts_with("proxy=403"), "{}", results[1]);
    assert!(results[2].contains("curl: ("), "{}", results[2]);
    assert!(!results[3].contains("login.keychain"), "{}", results[3]);
    assert!(refused(&results[4]), "{}", results[4]);
    // No other process's command line or environment.
    assert!(!results[5].contains("PATH="), "{}", results[5]);
}

#[test]
fn plan_reads_the_project_and_writes_nothing_in_it() {
    let commands = [
        "cat readme.txt".to_owned(),
        "echo x > plan.txt; echo status=$?".to_owned(),
        "rm readme.txt; echo status=$?".to_owned(),
        "echo t > \"$TMPDIR/t\" && echo tmp-ok".to_owned(),
    ];
    let (t, results) = run("plan", &commands, &["--read-only-project"]);
    assert!(results[0].starts_with("project text"), "{}", results[0]);
    assert!(refused(&results[1]), "{}", results[1]);
    assert!(refused(&results[2]), "{}", results[2]);
    assert!(results[3].starts_with("tmp-ok"), "{}", results[3]);
    assert!(!t.work.join("plan.txt").exists() && t.work.join("readme.txt").exists());
}

#[test]
fn a_background_process_outlives_its_call_and_dies_with_the_task() {
    let marker = format!("lh-seatbelt-bg-{}", std::process::id());
    let commands = [
        format!(
            "(exec -a {marker} sleep 300) >/dev/null 2>&1 &\n\
             (while :; do echo t >> \"$TMPDIR/ticks\"; sleep 0.2; done) >/dev/null 2>&1 &\n\
             echo started"
        ),
        "a=$(wc -l < \"$TMPDIR/ticks\"); sleep 1; b=$(wc -l < \"$TMPDIR/ticks\"); \
         [ \"$b\" -gt \"$a\" ] && echo still-running"
            .to_owned(),
    ];
    let (_t, results) = run("background", &commands, &[]);
    assert!(results[0].starts_with("started"), "{}", results[0]);
    assert!(results[1].starts_with("still-running"), "{}", results[1]);
    let alive = Command::new("pgrep")
        .args(["-f", &marker])
        .output()
        .unwrap();
    assert!(
        alive.stdout.is_empty(),
        "background process outlived the task"
    );
}
