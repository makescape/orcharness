//! A request made under a key of the client's choice (`idempotencyKey`), and the messages of a
//! session that has one (`harness_send`, `harness_resume`; a `harness_start` is in `starts`): sent again, it gets the same answer and starts no second turn, after a
//! restart of the daemon too. A client whose link was cut learns this way what became of a
//! message it does not know the fate of.
//!
//! The key is kept on the `turn.started` event of its turn, saved with the session before the
//! turn starts, and lives as long as the session. A refused message keeps none.

use super::*;
use orcharness_rpc::admission::{EXPECTED_TURN_CHANGED, SendAdmissionView, SendState};

/// The refusal of a key that came with another request (the Kernel's words).
pub(super) const USED: &str = "the idempotency key was already used for another request";
/// Over this, a key is refused (the Kernel's limit).
pub(super) const KEY_BYTES: usize = 256;

/// The key of a request and what was asked under it, by their digests: neither is kept.
pub(super) struct Asked {
    pub(super) key: String,
    pub(super) request: String,
}

impl Asked {
    /// None: no key.
    pub(super) fn read(method: &str, params: &Value) -> Result<Option<Self>, String> {
        if params["idempotencyKey"].is_null() {
            return Ok(None);
        }
        let key = params["idempotencyKey"]
            .as_str()
            .filter(|key| !key.is_empty() && key.len() <= KEY_BYTES)
            .ok_or("invalid idempotency key: 1 to 256 bytes expected")?;
        let (mut named, mut digest) = (Digest::default(), Digest::default());
        named.add(key.as_bytes());
        digest.add(method.as_bytes());
        digest.value(params, true);
        Ok(Some(Self {
            key: named.text(),
            request: digest.text(),
        }))
    }

    /// Writes it on the `turn.started` event of its turn.
    pub(super) fn keep(&self, payload: &mut Value) {
        payload["idempotencyKeyDigest"] = json!(self.key);
        payload["requestDigest"] = json!(self.request);
    }
}

impl State {
    /// Whether `task` took this message already. A key used for another one is an error.
    pub(super) fn admitted(&self, task: &str, asked: Option<&Asked>) -> Result<bool, String> {
        let (Some(asked), Some(session)) = (asked, self.sessions.get(task)) else {
            return Ok(false);
        };
        let mut kept = session.turn_events.iter().map(|event| &event["payload"]);
        match kept.find(|payload| payload["idempotencyKeyDigest"] == asked.key) {
            None => Ok(false),
            Some(payload) if payload["requestDigest"] == asked.request => Ok(true),
            Some(_) => Err(USED.into()),
        }
    }

    /// Refuses a message whose client did not see the last turn of the thread of `task`
    /// (0: it saw none). A turn taken back no longer counts.
    pub(super) fn stands_at_turn(&self, task: &str, expected: u32) -> Result<(), String> {
        let session = self.sessions.get(task).ok_or("Unknown Bash session")?;
        let last = session.entries.iter().filter_map(|e| e["turn"].as_u64());
        if last.max().unwrap_or(0) != u64::from(expected) {
            return Err(EXPECTED_TURN_CHANGED.into());
        }
        Ok(())
    }

    /// `harness_send_admission`. The key is saved with the start of its turn, before the
    /// engine runs: an admitted message never waits here.
    pub(super) fn send_admission(&self, params: &Value) -> Answer {
        let asked = Asked::read("harness_send_admission", params)?;
        let asked = asked.ok_or("missing field: idempotencyKey")?;
        let session = session(self, params)?;
        let start = (session.turn_events.iter())
            .find(|event| event["payload"]["idempotencyKeyDigest"] == asked.key);
        let view = SendAdmissionView {
            admitted: start.is_some(),
            state: start.map(|_| SendState::Started),
            turn: start
                .and_then(|event| event["turn"].as_u64())
                .and_then(|turn| u32::try_from(turn).ok()),
        };
        serde_json::to_value(view).map_err(|error| error.to_string())
    }
}

/// FNV-1a on 128 bits, written here so that every build reads what another one kept. It tells
/// a key used twice by mistake, not a forged request: who holds the socket needs no forgery.
struct Digest(u128);

impl Default for Digest {
    fn default() -> Self {
        Self(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d)
    }
}

impl Digest {
    fn text(&self) -> String {
        format!("{:032x}", self.0)
    }

