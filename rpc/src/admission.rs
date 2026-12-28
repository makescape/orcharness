//! A start admitted under a key of the client's choice (`harness_start` with
//! `idempotencyKey`), and the reading of that key afterwards (`harness_start_admission`).
//! The same for a message of a session that exists, bound to the turn its client saw
//! (`expectedTurn`, `harness_send_admission`).

use serde::{Deserialize, Serialize};

/// Keyed starts, announced in `harness_status`. An older host ignores the key and starts
/// again at each request: check this before sending one.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StartAdmissionCapabilities {
    /// Version 1 accepts `idempotencyKey` (1 to 256 UTF-8 bytes) in `harness_start` and
    /// serves `harness_start_admission`. The key covers the session and its first message.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub start_admission_protocol: Option<u32>,
}

/// `harness_start_admission`: what became of a key given to `harness_start`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StartAdmissionCall {
    /// The key, as `harness_start` received it.
    pub idempotency_key: String,
}

/// Where an admitted start stands. Only `starting` changes by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum StartState {
    /// This host is setting the session up; its first turn has not started yet.
    Starting,
    /// Its first turn started: the message may have reached the engine, once.
    Started,
    /// The session could not start: the message never reached the engine.
    Failed,
    /// The host stopped, or the session was closed, between the admission and the first
    /// turn: the message never reached the engine, and this key never starts anything.
    Interrupted,
    /// The session was deleted since; `turnStarted` says whether its first turn started.
    Deleted,
}

/// The answer to `harness_start_admission`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StartAdmissionView {
    /// Whether this host admitted a start under the key. `false`: it never did, unless the
    /// key was first sent before `knownSinceMs`.
    pub admitted: bool,
    /// The task it was admitted for.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub task_id: Option<String>,
    /// When it was admitted, in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub admitted_at_ms: Option<i64>,
    /// Where it stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub state: Option<StartState>,
    /// Whether its first turn started. `false` in any state but `starting` is final: the
    /// message never reached the engine.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub turn_started: Option<bool>,
    /// Every key admitted since then is still known, in Unix milliseconds. Keys are kept
    /// 30 days, 10,000 at most: an absent key proves nothing about an earlier request.
    pub known_since_ms: i64,
}

/// Messages bound to what their client saw, announced in `harness_status`. An older host
/// ignores `expectedTurn` and sends anyway: check this before relying on it.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SendAdmissionCapabilities {
    /// Version 1 accepts `expectedTurn` in `harness_send` and `harness_resume`, beside
    /// their `idempotencyKey`, and serves `harness_send_admission`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub send_admission_protocol: Option<u32>,
}

/// Optional field of `harness_send` and `harness_resume`, with an `idempotencyKey`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExpectedTurn {
    /// The last turn the client read in the transcript, 0 for none. If the session has
    /// another one now, or a message waiting for its turn, this one is refused and its key
    /// stays free.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub expected_turn: Option<u32>,
}

/// The refusal of a message whose `expectedTurn` is no longer the last one.
pub const EXPECTED_TURN_CHANGED: &str =
    "the session changed since the expected turn: read it again before sending";

impl ExpectedTurn {
    /// The turn a message names, `None` without one. It goes with a key: a client that is
    /// this careful must be able to learn what became of its message.
    pub fn of(params: &serde_json::Value) -> Result<Option<u32>, String> {
        let named: Self = serde_json::from_value(serde_json::json!({
            "expectedTurn": params["expectedTurn"],
        }))
        .map_err(|_| "expectedTurn must be a turn number")?;
        if named.expected_turn.is_some() && params["idempotencyKey"].is_null() {
            return Err("expectedTurn needs an idempotencyKey".into());
        }
        Ok(named.expected_turn)
    }
}

/// `harness_send_admission`: what became of a key given to `harness_send` or
/// `harness_resume`. It reads, and never sends.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SendAdmissionCall {
    /// The session of the message.
    pub task_id: String,
    /// The key, as the message carried it.
    pub idempotency_key: String,
}

/// Where an admitted message stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SendState {
    /// The host keeps it: it runs once the session is ready, or is opened again.
    Waiting,
    /// Its turn started: the message may have reached the engine, once.
    Started,
    /// Its turn could not start: the message never reached the engine.
    Failed,
}

/// The answer to `harness_send_admission`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SendAdmissionView {
    /// Whether this session took a message under the key. A key lives as long as its
    /// session: `false` means that nothing was sent under it.
    pub admitted: bool,
    /// Where it stands, once admitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub state: Option<SendState>,
    /// The turn it started.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub turn: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::ExpectedTurn;
    use serde_json::json;

    #[test]
    fn an_expected_turn_is_a_number_and_comes_with_a_key() {
        let of = |params| ExpectedTurn::of(&params);
        assert_eq!(of(json!({"taskId": "t"})), Ok(None));
        assert_eq!(of(json!({"expectedTurn": null})), Ok(None));
        let keyed = json!({"expectedTurn": 0, "idempotencyKey": "k"});
        assert_eq!(of(keyed), Ok(Some(0)));
        assert!(of(json!({"expectedTurn": 3})).is_err());
        for turn in [json!(-1), json!(1.5), json!("3")] {
            assert!(of(json!({"expectedTurn": turn, "idempotencyKey": "k"})).is_err());
        }
    }
}
