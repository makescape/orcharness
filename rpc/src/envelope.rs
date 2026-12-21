//! One call per line of JSON: `{"id", "method", "params"}` in, `{"id", "result"}` or
//! `{"id", "error"}` out, and `{"event": …}` lines pushed in between. The same for
//! `orcharness-kernel-server` behind `ssh` and for `orcharness-kerneld` behind its socket.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One call from the client, on its own line.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Request {
    /// Chosen by the client; the response carries it back.
    pub id: u64,
    /// A name of [`crate::METHODS`].
    pub method: String,
    /// The method's parameters; `null` when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(type = "unknown"))]
    pub params: Value,
}

/// `error` or `result`, never both.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Response {
    /// The `id` of the request answered.
    pub id: u64,
    /// The method's result, on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "unknown"))]
    pub result: Option<Value>,
    /// Why the call failed, in words a user can read.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
}

impl Response {
    /// The response of request `id` to its outcome.
    pub fn of(id: u64, outcome: Result<Value, String>) -> Self {
        match outcome {
            Ok(result) => Self {
                id,
                result: Some(result),
                error: None,
            },
            Err(error) => Self {
                id,
                result: None,
                error: Some(error),
            },
        }
    }
}

/// What the server pushes to a subscribed client between answers: `{"event": …}`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Event<T> {
    /// The pushed value: a task update, a card, a progress.
    pub event: T,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_response_holds_a_result_or_an_error() {
        assert_eq!(
            serde_json::to_value(Response::of(1, Ok(json!(true)))).unwrap(),
            json!({ "id": 1, "result": true })
        );
        assert_eq!(
            serde_json::to_value(Response::of(2, Err("no".into()))).unwrap(),
            json!({ "id": 2, "error": "no" })
        );
    }

    /// The bytes a client reads: the event frame is the one `json!` wrote.
    #[test]
    fn an_event_is_the_frame_an_older_client_reads() {
        let update = json!({ "type": "status", "taskId": "desk-1", "state": "idle" });
        let frame = Event {
            event: update.clone(),
        };
        assert_eq!(
            serde_json::to_string(&frame).unwrap(),
            serde_json::to_string(&json!({ "event": update })).unwrap()
        );
    }

    #[test]
    fn a_request_without_params_reads_as_null() {
        let request: Request =
            serde_json::from_str(r#"{"id":7,"method":"harness_status"}"#).unwrap();
        assert_eq!(
            (request.id, request.method.as_str(), request.params),
            (7, "harness_status", Value::Null)
        );
    }
}
