//! The network of a kernel in Auto under Seatbelt: what the harness decides of each
//! connection, through a double of the host's proxy that answers for the hosts it allows.
//! The proxy itself is tested in `orcharness-kernel-host` (`web/proxy.rs`), the sandbox in
//! `orcharness-kernel-sandbox` (`tests/seatbelt.rs`).
use crate::own_files::Judging;
use crate::support::{allow, cell, python, tempdir, Collect, Scripted};
use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::harness::{ProxyGate, RunningProxy};
use orcharness_kernel::permissions::{
    Answer, Approver, Card, CardPayload, Decision, PermissionMode, Rule, Scope, Unanswered,
};
use orcharness_kernel::{analysis, Harness, HarnessConfig, Task};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Defines `ask(host, port=443, url=…)`, the status the proxy answers.
pub(crate) const ASK: &str = r#"
import base64, os, socket, threading, urllib.parse
def ask(host, port=443, url=None):
    proxy = urllib.parse.urlparse(url or os.environ['HTTPS_PROXY'])
    with socket.create_connection((proxy.hostname, proxy.port), 30) as s:
        user = base64.b64encode(f'{proxy.username}:{proxy.password}'.encode()).decode()
        s.sendall(f'CONNECT {host}:{port} HTTP/1.1\r\nProxy-Authorization: Basic {user}\r\n\r\n'.encode())
        return int(s.recv(4096).split()[1])
"#;

struct Double {
    port: u16,
    stopped: Arc<AtomicBool>,
}

impl RunningProxy for Double {
    fn port(&self) -> u16 {
        self.port
    }
    fn alive(&self) -> bool {
        !self.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for Double {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

pub(crate) fn double(
    gate: Arc<dyn ProxyGate>,
    port: u16,
) -> std::io::Result<Box<dyn RunningProxy>> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let port = listener.local_addr()?.port();
    let stopped = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&stopped);
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            if ended.load(Ordering::SeqCst) {
                return;
            }
            let (gate, ended) = (Arc::clone(&gate), Arc::clone(&ended));
            std::thread::spawn(move || answer(client, &*gate, &ended));
        }
    });
    Ok(Box::new(Double { port, stopped }))
}

/// `late.example`'s connections: how many were allowed, when they may fail, how many did.
struct Late {
    allowed: AtomicUsize,
    release: AtomicBool,
    failed: AtomicUsize,
}

static LATE: Late = Late {
    allowed: AtomicUsize::new(0),
    release: AtomicBool::new(false),
    failed: AtomicUsize::new(0),
};

/// The longest anything of `late.example` waits for the next step.
const LATE_WAIT: Duration = Duration::from_secs(20);

/// Set by `fail.example`: the next start of `flaky` on a known port fails.
static FAIL_ONCE: AtomicBool = AtomicBool::new(false);

/// [`double`], whose next start after `fail.example` cannot bind.
fn flaky(gate: Arc<dyn ProxyGate>, port: u16) -> std::io::Result<Box<dyn RunningProxy>> {
    if port != 0 && FAIL_ONCE.swap(false, Ordering::SeqCst) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "busy for a moment",
        ));
    }
    double(gate, port)
}

fn answer(mut client: TcpStream, gate: &dyn ProxyGate, stopped: &AtomicBool) {
    let mut head = [0u8; 2048];
    let read = client.read(&mut head).unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..read]).into_owned();
    let target = head.split(' ').nth(1).unwrap_or_default();
    let (host, port) = target.rsplit_once(':').unwrap_or((target, "0"));
    let credential = head
        .split_once("Basic ")
        .and_then(|(_, rest)| rest.lines().next())
        .and_then(|text| orcharness_kernel::image::decode_base64(text.trim()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| text.split_once(':').map(|(user, _)| user.to_owned()))
        .unwrap_or_default();
    let mut tunnel = None;
    let status = match gate.knows(&credential) {
        // As a proxy that fell: what listens is gone until it is started again.
        _ if host == "stop.example" || host == "fail.example" => {
            // And it will not start again at once (`flaky`).
            if host == "fail.example" {
                FAIL_ONCE.store(true, Ordering::SeqCst);
            }
            stopped.store(true, Ordering::SeqCst);
            "200"
        }
        false => "407",
        // As the host's proxy before a host that answers late, once its cell gave up: it
        // fails when the test says so ([`LATE`]).
        true if host == "late.example" => match gate.allow(&credential, host, 443) {
            Ok(allowed) => {
                LATE.allowed.fetch_add(1, Ordering::SeqCst);
                let started = std::time::Instant::now();
                while !LATE.release.load(Ordering::SeqCst) && started.elapsed() < LATE_WAIT {
                    std::thread::sleep(Duration::from_millis(20));
                }
                gate.failed(&credential, &allowed, host, "it did not answer in time");
                LATE.failed.fetch_add(1, Ordering::SeqCst);
                "502"
            }
            Err(_) => "403",
        },
        true => match gate.allow(&credential, host, port.parse().unwrap_or(0)) {
            // As the host's proxy: no success for an answer that already ended, and the
            // command that asked is told why.
            Ok(allowed) if gate.holds(&credential, &allowed.lease) => {
                tunnel = Some(allowed.lease);
                "200"
            }
            Ok(allowed) => {
                gate.failed(
                    &credential,
                    &allowed,
                    host,
                    "the answer that allowed it ended",
                );
                "403"
            }
            Err(_) => "403",
        },
    };
    // Whole, as the probe reads it: once.
    let _ = client.write_all(format!("HTTP/1.1 {status} \r\n\r\n").as_bytes());
    if stopped.load(Ordering::SeqCst) {
        if let Ok(own) = client.local_addr() {
            let _ = TcpStream::connect(own);
        }
    }
    // A tunnel echoes in capitals as long as the answer that opened it holds, as the
    // host's proxy carries one.
    let Some(lease) = tunnel else {
        return;
    };
    let _ = client.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buffer = [0u8; 256];
    while gate.holds(&credential, &lease) {
        match client.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                let _ = client.write_all(&buffer[..read].to_ascii_uppercase());
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    }
    let _ = client.shutdown(std::net::Shutdown::Both);
}

fn open(dir: &Path, name: &str, approver: Arc<dyn Approver>) -> Option<(Harness, PathBuf)> {
    open_with(dir, name, approver, |_| ())
}

fn open_with(
    dir: &Path,
    name: &str,
    approver: Arc<dyn Approver>,
    change: impl FnOnce(&mut HarnessConfig),
) -> Option<(Harness, PathBuf)> {
    let python = python()?;
    if !orcharness_kernel::sandbox::testing::seatbelt_or_skip() {
        return None;
    }
    let folder = dir.join(format!("project-{name}"));
    std::fs::create_dir_all(&folder).unwrap();
    let mut config = HarnessConfig::new(dir.join(format!("data-{name}")));
    config.python = Some(python);
    config.proxy = Some(double);
    change(&mut config);
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    Some((harness, folder))
}

fn task(harness: &Harness, folder: &Path, id: &str, mode: PermissionMode) -> Task {
    harness
        .create_task_in_folder_with(folder, id, mode, None)
        .unwrap()
}

/// Several cells in one turn; what each returned.
fn turn(harness: &Harness, task: &mut Task, cells: &[&str]) -> Vec<Value> {
    let mut engine = ScriptedEngine::from_cells(cells);
    harness.run_turn(task, "Cherche", &mut engine).unwrap();
    let results: Vec<_> = harness
        .journal()
        .task_events(&task.id)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "kernel.result")
        .map(|e| e.payload["outcome"].clone())
        .collect();
    results[results.len() - cells.len()..].to_vec()
}

