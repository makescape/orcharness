//! What a daemon session asks its user and remembers from one turn to the next: Docker's card,
//! the files its task made, the user's own instructions. From the outside, over `--stdio`, with
//! a fake Claude, a fake Docker and the platform's sandbox (bwrap or Seatbelt).

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Trial(PathBuf);

impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn script(from: &str, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(from),
        to,
    )
    .unwrap();
    let mut chmod = Command::new("chmod");
    assert!(chmod.arg("700").arg(to).status().unwrap().success());
}

impl Trial {
    /// A project, a home, a fake `claude` that runs `first` in its first turn and `later` in
    /// each one after, and a fake `docker`.
    fn new(first: &[&str], later: &[&str]) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let clock = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let name = format!(
            "ob-session-{}-{}-{next}",
            std::process::id(),
            clock.as_nanos()
        );
        let root = Path::new("/tmp").join(name);
        fs::create_dir(&root).unwrap();
        let trial = Trial(root.canonicalize().unwrap());
        fs::create_dir(trial.project()).unwrap();
        fs::create_dir(trial.0.join("home")).unwrap();
        script("fake_claude.py", &trial.0.join("claude"));
        script("fake_docker.sh", &trial.0.join("bin/docker"));
        let steps = |commands: &[&str]| {
            let steps = commands.iter().map(|command| json!({"command": command}));
            steps.chain([json!({"text": "Done."})]).collect::<Vec<_>>()
        };
        // Claude Code without its auto mode, whose classifier would judge the commands
        // (`claude::classified`): Docker keeps its card, as with the other engines.
        let scenario =
            json!({"steps": steps(first), "steps2": steps(later), "auto_unavailable": true});
        fs::write(trial.0.join("script.json"), scenario.to_string()).unwrap();
        trial
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    /// Claude Code with its auto mode, whose classifier then judges the commands in Auto.
    fn judged(&self) {
        let file = self.0.join("script.json");
        let mut scenario: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        scenario.as_object_mut().unwrap().remove("auto_unavailable");
        fs::write(file, scenario.to_string()).unwrap();
    }

