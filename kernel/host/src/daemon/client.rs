//! The window's end of the JSON lines: a call per line, its answer by `id`, and the
//! events (`{"event": …}`) that come in between. The same for `orcharness-kernel-server` behind
//! `ssh` and for `orcharness-kerneld` behind its socket.
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::Duration;

type Answer = mpsc::Sender<Result<Box<RawValue>, String>>;

/// Read buffer of the connection: a transcript of several MiB comes in a few reads.
const READ_BUFFER: usize = 256 * 1024;

/// A line as it comes: `result` and `event` stay unparsed text until someone reads them.
/// A field written `null` is present (`Some` of the text `null`), as `Value::get` saw it.
#[derive(Deserialize)]
struct Envelope<'a> {
    /// Kept as text: an `id` that is not an integer leaves the line unanswered, as before,
    /// and never discards an event that carries one.
    #[serde(default, borrow, deserialize_with = "present")]
    id: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    event: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    result: Option<&'a RawValue>,
    error: Option<Value>,
}

fn present<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(field).map(Some)
}

/// The longest a call may take: an engine's catalog, an installation, a sign-in.
/// Past it the window gives up, and cancels what it started (a sign-in).
pub const CALL_LIMIT: Duration = Duration::from_secs(300);

/// RPC client that correlates responses and dispatches daemon notifications.
pub struct Client {
    input: Mutex<Box<dyn Write + Send>>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Answer>>,
    /// Who answers, for the errors: "the remote machine", "the orcharness-kerneld daemon".
    peer: &'static str,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Client {
    /// Creates a client over the writer for its request stream.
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
        let raw = self.call_raw(method, params, limit)?;
        serde_json::from_str(raw.get()).map_err(|e| e.to_string())
    }

    /// The answer as the JSON text the daemon wrote, for a caller that only passes it on
    /// (the window to its WebView): no tree is built nor written again.
    pub fn call_raw(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Box<RawValue>, String> {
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
            return Err(format!("connection lost: {error}"));
        }
        let result = answer.recv_timeout(limit);
        lock(&self.pending).remove(&id);
        result.map_err(|_| format!("{} did not answer", self.peer))?
    }

    /// Reads answers and events until the connection ends; then every call still
    /// waiting fails at once instead of waiting out its limit.
    pub fn read(&self, output: impl Read, mut on_event: impl FnMut(Value)) {
        let mut output = BufReader::with_capacity(READ_BUFFER, output);
        let mut line = Vec::new();
        loop {
            line.clear();
            // One reply of some MiB does not keep its memory for the connection's life.
            line.shrink_to(READ_BUFFER);
            match output.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // As `lines()` did: a line that is not UTF-8 ends the connection.
            if std::str::from_utf8(&line).is_err() {
                break;
            }
            let Ok(message) = serde_json::from_slice::<Envelope>(&line) else {
                continue;
            };
            if let Some(update) = message.event {
                if let Ok(update) = serde_json::from_str(update.get()) {
                    on_event(update);
                }
            } else if let Some(id) = message.id.and_then(|id| id.get().parse::<u64>().ok()) {
                if let Some(sender) = lock(&self.pending).remove(&id) {
                    let _ = sender.send(answer_of(message));
                }
            }
        }
        for (_, sender) in lock(&self.pending).drain() {
            let _ = sender.send(Err("connection lost".into()));
        }
    }
}

fn answer_of(message: Envelope) -> Result<Box<RawValue>, String> {
    match message.error.as_ref().and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(message.result.map_or_else(null, ToOwned::to_owned)),
    }
}