pub(crate) fn connections(harness: &Harness, task: &str) -> Vec<(String, String, String)> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .iter()
        .filter(|e| e.kind == "kernel.connection")
        .map(|e| {
            let p = &e.payload;
            (text(&p["host"]), text(&p["decision"]), text(&p["by"]))
        })
        .collect()
}

fn output(harness: &Harness, task: &str) -> String {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn refuse() -> Answer {
    Decision::Deny {
        reason: "refused by the user".into(),
    }
    .into()
}

/// Opens a tunnel to `host` and keeps it (`tunnel`); whether one still carries data
/// (`alive`).
const TUNNEL: &str = r#"
import base64, os, socket, time, urllib.parse
def tunnel(host):
    proxy = urllib.parse.urlparse(os.environ['HTTPS_PROXY'])
    s = socket.create_connection((proxy.hostname, proxy.port), 30)
    user = base64.b64encode(f'{proxy.username}:{proxy.password}'.encode()).decode()
    s.sendall(f'CONNECT {host}:443 HTTP/1.1\r\nProxy-Authorization: Basic {user}\r\n\r\n'.encode())
    return s, int(s.recv(4096).split()[1])
def alive(s):
    try:
        s.settimeout(3)
        s.sendall(b'ping')
        return s.recv(4) == b'PING'
    except OSError:
        return False
"#;

/// Ninth review: a tunnel allowed once is the cell's. A persistent session that keeps it
/// finds it closed in the next cell, whose own connection asks again.
#[test]
fn a_tunnel_allowed_once_closes_with_its_cell() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Once), refuse()]);
    let Some((h, folder)) = open(dir.path(), "once", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "once", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!(
                "{TUNNEL}\nsession, status = tunnel('example.test')\n(status, alive(session))"
            ),
            "time.sleep(0.3)\n(alive(session), tunnel('example.test')[1])",
        ],
    );
    assert_eq!(results[0]["value"], "(200, True)", "{results:?}");
    assert_eq!(results[1]["value"], "(False, 403)", "{results:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 2);
}

/// Ninth review: a tunnel allowed for the turn outlives its cell, until the task meets a
/// secret; a registry's stays.
#[test]
fn a_secret_met_closes_the_tunnels_but_a_registrys() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Turn)]);
    let Some((h, folder)) = open(dir.path(), "tainted", cards.clone()) else {
        return;
    };
    std::fs::write(folder.join(".env"), "KEY=value-of-the-user\n").unwrap();
    let mut t = task(&h, &folder, "tainted", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!(
                "{TUNNEL}\nsession, status = tunnel('example.test')\nregistry, _ = tunnel('pypi.org')\n\
                 (status, alive(session), alive(registry))"
            ),
            "alive(session)",
            "len(open('.env').read())\ntime.sleep(0.3)\n(alive(session), alive(registry))",
        ],
    );
    assert_eq!(results[0]["value"], "(200, True, True)", "{results:?}");
    assert_eq!(results[1]["value"], "True", "{results:?}");
    assert_eq!(results[2]["value"], "(False, True)", "{results:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 1);
}

#[test]
fn package_registries_open_without_a_card_even_for_a_tainted_task() {
    let dir = tempdir();
    let cards = Scripted::new(vec![]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    // The user's own `.env`: reading it taints (one the task makes would not).
    std::fs::write(folder.join(".env"), "KEY=value-of-the-user\n").unwrap();
    let mut t = task(&h, &folder, "registry", PermissionMode::Auto);
    let hosts = [
        "registry.npmjs.org",
        "pypi.org",
        "files.pythonhosted.org",
        "index.crates.io",
        "static.crates.io",
        "proxy.golang.org",
        "sum.golang.org",
    ];
    // `.env` read by a cell taints the task: an install stays an install.
    let results = turn(
        &h,
        &mut t,
        &[
            "len(open('.env').read()) > 0",
            &format!("{ASK}\n[ask(host) for host in {hosts:?}], ask('Registry.NPMJS.org.')"),
            // Another port of the same host, and a name that only looks like one: the last
            // takes a card, which nobody allows here.
            "ask('registry.npmjs.org', 80), ask('registry.npmjs.org.evil.example')",
        ],
    );
    assert_eq!(
        results[1]["value"], "([200, 200, 200, 200, 200, 200, 200], 200)",
        "{results:?}"
    );
    assert_eq!(results[2]["value"], "(403, 403)", "{results:?}");
    let cards = cards.1.lock().unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0].name, "net.connect");
    assert_eq!(
        cards[0].input,
        json!({"host": "registry.npmjs.org.evil.example", "port": 443})
    );
    assert!(
        cards[0]
            .summary
            .contains("registry.npmjs.org.evil.example:443"),
        "{}",
        cards[0].summary
    );
    // The tainted exit: a card of its own, that no answer groups.
    assert!(!cards[0].groupable && cards[0].taint.is_some());
    let seen = connections(&h, "registry");
    assert_eq!(seen.iter().filter(|c| c.2 == "registry").count(), 8);
    assert!(seen.contains(&("registry.npmjs.org".into(), "deny".into(), "proxy".into())));
    let events = h.journal().task_events("registry").unwrap();
    let report = orcharness_kernel::analysis::analyze(&events);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
}

/// What the kernel reads counts before its next connection (fifth review): a cell that
/// opens the user's `.env`, however it names it, or runs a command whose arguments name
/// it, then connects in the same cell, gets the tainted exit's own card.
#[test]
fn a_read_seen_by_the_kernel_taints_its_next_connection() {
    let dir = tempdir();
    let cards = Scripted::new(vec![]);
    let Some((h, folder)) = open(dir.path(), "read", cards.clone()) else {
        return;
    };
    std::fs::write(folder.join(".env"), "KEY=value-of-the-user\n").unwrap();
    for (index, read) in [
        "len(open('.e' + 'nv').read())",
        "import os; os.system('cat .env > /dev/null')",
        "import subprocess; subprocess.run(['cat', '.env'], capture_output=True).returncode",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("read-{index}");
        let mut t = task(&h, &folder, &id, PermissionMode::Auto);
        let results = turn(
            &h,
            &mut t,
            &[&format!("{ASK}\n{read}\nask('example.test')")],
        );
        assert_eq!(results[0]["value"], "403", "{read}: {results:?}");
        let cards = cards.1.lock().unwrap();
        let card = cards.last().unwrap();
        assert_eq!(card.name, "net.connect", "{read}");
        assert_eq!(
            card.taint.as_deref(),
            Some("context tainted by `.env`"),
            "{read}"
        );
        assert!(!card.groupable, "{read}");
        drop(cards);
        h.close_task(t).unwrap();
    }
    assert_eq!(cards.1.lock().unwrap().len(), 3);
}

