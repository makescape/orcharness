//! Cancelable direct HTTPS streaming. No process, plugin, account cache.
//! OpenRouter and declarative endpoints use fixed keys. Grok can renew a
//! subscription on a rejection, exclusively at its own proxy.
use super::grok;
use orcharness_kernel_core::engine_env::SecretValue;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::Duration;

const URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const CONTEXT_OVERFLOW: &str = "context length exceeded";

#[derive(Clone)]
pub(super) enum Authorization {
    Fixed(SecretValue),
    Grok(grok::Subscription),
}

impl From<SecretValue> for Authorization {
    fn from(value: SecretValue) -> Self {
        Self::Fixed(value)
    }
}

pub(super) struct Bearer {
    key: SecretValue,
    /// Only the official Grok subscription route uses this random conversation ID.
    grok: Option<(String, grok::Subscription)>,
}

impl From<SecretValue> for Bearer {
    fn from(key: SecretValue) -> Self {
        Self { key, grok: None }
    }
}

impl Authorization {
    pub(super) fn resolve(
        &self,
        target: &Target,
        conversation: &str,
    ) -> Result<Bearer, orcharness_kernel_core::engine::EngineError> {
        use orcharness_kernel_core::engine::EngineError;
        match self {
            Self::Fixed(value) => Ok(value.clone().into()),
            Self::Grok(sub) if target.https && target.url == grok::URL => Ok(Bearer {
                key: sub.access(None).map_err(EngineError)?,
                grok: Some((conversation.to_owned(), sub.clone())),
            }),
            Self::Grok(_) => Err(EngineError(
                "Grok credentials require the official HTTPS proxy".into(),
            )),
        }
    }
}

pub enum Wire {
    Chunk(Value),
    Done,
    Retry {
        attempt: u32,
        delay: u64,
        detail: String,
    },
    ContextOverflow(String),
    Error(String),
}

/// Where a request goes and how its errors name it. `https` is false only for the
/// loopback mocks of the tests (`Target::loopback`); every production target is https.
#[derive(Debug, Clone)]
pub struct Target {
    pub url: String,
    pub name: String,
    https: bool,
    #[cfg(test)]
    fixture: Option<Arc<std::sync::Mutex<Fixture>>>,
}

impl Target {
    /// OpenRouter's official chat completions address.
    pub fn openrouter() -> Self {
        Self::https(URL.into(), "OpenRouter".into())
    }

    /// An HTTPS address: the client refuses anything else, whatever the URL says.
    pub fn https(url: String, name: String) -> Self {
        Self {
            url,
            name,
            https: true,
            #[cfg(test)]
            fixture: None,
        }
    }

    /// A plain HTTP loopback mock, for tests only.
    #[cfg(test)]
    pub fn loopback(url: String, name: &str) -> Self {
        Self {
            url,
            name: name.into(),
            https: false,
            fixture: None,
        }
    }

    /// Script SSE bodies and capture serialized requests without opening a socket.
    #[cfg(test)]
    pub fn fixture(name: &str, replies: Vec<String>) -> (Self, Arc<std::sync::Mutex<Fixture>>) {
        let fixture = Arc::new(std::sync::Mutex::new(Fixture {
            requests: Vec::new(),
            replies: replies.into(),
        }));
        let mut target = Self::loopback(String::new(), name);
        target.fixture = Some(Arc::clone(&fixture));
        (target, fixture)
    }
}

#[cfg(test)]
#[derive(Debug)]
pub struct Fixture {
    pub requests: Vec<Vec<u8>>,
    replies: std::collections::VecDeque<String>,
}