    fn command(&self, first_in_path: &[PathBuf]) -> Command {
        let inherited = std::env::var_os("PATH").unwrap();
        let own = first_in_path.iter().cloned().chain([self.0.join("bin")]);
        let path = std::env::join_paths(own.chain(std::env::split_paths(&inherited))).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"));
        command
            .env("PATH", path)
            .env("HOME", self.0.join("home"))
            .env("ORCHARNESS_BASH_CLAUDE", self.0.join("claude"))
            .env("HOST_ONLY", "not for docker");
        for name in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
            "XDG_CONFIG_HOME",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn start(&self) -> Daemon {
        self.start_with(&[])
    }

    fn start_with(&self, first_in_path: &[PathBuf]) -> Daemon {
        let mut child = self
            .command(first_in_path)
            .arg("--data")
            .arg(self.0.join("data"))
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (send, lines) = channel();
        let output = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if send.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut daemon = Daemon {
            input: child.stdin.take().unwrap(),
            child,
            lines,
            waiting: Vec::new(),
            id: 0,
        };
        daemon.call("subscribe", Value::Null);
        daemon
    }

    /// What the model read of each command so far.
    fn results(&self) -> Vec<String> {
        let text = |row: Value| {
            let text = row["tool_answer"]["result"]["content"][0]["text"].as_str()?;
            Some(text.to_owned())
        };
        self.log().into_iter().filter_map(text).collect()
    }

    fn log(&self) -> Vec<Value> {
        let log = fs::read_to_string(self.0.join("log.jsonl")).unwrap_or_default();
        log.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// What the fake Docker was given.
    fn docker(&self) -> String {
        fs::read_to_string(self.0.join("bin/docker.log")).unwrap_or_default()
    }
}

struct Daemon {
    child: Child,
    input: ChildStdin,
    lines: Receiver<Value>,
    waiting: Vec<Value>,
    id: u64,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn reply(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({"id": self.id, "method": method, "params": params});
        writeln!(self.input, "{request}").unwrap();
        loop {
            let frame = self.lines.recv_timeout(Duration::from_secs(60)).unwrap();
            if frame.get("event").is_none() {
                assert_eq!(frame["id"], self.id);
                return frame;
            }
            self.waiting.push(frame["event"].clone());
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let reply = self.reply(method, params);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }

    fn event(&mut self) -> Value {
        if !self.waiting.is_empty() {
            return self.waiting.remove(0);
        }
        self.lines.recv_timeout(Duration::from_secs(60)).unwrap()["event"].clone()
    }

    /// The next event of `kind`. Those before it stay to be read: a card can go away just after
    /// the next one is shown.
    fn next(&mut self, kind: &str) -> Value {
        let mut before = Vec::new();
        loop {
            let event = self.event();
            if event["type"] == kind {
                before.append(&mut self.waiting);
                self.waiting = before;
                return event;
            }
            before.push(event);
        }
    }

    fn begin(&mut self, trial: &Trial, method: &str, mode: &str) {
        self.call(
            method,
            json!({"taskId": "t", "repo": trial.project(), "engine": "claude-bash",
                "placement": "folder", "permissionMode": mode, "consigne": "Use bash"}),
        );
    }

    /// One turn to its end, its cards answered in order with `answers` (decision and scope).
    /// Past them, a card is a failure.
    fn turn(
        &mut self,
        trial: &Trial,
        method: &str,
        mode: &str,
        answers: &[(&str, &str)],
    ) -> Vec<Value> {
        self.begin(trial, method, mode);
        let mut cards = Vec::new();
        loop {
            let event = self.event();
            if event["type"] == "card" {
                let card = event["card"].clone();
                let (decision, scope) = answers.get(cards.len()).expect("one more card");
                self.call(
                    "harness_answer",
                    json!({"cardId": card["id"], "decision": decision, "scope": scope}),
                );
                cards.push(card);
            } else if event["type"] == "status" && event["state"] == "idle" {
                assert!(event["error"].is_null(), "{event}");
                assert_eq!(cards.len(), answers.len(), "{cards:?}");
                return cards;
            }
        }
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < limit, "{what}: not within 20 s");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: &str) -> bool {
    let mut kill = Command::new("kill");
    kill.args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

const START: &str = "harness_start";
const SEND: &str = "harness_send";

#[test]
fn docker_works_as_typed_after_one_card_for_the_turn() {
    let trial = Trial::new(
        &[
            "docker --version",
            "mkdir -p sub && cd sub && docker run -d --name pg -e 'A=b c' postgres:17 && docker exec pg pg_isready",
            "printf 'a\\nb\\n' | docker exec -i pg cat | tail -1",
            "docker logs pg 2>/dev/null; echo --; docker logs pg 2>&1 >/dev/null; docker logs pg 2>&1 | cat",
            "docker fail; echo status=$?",
            "printf '1\\n2\\n' | while read n; do docker logs $n >/dev/null 2>&1; echo n=$n; done",
            // `-i` is grep's: Docker leaves the list to the loop.
            "printf '1\\n2\\n' | while read id; do docker exec $id grep -i error log >/dev/null; echo id=$id; done",
            // A `-` operand reads the archive the shell gives.
            "printf abc | docker cp - pg:/tmp; printf abcd | docker import - img; \
             printf abcde | docker cp --archive --follow-link - pg:/tmp; \
             printf 'FROM alpine\\n' | docker build --pull -; \
             printf hi | docker run --rm -a stdout -i alpine cat",
            // Past what a card shows, granted for the turn: no card, so no limit.
            "docker logs \"$(head -c 17000 /dev/zero | tr '\\0' x)\" >/dev/null 2>&1; echo long=$?",
            "PORT=4000 docker compose up -d",
        ],
        &["docker ps"],
    );
    let mut daemon = trial.start();
    let cards = daemon.turn(&trial, START, "auto", &[("allow", "turn")]);
    let card = &cards[0];
    let sub = trial.project().join("sub");
    let command = "docker run -d --name pg -e 'A=b c' postgres:17";
    assert_eq!(
        (&card["name"], &card["kind"]),
        (&json!("bash.docker"), &json!("host_call"))
    );
    assert_eq!(card["input"]["command"], command);
    assert_eq!(card["input"]["folder"], json!(sub));
    // What a client that knows nothing of this card needs: yes or no, and why it is asked.
    assert_eq!(
        (&card["input"]["allowForTurn"], &card["groupable"]),
        (&json!(true), &json!(false))
    );
    for text in [&card["summary"], &card["input"]["warning"]] {
        assert!(
            text.as_str().unwrap().contains("your account's rights"),
            "{card}"
        );
    }
    assert!(
        card["summary"].as_str().unwrap().contains(command),
        "{card}"
    );

    let results = trial.results();
    for (index, expected) in [
        "Docker version 99\n",
        "container-id\naccepting connections\n",
        "b\n",
        // In the order they were written once they go to the same place.
        "to stdout 1\nto stdout 2\n--\nto stderr 1\nto stderr 2\n\
         to stdout 1\nto stderr 1\nto stdout 2\nto stderr 2\n",
        "status=7\n",
        "n=1\nn=2\n",
        "id=1\nid=2\n",
        "cp read 3\nimport read 4\ncp read 5\nbuild read 12\nrun read 2\n",
        "long=0\n",
    ]
    .iter()
    .enumerate()
    {
        let expected = format!("{expected}\n[exit code: 0]");
        assert!(results[index].starts_with(&expected), "{}", results[index]);
    }
    // The card, after the result of the command that waited for it.
    let card = "\n[exit code: 0]\n[waiting for the user's approval of: docker run -d --name pg -e \
        'A=b c' postgres:17]\n[docker run -d --name pg -e 'A=b c' postgres:17: approved]";
    assert!(results[1].contains(card), "{}", results[1]);
    let log = trial.docker();
    assert!(
        log.contains("args <run> <-d> <--name> <pg> <-e> <A=b c> <postgres:17>\n"),
        "{log}"
    );
    assert!(log.contains(&format!("cwd {}\n", sub.display())), "{log}");
    // The command's variable, the user's home, and nothing else of the host or the sandbox.
    assert_eq!(log.matches("env PORT=4000\n").count(), 1);
    assert!(log.contains(&format!("env HOME={}\n", trial.0.join("home").display())));
    for absent in [
        "HOST_ONLY",
        "roxy",
        "ROXY",
        "ORCHARNESS",
        &trial.project().join("bin").display().to_string(),
    ] {
        let given = log
            .lines()
            .any(|line| line.starts_with("env ") && line.contains(absent));
        assert!(!given, "{absent}: {log}");
    }
    // The next turn asks again.
    daemon.turn(&trial, SEND, "auto", &[("deny", "once")]);
}

#[test]
fn an_answer_for_one_command_asks_again_and_a_refusal_holds_for_the_turn() {
    let trial = Trial::new(
        &["docker run one; docker run two; echo end"],
        &["docker run three; echo status=$?; docker run four"],
    );
    let mut daemon = trial.start();
    let cards = daemon.turn(
        &trial,
        START,
        "auto",
        &[("allow", "once"), ("allow", "once")],
    );
    assert_eq!(cards[1]["input"]["command"], "docker run two");
    daemon.turn(&trial, SEND, "auto", &[("deny", "once")]);
    let refused = &trial.results()[1];
    assert_eq!(
        refused
            .matches("the user refused Docker for this turn")
            .count(),
        2,
        "{refused}"
    );
    assert!(refused.contains("status=126"), "{refused}");
    assert!(!trial.docker().contains("three") && !trial.docker().contains("four"));
}

#[test]
fn a_docker_card_takes_no_session_wide_answer() {
    let trial = Trial::new(&["docker run one"], &[]);
    let mut daemon = trial.start();
    daemon.begin(&trial, START, "auto");
    loop {
        let event = daemon.event();
        if event["type"] == "card" {
            let id = &event["card"]["id"];
            let answer = |scope: &str| json!({"cardId": id, "decision": "allow", "scope": scope});
            assert!(daemon.reply("harness_answer", answer("task"))["error"].is_string());
            daemon.call("harness_answer", answer("once"));
        } else if event["type"] == "status" && event["state"] == "idle" {
            break;
        }
    }
    assert!(trial.docker().contains("<one>"));
}

/// Plays the daemon on a run's approval socket: each question must hold `asked`; it is
/// answered `answer` (a `proxy::Decision` byte) after `delay`. The socket's path.
fn answer_cards(trial: &Trial, delay: Duration, answer: u8, asked: impl Into<String>) -> PathBuf {
    let asked = asked.into();
    let socket = trial.0.join("cards.sock");
    let cards = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for card in cards.incoming() {
            let mut card = card.unwrap();
            let mut question = String::new();
            BufReader::new(&card).read_line(&mut question).unwrap();
            assert!(question.contains(&asked), "{question}");
            std::thread::sleep(delay);
            let _ = card.write_all(&[answer]);
        }
    });
    socket
}

/// A card left open past what the command's call may last, its grace included (one second
/// here), takes none of its time: the session is not restarted, the command ends.
fn a_late_answer(extra: &[&str]) {
    let trial = Trial::new(
        &["curl -sS -m 30 https://late.invalid/ 2>&1; echo end"],
        &[],
    );
    let socket = answer_cards(&trial, Duration::from_secs(9), b'0', "late.invalid");
    let mut run = trial.command(&[]);
    run.args(["run", "--task", "t", "--timeout", "1", "--workdir"])
        .arg(trial.project())
        .arg("--journal")
        .arg(trial.0.join("journal.jsonl"))
        .arg("--approval-socket")
        .arg(&socket)
        .args(extra)
        .env("ORCHARNESS_BASH_GRACE_S", "1");
    assert!(run.stdin(Stdio::null()).output().unwrap().status.success());
    let result = trial.results().remove(0);
    assert!(result.contains("end\n"), "{result}");
    assert!(result.contains("late.invalid: refused"), "{result}");
    for cut in ["still running", "did not answer"] {
        assert!(!result.contains(cut), "{result}");
    }
}

/// What the cards did reaches the model masked as its output is: not the proxy's credential
/// that a command put in its arguments (a secret: `code_mode.rs`).
#[test]
fn a_card_s_lines_are_masked_as_the_output_is() {
    let command = "echo \"$HTTPS_PROXY\" > proxy.txt; \
        docker run -e P=$HTTPS_PROXY alpine >/dev/null; echo done";
    let trial = Trial::new(&[command], &[]);
    let socket = answer_cards(&trial, Duration::ZERO, b'1', "\"docker\":");
    let mut run = trial.command(&[]);
    run.args(["run", "--task", "t", "--workdir"])
        .arg(trial.project())
        .arg("--journal")
        .arg(trial.0.join("journal.jsonl"))
        .arg("--approval-socket")
        .arg(&socket);
    let out = run.stdin(Stdio::null()).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proxy = fs::read_to_string(trial.project().join("proxy.txt")).unwrap();
    let credential = proxy.trim().rsplit_once('@').unwrap().0;
    let result = trial.results().remove(0);
    assert!(
        result.contains("[waiting for the user's approval of: docker run -e P="),
        "{result}"
    );
    assert!(result.contains("[REDACTED]"), "{result}");
    assert!(!result.contains(credential), "{result}");
}

#[test]
fn a_card_open_past_the_call_s_deadline_and_grace_does_not_end_it() {
    a_late_answer(&[]);
}

#[test]
fn the_wait_for_a_card_is_counted_without_kept_outputs_too() {
    a_late_answer(&["--no-keep-outputs"]);
}

const POLL: &str =
    "for i in 1 2 3 4 5 6 7 8; do grep -q rc= out.txt && break; sleep 0.1; done; cat out.txt";

/// A first build can take longer than `--max-timeout`, which then waits for it. The card's
/// answer comes from this test, which plays the daemon on the run's approval socket.
#[test]
fn a_long_docker_command_is_not_cut_by_the_time_limit() {
    // On a busy machine the limit may fall before the command got as far as `docker`: it is cut
    // then, as any command, and nothing was tried. Docker's own log says that it got there.
    let mut first_result = String::new();
    for limit in [4, 8, 16, 32] {
        let slow = limit + 2;
        let docker = format!("docker slow {slow}");
        let first = format!("{docker} > out.txt; echo rc=$? >> out.txt");
        // Each command goes to the background after a second: these wait for it in turn.
        let mut commands = vec![&*first];
        commands.extend(vec![POLL; slow * 5 / 4 + 7]);
        let trial = Trial::new(&commands, &[]);
        let asked = format!("\"docker\":\"{docker}\"");
        let socket = answer_cards(&trial, Duration::ZERO, b'2', asked);
        let mut run = trial.command(&[]);
        run.args(["run", "--task", "t", "--timeout", "1", "--max-timeout"])
            .arg(limit.to_string())
            .arg("--workdir")
            .arg(trial.project())
            .arg("--journal")
            .arg(trial.0.join("journal.jsonl"))
            .arg("--approval-socket")
            .arg(&socket);
        assert!(run.stdin(Stdio::null()).output().unwrap().status.success());
        let results = trial.results();
        first_result = results[0].clone();
        if !first_result.contains("still running") || !trial.docker().contains("<slow>") {
            continue;
        }
        // Past `--max-timeout`, which would have killed it.
        assert!(
            results.iter().any(|r| r.starts_with("built\nrc=0\n")),
            "{results:?}"
        );
        return;
    }
    panic!("no command got as far as `docker` within 32 s: {first_result}");
}

#[test]
fn plan_full_and_unattended_runs_refuse_docker_at_once() {
    let command = "docker --version; docker ps; echo status=$?";
    for (mode, why) in [
        ("plan", "not available in Plan mode"),
        ("full", "needs the user's approval"),
    ] {
        let trial = Trial::new(&[command], &[]);
        trial.start().turn(&trial, START, mode, &[]);
        let result = trial.results().remove(0);
        assert!(
            result.starts_with("Docker version 99\n"),
            "{mode}: {result}"
        );
        assert!(
            result.contains(why) && result.contains("status=126"),
            "{mode}: {result}"
        );
        assert!(!trial.docker().contains("<ps>"));
    }
    let trial = Trial::new(&[command], &[]);
    let mut run = trial.command(&[]);
    run.args(["run", "--task", "t", "--workdir"])
        .arg(trial.project());
    run.arg("--journal").arg(trial.0.join("journal.jsonl"));
    assert!(run.stdin(Stdio::null()).output().unwrap().status.success());
    let result = trial.results().remove(0);
    assert!(result.contains("needs the user's approval"), "{result}");
    // The host's action is in the journal before it runs, the refusal too.
    let journal = fs::read_to_string(trial.0.join("journal.jsonl")).unwrap();
    let rows: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let decisions: Vec<_> = rows
        .iter()
        .filter(|row| row["role"] == "proxy")
        .map(|row| {
            (
                row["decision"].as_str().unwrap(),
                row["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(decisions[0], ("allowed", "docker --version"));
    assert_eq!(decisions[1].0, "denied");
}

#[test]
fn docker_stays_on_the_user_s_own_program_context_and_folder() {
    let trial = Trial::new(
        &[
            "docker --host=tcp://x:1 ps; docker --config . ps; docker -c other ps",
            "DOCKER_HOST=tcp://x:1 docker ps; DOCKER_CONTEXT=other docker ps",
            "cd \"$TMPDIR\" && docker ps",
        ],
        &["docker ps"],
    );
    // A `docker` the task could have written, before the real one in the user's PATH.
    let planted = trial.project().join("bin/docker");
    script("fake_docker.sh", &planted);
    let mut daemon = trial.start_with(&[planted.parent().unwrap().to_path_buf()]);
    daemon.turn(&trial, START, "auto", &[]);
    let results = trial.results();
    assert_eq!(
        results[0].matches("is refused").count(),
        3,
        "{}",
        results[0]
    );
    assert_eq!(
        results[1].matches("is refused").count(),
        2,
        "{}",
        results[1]
    );
    assert!(results[2].contains("project folder"), "{}", results[2]);
    assert_eq!(trial.docker(), "");
    daemon.turn(&trial, SEND, "auto", &[("allow", "once")]);
    assert!(trial.docker().contains("args <ps>"));
    assert!(!planted.with_file_name("docker.log").exists());
}

#[test]
fn docker_is_refused_when_the_task_could_write_its_plugins() {
    let trial = Trial::new(&["docker compose version; docker ps"], &[]);
    let config = trial.project().join("config");
    fs::create_dir(&config).unwrap();
    let mut run = trial.command(&[]);
    run.args(["run", "--task", "t", "--workdir"])
        .arg(trial.project());
    run.arg("--journal").arg(trial.0.join("journal.jsonl"));
    run.env("DOCKER_CONFIG", config).stdin(Stdio::null());
    assert!(run.output().unwrap().status.success());
    let result = trial.results().remove(0);
    assert_eq!(
        result.matches("configuration lies in the project").count(),
        2,
        "{result}"
    );
    assert_eq!(trial.docker(), "");
}

#[test]
fn docker_s_output_comes_as_it_is_written() {
    let trial = Trial::new(
        &["docker build . | while read line; do echo $line >> seen; done"],
        &[],
    );
    let (seen, go) = (trial.project().join("seen"), trial.project().join("go"));
    let read = move || fs::read_to_string(&seen).unwrap_or_default();
    let turn = std::thread::scope(|scope| {
        let turn = scope.spawn(|| {
            trial
                .start()
                .turn(&trial, START, "auto", &[("allow", "once")])
        });
        until("the first line", || read() == "first\n");
        fs::write(go, "").unwrap();
        turn.join()
    });
    turn.unwrap();
    assert_eq!(read(), "first\nsecond\n");
}

#[test]
fn stop_ends_docker_and_a_command_that_leaves_takes_its_card_away() {
    let trial = Trial::new(
        &["docker run one & until [ -e go ]; do sleep 0.1; done; kill $!; wait; docker wait two"],
        &[],
    );
    let mut daemon = trial.start();
    daemon.begin(&trial, START, "auto");
    let first = daemon.next("card")["card"]["id"].clone();
    fs::write(trial.project().join("go"), "").unwrap();
    assert_eq!(daemon.next("cardClosed")["cardId"], first);
    let second = daemon.next("card")["card"].clone();
    assert_eq!(second["input"]["command"], "docker wait two");
    let allow = json!({"cardId": second["id"], "decision": "allow", "scope": "once"});
    daemon.call("harness_answer", allow);
    let pid = trial.0.join("bin/docker.pid");
    let read = || {
        fs::read_to_string(&pid)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    until("docker's start", || !read().is_empty());
    assert!(alive(&read()));
    daemon.call("harness_stop", json!({"taskId": "t"}));
    assert!(!alive(&read()), "Docker outlived the Stop");
    assert!(!trial.docker().contains("<one>"));
}

/// The file named `name` beneath `dir`.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path());
    entries.into_iter().find_map(|path| match path.is_dir() {
        true => find(&path, name),
        false => path.ends_with(name).then_some(path),
    })
}

/// orcli's print mode answers no card: Claude Code's classifier does not stand in for the user
/// there. A client that says nothing, an older one, keeps Docker's card; one that says a person
/// answers (`attended`) runs Docker without a card (D3').
#[test]
fn only_a_turn_a_person_attends_lets_claude_code_s_classifier_allow_docker() {
    let command = "docker ps; echo rc=$?";
    let trial = Trial::new(&[command], &[command]);
    trial.judged();
    let mut daemon = trial.start();
    let without_card = |daemon: &mut Daemon, method: &str, said: (&str, bool)| {
        let mut params = json!({"taskId": "t", "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "auto", "consigne": "Use bash"});
        params[said.0] = json!(said.1);
        daemon.call(method, params);
        loop {
            let event = daemon.event();
            assert_ne!(event["type"], "card", "{event}");
            if event["type"] == "status" && event["state"] == "idle" {
                break;
            }
        }
    };
    without_card(&mut daemon, START, ("unattended", true));
    let result = trial.results().remove(0);
    assert!(result.contains("runs unattended"), "{result}");
    assert!(!trial.docker().contains("<ps>"), "{}", trial.docker());
    daemon.turn(&trial, SEND, "auto", &[("allow", "once")]);
    assert_eq!(trial.docker().matches("args <ps>").count(), 1);
    without_card(&mut daemon, SEND, ("attended", true));
    assert_eq!(trial.docker().matches("args <ps>").count(), 2);
    // Claude's cache lives five minutes until a pause has lost it, then an hour, for good.
    let runs = trial.0.join("data");
    let journal = find(&runs, "3.jsonl").expect("the third turn's journal");
    let earlier = SystemTime::now() - Duration::from_secs(6 * 60);
    fs::File::options()
        .append(true)
        .open(&journal)
        .unwrap()
        .set_modified(earlier)
        .unwrap();
    without_card(&mut daemon, SEND, ("attended", true));
    without_card(&mut daemon, SEND, ("attended", true));
    // The title asked for once a person attends is another request, with no conversation to cache.
    let lifetimes = (trial.log().into_iter())
        .filter(|row| row["argv"].is_array() && row["title_prompt"].is_null());
    let lifetimes = lifetimes.map(|row| row["env"]["CLAUDE_CODE_PROMPT_CACHE_TTL"].clone());
    assert_eq!(
        lifetimes.collect::<Vec<_>>(),
        ["5m", "5m", "5m", "1h", "1h"]
    );
}

/// The program found when the turn started is the one that runs, even to print its version.
#[test]
fn a_docker_program_replaced_during_the_turn_is_refused_even_for_its_version() {
    let wait = "until [ -e go ]; do sleep 0.05; done; ";
    let trial = Trial::new(&[&format!("{wait}docker --version; echo rc=$?")], &[]);
    let turn = std::thread::scope(|scope| {
        let turn = scope.spawn(|| trial.start().turn(&trial, START, "auto", &[]));
        until("the turn's start", || {
            trial
                .log()
                .iter()
                .any(|row| row.get("permission_answer").is_some())
        });
        let mut docker = fs::OpenOptions::new()
            .append(true)
            .open(trial.0.join("bin/docker"));
        writeln!(docker.as_mut().unwrap(), "# another docker").unwrap();
        fs::write(trial.project().join("go"), "").unwrap();
        turn.join()
    });
    turn.unwrap();
    let result = trial.results().remove(0);
    assert!(
        result.contains("changed since the turn started"),
        "{result}"
    );
    assert!(!result.contains("Docker version 99"), "{result}");
}

/// A command killed while its card waits never starts Docker, even when the user's answer
/// comes right after, before the card is seen to go; nor does that answer, given for the
/// turn, let the next command in unasked. The turn goes on.
#[test]
fn a_killed_docker_command_never_starts_on_a_late_answer() {
    let command = "docker run one & until [ -e go ]; do sleep 0.01; done; kill $!; \
        touch killed; sleep 1; docker ps; echo end";
    let trial = Trial::new(&[command], &[]);
    let mut daemon = trial.start();
    daemon.begin(&trial, START, "auto");
    let card = daemon.next("card")["card"]["id"].clone();
    fs::write(trial.project().join("go"), "").unwrap();
    let killed = trial.project().join("killed");
    while !killed.exists() {
        std::thread::sleep(Duration::from_millis(2));
    }
    let allow = json!({"cardId": card, "decision": "allow", "scope": "turn"});
    let _ = daemon.reply("harness_answer", allow);
    let next = daemon.next("card")["card"].clone();
    assert_eq!(next["input"]["command"], "docker ps", "{next}");
    let deny = json!({"cardId": next["id"], "decision": "deny", "scope": "once"});
    daemon.call("harness_answer", deny);
    until("the turn's end", || !trial.results().is_empty());
    let result = trial.results().remove(0);
    assert!(result.contains("end\n"), "{result}");
    // Taken for no answer, whichever came first: the answer, or the card seen to go.
    let unanswered = "[docker run one: nobody answered the approval card]";
    assert!(result.contains(unanswered), "{result}");
    assert!(!trial.docker().contains("<one>"), "{}", trial.docker());
    assert!(!trial.docker().contains("<ps>"), "{}", trial.docker());
}

#[test]
fn stop_ends_what_docker_started_even_once_docker_has_left() {
    let trial = Trial::new(&["docker helper"], &[]);
    let mut daemon = trial.start();
    daemon.begin(&trial, START, "auto");
    let card = daemon.next("card")["card"]["id"].clone();
    let allow = json!({"cardId": card, "decision": "allow", "scope": "once"});
    daemon.call("harness_answer", allow);
    let pid = trial.0.join("bin/helper.pid");
    let read = || {
        fs::read_to_string(&pid)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    until("the helper's start", || !read().is_empty());
    assert!(alive(&read()));
    daemon.call("harness_stop", json!({"taskId": "t"}));
    assert!(!alive(&read()), "Docker's helper outlived the Stop");
}

/// The same once the CLI has exited by itself, its helper still holding its output.
#[test]
fn stop_ends_what_docker_left_holding_its_output() {
    let trial = Trial::new(&["docker leave; sleep 30"], &[]);
    let mut daemon = trial.start();
    daemon.begin(&trial, START, "auto");
    let card = daemon.next("card")["card"]["id"].clone();
    let allow = json!({"cardId": card, "decision": "allow", "scope": "once"});
    daemon.call("harness_answer", allow);
    let pid = trial.0.join("bin/helper.pid");
    let read = || {
        fs::read_to_string(&pid)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    until("the helper's start", || !read().is_empty());
    assert!(alive(&read()));
    daemon.call("harness_stop", json!({"taskId": "t"}));
    assert!(!alive(&read()), "Docker's helper outlived the Stop");
}

#[test]
fn what_a_turn_made_stays_usable_until_the_user_changes_it() {
    // A new content each turn: each commit is one more.
    let next = "cat .env; cat old/.env; cat old/.git/config; echo x >> old/.git/config; \
        cd api && git rev-list --count HEAD 2>/dev/null > b; git add b && \
        git -c user.name=t -c user.email=t@t commit -qm b && echo committed";
    let made = "echo PORT=3000 > .env && git init -q api";
    let trial = Trial::new(&[made], &[next]);
    let old = trial.project().join("old");
    fs::create_dir_all(old.join(".git")).unwrap();
    fs::write(old.join(".env"), "KEY=before-the-task").unwrap();
    fs::write(old.join(".git/config"), "[core]\n").unwrap();
    let mut daemon = trial.start();
    for method in [START, SEND, SEND] {
        daemon.turn(&trial, method, "auto", &[]);
    }
    // A restart of the daemon keeps the list, and so does another mode.
    drop(daemon);
    let mut daemon = trial.start();
    daemon.turn(&trial, "harness_resume", "full", &[]);
    fs::write(trial.project().join(".env"), "PORT=3000\nKEY=real").unwrap();
    daemon.turn(&trial, SEND, "auto", &[]);

    let results = trial.results();
    assert_eq!(results.len(), 5);
    // The repository the task made: a file more at each turn is a commit more.
    for result in &results[1..4] {
        assert!(result.contains("PORT=3000\n"), "{result}");
        assert!(!result.contains("before-the-task"), "{result}");
    }
    // After the restart and the changes of mode too.
    for result in &results[1..5] {
        assert!(result.contains("committed"), "{result}");
    }
    assert_eq!(
        fs::read_to_string(old.join(".git/config")).unwrap(),
        "[core]\n"
    );
    // The user's key came between two turns.
    assert!(
        !results[4].contains("PORT=3000") && !results[4].contains("KEY=real"),
        "{}",
        results[4]
    );
}

#[test]
fn a_session_reads_its_user_s_instructions_and_a_bare_run_none() {
    let prompt = |trial: &Trial| {
        let system = |row: &Value| row["system"].as_str().map(str::to_owned);
        trial.log().iter().find_map(system).unwrap()
    };
    let bare = |trial: &Trial| {
        let mut run = trial.command(&[]);
        run.args(["run", "--task", "t", "--workdir"])
            .arg(trial.project());
        run.arg("--journal").arg(trial.0.join("journal.jsonl"));
        assert!(run.stdin(Stdio::null()).output().unwrap().status.success());
        prompt(trial)
    };
    let write = |path: PathBuf, text: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let project = |user: bool| {
        let trial = Trial::new(&[], &[]);
        write(trial.project().join("AGENTS.md"), "Shared rule.\n");
        write(
            trial.project().join("skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: How to deploy.\n---\n",
        );
        if user {
            write(trial.project().join("CLAUDE.md"), "Claude rule.\n");
            write(
                trial.0.join("home/.claude/CLAUDE.md"),
                "Always answer in French.\n",
            );
            write(
                trial.0.join("home/.config/orcharness/AGENTS.md"),
                "Other engines.\n",
            );
            write(
                trial.0.join("home/.claude/skills/mine/SKILL.md"),
                "---\nname: mine\ndescription: The user's own.\n---\n",
            );
        }
        trial
    };
    // The bench's run: to the byte what it was, whatever instructions lie around.
    let before = bare(&project(false));
    assert!(
        before.contains(".\n\n# AGENTS.md\n\nShared rule.\n\n# Skills"),
        "{before}"
    );
    assert_eq!(bare(&project(true)), before);

    let trial = project(true);
    trial.start().turn(&trial, START, "auto", &[]);
    let system = prompt(&trial);
    let user = "Always answer in French.\n\n# CLAUDE.md\n\nClaude rule.\n\n# Skills";
    assert!(
        system.contains("# The user's instructions\n") && system.contains(user),
        "{system}"
    );
    assert!(
        !system.contains("Shared rule") && !system.contains("Other engines"),
        "{system}"
    );
    // The skills of a project are nobody's word without a Kernel that says the user trusts them.
    assert!(
        system.contains("- mine: ") && !system.contains("deploy"),
        "{system}"
    );

    // Instructions that do not read stop the turn with their name, not without a word.
    let trial = project(false);
    fs::create_dir_all(trial.0.join("home/.claude/CLAUDE.md")).unwrap();
    let mut daemon = trial.start();
    let refused = daemon.reply(
        START,
        json!({"taskId": "t", "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "auto", "consigne": "Use bash"}),
    );
    let why = refused["error"].to_string();
    assert!(
        why.contains("CLAUDE.md") && why.contains("cannot be read"),
        "{refused}"
    );
    // Made readable, the same start goes through.
    fs::remove_dir(trial.0.join("home/.claude/CLAUDE.md")).unwrap();
    write(trial.0.join("home/.claude/CLAUDE.md"), "Fixed rule.\n");
    daemon.turn(&trial, START, "auto", &[]);
    assert!(prompt(&trial).contains("Fixed rule."));
    // Unreadable again before the next message: refused before its attachment is written.
    fs::remove_file(trial.0.join("home/.claude/CLAUDE.md")).unwrap();
    fs::create_dir(trial.0.join("home/.claude/CLAUDE.md")).unwrap();
    let refused = daemon.reply(
        SEND,
        json!({"taskId": "t", "permissionMode": "auto", "consigne": "Read it",
            "attachments": [{"name": "notes.txt", "content": "data:text/plain;base64,am9pbmVk"}]}),
    );
    assert!(
        refused["error"].to_string().contains("cannot be read"),
        "{refused}"
    );
    assert!(!trial.project().join(".orcharness-attachments").exists());
}