#[test]
fn another_host_asks_once_per_cell_or_turn_and_a_refusal_holds_for_the_turn() {
    let dir = tempdir();
    let cards = Scripted::new(vec![
        allow(Scope::Once),
        refuse(),
        allow(Scope::Turn),
        allow(Scope::Once),
    ]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "cards", PermissionMode::Auto);
    let many = "
answers = []
threads = [threading.Thread(target=lambda: answers.append(ask('docs.example'))) for _ in range(5)]
[x.start() for x in threads]; [x.join() for x in threads]
answers";
    let asked = |n: usize| assert_eq!(cards.1.lock().unwrap().len(), n);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!("{ASK}{many}"),
            // « Once » was for that cell. Refused in this one, and for the turn.
            &format!("ask('docs.example'), ask('docs.example'), ask('registry.npmjs.org'){many}"),
            "ask('docs.example')",
        ],
    );
    assert_eq!(results[0]["value"], "[200, 200, 200, 200, 200]");
    assert_eq!(results[1]["value"], "[403, 403, 403, 403, 403]");
    assert_eq!(results[2]["value"], "403");
    asked(2);
    assert!(cards.1.lock().unwrap().iter().all(|card| card.groupable));
    // The model reads why, once per cell, where a program prints `403` at best.
    let told = output(&h, "cards");
    let notice = "[orcharness] Connection to docs.example:443 refused: refused by the user.\n";
    assert_eq!(told.matches(notice).count(), 2, "{told}");
    // A new turn forgets the refusal; this answer covers it whole, for this host only.
    let results = turn(
        &h,
        &mut t,
        &[
            "ask('docs.example')",
            "ask('docs.example')",
            "ask('other.example')",
        ],
    );
    let values: Vec<_> = results.iter().map(|r| r["value"].clone()).collect();
    assert_eq!(values, ["200", "200", "200"]);
    asked(4);
    // And the next one asks again: nobody is left to answer yes.
    assert_eq!(cell(&h, &mut t, "ask('docs.example')")["value"], "403");
    asked(5);
    // The answer of a task is not another's.
    let mut other = task(&h, &folder, "other", PermissionMode::Auto);
    assert_eq!(
        cell(&h, &mut other, &format!("{ASK}\nask('docs.example')"))["value"],
        "403"
    );
    asked(6);
}

/// Answers `yes` after a while, or never: then the card waits for what ends it.
struct Slow {
    answers_after: Option<Duration>,
    withdrawn: Mutex<Vec<String>>,
}

impl Approver for Slow {
    fn decide(&self, _: &Card) -> Answer {
        unreachable!("a connection's card can be withdrawn")
    }
    fn decide_while(&self, card: &Card, _: CardPayload, gone: &dyn Fn() -> bool) -> Answer {
        let started = std::time::Instant::now();
        while !gone() {
            if self.answers_after.is_some_and(|t| started.elapsed() >= t) {
                return allow(Scope::Once);
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "never withdrawn"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        self.withdrawn.lock().unwrap().push(card.id.clone());
        Decision::Deny {
            reason: "what asked for it ended first".into(),
        }
        .into()
    }
}

#[test]
fn a_card_goes_with_the_cell_or_the_command_that_raised_it() {
    let dir = tempdir();
    let approver = Arc::new(Slow {
        answers_after: None,
        withdrawn: Mutex::default(),
    });
    let Some((h, folder)) = open(dir.path(), "a", approver.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "withdrawn", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            // The connection outlives the cell, on a thread of the kernel.
            &format!(
                "{ASK}\nlate = []\nx = threading.Thread(target=lambda: late.append(ask('docs.example')))\nx.start(); x.join(1); late"
            ),
            "x.join(10); late",
            // A command stopped while its card is up.
            &format!(
                "open('ask.py', 'w').write({ASK:?} + \"\\nprint(ask('job.example'))\")\n\
                 job = orcharness.run('python3 ask.py')\n\
                 before = job.wait(3)['status']; job.cancel(); before, job.wait()['status']"
            ),
        ],
    );
    assert_eq!(results[0]["value"], "[]");
    assert_eq!(results[1]["value"], "[403]", "{results:?}");
    assert_eq!(results[2]["value"], "('running', 'interrupted')");
    for _ in 0..100 {
        if approver.withdrawn.lock().unwrap().len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(approver.withdrawn.lock().unwrap().len(), 2);
    // Nobody refused it: the same turn may ask again, and the journal says who withdrew it.
    let events = h.journal().task_events("withdrawn").unwrap();
    let decided: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["cardId"].is_string())
        .map(|e| (e.payload["by"].clone(), e.payload["connection"].clone()))
        .collect();
    assert_eq!(
        decided,
        [
            (json!("harness"), json!("docs.example")),
            (json!("harness"), json!("job.example"))
        ]
    );
}

/// The time a person takes to answer is not the cell's: here longer than its limit.
#[test]
fn a_cell_waiting_for_an_answer_does_not_run_out_of_time() {
    let dir = tempdir();
    let approver = Arc::new(Slow {
        answers_after: Some(Duration::from_secs(4)),
        withdrawn: Mutex::default(),
    });
    let Some((h, folder)) = open_with(dir.path(), "a", approver, |config| {
        config.exec_timeout = Duration::from_secs(2);
    }) else {
        return;
    };
    let mut t = task(&h, &folder, "slow", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!("{ASK}\nask('docs.example')"),
            // Its own time still ends it.
            "import time; time.sleep(8)",
        ],
    );
    assert_eq!(results[0]["value"], "200", "{results:?}");
    assert_eq!(results[1]["status"], "interrupted", "{results:?}");
}

#[test]
fn a_command_and_each_task_have_their_own_credential_which_ends_with_them() {
    let dir = tempdir();
    let cards = Scripted::new(vec![]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    let mut first = task(&h, &folder, "first", PermissionMode::Auto);
    let mut second = task(&h, &folder, "second", PermissionMode::Auto);
    let url = |value: &Value| {
        value["value"]
            .as_str()
            .unwrap()
            .trim_matches('\'')
            .to_owned()
    };
    let theirs = url(&cell(
        &h,
        &mut second,
        "import os; os.environ['HTTPS_PROXY']",
    ));
    let results = turn(
        &h,
        &mut first,
        &[
            &format!("{ASK}\nask('pypi.org'), ask('pypi.org', url={theirs:?})"),
            &format!(
                "open('ask.py', 'w').write({ASK:?} + \"\\nprint(ask('pypi.org'), os.environ['HTTPS_PROXY'])\")\n\
                 job = orcharness.run('python3 ask.py'); job.wait(); status, theirs = job.output().split()\n\
                 status, theirs != os.environ['HTTPS_PROXY'], ask('pypi.org', url=theirs), ask('pypi.org')"
            ),
        ],
    );
    // The other task's proxy is another program's port, opened after this one's list or
    // before: closed, or open to a credential it only knows from there.
    let first_answer = results[0].to_string();
    assert!(
        first_answer.contains("Operation not permitted") || first_answer.contains("(200, "),
        "{first_answer}"
    );
    assert_eq!(
        results[1]["value"], "('200', True, 407, 200)",
        "{results:?}"
    );
    let port = |url: &str| url.rsplit(':').next().unwrap().parse::<u16>().unwrap();
    // Printed, it is no secret that taints the task.
    turn(&h, &mut first, &["print(os.environ['HTTPS_PROXY'])"]);
    let events = h.journal().task_events("first").unwrap();
    assert!(!events.iter().any(|e| e.kind == "task.tainted"), "tainted");
    // Closed, a task takes its proxy with it, and what its installs downloaded.
    let made = cell(
        &h,
        &mut second,
        "os.makedirs(os.environ['npm_config_cache']); os.path.dirname(os.environ['npm_config_cache'])",
    );
    let packages = PathBuf::from(url(&made));
    assert!(packages.join("npm").is_dir(), "{made}");
    // One cache for the kernel and its commands, pnpm's store included: what one writes,
    // the other reads.
    let shared = cell(
        &h,
        &mut second,
        "stores = lambda: (os.environ['npm_config_cache'], os.path.join(os.environ['XDG_DATA_HOME'], 'pnpm'))\n\
         for store in stores():\n    os.makedirs(store, exist_ok=True); open(os.path.join(store, 'kernel'), 'w').write('k')\n\
         job = orcharness.run(['python3', '-c', \"import os\\nfor store in (os.environ['npm_config_cache'], os.path.join(os.environ['XDG_DATA_HOME'], 'pnpm')):\\n    print(sorted(os.listdir(store)))\\n    open(os.path.join(store, 'command'), 'w').write('c')\"])\n\
         job.wait(); job.output().split(), [sorted(os.listdir(store)) for store in stores()]",
    );
    assert_eq!(
        shared["value"],
        "([\"['kernel']\", \"['kernel']\"], [['command', 'kernel'], ['command', 'kernel']])",
        "{shared}"
    );
    h.close_task(second).unwrap();
    assert!(!packages.exists());
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        TcpStream::connect(("127.0.0.1", port(&theirs))).is_err()
    });
    assert!(gone, "the proxy of a closed task still listens");
    assert!(cards.1.lock().unwrap().is_empty());
}