fn null() -> Box<RawValue> {
    RawValue::from_string("null".into()).expect("null is JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn an_answer_is_a_result_or_an_error() {
        let answer = |line: &str| {
            answer_of(serde_json::from_str(line).unwrap()).map(|raw| raw.get().to_owned())
        };
        assert_eq!(answer(r#"{"id":1,"result":3}"#), Ok("3".into()));
        assert_eq!(answer(r#"{"id":1}"#), Ok("null".into()));
        assert_eq!(answer(r#"{"id":1,"error":"no"}"#), Err("no".into()));
    }

    /// The text of a result reaches `call_raw` as the daemon wrote it, and `call`
    /// reads the same value, however many reads the line takes.
    #[test]
    fn a_long_answer_passes_through_unchanged() {
        let client = Arc::new(Client::new(
            std::io::sink(),
            "the orcharness-kerneld daemon",
        ));
        let (raw, value) = (Arc::clone(&client), Arc::clone(&client));
        let raw =
            std::thread::spawn(move || raw.call_raw("a", Value::Null, Duration::from_secs(30)));
        let value =
            std::thread::spawn(move || value.call("b", Value::Null, Duration::from_secs(30)));
        while lock(&client.pending).len() < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ids: Vec<u64> = lock(&client.pending).keys().copied().collect();
        let text = "é".repeat(READ_BUFFER);
        let result = format!(r#"{{"text":"{text}","n":[1, 2]}}"#);
        let lines: String = ids
            .iter()
            .map(|id| format!("{{\"id\":{id},\"result\":{result}}}\n"))
            .collect();
        client.read(lines.as_bytes(), |_| {});
        assert_eq!(raw.join().unwrap().unwrap().get(), result);
        assert_eq!(
            value.join().unwrap(),
            Ok(json!({ "text": text, "n": [1, 2] }))
        );
    }

    /// As with a parsed `Value`: an event written `null` still reaches the window, and
    /// an event with a stray `id` is neither dropped nor taken for an answer.
    #[test]
    fn odd_events_pass_through_as_before() {
        let client = Client::new(std::io::sink(), "the orcharness-kerneld daemon");
        let mut events = Vec::new();
        client.read(
            &b"{\"event\":null}\n{\"id\":\"x\",\"event\":2}\n{\"id\":7,\"event\":3}\n"[..],
            |e| events.push(e),
        );
        assert_eq!(events, vec![Value::Null, json!(2), json!(3)]);
    }

    /// Answers that come back in the other order, between events, each reach their own call.
    #[test]
    fn answers_out_of_order_reach_their_own_call() {
        let client = Arc::new(Client::new(
            std::io::sink(),
            "the orcharness-kerneld daemon",
        ));
        // Started one after the other, so the id of each call is known.
        let mut calls = Vec::new();
        for method in ["a", "b"] {
            let caller = Arc::clone(&client);
            let waiting = calls.len();
            let call = std::thread::spawn(move || {
                caller.call_raw(method, Value::Null, Duration::from_secs(30))
            });
            while lock(&client.pending).len() == waiting {
                std::thread::sleep(Duration::from_millis(5));
            }
            let id = *lock(&client.pending).keys().max().unwrap();
            calls.push((id, call));
        }
        let (a, b) = (calls[0].0, calls[1].0);
        let lines = format!(
            "{{\"id\":{b},\"result\":\"for b\"}}\n{{\"event\":1}}\n{{\"id\":{a},\"result\":\"for a\"}}\n{{\"event\":2}}\n"
        );
        let mut events = Vec::new();
        client.read(lines.as_bytes(), |e| events.push(e));
        assert_eq!(events, vec![json!(1), json!(2)]);
        let answers: Vec<String> = calls
            .into_iter()
            .map(|(_, call)| call.join().unwrap().unwrap().get().to_owned())
            .collect();
        assert_eq!(answers, vec!["\"for a\"", "\"for b\""]);
    }

    #[test]
    fn a_line_that_is_not_utf8_ends_the_connection() {
        let client = Arc::new(Client::new(
            std::io::sink(),
            "the orcharness-kerneld daemon",
        ));
        let caller = Arc::clone(&client);
        let call = std::thread::spawn(move || {
            caller.call("harness_status", Value::Null, Duration::from_secs(30))
        });
        while lock(&client.pending).is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut events = Vec::new();
        client.read(&b"\xff\n{\"event\":1}\n"[..], |e| events.push(e));
        assert!(events.is_empty());
        assert_eq!(call.join().unwrap(), Err("connection lost".into()));
    }

    #[test]
    fn a_closed_connection_fails_the_calls_waiting_and_events_pass_through() {
        let client = Arc::new(Client::new(
            std::io::sink(),
            "the orcharness-kerneld daemon",
        ));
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
        assert_eq!(call.join().unwrap(), Err("connection lost".into()));
    }

    #[test]
    fn an_unanswered_call_names_its_peer() {
        let client = Client::new(std::io::sink(), "the orcharness-kerneld daemon");
        let answer = client.call("x", Value::Null, Duration::from_millis(10));
        assert_eq!(
            answer,
            Err("the orcharness-kerneld daemon did not answer".into())
        );
    }
}
