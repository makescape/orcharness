//! JSON and NDJSON answers, and the error body shared by every route.
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::{Response, StatusCode};
use serde_json::{json, Value};

pub type Reply = Response<Full<Bytes>>;

/// Why a request failed; becomes a [`Reply`] only at the edge (`handle`).
#[derive(Debug)]
pub struct Fault {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl Fault {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn bad_query(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_query", message)
    }

    pub fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, code, message)
    }

    pub fn unknown_task() -> Self {
        Self::new(StatusCode::NOT_FOUND, "unknown_task", "no such task")
    }

    pub fn into_reply(self) -> Reply {
        error(self.status, self.code, self.message)
    }
}

pub fn reply(status: StatusCode, content_type: &'static str, body: Vec<u8>) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

pub fn ok(value: Value) -> Reply {
    let mut body = serde_json::to_vec(&value).unwrap_or_default();
    body.push(b'\n');
    reply(StatusCode::OK, "application/json", body)
}

pub fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Reply {
    let mut body = serde_json::to_vec(&json!({ "error": code, "message": message.into() }))
        .unwrap_or_default();
    body.push(b'\n');
    reply(status, "application/json", body)
}