    fn add(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u128::from(*byte)).wrapping_mul(0x0100_0000_0000_0000_0000_013b);
        }
    }

    /// Fields in the order of their names, whatever the order they came or are kept in. `request`:
    /// the whole request, which is told without its key.
    fn value(&mut self, value: &Value, request: bool) {
        match value {
            Value::Object(fields) => {
                let mut fields: Vec<_> = fields
                    .iter()
                    .filter(|(name, _)| !request || *name != "idempotencyKey")
                    .collect();
                fields.sort_unstable_by_key(|(name, _)| *name);
                self.add(b"{");
                for (name, value) in fields {
                    self.add(json!(name).to_string().as_bytes());
                    self.add(b":");
                    self.value(value, false);
                }
                self.add(b"}");
            }
            Value::Array(items) => {
                self.add(b"[");
                for item in items {
                    self.value(item, false);
                    self.add(b",");
                }
                self.add(b"]");
            }
            other => self.add(other.to_string().as_bytes()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(method: &str, request: &str) -> Asked {
        let params = serde_json::from_str(request).unwrap();
        Asked::read(method, &params).unwrap().unwrap()
    }

    #[test]
    fn a_request_is_told_by_all_it_says_but_its_key_whatever_the_order() {
        let sent = r#"{"taskId":"t","consigne":"go","attachments":[{"name":"a","text":"b"}],"idempotencyKey":"k"}"#;
        let same = r#"{"idempotencyKey":"other","attachments":[{"text":"b","name":"a"}],"consigne":"go","taskId":"t"}"#;
        let reference = asked("harness_send", sent).request;
        assert_eq!(reference, asked("harness_send", same).request);
        // Known by the next builds: a change of the digest would make every kept key a conflict.
        assert_eq!(reference, "250de7daaef0ff0fdd7b9b2691664a23");
        for (method, other) in [
            ("harness_resume", sent.to_owned()),
            ("harness_send", sent.replace("go", "stop")),
            ("harness_send", sent.replace(r#""b""#, r#""c""#)),
            (
                "harness_send",
                sent.replace(r#""taskId""#, r#""fast":null,"taskId""#),
            ),
            // A key deeper than the request's own is a part of it.
            (
                "harness_send",
                sent.replace(r#""name""#, r#""idempotencyKey":"k","name""#),
            ),
        ] {
            assert_ne!(reference, asked(method, &other).request, "{method} {other}");
        }
    }

    #[test]
    fn a_key_is_a_text_of_1_to_256_bytes() {
        let read = |key: Value| {
            let params = json!({"taskId": "t", "idempotencyKey": key});
            Asked::read("harness_send", &params).map(|asked| asked.is_some())
        };
        assert_eq!(read(json!("k".repeat(256))), Ok(true));
        assert_eq!(read(Value::Null), Ok(false));
        for key in [json!(""), json!("k".repeat(257)), json!(7), json!(["k"])] {
            assert!(
                read(key.clone())
                    .unwrap_err()
                    .contains("invalid idempotency key"),
                "{key}"
            );
        }
        let one = |key: &str| {
            let params = json!({"idempotencyKey": key});
            Asked::read("harness_start", &params).unwrap().unwrap().key
        };
        assert!(one("k") != one("l") && !one("secret").contains("secret"));
    }

    #[test]
    fn a_message_cut_before_its_engine_started_is_known_again_and_says_so() {
        let (mut session, _guard) = fixture_session("admission");
        let data = tempfile::tempdir().unwrap();
        session.runs = data.path().join("cut");
        fs::create_dir(&session.runs).unwrap();
        (session.turns, session.state) = (1, "running");
        session.entries.push(message("user", 1, "go"));
        let sent = r#"{"taskId":"cut","consigne":"go","idempotencyKey":"k"}"#;
        let mut event = json!({"kind": "turn.started", "seq": 1, "turn": 1, "payload": {}});
        asked("harness_send", sent).keep(&mut event["payload"]);
        session.turn_events.push(event);
        session.save("cut").unwrap();
        // Read twice: the second daemon finds what the first one said, once.
        for _ in 0..2 {
            let state = read_sessions(data.path()).unwrap();
            let known =
                |request: &str| state.admitted("cut", Some(&asked("harness_send", request)));
            assert_eq!(known(sent), Ok(true));
            assert_eq!(known(&sent.replace(r#""k""#, r#""k2""#)), Ok(false));
            assert!(
                known(&sent.replace("go", "stop"))
                    .unwrap_err()
                    .contains("already used for another request")
            );
            let session = &state.sessions["cut"];
            assert_eq!(session.entries.len(), 2, "{:?}", session.entries);
            assert_eq!(session.entries[1]["content"][0]["kind"], "turn.interrupted");
        }
    }
}