#[test]
fn plan_has_no_network_a_deny_rule_refuses_registries_and_the_switch_removes_the_way_out() {
    let dir = tempdir();
    let probe = "
import os, socket
def can(f):
    try: f(); return True
    except OSError: return False
('HTTPS_PROXY' in os.environ, can(lambda: socket.create_server(('127.0.0.1', 0))))";
    let Some((h, folder)) = open(dir.path(), "plan", Scripted::new(vec![])) else {
        return;
    };
    let mut plan = task(&h, &folder, "plan", PermissionMode::Plan);
    assert_eq!(cell(&h, &mut plan, probe)["value"], "(False, False)");
    // Auto opens it, on a kernel started again; and Plan closes it.
    h.set_mode(&mut plan, PermissionMode::Auto).unwrap();
    assert_eq!(cell(&h, &mut plan, probe)["value"], "(True, True)");
    h.set_mode(&mut plan, PermissionMode::Plan).unwrap();
    assert_eq!(cell(&h, &mut plan, probe)["value"], "(False, False)");

    let cards = Scripted::new(vec![]);
    let denied = open_with(dir.path(), "denied", cards.clone(), |config| {
        let rules = &mut config.policy.rules;
        rules.insert("host:net.connect".into(), Rule::Deny);
    });
    let (h, folder) = denied.unwrap();
    let mut t = task(&h, &folder, "denied", PermissionMode::Auto);
    let result = cell(&h, &mut t, &format!("{ASK}\nask('registry.npmjs.org')"));
    assert_eq!(result["value"], "403", "{result}");
    assert!(cards.1.lock().unwrap().is_empty());

    // Web access off: its own servers only, and the engine is told so.
    let (h, folder) = open_with(dir.path(), "off", cards, |config| {
        let data = config.data_dir.clone();
        config.flags =
            orcharness_kernel::flags::Flags::load(&data, Some("web.access=off"), &[]).unwrap();
    })
    .unwrap();
    let mut t = task(&h, &folder, "off", PermissionMode::Auto);
    assert_eq!(cell(&h, &mut t, probe)["value"], "(False, True)");
    let context = t
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(
        context.contains("No connection leaves this machine"),
        "{context}"
    );
}

/// A cell never asks for a connection as a call: only the proxy does.
#[test]
fn a_connection_is_not_a_call_a_cell_can_make() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Task)]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "call", PermissionMode::Auto);
    let result = cell(
        &h,
        &mut t,
        "orcharness.call('net.connect', host='docs.example', port=443)",
    );
    assert!(
        result.to_string().contains("unknown host method"),
        "{result}"
    );
    assert!(cards.1.lock().unwrap().is_empty());
}

/// A5: a restart that failed once does not lose the port the kernels know.
#[test]
fn a_proxy_that_could_not_start_again_at_once_comes_back_on_its_port() {
    let dir = tempdir();
    let Some((h, folder)) = open_with(dir.path(), "a", Scripted::new(vec![]), |config| {
        config.proxy = Some(flaky);
    }) else {
        return;
    };
    let mut t = task(&h, &folder, "flaky", PermissionMode::Auto);
    let tried = "def tried():\n    try:\n        return ask('pypi.org')\n    except OSError:\n        return 'down'\ntried()";
    let results = turn(
        &h,
        &mut t,
        &[
            &format!("{ASK}\nask('pypi.org'), ask('fail.example')"),
            tried,
            tried,
        ],
    );
    assert_eq!(results[0]["value"], "(200, 200)");
    assert_eq!(results[1]["value"], "'down'", "{results:?}");
    assert_eq!(results[2]["value"], "200", "{results:?}");
}

/// B8: a host is allowed once or for the turn, never for the task: the card says so to its
/// client, and an older client's « task » covers the turn.
#[test]
fn a_host_is_allowed_for_the_turn_at_most() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Task), refuse()]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "turn-at-most", PermissionMode::Auto);
    let first = turn(
        &h,
        &mut t,
        &[
            &format!("{ASK}\nask('docs.example')"),
            "ask('docs.example')",
        ],
    );
    assert_eq!(
        (&first[0]["value"], &first[1]["value"]),
        (&json!("200"), &json!("200"))
    );
    let second = turn(&h, &mut t, &["ask('docs.example')"]);
    assert_eq!(second[0]["value"], "403", "{second:?}");
    let cards = cards.1.lock().unwrap();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0].input["allowForTurn"], true);
    let events = h.journal().task_events("turn-at-most").unwrap();
    let scope = events
        .iter()
        .find(|e| e.kind == "permission.decided" && e.payload["cardId"] == json!(cards[0].id))
        .map(|e| e.payload["scope"].clone());
    assert_eq!(scope, Some(json!("turn")));
}

/// The command of these tests: asks for `docs.example`, waits for a file `go`, asks again.
fn twice() -> String {
    format!(
        "{ASK}\nimport time\nprint(ask('docs.example'), flush=True)\n\
         while not os.path.exists('go'): time.sleep(0.05)\nprint(ask('docs.example'), flush=True)"
    )
}

/// Starts [`twice`] as a background command and waits for its first answer.
fn start_twice() -> String {
    format!(
        "{ASK}\nimport time\nopen('twice.py', 'w').write({:?})\n\
         job = orcharness.run('python3 twice.py', timeout=60)\n\
         while not job.output().split() and job.status()['status'] == 'running': time.sleep(0.05)\n\
         job.output().split()[:1]",
        twice()
    )
}

/// A3 (second review): a refusal for the turn holds against what a command was allowed
/// before it, once, for itself.
#[test]
fn a_refusal_of_the_turn_holds_against_a_commands_earlier_answer() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Once), refuse()]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "refused-after", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &start_twice(),
            "ask('docs.example')",
            "open('go', 'w').write('x'); job.wait(); job.output().split()[:2]",
        ],
    );
    assert_eq!(results[0]["value"], "['200']", "{results:?}");
    assert_eq!(results[1]["value"], "403", "{results:?}");
    assert_eq!(results[2]["value"], "['200', '403']", "{results:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 2);
}

