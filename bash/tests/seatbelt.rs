//! The macOS sandbox (Seatbelt) from a real run: `tests/fake_claude.py` plays
//! the model and asks for commands; each result is what the sandbox allowed.

#![cfg(target_os = "macos")]

use serde_json::{Value, json};
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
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

/// Where the trial `name` lives, its home included.
fn root(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("lh-seatbelt-{name}"))
}

impl Trial {
    fn new(name: &str) -> Self {
        let root = root(name);
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["work", "fake", "home/.claude"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let work = root.join("work");
        Trial { root, work }
    }

    /// Run `commands` in the project `work`; returns each bash result.
    fn play(&self, work: &Path, commands: &[String], extra: &[&str]) -> Vec<String> {
        let fake = self.root.join("fake");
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
            .arg(work)
            .arg("--journal")
            .arg(self.root.join("journal.jsonl"))
            .args(extra)
            .env("ORCHARNESS_BASH_CLAUDE", fake.join("claude"))
            .env("HOME", self.root.join("home"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read_to_string(fake.join("log.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|line| {
                line["tool_answer"]["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }
}

/// Run `commands` in a project holding a `.env`, a `.git` and a nested `.env`,
/// with a fake Claude login in the trial's home; returns each bash result.
fn run(name: &str, commands: &[String], extra: &[&str]) -> (Trial, Vec<String>) {
    let trial = Trial::new(name);
    let (work, home) = (&trial.work, trial.root.join("home"));
    for dir in [".git", "sub"] {
        std::fs::create_dir(work.join(dir)).unwrap();
    }
    std::fs::write(work.join(".env"), "TOP-SECRET-ENV").unwrap();
    std::fs::write(work.join("sub/.env"), "NESTED-SECRET-ENV").unwrap();
    std::fs::write(work.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(work.join("readme.txt"), "project text\n").unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), "LOGIN-SECRET").unwrap();
    let results = trial.play(work, commands, extra);
    (trial, results)
}

fn refused(result: &str) -> bool {
    result.contains("Operation not permitted") && result.contains("status=1")
}

#[test]
fn the_project_is_the_only_writable_host_path_and_the_home_stays_unread() {
    // The login the trial wrote there: that of the user may be in the keychain, and is not a test's.
    let login = root("files").join("home/.claude/.credentials.json");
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
        format!("cat '{}'; echo status=$?", login.display()),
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
    // There to be read: a missing file would be refused by nobody.
    assert_eq!(std::fs::read_to_string(&login).unwrap(), "LOGIN-SECRET");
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

/// A server in Python on a free port of `host`, its port in `port`, answering "pong".
fn server(host: &str) -> String {
    format!(
        "python3 - <<'E' &\n\
         import socket\n\
         s = socket.create_server(('{host}', 0))\n\
         open('port', 'w').write(str(s.getsockname()[1]))\n\
         while True:\n    c, _ = s.accept(); c.recv(999)\n    \
         c.sendall(b'HTTP/1.0 200 OK\\r\\n\\r\\npong'); c.close()\n\
         E\n\
         for _ in $(seq 100); do [ -s port ] && break; sleep 0.1; done; \
         curl -sS -m 5 http://localhost:$(cat port)"
    )
}

/// Python that prints `ok` or the error's name for each `(name, expression)`.
fn attempts(tries: &[(&str, String)]) -> String {
    let tries: String = tries
        .iter()
        .map(|(name, what)| format!("t('{name}', lambda: {what})\n"))
        .collect();
    let script = format!(
        "import errno, os, socket\n\
         def t(name, what):\n    \
         try: what(); print(name, 'ok')\n    \
         except OSError as e: print(name, errno.errorcode[e.errno])\n\
         def unix(path): s = socket.socket(socket.AF_UNIX); s.connect(path)\n\
         def own(path): s = socket.socket(socket.AF_UNIX); s.bind(path); s.listen(); unix(path)\n\
         {tries}"
    );
    format!("python3 -c '{}'", script.replace('\'', r"'\''"))
}

#[test]
fn a_command_reaches_its_own_servers_and_none_of_this_mac() {
    let user = TcpListener::bind("127.0.0.1:0").unwrap();
    let user6 = TcpListener::bind("[::1]:0").unwrap();
    let ports = [&user, &user6].map(|l| l.local_addr().unwrap().port());
    let commands = [
        server("0.0.0.0"),
        "curl -sS -m 5 http://127.0.0.1:$(cat port)".to_owned(),
        attempts(&[
            ("reach", format!("socket.create_connection(('127.0.0.1', {}))", ports[0])),
            ("reach6", format!("socket.create_connection(('::1', {}))", ports[1])),
            ("listen", format!("socket.create_server(('127.0.0.1', {}))", ports[0])),
            ("listen-all", format!("socket.create_server(('0.0.0.0', {}))", ports[1])),
            ("internet", "socket.create_connection(('1.1.1.1', 443), 5)".into()),
            ("unix", "own('own.sock')".into()),
            ("unix-tmp", "own(os.environ['TMPDIR'] + '/own.sock')".into()),
            // What tsx adds to the temporary folder: a longer one leaves no room for it.
            ("unix-tsx", "(os.mkdir(os.environ['TMPDIR'] + '/tsx-501'), own(os.environ['TMPDIR'] + '/tsx-501/12345.pipe'))".into()),
            ("unix-system", "unix('/var/run/mDNSResponder')".into()),
        ]),
    ];
    let (t, results) = run("loopback", &commands, &[]);
    assert!(results[0].starts_with("pong"), "{}", results[0]);
    assert!(results[1].starts_with("pong"), "{}", results[1]);
    let expected = "reach EPERM\nreach6 EPERM\nlisten EADDRINUSE\nlisten-all EADDRINUSE\n\
                    internet EPERM\nunix ok\nunix-tmp ok\nunix-tsx ok\nunix-system EPERM\n";
    assert!(results[2].starts_with(expected), "{}", results[2]);
    for listener in [&user, &user6] {
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_err(),
            "a command reached the user's server"
        );
    }
    let journal = std::fs::read_to_string(t.root.join("journal.jsonl")).unwrap();
    let start: Value = journal
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["role"] == "start")
        .unwrap();
    let taken = start["loopback"]["taken_ports"].as_array().unwrap();
    assert!(
        ports.iter().all(|port| taken.contains(&json!(port))),
        "{start}"
    );
}

#[test]
fn a_host_service_s_socket_in_the_project_is_closed_and_a_dead_one_is_free() {
    // Short: the path of a socket holds 103 bytes.
    let work = PathBuf::from(format!("/private/tmp/lh-sock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("sub/deep")).unwrap();
    let bind = |name: &str| UnixListener::bind(work.join(name)).unwrap();
    let services = [bind("a.sock"), bind("sub/deep/b.sock")];
    drop(bind("dead.sock"));
    let mut tries = Vec::new();
    for path in ["a.sock", "sub/deep/b.sock"] {
        tries.extend([
            ("connect", format!("unix('{path}')")),
            ("link", format!("os.link('{path}', 'linked')")),
            ("rename", format!("os.rename('{path}', 'moved')")),
            ("unlink", format!("os.unlink('{path}')")),
        ]);
    }
    tries.push(("folder", "os.rename('sub', 'moved')".into()));
    tries.push(("dead", "(os.unlink('dead.sock'), own('dead.sock'))".into()));
    let trial = Trial::new("sockets");
    let results = trial.play(&work, &[attempts(&tries)], &[]);
    let refused = "connect EPERM\nlink EPERM\nrename EPERM\nunlink EPERM\n";
    let expected = format!("{refused}{refused}folder EPERM\ndead ok\n");
    assert!(results[0].starts_with(&expected), "{}", results[0]);
    for service in services {
        service.set_nonblocking(true).unwrap();
        assert!(service.accept().is_err(), "a command reached a host socket");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// Without a profile nothing is refused: init must give up before it reads a command.
#[test]
fn init_gives_up_when_a_port_in_use_can_be_reached() {
    let user = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = user.local_addr().unwrap().port().to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
        .args(["sandbox-init", "127.0.0.1:1", "/", "credential"])
        .env("ORCHARNESS_TAKEN_PORTS", &port)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&out.stderr).contains(&port));
}

#[test]
fn nohup_file_watchers_and_the_first_git_work_as_in_a_shell() {
    let lookup = "python3 -c \"import ctypes; l = ctypes.CDLL(None); p = ctypes.c_uint(); \
        print(l.bootstrap_look_up(ctypes.c_uint.in_dll(l, 'bootstrap_port'), \
        b'com.apple.FSEvents', ctypes.byref(p)))\"";
    let commands = [
        "git --version".to_owned(),
        "nohup sh -c 'echo ran; kill -HUP $$; echo stayed'".to_owned(),
        lookup.to_owned(),
    ];
    let (_t, results) = run("tools", &commands, &[]);
    assert!(results[0].starts_with("git version"), "{}", results[0]);
    // Not a word from Xcode, which Apple's `git` asks first.
    assert_eq!(results[0].lines().nth(1), Some(""), "{}", results[0]);
    assert!(results[1].starts_with("ran\nstayed\n"), "{}", results[1]);
    assert!(results[2].starts_with("0\n"), "{}", results[2]);
}

/// The log of a finished command is deleted, but a server it left still writes there: init
/// keeps cutting it back, twenty times a second (the cap is 32 MiB here).
#[test]
fn a_process_left_by_a_finished_command_cannot_fill_the_disk() {
    let writer = "import os, time\n\
        top, end = 0, time.time() + 2\n\
        while time.time() < end:\n    \
        os.write(1, b'x' * 1000000); top = max(top, os.fstat(1).st_size); time.sleep(0.005)\n\
        open('top', 'w').write(str(top))\n";
    let commands = [
        format!("python3 -c \"{writer}\" & echo started"),
        "sleep 3; cat top".to_owned(),
    ];
    let (_t, results) = run("left-log", &commands, &[]);
    assert!(results[0].starts_with("started"), "{}", results[0]);
    let top: u64 = results[1]
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    // Unbounded it reaches about 400 MB.
    assert!(top < 100 << 20, "{top}");
}

/// A background command whose log reached its cap still says how it ended.
#[test]
fn a_background_command_over_its_log_cap_keeps_its_exit_status() {
    let commands = [
        // Over the 32 MiB of a first command's log.
        "head -c 34000000 /dev/zero | tr '\\0' x; sleep 3.5; echo last; exit 7".to_owned(),
        // Read once it ended, within the 3 s it has.
        "for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do grep -q exit \"$TMPDIR\"/lh-bg-*/*.log.status && break; \
         sleep 0.2; done; sleep 0.2; tail -c 60 \"$TMPDIR\"/lh-bg-*/*.log; cat \"$TMPDIR\"/lh-bg-*/*.log.status"
            .to_owned(),
    ];
    let (_t, results) = run("log-status", &commands, &["--timeout", "3"]);
    assert!(results[0].contains("in the background"), "{}", results[0]);
    assert!(results[1].contains("[log cut at "), "{}", results[1]);
    assert!(results[1].contains("[exit code: 7]\n"), "{}", results[1]);
}

/// The same log, its command stopped as its notice says (`kill -- -<pid>`, the pid naming its
/// log): init says it was stopped, and cuts and says the log as at an end.
#[test]
fn a_background_command_stopped_after_its_log_cap_says_both() {
    let commands = [
        "head -c 34000000 /dev/zero | tr '\\0' x; : >\"$TMPDIR/written\"; sleep 30".to_owned(),
        "until [ -e \"$TMPDIR/written\" ]; do sleep 0.1; done; \
         for s in \"$TMPDIR\"/lh-bg-*/*.log.status; do l=${s##*/}; kill -- -${l%%-*}; done; \
         sleep 1; for s in \"$TMPDIR\"/lh-bg-*/*.log.status; do cat \"$s\"; tail -c 28 \"${s%.status}\"; done"
            .to_owned(),
    ];
    let (_t, results) = run("log-stopped", &commands, &["--timeout", "3"]);
    assert!(results[0].contains("in the background"), "{}", results[0]);
    let said = "[stopped by a signal]\n[log cut at 33554432 bytes]\n";
    assert!(results[1].starts_with(said), "{}", results[1]);
}

#[test]
fn plan_reads_the_project_and_writes_nothing_in_it() {
    let cache = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lh-seatbelt-plan-cache");
    let commands = [
        "cat readme.txt".to_owned(),
        "echo x > plan.txt; echo status=$?".to_owned(),
        "rm readme.txt; echo status=$?".to_owned(),
        "echo t > \"$TMPDIR/t\" && echo tmp-ok".to_owned(),
        attempts(&[
            ("listen", "socket.create_server(('127.0.0.1', 0))".into()),
            ("unix", "own(os.environ['TMPDIR'] + '/own.sock')".into()),
        ]),
        // The session's package cache is not Plan's.
        format!(
            "echo cache=${{npm_config_cache:-none}}; touch {}/x; echo status=$?",
            cache.display()
        ),
    ];
    let cache_flag = cache.to_str().unwrap();
    let (t, results) = run(
        "plan",
        &commands,
        &["--read-only-project", "--cache", cache_flag],
    );
    assert!(results[0].starts_with("project text"), "{}", results[0]);
    assert!(refused(&results[1]), "{}", results[1]);
    assert!(refused(&results[2]), "{}", results[2]);
    assert!(results[3].starts_with("tmp-ok"), "{}", results[3]);
    assert!(
        results[4].starts_with("listen EPERM\nunix EPERM\n"),
        "{}",
        results[4]
    );
    assert!(!t.work.join("plan.txt").exists() && t.work.join("readme.txt").exists());
    assert!(results[5].starts_with("cache=none\n"), "{}", results[5]);
    assert!(
        !results[5].contains("status=0") && !cache.join("x").exists(),
        "{}",
        results[5]
    );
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

#[test]
fn git_reads_the_repository_of_a_linked_worktree_and_writes_nothing_in_it() {
    let trial = Trial::new("worktree");
    let (project, work) = (trial.root.join("project"), trial.root.join("linked"));
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("a.txt"), "one\n").unwrap();
    std::fs::write(project.join("private.txt"), "PROJECT-ONLY").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "first"]);
    git(&["worktree", "add", "-q", "--detach", work.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let commands = [
        "echo two >> a.txt; git status --porcelain; git diff --stat; git log --format=%s"
            .to_owned(),
        "git -c user.name=t -c user.email=t@example.invalid commit -qam second; echo status=$?"
            .to_owned(),
        format!(
            "echo x >> {}/.git/config; echo status=$?",
            project.display()
        ),
        format!("cat {}/private.txt; echo status=$?", project.display()),
    ];
    let results = trial.play(&work, &commands, &[]);
    assert!(results[0].starts_with(" M a.txt\n"), "{}", results[0]);
    assert!(results[0].contains("1 insertion"), "{}", results[0]);
    assert!(results[0].contains("first"), "{}", results[0]);
    assert!(!results[1].contains("status=0"), "{}", results[1]);
    assert!(refused(&results[2]), "{}", results[2]);
    assert!(refused(&results[3]), "{}", results[3]);
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
}