pub struct Request {
    pub receiver: mpsc::Receiver<Wire>,
    pub recovery: bool,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Request {
    pub fn start(
        target: &Target,
        key: impl Into<Bearer>,
        body: Value,
        recovery: bool,
    ) -> Result<Self, String> {
        #[cfg(test)]
        if let Some(fixture) = &target.fixture {
            let mut fixture = fixture.lock().unwrap();
            fixture.requests.push(serde_json::to_vec(&body).unwrap());
            let reply = fixture
                .replies
                .pop_front()
                .ok_or("unexpected fixture request")?;
            let mut request =
                Self::scripted_wire(Decoder::new(&target.name).feed(reply.as_bytes())?);
            request.recovery = recovery;
            return Ok(request);
        }
        let target = target.clone();
        let key = key.into();
        let (sender, receiver) = mpsc::sync_channel(64);
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("openrouter-api".into())
            .spawn(move || {
                let run = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match run {
                    Ok(runtime) => runtime.block_on(async {
                        let result = tokio::select! {
                            result = stream(&target, key, body, recovery, &sender, &stopped) => result,
                            _ = cancelled(&stopped) => Ok(()),
                        };
                        if let Err(error) = result {
                            send(&sender, Wire::Error(error), &stopped).await;
                        }
                    }),
                    Err(_) => {
                        let _ = sender.send(Wire::Error("API executor unavailable".into()));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            receiver,
            recovery,
            cancel,
            thread: Some(thread),
        })
    }
    #[cfg(test)]
    pub fn scripted(chunks: Vec<Value>) -> Self {
        Self::scripted_wire(
            chunks
                .into_iter()
                .map(Wire::Chunk)
                .chain([Wire::Done])
                .collect(),
        )
    }
    #[cfg(test)]
    pub fn scripted_wire(events: Vec<Wire>) -> Self {
        let (sender, receiver) = mpsc::sync_channel(events.len());
        for event in events {
            sender.send(event).unwrap();
        }
        Self {
            receiver,
            recovery: false,
            cancel: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn send(sender: &mpsc::SyncSender<Wire>, mut wire: Wire, cancel: &AtomicBool) -> bool {
    while !cancel.load(Ordering::Acquire) {
        match sender.try_send(wire) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(value)) => wire = value,
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// Keep a closed set of provider categories. Unrecognized payloads can contain
/// credentials, fragments of user prompts, or HTML and stay out of diagnostics.
async fn error_category(mut response: reqwest::Response) -> Option<&'static str> {
    let bad_request = response.status() == reqwest::StatusCode::BAD_REQUEST;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > 8192 - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&bytes).ok()?;
    classify_error(&body["error"], bad_request)
}

fn classify_error(error: &Value, bad_request: bool) -> Option<&'static str> {
    let canonical = error
        .pointer("/metadata/error_type")
        .and_then(Value::as_str);
    if canonical == Some("context_length_exceeded") {
        return Some(CONTEXT_OVERFLOW);
    }
    ["code", "type"]
        .into_iter()
        .filter_map(|field| error[field].as_str())
        .find_map(|code| match code {
            "context_length_exceeded" => Some(CONTEXT_OVERFLOW),
            "insufficient_quota" | "billing_hard_limit_reached" | "billing_error" => {
                Some("quota used up")
            }
            "content_policy_violation" | "content_filter" => Some("request refused"),
            "invalid_api_key" | "authentication_error" => Some("authentication refused"),
            "rate_limit_exceeded" | "rate_limit_error" => Some("temporary rate limit"),
            "overloaded_error" | "server_overloaded" => Some("service overloaded"),
            _ => None,
        })
        .or_else(|| {
            // Older OpenRouter envelopes expose only a numeric status and this
            // message. Never treat a phrase embedded in an arbitrary error as a signal.
            if !bad_request || canonical.is_some() || error["code"].is_string() {
                return None;
            }
            let (limit, _) = error["message"]
                .as_str()?
                .strip_prefix("This endpoint's maximum context length is ")?
                .split_once(" tokens.")?;
            limit.parse::<u64>().is_ok().then_some(CONTEXT_OVERFLOW)
        })
}

async fn stream(
    target: &Target,
    mut auth: Bearer,
    body: Value,
    recovery: bool,
    sender: &mpsc::SyncSender<Wire>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .https_only(target.https)
        // No redirect can forward a request body or credential elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .user_agent("orcharness-desktop");
    // A refresh consumes the subscription once. It must not change the cache route.
    let (conversation, mut renew) = auth.grok.take().unzip();
    let grok = conversation.is_some();
    let client = if grok { client.no_proxy() } else { client };
    let client = if recovery || grok {
        client.retry(reqwest::retry::never())
    } else {
        client
    };
    let client = client.build().map_err(|_| "HTTPS client unavailable")?;
    let name = &target.name;
    let encoded = serde_json::to_vec(&body).map_err(|_| "invalid JSON request")?;
    let mut attempt = 0u32;
    // Retry only before a successful response starts. A stream already accepted
    // by the provider may have delivered usage or an action to the harness.
    let mut response = loop {
        let request = client
            .post(&target.url)
            .bearer_auth(auth.key.expose())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(encoded.clone());
        let request = if let Some(id) = &conversation {
            grok::headers(request, body["model"].as_str().unwrap_or_default(), id)?
        } else {
            request
        };
        let reply = request.send().await;
        let (detail, wait, transient) = match reply {
            Ok(reply) if reply.status().is_success() => break reply,
            Ok(reply) => {
                let status = reply.status();
                if status == reqwest::StatusCode::UNAUTHORIZED {
                    if let Some(sub) = renew.take() {
                        // Only a rejection before any streamed output can trigger one
                        // refresh. Re-read under the same cross-process lock as login.
                        let rejected = auth.key;
                        auth.key = tokio::task::spawn_blocking(move || sub.access(Some(&rejected)))
                            .await
                            .map_err(|_| "Grok sign-in helper stopped")??;
                        continue;
                    }
                }
                let wait = reply
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok());
                let category = error_category(reply).await;
                let detail = format!(
                    "{name} answered HTTP {} ({})",
                    status.as_u16(),
                    category
                        .or_else(|| status.canonical_reason())
                        .unwrap_or("provider error")
                );
                if category == Some(CONTEXT_OVERFLOW) {
                    send(sender, Wire::ContextOverflow(detail), cancel).await;
                    return Ok(());
                }
                let transient = matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504 | 529)
                    && !matches!(
                        category,
                        Some("quota used up" | "request refused" | "authentication refused")
                    );
                (detail, wait, transient)
            }
            Err(error) => (
                format!("{name} unreachable or answer timed out"),
                None,
                error.is_connect(),
            ),
        };
        let delay = wait.unwrap_or(15 << attempt);
        if recovery || !transient || attempt >= 4 || delay > 120 {
            let retry = wait
                .map(|seconds| format!(", Retry-After {seconds} s"))
                .unwrap_or_default();
            return Err(format!("{detail}, attempt {}{retry}", attempt + 1));
        }
        attempt += 1;
        if !send(
            sender,
            Wire::Retry {
                attempt,
                delay,
                detail,
            },
            cancel,
        )
        .await
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
    };
    let mut decoder = Decoder::new(name);
    let mut guard = grok.then(|| grok::EchoGuard::new(&auth.key));
    let mut pending = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| format!("{name} stream interrupted"))?
    {
        for wire in decoder.feed(&chunk)? {
            if let (Some(guard), Wire::Chunk(value)) = (&mut guard, &wire) {
                if guard.hold(value)? {
                    pending.push(wire);
                    continue;
                }
            }
            for safe in pending.drain(..) {
                if !send(sender, safe, cancel).await {
                    return Ok(());
                }
            }
            let done = matches!(wire, Wire::Done | Wire::ContextOverflow(_));
            if !send(sender, wire, cancel).await || done {
                return Ok(());
            }
        }
    }
    Err(format!("{name} stream incomplete: end of answer missing"))
}

struct Decoder {
    name: String,
    pending: Vec<u8>,
    data: Vec<u8>,
    bytes: usize,
}

impl Decoder {
    fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            pending: Vec::new(),
            data: Vec::new(),
            bytes: 0,
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<Vec<Wire>, String> {
        self.bytes = self.bytes.saturating_add(chunk.len());
        if self.bytes > MAX_BYTES {
            return Err(format!("{} answer over 8 MiB", self.name));
        }
        self.pending.extend_from_slice(chunk);
        let mut result = Vec::new();
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() && !self.data.is_empty() {
                let data = std::mem::take(&mut self.data);
                if data == b"[DONE]" {
                    result.push(Wire::Done);
                    break;
                }
                let value: Value = serde_json::from_slice(&data)
                    .map_err(|_| format!("{} JSON event unreadable", self.name))?;
                let error = &value["error"];
                if classify_error(error, error["code"].as_u64() == Some(400))
                    == Some(CONTEXT_OVERFLOW)
                {
                    result.push(Wire::ContextOverflow(format!(
                        "{}: {CONTEXT_OVERFLOW}",
                        self.name
                    )));
                    break;
                }
                result.push(Wire::Chunk(value));
            } else if let Some(mut data) = line.strip_prefix(b"data:") {
                if data.first() == Some(&b' ') {
                    data = &data[1..];
                }
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(data);
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_reloads_a_rotated_grant_once_and_never_forwards_it_to_another_service() {
        use crate::engines::AccountId;
        use chrono::{TimeDelta, Utc};
        use orcharness_kernel_platform::{private_dir, private_file};
        use serde_json::json;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let data = tempfile::tempdir().unwrap();
        let subscription = grok::Subscription {
            data: data.path().to_owned(),
            account: AccountId::default(),
        };
        let authorization = Authorization::Grok(subscription.clone());
        let dir = data.path().join("grok-home/default");
        private_dir(&dir).unwrap();
        let mut file = private_file(std::fs::OpenOptions::new().create_new(true).write(true))
            .open(dir.join("credentials.json"))
            .unwrap();
        let now = Utc::now();
        serde_json::to_writer(
            &mut file,
            &json!({
                "state":"credentials","access":"fixture.current","refresh":"fixture.renew",
                "issued":now,"expires":now+TimeDelta::hours(6)
            }),
        )
        .unwrap();
        drop(file);
        let conversation = "test-conversation";
        assert!(authorization
            .resolve(&Target::openrouter(), conversation)
            .is_err());
        assert!(authorization
            .resolve(&Target::loopback(grok::URL.into(), "Grok"), conversation)
            .is_err());
        let proxy = Target::https(grok::URL.into(), "Grok".into());
        let resolved = authorization.resolve(&proxy, conversation).unwrap();
        assert!(resolved.key.expose() == "fixture.current");
        assert!(resolved.grok.is_some_and(|(id, _)| id == conversation));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = Target::loopback(format!("http://{}", listener.local_addr().unwrap()), "Grok");
        let server = std::thread::spawn(move || {
            let denied = ("rejected", "401 Unauthorized", "fixture.private");
            let accepted = (
                "current",
                "200 OK",
                "data: {\"usage\":{\"total_tokens\":9}}\n\ndata: [DONE]\n\n",
            );
            let twice = ("current", "401 Unauthorized", "fixture.current");
            let echo = ("current", "200 OK", "data: {\"choices\":[{\"delta\":{\"content\":\"fixture.current\"}}]}\n\ndata: [DONE]\n\n");
            let split = ("current", "200 OK", "data: {\"choices\":[{\"delta\":{\"content\":\"fixture.\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"current\"}}]}\n\ndata: [DONE]\n\n");
            let clean = ("current", "200 OK", "data: {\"choices\":[{\"delta\":{\"content\":\"fixture.\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"legitimate\"}}]}\n\ndata: [DONE]\n\n");
            for (key, status, response) in [denied, accepted, denied, twice, echo, split, clean] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut headers).unwrap() > 0);
                }
                let headers = headers.to_ascii_lowercase();
                assert!(headers.contains(&format!("authorization: bearer fixture.{key}\r\n")));
                assert!(headers.contains("x-xai-token-auth: xai-grok-cli\r\n"));
                assert!(headers.contains("x-grok-model-override: grok-4.7-build-fast\r\n"));
                assert!(headers.contains("x-grok-conv-id: test-conversation\r\n"));
                assert!(!headers.contains("fixture.renew"));
                let length: usize = headers
                    .lines()
                    .find_map(|h| h.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                assert!(
                    serde_json::from_slice::<Value>(&bytes).unwrap()
                        == json!({"model":"grok-4.7-build-fast"})
                );
                write!(socket,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });
        let start = |key: &str| {
            Request::start(
                &target,
                Bearer {
                    key: SecretValue::new(format!("fixture.{key}")),
                    grok: Some((conversation.to_owned(), subscription.clone())),
                },
                json!({"model":"grok-4.7-build-fast"}),
                false,
            )
            .unwrap()
        };
        let next = |request: &Request| {
            request
                .receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
        };
        let success = start("rejected");
        assert!(
            matches!(next(&success), Wire::Chunk(value) if value["usage"]["total_tokens"] == 9)
        );
        assert!(matches!(next(&success), Wire::Done));
        assert!(
            matches!(next(&start("rejected")), Wire::Error(error) if error.contains("HTTP 401") && !error.contains("fixture."))
        );
        for _ in 0..2 {
            assert!(
                matches!(next(&start("current")), Wire::Error(error) if error.contains("discarded") && !error.contains("fixture."))
            );
        }
        let safe = start("current");
        for part in ["fixture.", "legitimate"] {
            assert!(
                matches!(next(&safe), Wire::Chunk(value) if value["choices"][0]["delta"]["content"] == part)
            );
        }
        assert!(matches!(next(&safe), Wire::Done));
        server.join().unwrap();
    }

    #[test]
    fn classifies_only_recognized_context_length_errors() {
        use serde_json::json;

        let legacy = json!({"code":400,"message":"This endpoint's maximum context length is 8192 tokens. However, you requested about 8193 tokens."});
        assert_eq!(classify_error(&legacy, true), Some(CONTEXT_OVERFLOW));
        assert_eq!(classify_error(&legacy, false), None);
        for error in [
            json!({"code":"context_length_exceeded","type":"invalid_request_error"}),
            json!({"type":"context_length_exceeded"}),
            json!({"code":400,"metadata":{"error_type":"context_length_exceeded"}}),
        ] {
            assert_eq!(classify_error(&error, true), Some(CONTEXT_OVERFLOW));
        }
        for error in [
            json!({"code":400,"metadata":{"error_type":"max_tokens_exceeded"},"message":legacy["message"]}),
            json!({"code":"invalid_request_error","message":legacy["message"]}),
            json!({"code":400,"message":"Invalid request: This endpoint's maximum context length is 8192 tokens."}),
            json!({"code":400,"message":"This endpoint's maximum context length is unknown tokens."}),
            json!({"code":400,"message":"context_length_exceeded"}),
            json!({"code":413,"metadata":{"error_type":"payload_too_large"}}),
        ] {
            assert_eq!(classify_error(&error, true), None, "{error}");
        }
    }

    #[test]
    fn sse_handles_comments_crlf_multiple_events_and_split_utf8() {
        let body = ": keepalive\r\ndata: {\"text\":\"été\"}\r\n\r\ndata: [DONE]\n\n";
        let mut decoder = Decoder::new("OpenRouter");
        let mut events = Vec::new();
        for byte in body.as_bytes() {
            events.extend(decoder.feed(&[*byte]).unwrap());
        }
        assert!(matches!(&events[0], Wire::Chunk(v) if v["text"] == "été"));
        assert!(matches!(events[1], Wire::Done));
        assert_eq!(
            Decoder::new("OpenRouter")
                .feed(b"data: bad\n\n")
                .err()
                .unwrap(),
            "OpenRouter JSON event unreadable"
        );
        let mut decoder = Decoder::new("OpenRouter");
        decoder.bytes = MAX_BYTES;
        assert!(decoder.feed(b"x").is_err());
    }
    #[test]
    fn http_retries_preserve_the_body_and_stop_for_billing_overflow_or_recovery() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = Target::loopback(
            format!("http://{}", listener.local_addr().unwrap()),
            "fixture",
        );
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for (status, body) in [
                (
                    "429 Too Many Requests",
                    r#"{"error":{"code":"rate_limit_exceeded"}}"#,
                ),
                ("200 OK", "data: [DONE]\n\n"),
                (
                    "429 Too Many Requests",
                    r#"{"error":{"code":"insufficient_quota","message":"hidden fixture"}}"#,
                ),
                (
                    "400 Bad Request",
                    r#"{"error":{"code":400,"message":"This endpoint's maximum context length is 8192 tokens. However, you requested about 8193 tokens. hidden fixture"}}"#,
                ),
                ("503 Service Unavailable", r#"{"error":{"code":503}}"#),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                bodies.push(bytes);
                write!(socket,"HTTP/1.1 {status}\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
            assert_eq!(bodies[0], bodies[1]);
        });
        let start = |recovery| {
            Request::start(
                &target,
                SecretValue::new("fixture".into()),
                serde_json::json!({"model":"fixture"}),
                recovery,
            )
            .unwrap()
        };
        let first = start(false);
        assert!(matches!(
            first.receiver.recv_timeout(Duration::from_secs(3)),
            Ok(Wire::Retry {
                delay: 0,
                attempt: 1,
                ..
            })
        ));
        assert!(matches!(
            first.receiver.recv_timeout(Duration::from_secs(3)),
            Ok(Wire::Done)
        ));
        let second = start(false);
        assert!(
            matches!(second.receiver.recv_timeout(Duration::from_secs(3)), Ok(Wire::Error(s)) if s.contains("quota used up") && !s.contains("hidden fixture"))
        );
        let overflow = start(false);
        assert!(matches!(
            overflow.receiver.recv_timeout(Duration::from_secs(3)),
            Ok(Wire::ContextOverflow(s)) if s == "fixture answered HTTP 400 (context length exceeded)"
        ));
        let recovery = start(true);
        assert!(matches!(
            recovery.receiver.recv_timeout(Duration::from_secs(3)),
            Ok(Wire::Error(s)) if s.contains("HTTP 503")
        ));
        server.join().unwrap();
    }

    #[test]
    fn http_stream_status_failures_and_cancellation_are_bounded() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        fn server(status: &str, body: &str) -> (String, std::thread::JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let response=format!("HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            let thread = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut bytes = [0; 8192];
                let count = socket.read(&mut bytes).unwrap();
                let request = String::from_utf8_lossy(&bytes[..count]);
                assert!(request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-key"));
                socket.write_all(response.as_bytes()).unwrap();
            });
            (url, thread)
        }
        for (status, body, ok) in [
            ("200 OK", "data: {\"choices\":[]}\n\ndata: [DONE]\n\n", true),
            ("200 OK", "data: {\"choices\":[]}\n\n", false),
            ("401 Unauthorized", "test-key never echoed", false),
        ] {
            let (url, thread) = server(status, body);
            let request = Request::start(
                &Target::loopback(url, "OpenRouter"),
                SecretValue::new("test-key".into()),
                serde_json::json!({"model":"test"}),
                false,
            )
            .unwrap();
            loop {
                match request
                    .receiver
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                {
                    Wire::Chunk(_) | Wire::Retry { .. } => {}
                    Wire::Done => {
                        assert!(ok);
                        break;
                    }
                    Wire::Error(error) => {
                        assert!(!ok);
                        assert!(!error.contains("test-key"));
                        break;
                    }
                    Wire::ContextOverflow(_) => panic!("unexpected context overflow"),
                }
            }
            drop(request);
            thread.join().unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let request = Request::start(
            &Target::loopback(url, "OpenRouter"),
            SecretValue::new("test-key".into()),
            serde_json::json!({}),
            false,
        )
        .unwrap();
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut bytes = [0; 4096];
        assert!(socket.read(&mut bytes).unwrap() > 0);
        let start = std::time::Instant::now();
        drop(request);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