/// A4 (second review): an answer for its command alone reaches as far as that command,
/// whatever grant of the turn exists for the host: the next turn does not ask it again.
#[test]
fn a_commands_own_answer_is_not_taken_for_the_turns() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Turn), allow(Scope::Once)]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    std::fs::write(folder.join(".env"), "KEY=Zx9the-key-of-the-user\n").unwrap();
    let mut t = task(&h, &folder, "own-answer", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!("{ASK}\nask('docs.example')"),
            // Tainted: the command's card is its own, never grouped.
            "len(open('.env').read())",
            &start_twice(),
        ],
    );
    assert_eq!(results[0]["value"], "200", "{results:?}");
    assert_eq!(results[2]["value"], "['200']", "{results:?}");
    let second = turn(
        &h,
        &mut t,
        &["open('go', 'w').write('x'); job.wait(); job.output().split()[:2]"],
    );
    assert_eq!(second[0]["value"], "['200', '200']", "{second:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 2);
}

/// A5 (second review): a command the user runs between turns answers to the upcoming
/// turn: the last turn's grant does not cover it, nor does its refusal hold.
#[test]
fn a_user_shell_command_answers_to_the_upcoming_turn() {
    for (first, then, expected) in [
        (allow(Scope::Turn), refuse(), "403"),
        (refuse(), allow(Scope::Once), "200"),
    ] {
        let dir = tempdir();
        let cards = Scripted::new(vec![first, then]);
        let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
            return;
        };
        let mut t = task(&h, &folder, "shell", PermissionMode::Auto);
        turn(
            &h,
            &mut t,
            &[&format!(
                "{ASK}\nopen('once.py', 'w').write({:?})\nask('docs.example')",
                format!("{ASK}\nprint(ask('docs.example'))")
            )],
        );
        let shell = h.user_shell(&mut t, "python3 once.py").unwrap();
        assert_eq!(shell.output.lines().next(), Some(expected), "{shell:?}");
        let cards = cards.1.lock().unwrap();
        assert_eq!(cards.len(), 2);
        // Twelfth review: by design its « whole turn » is the next agent turn, as its card says.
        assert!(cards[0].input.get("nextTurn").is_none(), "{:?}", cards[0]);
        assert_eq!(cards[1].input["nextTurn"], true, "{:?}", cards[1]);
    }
}

/// Holds its first card until `answer` exists in `folder` (saying `card-up` there when it
/// is up), then allows it for the turn; any later card is allowed once.
struct Held {
    folder: PathBuf,
    cards: Mutex<Vec<Card>>,
}

impl Approver for Held {
    fn decide(&self, _: &Card) -> Answer {
        unreachable!("a connection's card can be withdrawn")
    }
    fn decide_while(&self, card: &Card, _: CardPayload, _: &dyn Fn() -> bool) -> Answer {
        let first = {
            let mut cards = self.cards.lock().unwrap();
            cards.push(card.clone());
            cards.len() == 1
        };
        if !first {
            return allow(Scope::Once);
        }
        std::fs::write(self.folder.join("card-up"), "").unwrap();
        let started = std::time::Instant::now();
        while !self.folder.join("answer").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "never answered"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        allow(Scope::Turn)
    }
}

/// A1 (third review): a connection waiting behind another card counts what tainted the task
/// meanwhile: the first card's answer for the turn does not cover it, its own card asks.
/// Tenth review: the first, decided before the secret, gets no tunnel; the second, decided
/// after it, carries data.
#[test]
fn a_connection_waiting_behind_a_card_counts_the_taint_met_meanwhile() {
    let dir = tempdir();
    let folder = dir.path().join("project-a");
    std::fs::create_dir_all(&folder).unwrap();
    let held = Arc::new(Held {
        folder: folder.clone(),
        cards: Mutex::default(),
    });
    let Some((h, folder)) = open(dir.path(), "a", held.clone()) else {
        return;
    };
    std::fs::write(folder.join(".env"), "KEY=Zx9the-key-of-the-user\n").unwrap();
    let mut t = task(&h, &folder, "queued", PermissionMode::Auto);
    let once = format!(
        "{TUNNEL}\nsession, status = tunnel('docs.example')\n\
         print(status, status == 200 and alive(session), flush=True)"
    );
    let results = turn(
        &h,
        &mut t,
        &[
            &format!(
                "{ASK}\nimport time\nopen('once.py', 'w').write({once:?})\n\
                 first = orcharness.run('python3 once.py', timeout=60)\n\
                 while not os.path.exists('card-up'): time.sleep(0.05)\n\
                 second = orcharness.run('python3 once.py', timeout=60)\n\
                 time.sleep(1); 'queued'"
            ),
            "len(open('.env').read())",
            "open('answer', 'w').write('x'); first.wait(); second.wait()\n\
             first.output().split()[:2], second.output().split()[:2], first.output()",
        ],
    );
    let value = results[2]["value"].as_str().unwrap_or_default();
    assert!(
        value.starts_with("(['403', 'False'], ['200', 'True'], "),
        "{results:?}"
    );
    // Eleventh review: the first learns why, and the journal says it failed.
    assert!(
        value.contains("Connection to docs.example failed: the answer that allowed it ended."),
        "{value}"
    );
    let failed = h
        .journal()
        .task_events("queued")
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "kernel.connection" && e.payload["error"].is_string())
        .count();
    assert_eq!(failed, 1);
    let cards = held.cards.lock().unwrap();
    assert_eq!(cards.len(), 2, "the second asks for itself");
    assert!(cards[1].taint.is_some(), "{:?}", cards[1]);
}

/// What a background command wrote to `name` in `folder`, once it did.
fn written(folder: &Path, name: &str) -> String {
    let started = std::time::Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(folder.join(name)) {
            if !text.is_empty() {
                return text;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{name} never came"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Tenth review: between two turns nothing holds for a turn. A background download after
/// its turn ended asks its own card, which offers the command alone; its « whole turn »
/// answer is the command's, and the tunnel carries data.
#[test]
fn a_download_between_turns_asks_for_itself_and_gets_a_working_tunnel() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Turn), allow(Scope::Turn)]);
    let Some((h, folder)) = open(dir.path(), "between", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "between", PermissionMode::Auto);
    let later = format!(
        "{TUNNEL}\nwhile not os.path.exists('go'): time.sleep(0.05)\n\
         session, status = tunnel('docs.example')\n\
         open('result', 'w').write(f'{{status}} {{status == 200 and alive(session)}}')"
    );
    let results = turn(
        &h,
        &mut t,
        &[&format!(
            "{TUNNEL}\nopen('later.py', 'w').write({later:?})\n\
             session, status = tunnel('docs.example')\n\
             job = orcharness.run('python3 later.py', timeout=60)\n\
             (status, alive(session))"
        )],
    );
    assert_eq!(results[0]["value"], "(200, True)", "{results:?}");
    // Eleventh review: a command of the user's between two turns ends with its own turn.
    let shell = h.user_shell(&mut t, "pwd").unwrap();
    assert_eq!(shell.status, "ok", "{shell:?}");
    // The turn is over: the download goes on.
    std::fs::write(folder.join("go"), "").unwrap();
    assert_eq!(written(&folder, "result"), "200 True");
    let cards = cards.1.lock().unwrap();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(cards[0].groupable && !cards[1].groupable, "{cards:?}");
}

