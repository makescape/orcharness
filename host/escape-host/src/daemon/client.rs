//! The window's end of the JSON lines: a call per line, its answer by `id`, and the
//! events (`{"event": …}`) that come in between. The same for `escape-server` behind
//! `ssh` and for `escaped` behind its socket.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::Duration;

type Answer = mpsc::Sender<Result<Value, String>>;

/// The longest a call may take: an engine's catalog, an installation, a sign-in.
/// Past it the window gives up, and cancels what it started (a sign-in).
pub const CALL_LIMIT: Duration = Duration::from_secs(300);

pub struct Client {
    input: Mutex<Box<dyn Write + Send>>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Answer>>,
    /// Who answers, for the errors: « la machine distante », « le daemon escaped ».
    peer: &'static str,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Client {
    pub fn new(input: impl Write + Send + 'static, peer: &'static str) -> Self {
        Self {
            input: Mutex::new(Box::new(input)),
            next: AtomicU64::new(1),
            pending: Mutex::default(),
            peer,
        }
    }

    /// One call, answered within `limit` or given up.
    pub fn call(&self, method: &str, params: Value, limit: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (sender, answer) = mpsc::channel();
        lock(&self.pending).insert(id, sender);
        let mut line = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|e| e.to_string())?;
        line.push(b'\n');
        let written = {
            let mut input = lock(&self.input);
            input.write_all(&line).and_then(|()| input.flush())
        };
        if let Err(error) = written {
            lock(&self.pending).remove(&id);
            return Err(format!("connexion perdue : {error}"));
        }
        let result = answer.recv_timeout(limit);
        lock(&self.pending).remove(&id);
        result.map_err(|_| format!("{} n’a pas répondu", self.peer))?
    }

    /// Reads answers and events until the connection ends; then every call still
    /// waiting fails at once instead of waiting out its limit.
    pub fn read(&self, output: impl Read, mut on_event: impl FnMut(Value)) {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else { break };
            let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(update) = message.get_mut("event") {
                on_event(update.take());
            } else if let Some(id) = message.get("id").and_then(Value::as_u64) {
                if let Some(sender) = lock(&self.pending).remove(&id) {
                    let _ = sender.send(answer_of(message));
                }
            }
        }
        for (_, sender) in lock(&self.pending).drain() {
            let _ = sender.send(Err("connexion perdue".into()));
        }
    }
}

fn answer_of(mut message: Value) -> Result<Value, String> {
    match message.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(message
            .get_mut("result")
            .map(Value::take)
            .unwrap_or(Value::Null)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn an_answer_is_a_result_or_an_error() {
        assert_eq!(answer_of(json!({ "id": 1, "result": 3 })), Ok(json!(3)));
        assert_eq!(answer_of(json!({ "id": 1 })), Ok(Value::Null));
        assert_eq!(
            answer_of(json!({ "id": 1, "error": "non" })),
            Err("non".into())
        );
    }

    #[test]
    fn a_closed_connection_fails_the_calls_waiting_and_events_pass_through() {
        let client = Arc::new(Client::new(std::io::sink(), "le daemon escaped"));
        let caller = Arc::clone(&client);
        let call = std::thread::spawn(move || {
            caller.call("harness_status", Value::Null, Duration::from_secs(30))
        });
        // The call is registered before the line goes out.
        while lock(&client.pending).is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut events = Vec::new();
        client.read(&b"{\"event\":{\"type\":\"status\"}}\nnot json\n"[..], |e| {
            events.push(e)
        });
        assert_eq!(events, vec![json!({ "type": "status" })]);
        assert_eq!(call.join().unwrap(), Err("connexion perdue".into()));
    }

    #[test]
    fn an_unanswered_call_names_its_peer() {
        let client = Client::new(std::io::sink(), "le daemon escaped");
        let answer = client.call("x", Value::Null, Duration::from_millis(10));
        assert_eq!(answer, Err("le daemon escaped n’a pas répondu".into()));
    }
}
