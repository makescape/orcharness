//! A machine reached as through `ssh`: its home, a project, a fake `claude`, the daemon that
//! `orcharness-bash attach` starts there and the links of its clients. For `attach.rs` and
//! `starts.rs`, each of which uses a part of it.
#![allow(dead_code)]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const BASH: &str = env!("CARGO_BIN_EXE_orcharness-bash");
pub const SOCKET: &str = "orcharness-kerneld.sock";
pub const LOG: &str = "orcharness-kerneld.log";
pub const WAIT: Duration = Duration::from_secs(20);

pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

pub fn program(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// A machine: a home, a project, a fake `claude`. Its daemon ends with the trial.
pub struct Trial(pub PathBuf);

impl Drop for Trial {
    fn drop(&mut self) {
        for pid in self.daemons() {
            let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Trial {
    /// Short, for the socket's path.
    pub fn new(scenario: Value) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let clock = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = Path::new("/tmp").join(format!(
            "oba-{}-{}-{}",
            std::process::id(),
            clock.subsec_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let trial = Self(root.canonicalize().unwrap());
        for folder in ["project", "home"] {
            fs::create_dir(trial.0.join(folder)).unwrap();
        }
        program(&trial.0.join("claude"), include_str!("../fake_claude.py"));
        fs::write(trial.0.join("script.json"), scenario.to_string()).unwrap();
        trial
    }

    pub fn data(&self) -> PathBuf {
        self.0.join("home/.orcharness/bash")
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BASH);
        command
            .args(args)
            .current_dir(self.0.join("home"))
            .env("HOME", self.0.join("home"))
            .env("ORCHARNESS_BASH_CLAUDE", self.0.join("claude"))
            .env("ORCHARNESS_KERNEL_NO_LOGIN_SHELL", "1")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        command
    }

    pub fn attach_with(&self, set: impl FnOnce(&mut Command)) -> Link {
        let mut command = self.command(&["attach", "--data", self.data().to_str().unwrap()]);
        set(&mut command);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Link {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            id: 0,
        }
    }

    pub fn attach(&self) -> Link {
        self.attach_with(|_| {})
    }

    /// The daemons of this machine's data, from the system's own list.
    pub fn daemons(&self) -> Vec<u32> {
        let listed = Command::new("ps").args(["-axo", "pid=,command="]).output();
        let served = format!(" --data {}", self.data().display());
        String::from_utf8_lossy(&listed.unwrap().stdout)
            .lines()
            .filter(|line| line.ends_with(&served) && !line.contains(" attach "))
            .filter_map(|line| line.split_whitespace().next()?.parse().ok())
            .collect()
    }

    pub fn message(&self, text: &str) -> Value {
        json!({"taskId": "t", "permissionMode": "full", "consigne": text})
    }

    pub fn first(&self, text: &str) -> Value {
        let mut first = self.message(text);
        first["repo"] = json!(self.0.join("project"));
        first["engine"] = json!("claude-bash");
        first["placement"] = json!("folder");
        first
    }

    pub fn made(&self, name: &str) -> bool {
        self.0.join("project").join(name).exists()
    }
}

/// One `attach`, as the client at the other end of `ssh` holds it.
pub struct Link {
    pub child: Child,
    pub input: Option<ChildStdin>,
    pub output: BufReader<ChildStdout>,
    pub id: u64,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Link {
    pub fn ask(&mut self, method: &str, params: Value) {
        self.id += 1;
        let request = json!({"id": self.id, "method": method, "params": params});
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
    }

    pub fn line(&mut self) -> Value {
        let mut line = String::new();
        let read = self.output.read_line(&mut line).unwrap();
        if read == 0 {
            let mut said = String::new();
            let _ = self.child.stderr.take().unwrap().read_to_string(&mut said);
            panic!("the link is cut: {said}");
        }
        serde_json::from_str(&line).unwrap()
    }

    pub fn reply(&mut self, method: &str, params: Value) -> Value {
        self.ask(method, params);
        loop {
            let line = self.line();
            if line["event"].is_null() {
                assert_eq!(line["id"], self.id, "{line}");
                return line;
            }
        }
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
        let reply = self.reply(method, params);
        assert!(reply["error"].is_null(), "{method}: {reply}");
        reply["result"].clone()
    }

    pub fn refused(&mut self, method: &str, params: Value) -> String {
        let reply = self.reply(method, params);
        reply["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"))
            .to_owned()
    }

    pub fn state(&mut self) -> Value {
        let tasks = self.call("subscribe", Value::Null)["tasks"].clone();
        tasks[0]["state"].clone()
    }

    pub fn idle(&mut self) {
        until("the turn did not end", || self.state() != "running");
    }

    /// The thread, one line per entry.
    pub fn thread(&mut self) -> Vec<String> {
        let thread = self.call("harness_transcript", json!({"taskId": "t"}));
        let told = |entry: &Value| {
            let block = &entry["content"][0];
            let said = ["text", "output", "input"].map(|name| block[name].to_string());
            format!("{} {} {}", entry["turn"], entry["role"], said.join(" "))
        };
        thread.as_array().unwrap().iter().map(told).collect()
    }

    pub fn turns(&mut self) -> usize {
        let asked = json!({"taskId": "t", "kind": "turn.started"});
        self.call("harness_journal", asked)
            .as_array()
            .unwrap()
            .len()
    }

    /// The client goes as a user quits: its end of the link closes.
    pub fn close(mut self) {
        drop(self.input.take());
        until("attach outlived its client", || {
            self.child.try_wait().unwrap().is_some()
        });
        assert!(self.child.wait().unwrap().success());
    }

    /// The link is cut.
    pub fn cut(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

pub fn output(command: &mut Command) -> Output {
    command.stdin(Stdio::null()).output().unwrap()
}
