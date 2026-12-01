//! Cancelable direct HTTPS streaming. No process, plugin, account cache or retry.
//! The same transport serves OpenRouter and the declarative OpenAI-compatible
//! endpoints (`providers::declarative`): only the address and the name in errors differ.
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::Duration;
use termorcharness_core::engine_env::SecretValue;

const URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const MAX_BYTES: usize = 8 * 1024 * 1024;

pub enum Wire {
    Chunk(Value),
    Done,
    Error(String),
}

/// Where a request goes and how its errors name it. `https` is false only for the
/// loopback mocks of the tests (`Target::loopback`); every production target is https.
#[derive(Debug, Clone)]
pub struct Target {
    pub url: String,
    pub name: String,
    https: bool,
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
        }
    }

    /// A plain HTTP loopback mock, for tests only.
    #[cfg(test)]
    pub fn loopback(url: String, name: &str) -> Self {
        Self {
            url,
            name: name.into(),
            https: false,
        }
    }
}

pub struct Request {
    pub receiver: mpsc::Receiver<Wire>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Request {
    pub fn start(target: &Target, key: SecretValue, body: Value) -> Result<Self, String> {
        let target = target.clone();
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
                            result = stream(&target, &key, body, &sender, &stopped) => result,
                            _ = cancelled(&stopped) => Ok(()),
                        };
                        if let Err(error) = result {
                            send(&sender, Wire::Error(error), &stopped).await;
                        }
                    }),
                    Err(_) => {
                        let _ = sender.send(Wire::Error("exécuteur API indisponible".into()));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            receiver,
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

async fn stream(
    target: &Target,
    key: &SecretValue,
    body: Value,
    sender: &mpsc::SyncSender<Wire>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .https_only(target.https)
        // No redirect can forward a request body or credential elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .user_agent("termorcharness-desktop")
        .build()
        .map_err(|_| "client HTTPS indisponible")?;
    let name = &target.name;
    let mut response = client
        .post(&target.url)
        .bearer_auth(key.expose())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&body).map_err(|_| "requête JSON invalide")?)
        .send()
        .await
        .map_err(|_| format!("{name} injoignable ou délai de réponse dépassé"))?;
    if !response.status().is_success() {
        return Err(format!(
            "{name} a répondu HTTP {}",
            response.status().as_u16()
        ));
    }
    let mut decoder = Decoder::new(name);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| format!("flux {name} interrompu"))?
    {
        for wire in decoder.feed(&chunk)? {
            let done = matches!(wire, Wire::Done);
            if !send(sender, wire, cancel).await || done {
                return Ok(());
            }
        }
    }
    Err(format!("flux {name} incomplet : fin de réponse absente"))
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
            return Err(format!("réponse {} de plus de 8 Mio", self.name));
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
                let value = serde_json::from_slice(&data)
                    .map_err(|_| format!("événement {} JSON illisible", self.name))?;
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
            "événement OpenRouter JSON illisible"
        );
        let mut decoder = Decoder::new("OpenRouter");
        decoder.bytes = MAX_BYTES;
        assert!(decoder.feed(b"x").is_err());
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
            )
            .unwrap();
            loop {
                match request
                    .receiver
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                {
                    Wire::Chunk(_) => {}
                    Wire::Done => {
                        assert!(ok);
                        break;
                    }
                    Wire::Error(error) => {
                        assert!(!ok);
                        assert!(!error.contains("test-key"));
                        break;
                    }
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