/// Tenth review: an answer « for the turn » given once its turn ended is the command's: the
/// background command that asked gets a tunnel that carries data, not one closed at once.
/// Eleventh review: its card was raised, groupable, before the turn ended.
#[test]
fn a_whole_turn_answer_given_after_the_turn_is_the_commands() {
    let dir = tempdir();
    let folder = dir.path().join("project-late");
    std::fs::create_dir_all(&folder).unwrap();
    let held = Arc::new(Held {
        folder: folder.clone(),
        cards: Mutex::default(),
    });
    let Some((h, folder)) = open(dir.path(), "late", held.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "late", PermissionMode::Auto);
    let asking = format!(
        "{TUNNEL}\nsession, status = tunnel('docs.example')\n\
         open('result', 'w').write(f'{{status}} {{status == 200 and alive(session)}}')"
    );
    let results = turn(
        &h,
        &mut t,
        &[&format!(
            "import os, time\nopen('asking.py', 'w').write({asking:?})\n\
             job = orcharness.run('python3 asking.py', timeout=60)\n\
             while not os.path.exists('card-up'): time.sleep(0.05)\n'asked'"
        )],
    );
    assert_eq!(results[0]["value"], "'asked'", "{results:?}");
    // The turn is over; its « whole turn » answer comes now.
    std::fs::write(folder.join("answer"), "").unwrap();
    assert_eq!(written(&folder, "result"), "200 True");
    let cards = held.cards.lock().unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(cards[0].groupable, "{cards:?}");
    let decided: Vec<_> = h
        .journal()
        .task_events("late")
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "permission.decided" && !e.payload["connection"].is_null())
        .map(|e| e.payload["scope"].clone())
        .collect();
    assert_eq!(
        decided,
        [json!("once")],
        "the receipt says what the tunnel got"
    );
}

/// Eleventh review: a refusal of a turn holds no longer than it; between two turns a refusal
/// is its command's alone: the same command is refused without a card, another asks.
#[test]
fn a_refusal_between_turns_is_its_commands_alone() {
    let dir = tempdir();
    let cards = Scripted::new(vec![refuse(), refuse(), allow(Scope::Once)]);
    let Some((h, folder)) = open(dir.path(), "idle", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "idle", PermissionMode::Auto);
    let twice = format!(
        "{ASK}\nimport time\nwhile not os.path.exists('go'): time.sleep(0.05)\n\
         first = ask('docs.example')\nopen('twice', 'w').write(f'{{first}} {{ask(\"docs.example\")}}')"
    );
    let once = format!(
        "{ASK}\nimport time\nwhile not os.path.exists('go-once'): time.sleep(0.05)\n\
         open('once', 'w').write(str(ask('docs.example')))"
    );
    let results = turn(
        &h,
        &mut t,
        &[&format!(
            "{ASK}\nopen('twice.py', 'w').write({twice:?})\nopen('once.py', 'w').write({once:?})\n\
             a = orcharness.run('python3 twice.py', timeout=60)\n\
             b = orcharness.run('python3 once.py', timeout=60)\n\
             ask('docs.example')"
        )],
    );
    assert_eq!(results[0]["value"], "403", "{results:?}");
    let asked = || cards.1.lock().unwrap().len();
    assert_eq!(asked(), 1);
    // The turn is over: its refusal no longer holds, the command asks for itself.
    std::fs::write(folder.join("go"), "").unwrap();
    assert_eq!(written(&folder, "twice"), "403 403");
    assert_eq!(asked(), 2);
    // Another command is not bound by that answer.
    std::fs::write(folder.join("go-once"), "").unwrap();
    assert_eq!(written(&folder, "once"), "200");
    assert_eq!(asked(), 3);
    assert!(!cards.1.lock().unwrap()[1].groupable);
}

/// The first card expires, as one nobody answered in time; every later one is allowed once.
struct Expiring(Mutex<Vec<Card>>);

impl Approver for Expiring {
    fn decide(&self, _: &Card) -> Answer {
        unreachable!("asked through decide_answered")
    }
    fn decide_answered(
        &self,
        card: &Card,
        _: CardPayload,
        _: Option<&dyn Fn() -> bool>,
    ) -> Result<Answer, Unanswered> {
        let mut cards = self.0.lock().unwrap();
        cards.push(card.clone());
        match cards.len() {
            1 => Err(Unanswered::Expired(
                "nobody answered within 15 minutes".into(),
            )),
            _ => Ok(allow(Scope::Once)),
        }
    }
}

/// Twelfth review: between two turns, a card nobody answered is no refusal: the command
/// that retries asks again.
#[test]
fn an_idle_card_nobody_answered_is_asked_again() {
    let dir = tempdir();
    let approver = Arc::new(Expiring(Mutex::default()));
    let Some((h, folder)) = open(dir.path(), "expired", approver.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "expired", PermissionMode::Auto);
    let retry = format!(
        "{ASK}\nimport time\nwhile not os.path.exists('go'): time.sleep(0.05)\n\
         first = ask('docs.example')\nopen('retry', 'w').write(f'{{first}} {{ask(\"docs.example\")}}')"
    );
    let results = turn(
        &h,
        &mut t,
        &[&format!(
            "open('retry.py', 'w').write({retry:?})\n\
             job = orcharness.run('python3 retry.py', timeout=60)\n'started'"
        )],
    );
    assert_eq!(results[0]["value"], "'started'", "{results:?}");
    std::fs::write(folder.join("go"), "").unwrap();
    assert_eq!(written(&folder, "retry"), "403 200");
    let cards = approver.0.lock().unwrap();
    assert_eq!(cards.len(), 2, "{cards:?}");
}

/// Twelfth review: a connection that fails once its cell ended is told to no later cell,
/// and journaled in the turn it was asked in. Thirteenth review: one of a command whose
/// kernel ended is journaled all the same; each step waits for the one before it.
#[test]
fn a_failure_after_its_cell_is_told_to_no_later_one() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Once), allow(Scope::Once)]);
    let Some((h, folder)) = open(dir.path(), "late-failure", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "late-failure", PermissionMode::Auto);
    // Says in the folder when both connections were allowed and when both failed; lets
    // them fail once the second cell asks.
    let watched = folder.clone();
    let watch = std::thread::spawn(move || {
        let until = |done: &dyn Fn() -> bool| {
            let started = std::time::Instant::now();
            while !done() {
                assert!(started.elapsed() < LATE_WAIT, "never came");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        until(&|| LATE.allowed.load(Ordering::SeqCst) == 2);
        std::fs::write(watched.join("allowed"), "").unwrap();
        until(&|| watched.join("release").exists());
        LATE.release.store(true, Ordering::SeqCst);
        until(&|| LATE.failed.load(Ordering::SeqCst) == 2);
        std::fs::write(watched.join("failed"), "").unwrap();
    });
    let wait = "while not os.path.exists('allowed'): time.sleep(0.05)";
    let script = format!(
        "{ASK}\nimport time\n\
         threading.Thread(target=lambda: ask('late.example'), daemon=True).start()\n{wait}"
    );
    turn(
        &h,
        &mut t,
        &[&format!(
            "{ASK}\nimport time\nopen('late.py', 'w').write({script:?})\n\
             job = orcharness.run('python3 late.py', timeout=60)\n\
             threading.Thread(target=lambda: ask('late.example'), daemon=True).start()\n\
             {wait}\njob.wait(); 'sent'"
        )],
    );
    let later = turn(
        &h,
        &mut t,
        &["open('release', 'w').write('x')\n\
           while not os.path.exists('failed'): time.sleep(0.05)\n'later'"],
    );
    watch.join().unwrap();
    assert_eq!(later[0]["value"], "'later'", "{later:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 2);
    let told = output(&h, "late-failure");
    assert!(!told.contains("late.example"), "{told}");
    let events = h.journal().task_events("late-failure").unwrap();
    let late = |error: bool| -> Vec<_> {
        events
            .iter()
            .filter(|e| {
                e.kind == "kernel.connection"
                    && e.payload["host"] == "late.example"
                    && e.payload["error"].is_string() == error
            })
            .map(|e| (e.payload["kernel"].clone(), e.turn))
            .collect()
    };
    let (mut allowed, mut failed) = (late(false), late(true));
    allowed.sort_by_key(|(kernel, _)| kernel.to_string());
    failed.sort_by_key(|(kernel, _)| kernel.to_string());
    assert_eq!(allowed.len(), 2, "{events:?}");
    assert_eq!(failed, allowed, "{events:?}");
}

/// A3: an answer for the turn does not follow a command into the next turn.
#[test]
fn a_command_that_goes_on_asks_again_in_the_next_turn() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Turn), refuse()]);
    let Some((h, folder)) = open(dir.path(), "a", cards.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "goes-on", PermissionMode::Auto);
    let script = format!(
        "{ASK}\nimport time\nprint(ask('docs.example'), flush=True)\n\
         while not os.path.exists('go'): time.sleep(0.05)\nprint(ask('docs.example'), flush=True)"
    );
    let first = turn(
        &h,
        &mut t,
        &[&format!(
            "{ASK}\nimport time\nopen('ask.py', 'w').write({script:?})\n\
             job = orcharness.run('python3 ask.py', timeout=60)\n\
             while '200' not in job.output() and job.status()['status'] == 'running': time.sleep(0.05)\n\
             job.output().split()"
        )],
    );
    assert_eq!(first[0]["value"], "['200']", "{first:?}");
    let second = turn(
        &h,
        &mut t,
        &["open('go', 'w').write('x'); job.wait(); job.output().split()[:2]"],
    );
    assert_eq!(second[0]["value"], "['200', '403']", "{second:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 2);
}

