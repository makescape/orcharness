//! What a client asks of a turn while it works (`--control-socket`, the daemon's alone): words for
//! the engine (`harness_steer`), or the end of one sub-agent of `delegate`
//! (`harness_interrupt_agent`). One request and its answer a connection, a JSON line each.
//!
//! The words leave from the socket's own thread, not from the loop that reads the engine: a command
//! or a sub-agent at work does not hold them back, the engine reads them once its call returns.

use super::Journal;
use crate::os::{self, Listener, Stream};
use orcharness_rpc::session::{
    InterruptAgentResult, InterruptAgentStatus, SteerResult, SteerStatus,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a message waits for the engine's turn to begin, or for the one before it: past it,
/// `busy`, and the client keeps it in its queue (the Kernel's two seconds).
pub(crate) const PATIENCE: Duration = Duration::from_secs(2);
/// A message of 16 KiB, escaped.
const MAX_REQUEST: u64 = 128 << 10;
/// Of a message whose delivery nothing confirms, what the thread shows.
const PREVIEW: usize = 100;

/// Hands the engine a message, `(id, text)`, and says what became of it.
pub(crate) type Way = Box<dyn FnMut(&str, &str) -> SteerStatus + Send>;

#[derive(Default)]
struct Steering {
    /// None: the engine's turn has not begun, or is `over`.
    way: Option<Way>,
    over: bool,
    /// How many messages the engine took.
    taken: u32,
    /// Those it has not shown to have read.
    sent: Vec<Sent>,
}

struct Sent {
    id: String,
    /// Its rank among those taken.
    n: u32,
    preview: String,
}

/// A sub-agent at work.
struct Working {
    /// Ends it alone; none: its engine runs it.
    stop: Option<PathBuf>,
    stopped: bool,
}

pub(crate) struct Control {
    journal: Arc<Mutex<Journal>>,
    steering: Mutex<Steering>,
    /// By batch and number in it.
    agents: Mutex<HashMap<(u64, u64), Working>>,
}

/// The place of a sub-agent, as its rows carry it.
fn place(stamp: &Value) -> (u64, u64) {
    let number = |key: &str| stamp[key].as_u64().unwrap_or_default();
    (number("batch"), number("n"))
}

impl Control {
    pub(super) fn new(journal: Arc<Mutex<Journal>>) -> Self {
        Self {
            journal,
            steering: Mutex::default(),
            agents: Mutex::default(),
        }
    }

    pub(super) fn listen(self: &Arc<Self>, socket: &Path) -> std::io::Result<()> {
        let listener = os::at_socket_path(socket, |path| Listener::bind(path))?;
        let control = Arc::clone(self);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let control = Arc::clone(&control);
                std::thread::spawn(move || control.answer(stream));
            }
        });
        Ok(())
    }

    fn answer(&self, mut stream: Stream) {
        let _ = stream.set_read_timeout(Some(PATIENCE));
        let mut line = String::new();
        let read = BufReader::new(&stream)
            .take(MAX_REQUEST)
            .read_line(&mut line);
        let Some(asked) = read
            .ok()
            .and_then(|_| serde_json::from_str::<Value>(&line).ok())
        else {
            return;
        };
        let answer = match (asked["op"].as_str(), asked["text"].as_str()) {
            (Some("steer"), Some(text)) => json!(SteerResult {
                status: self.steer(text)
            }),
            (Some("stop_agent"), _) => match self.stop_agent(&asked["agent"]) {
                Ok(result) => json!(result),
                Err(error) => json!({"error": error}),
            },
            _ => return,
        };
        let _ = stream.set_write_timeout(Some(PATIENCE));
        let _ = writeln!(stream, "{answer}");
    }

    fn write(&self, mut row: Value) -> Result<(), String> {
        let mut journal = self.journal.lock().unwrap();
        row["turn"] = json!(journal.turn);
        journal.write(&mut row).map_err(|error| error.to_string())
    }

    /// The engine's turn, once it takes messages; else why none can go.
    fn ready(&self) -> Result<MutexGuard<'_, Steering>, SteerStatus> {
        let until = Instant::now() + PATIENCE;
        loop {
            // Held while another message goes.
            if let Ok(steering) = self.steering.try_lock() {
                if steering.over {
                    return Err(SteerStatus::Unavailable);
                }
                if steering.way.is_some() {
                    return Ok(steering);
                }
            }
            if Instant::now() > until {
                return Err(SteerStatus::Busy);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn steer(&self, text: &str) -> SteerStatus {
        let mut steering = match self.ready() {
            Ok(steering) => steering,
            Err(status) => return status,
        };
        let id = match os::uuid() {
            Ok(id) => id,
            Err(_) => return SteerStatus::Rejected,
        };
        // Before it leaves: what the engine got is always in the journal.
        let asked = json!({"role": "steer", "step": "requested", "text": text});
        if self.write(asked).is_err() {
            return SteerStatus::Rejected;
        }
        let way = steering.way.as_mut().expect("the way just seen");
        let status = way(&id, text);
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview: String = line.chars().take(PREVIEW).collect();
        let mut told = json!({"role": "steer", "step": "refused", "status": status});
        match status {
            SteerStatus::Steered => {
                steering.taken += 1;
                let n = steering.taken;
                told = json!({"role": "steer", "step": "steered", "n": n, "text": text});
                steering.sent.push(Sent { id, n, preview });
            }
            SteerStatus::Uncertain => told["preview"] = json!(preview),
            _ => {}
        }
        match self.write(told) {
            Ok(()) => status,
            Err(_) => SteerStatus::Uncertain,
        }
    }

    /// The engine's turn begins: messages go to it by `way`.
    pub(crate) fn open(&self, way: Way) {
        let mut steering = self.steering.lock().unwrap();
        (steering.way, steering.over) = (Some(way), false);
    }

    /// Whether a message was handed over that the engine has not shown to have read.
    pub(crate) fn pending(&self) -> bool {
        !self.steering.lock().unwrap().sent.is_empty()
    }

    /// The engine ended a turn, having read the messages that `read` tells. `true`: others are
    /// left and it `goes_on` with them. Otherwise no message goes to it any more.
    pub(crate) fn ended(&self, read: impl Fn(&str) -> bool, goes_on: bool) -> bool {
        let mut steering = self.steering.lock().unwrap();
        let sent = std::mem::take(&mut steering.sent);
        let (done, left): (Vec<_>, Vec<_>) = sent.into_iter().partition(|sent| read(&sent.id));
        // The run itself says when its journal cannot be written.
        for sent in done {
            let _ = self.write(json!({"role": "steer", "step": "confirmed", "n": sent.n}));
        }
        if goes_on && !left.is_empty() {
            steering.sent = left;
            return true;
        }
        for Sent { n, preview, .. } in left {
            let _ = self
                .write(json!({"role": "steer", "step": "unconfirmed", "n": n, "preview": preview}));
        }
        (steering.way, steering.over) = (None, true);
        false
    }

    /// The end of the turn, whatever ended it. Asked twice, it changes nothing.
    pub(crate) fn close(&self) {
        self.ended(|_| false, false);
    }

    /// A sub-agent starts; `stop`: the file that ends it, none for one that its engine runs.
    pub(super) fn agent(&self, stamp: &Value, stop: Option<PathBuf>) {
        let working = Working {
            stop,
            stopped: false,
        };
        self.agents.lock().unwrap().insert(place(stamp), working);
    }

    /// It is over. Whether the user had stopped it alone.
    pub(super) fn agent_ended(&self, stamp: &Value) -> bool {
        let working = self.agents.lock().unwrap().remove(&place(stamp));
        working.is_some_and(|working| working.stopped)
    }

    fn stop_agent(&self, stamp: &Value) -> Result<InterruptAgentResult, String> {
        let mut agents = self.agents.lock().unwrap();
        let refused = |status, reason: &str| {
            Ok(InterruptAgentResult {
                status,
                reason: Some(reason.into()),
            })
        };
        let Some(working) = agents.get_mut(&place(stamp)) else {
            return refused(InterruptAgentStatus::NotRunning, NOT_RUNNING);
        };
        let Some(stop) = &working.stop else {
            return refused(
                InterruptAgentStatus::Unsupported,
                "its engine runs this subagent itself: Bash stops alone only those it hands work to with `delegate`",
            );
        };
        if !working.stopped {
            self.write(json!({"role": "agent_stop", "agent": stamp}))?;
            std::fs::File::create(stop).map_err(|error| error.to_string())?;
            working.stopped = true;
        }
        Ok(InterruptAgentResult {
            status: InterruptAgentStatus::Interrupted,
            reason: None,
        })
    }
}

/// Why nothing was stopped, in the Kernel's words.
pub(crate) const NOT_RUNNING: &str = "this subagent is no longer working in this turn";

/// Asks the process of a turn, on its `socket`. `None`: the turn's process is not there (not yet,
/// or no more), nothing was asked. `waits`: whether the turn still runs.
pub(crate) fn ask(
    socket: &Path,
    request: &Value,
    waits: impl Fn() -> bool,
) -> Option<Result<Value, String>> {
    let until = Instant::now() + PATIENCE;
    let mut stream = loop {
        match os::at_socket_path(socket, |path| Stream::connect(path)) {
            Ok(stream) => break stream,
            Err(_) if waits() && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    };
    // Longer than all that the other side waits for.
    let _ = stream.set_read_timeout(Some(PATIENCE * 6));
    let mut line = String::new();
    let answer = writeln!(stream, "{request}")
        .and_then(|()| BufReader::new(&stream).read_line(&mut line))
        .map_err(|error| error.to_string())
        .and_then(|_| {
            serde_json::from_str(&line).map_err(|_| "the turn ended before it answered".to_owned())
        });
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::super::Redactor;
    use super::*;
    use std::io::BufWriter;

    fn control(dir: &Path) -> (Arc<Control>, impl Fn() -> Vec<Value> + use<>) {
        let path = dir.join("rows.jsonl");
        let journal = Journal {
            out: BufWriter::new(std::fs::File::create(&path).unwrap()),
            redactor: Redactor::new(&["a-secret"]),
            turn: 1,
            proxy_denied: 0,
        };
        let rows = move || {
            let text = std::fs::read_to_string(&path).unwrap();
            text.lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        (Arc::new(Control::new(Arc::new(Mutex::new(journal)))), rows)
    }

    fn said(status: SteerStatus) -> String {
        json!(status).as_str().unwrap().to_owned()
    }

    #[test]
    fn a_message_goes_once_and_only_while_the_engine_s_turn_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (control, rows) = control(dir.path());
        // Not begun yet: the client queues it.
        assert_eq!(said(control.steer("too early")), "busy");
        let (send, got) = std::sync::mpsc::channel();
        control.open(Box::new(move |id, text| {
            send.send((id.to_owned(), text.to_owned())).unwrap();
            SteerStatus::Steered
        }));
        assert_eq!(said(control.steer("Look at a-secret\nfirst")), "steered");
        let (first, text) = got.try_recv().unwrap();
        assert_eq!(text, "Look at a-secret\nfirst");
        assert!(got.try_recv().is_err(), "sent once");
        assert_eq!(said(control.steer("Then this")), "steered");
        // The engine ends a turn that read the first only: it goes on with the other.
        assert!(control.ended(|id| id == first, true));
        assert!(control.pending());
        assert_eq!(said(control.steer("A third")), "steered");
        assert!(!control.ended(|_| false, false));
        assert_eq!(said(control.steer("too late")), "unavailable");
        control.close();
        let steps: Vec<_> = rows()
            .iter()
            .map(|row| format!("{} {}", row["step"].as_str().unwrap(), row["n"]))
            .collect();
        assert_eq!(
            steps,
            [
                "requested null",
                "steered 1",
                "requested null",
                "steered 2",
                "confirmed 1",
                "requested null",
                "steered 3",
                "unconfirmed 2",
                "unconfirmed 3"
            ]
        );
        assert_eq!(rows()[1]["text"], "Look at [REDACTED]\nfirst");
        assert_eq!(rows()[7]["preview"], "Then this");
    }

    #[test]
    fn a_message_the_engine_refuses_is_said_so_and_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let (control, rows) = control(dir.path());
        let mut answers = [SteerStatus::Rejected, SteerStatus::Uncertain].into_iter();
        control.open(Box::new(move |_, _| answers.next().unwrap()));
        assert_eq!(said(control.steer("one")), "rejected");
        assert_eq!(said(control.steer("two")), "uncertain");
        assert!(!control.pending());
        let rows = rows();
        assert_eq!(
            (&rows[1]["step"], &rows[1]["status"]),
            (&json!("refused"), &json!("rejected"))
        );
        assert!(rows[1].get("preview").is_none());
        assert_eq!(rows[3]["preview"], "two");
    }

    #[test]
    fn one_sub_agent_is_stopped_and_only_while_it_works() {
        let dir = tempfile::tempdir().unwrap();
        let (control, rows) = control(dir.path());
        let stamp = |n: u32| json!({"batch": 1, "n": n});
        let stop = |n: u32| dir.path().join(format!("{n}.stop"));
        for n in [1, 2] {
            control.agent(&stamp(n), Some(stop(n)));
        }
        control.agent(&stamp(3), None);
        let asked = |n: u32| json!(control.stop_agent(&stamp(n)).unwrap());
        assert_eq!(asked(2), json!({"status": "interrupted", "reason": null}));
        // Asked twice, it is stopped once.
        assert_eq!(asked(2)["status"], "interrupted");
        assert!(stop(2).exists() && !stop(1).exists());
        assert_eq!(asked(3)["status"], "unsupported");
        assert!(asked(3)["reason"].as_str().unwrap().contains("`delegate`"));
        assert_eq!(asked(4)["status"], "not_running");
        assert!(control.agent_ended(&stamp(2)) && !control.agent_ended(&stamp(1)));
        assert_eq!(
            asked(1),
            json!({"status": "not_running", "reason": NOT_RUNNING})
        );
        assert!(!stop(1).exists());
        assert_eq!(rows().len(), 1);
        assert_eq!(rows()[0]["agent"], stamp(2));
    }
}