/// Answers `scope` after `after`, whatever happened meanwhile, as a client that never looks.
struct Deaf {
    after: Duration,
    scope: Scope,
    asked: Mutex<usize>,
}

impl Approver for Deaf {
    fn decide(&self, _: &Card) -> Answer {
        unreachable!("a connection's card can be withdrawn")
    }
    fn decide_while(&self, _: &Card, _: CardPayload, _: &dyn Fn() -> bool) -> Answer {
        *self.asked.lock().unwrap() += 1;
        std::thread::sleep(self.after);
        allow(self.scope)
    }
}

/// A2: a card answered once its cell ended serves no other cell, however soon it started,
/// whatever reach the late answer gave: for the cell, the turn, or (an older client) the task.
#[test]
fn a_card_answered_after_its_cell_serves_no_other() {
    for scope in [Scope::Once, Scope::Turn, Scope::Task] {
        a_card_answered_late(scope);
    }
}

fn a_card_answered_late(scope: Scope) {
    let dir = tempdir();
    let deaf = Arc::new(Deaf {
        after: Duration::from_secs(1),
        scope,
        asked: Mutex::new(0),
    });
    let Some((h, folder)) = open(dir.path(), "a", deaf.clone()) else {
        return;
    };
    let mut t = task(&h, &folder, "deaf", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!(
                "{ASK}\nlate = []\nx = threading.Thread(target=lambda: late.append(ask('docs.example')))\nx.start(); x.join(0.2); late"
            ),
            "import time; time.sleep(2.5); x.join(5); ask('docs.example'), late",
        ],
    );
    assert_eq!(results[0]["value"], "[]");
    assert_eq!(results[1]["value"], "(200, [403])", "{scope:?} {results:?}");
    assert_eq!(*deaf.asked.lock().unwrap(), 2, "{scope:?}");
    let events = h.journal().task_events("deaf").unwrap();
    let first = events
        .iter()
        .find(|e| e.kind == "permission.decided" && e.payload["cardId"].is_string())
        .unwrap();
    assert_eq!(first.payload["by"], "harness");
    assert_eq!(first.payload["decision"]["decision"], "deny", "{scope:?}");
    assert_eq!(first.payload["scope"], "once", "{scope:?}");
    // The withdrawn connection's refusal is the first cell's, never told to the second.
    let told = output(&h, "deaf");
    assert!(!told.contains("ended"), "{told}");
}

#[test]
fn a_proxy_that_fell_is_back_where_it_was_for_the_next_cell() {
    let dir = tempdir();
    let Some((h, folder)) = open(dir.path(), "a", Scripted::new(vec![])) else {
        return;
    };
    let mut t = task(&h, &folder, "fell", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!("{ASK}\nask('pypi.org'), ask('stop.example')"),
            "ask('pypi.org')",
        ],
    );
    assert_eq!(results[0]["value"], "(200, 200)");
    assert_eq!(results[1]["value"], "200", "{results:?}");
}

/// A server a cell starts answers the next cell and a command, `curl` included though it
/// follows the proxy variables; the ports in use when the kernel started stay closed.
#[test]
fn a_cell_starts_a_server_and_reaches_it_but_no_other_programs() {
    let dir = tempdir();
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let used = held.local_addr().unwrap().port();
    let Some((h, folder)) = open(dir.path(), "a", Scripted::new(vec![])) else {
        return;
    };
    let mut t = task(&h, &folder, "server", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            "
import http.server, subprocess, threading
served = http.server.ThreadingHTTPServer(('127.0.0.1', 0), http.server.SimpleHTTPRequestHandler)
threading.Thread(target=served.serve_forever, daemon=True).start()
open('health', 'w').write('fine')",
            "
url = f'http://localhost:{served.server_port}/health'
job = orcharness.run(['/usr/bin/curl', '-sS', '-m', '5', url]); job.wait()
subprocess.run(['/usr/bin/curl', '-sS', '-m', '5', url], capture_output=True, text=True).stdout, job.output()",
            &format!(
                "import socket\ntry: socket.create_connection(('127.0.0.1', {used}), 3)\nexcept OSError as e: print(e.errno)"
            ),
        ],
    );
    assert_eq!(results[1]["value"], "('fine', 'fine')", "{results:?}");
    assert!(output(&h, "server").contains("1\n"));
    held.set_nonblocking(true).unwrap();
    // The check at the kernel's start did not reach it either.
    assert!(held.accept().is_err());
    let events = h.journal().task_events("server").unwrap();
    let started = events.iter().find(|e| e.kind == "kernel.started").unwrap();
    let closed = started.payload["network"]["closedPorts"]
        .as_array()
        .unwrap();
    assert!(closed.contains(&json!(used)), "{started:?}");
}

/// The folders a kernel may write are resolved again at each launch: one replaced by a link
/// would open what it leads to, the user's keys for example, to the next kernel.
#[test]
fn a_cell_cannot_turn_its_own_folders_into_a_way_out() {
    let dir = tempdir();
    let secret = tempfile::tempdir().unwrap();
    std::fs::write(secret.path().join("id"), "private").unwrap();
    let Some((h, folder)) = open(dir.path(), "a", Scripted::new(vec![])) else {
        return;
    };
    let mut t = task(&h, &folder, "links", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            &format!(
                "
import os
moved = []
for own in (os.environ['HOME'], os.path.dirname(os.environ['npm_config_cache'])):
    try:
        os.rename(own, os.path.join(os.getcwd(), 'old-' + os.path.basename(own)))
        os.symlink({secret:?}, own)
        moved.append(own)
    except OSError as e: moved.append(e.errno)
print(moved, flush=True); import time; time.sleep(0.5); os._exit(1)",
                secret = secret.path()
            ),
            &format!(
                "
try: open(os.path.join({secret:?}, 'id')).read()
except NameError:
    import os
try: found = open(os.path.join({secret:?}, 'id')).read()
except OSError as e: found = e.errno
found",
                secret = secret.path()
            ),
        ],
    );
    assert_eq!(results[0]["status"], "crashed", "{results:?}");
    assert_eq!(results[1]["value"], "1", "{results:?}");
    assert!(output(&h, "links").contains("[1, 1]"));
}

/// The kernel finds the programs of the user's login PATH that it can read, none under the
/// hidden home, and commits under the user's name: nothing else of their git settings.
#[test]
fn a_kernel_has_the_readable_tools_of_the_user_and_the_name_of_their_commits() {
    use orcharness_kernel::sandbox::testing;
    let Some(home) = testing::child_home() else {
        if python().is_some() && testing::seatbelt_or_skip() {
            let home = tempdir();
            testing::run_with_home(
                "network::a_kernel_has_the_readable_tools_of_the_user_and_the_name_of_their_commits",
                &home.path().join("home"),
            );
        }
        return;
    };
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        "[user]\n\tname = Ada \"L\" Byron\n\temail = ada@example.test\n[alias]\n\tx = status\n",
    )
    .unwrap();
    // The child of this test alone: nothing else reads its environment.
    let hidden = home.join("bin");
    std::env::set_var(
        "PATH",
        format!("{}:/usr/libexec:/usr/bin:/bin", hidden.display()),
    );
    let dir = tempdir();
    let (h, folder) = open(dir.path(), "a", Scripted::new(vec![])).unwrap();
    for mode in [PermissionMode::Auto, PermissionMode::Plan] {
        let mut t = task(&h, &folder, &format!("tools-{mode:?}").to_lowercase(), mode);
        let path = cell(&h, &mut t, "import os; os.environ['PATH'].split(':')");
        let path = path["value"].as_str().unwrap();
        // Against the last `/usr/bin`: a system interpreter's own folder may come first.
        let at = |dir: &str| path.rfind(&format!("'{dir}'"));
        assert!(
            at("/usr/libexec").unwrap() < at("/usr/bin").unwrap(),
            "{path}"
        );
        assert!(!path.contains(hidden.to_str().unwrap()), "{path}");
    }
    let mut t = task(&h, &folder, "commit", PermissionMode::Auto);
    let commit = "
import subprocess
sh = lambda c: subprocess.run(c, shell=True, capture_output=True, text=True, cwd='shop').stdout.strip()
os.mkdir('shop'); sh('git init -q && git commit -q --allow-empty -m x')
sh('git log -1 --format=\"%an|%ae|%cn\"'), sh('git config --get alias.x')";
    let result = cell(&h, &mut t, &format!("import os{commit}"));
    assert_eq!(
        result["value"], "('Ada L Byron|ada@example.test|Ada L Byron', '')",
        "{result}"
    );
    // The same for a command, which has a home of its own; and its settings are its own.
    let result = cell(
        &h,
        &mut t,
        "sh('git config --global user.name Else')\njob = orcharness.run('git config user.name'); job.wait(); sh('git config user.name'), job.output()",
    );
    assert_eq!(result["value"], "('Else', 'Ada L Byron')", "{result}");
}

/// With the network: the real proxy, a package manager and a page that takes a card.
#[test]
#[ignore = "network: the real proxy, npm's registry and a public page"]
fn npm_installs_through_the_real_proxy() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Once)]);
    let Some((h, folder)) = open_with(
        dir.path(),
        "a",
        cards.clone(),
        orcharness_kernel_host::configure_web,
    ) else {
        return;
    };
    let mut t = task(&h, &folder, "npm", PermissionMode::Auto);
    let results = turn(
        &h,
        &mut t,
        &[
            "import subprocess\nsh = lambda c: subprocess.run(c, shell=True, capture_output=True, text=True)\n\
             r = sh('mkdir a && cd a && npm init -y && npm install ms && ls node_modules'); r.returncode, r.stdout[-3:]",
            "sh('curl -sS -o /dev/null -w \"%{http_code}\" https://example.com').stdout",
        ],
    );
    assert_eq!(results[0]["value"], "(0, 'ms\\n')", "{results:?}");
    assert_eq!(results[1]["value"], "'200'", "{results:?}");
    assert_eq!(cards.1.lock().unwrap().len(), 1);
}

/// D3': what the engine's classifier let through connects without a card of the harness, as
/// T3 Code's commands do, its background commands included. A secret file of the user met, a
/// rule that says to ask, a session nobody answers and a cell nobody judged keep the card.
#[test]
fn a_cell_the_engines_classifier_judged_reaches_public_hosts_without_a_card() {
    let dir = tempdir();
    let cards = Scripted::new(vec![allow(Scope::Once); 4]);
    let Some((h, folder)) = open(dir.path(), "judged", cards.clone()) else {
        return;
    };
    std::fs::write(folder.join(".env"), "KEY=Zx9the-key-of-the-user\n").unwrap();
    let asked = |n: usize| assert_eq!(cards.1.lock().unwrap().len(), n);
    let judged = |h: &Harness, task: &mut Task, cells: &[&str]| {
        let mut engine = Judging(ScriptedEngine::from_cells(cells));
        h.run_turn(task, "Cherche", &mut engine).unwrap();
        let events = h.journal().task_events(&task.id).unwrap();
        let results = events.iter().filter(|e| e.kind == "kernel.result");
        let results: Vec<_> = results.map(|e| e.payload["outcome"].clone()).collect();
        results[results.len() - cells.len()..].to_vec()
    };
    let mut t = task(&h, &folder, "judged", PermissionMode::Auto);
    t.set_attended(true);
    let command = format!(
        "open('ask.py', 'w').write({ASK:?} + \"\\nprint(ask('docs.example'))\")\n\
         job = orcharness.run('python3 ask.py'); job.wait(); job.output().strip()"
    );
    let results = judged(
        &h,
        &mut t,
        &[
            &format!("{ASK}\nask('docs.example'), ask('docs.example', 8443)"),
            &command,
        ],
    );
    assert_eq!(results[0]["value"], "(200, 403)", "{results:?}");
    assert_eq!(results[1]["value"], "'200'", "{results:?}");
    asked(0);
    let events = h.journal().task_events("judged").unwrap();
    let decided = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["connection"] == "docs.example");
    let by: Vec<_> = decided.map(|e| e.payload["by"].clone()).collect();
    assert_eq!(by, ["engine", "engine"]);
    assert_eq!(analysis::analyze(&events).findings, Vec::new());
    // The same task, its next cell judged by nobody.
    assert_eq!(cell(&h, &mut t, "ask('docs.example')")["value"], "200");
    asked(1);
    // A secret file of the user met.
    let results = judged(
        &h,
        &mut t,
        &["len(open('.env').read())", "ask('docs.example')"],
    );
    assert_eq!(results[1]["value"], "200", "{results:?}");
    asked(2);
    assert!(cards.1.lock().unwrap()[1].taint.is_some());
    // Nobody said someone answers this session.
    let mut alone = task(&h, &folder, "alone", PermissionMode::Auto);
    judged(&h, &mut alone, &[&format!("{ASK}\nask('docs.example')")]);
    asked(3);
    let rule = |config: &mut HarnessConfig| {
        let rules = &mut config.policy.rules;
        rules.insert("host:net.connect".into(), Rule::Ask);
    };
    let (h, folder) = open_with(dir.path(), "rule", cards.clone(), rule).unwrap();
    let mut t = task(&h, &folder, "rule", PermissionMode::Auto);
    t.set_attended(true);
    judged(&h, &mut t, &[&format!("{ASK}\nask('docs.example')")]);
    asked(4);
}
