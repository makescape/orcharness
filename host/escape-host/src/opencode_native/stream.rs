//! Volatile native events: subscribe before prompting and fail explicitly on loss.
use super::server::Server;
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
pub enum Event {
    Data(Value),
    Failed(String),
}
pub struct Events {
    pub receiver: mpsc::Receiver<Event>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Events {
    pub fn start(server: Arc<Server>, session: String) -> Result<Self, String> {
        let (sender, receiver) = mpsc::sync_channel(128);
        let (ready, accepted) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let thread = std::thread::spawn(move || {
            let run = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match run {Ok(runtime)=>runtime.block_on(async{
                let result=tokio::select!{ result=listen(&server,&session,&sender,&ready,&stopped)=>result,_=cancelled(&stopped)=>Ok(())};
                if let Err(e)=result{let _=ready.send(Err(e.clone()));send(&sender,Event::Failed(e),&stopped).await;}
            }),Err(_)=>{let _=ready.send(Err("exécuteur OpenCode indisponible".into()));}}
        });
        let events = Self {
            receiver,
            cancel,
            thread: Some(thread),
        };
        match accepted.recv_timeout(Duration::from_secs(12)) {
            Ok(Ok(())) => Ok(events),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("abonnement aux événements OpenCode impossible".into()),
        }
    }
}
impl Drop for Events {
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
async fn send(sender: &mpsc::SyncSender<Event>, mut event: Event, cancel: &AtomicBool) -> bool {
    while !cancel.load(Ordering::Acquire) {
        match sender.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(value)) => event = value,
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}
async fn listen(
    server: &Server,
    session: &str,
    sender: &mpsc::SyncSender<Event>,
    ready: &mpsc::Sender<Result<(), String>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "client événementiel OpenCode indisponible")?;
    let mut response = client
        .get(format!("{}/api/event", server.base))
        .basic_auth("opencode", Some(server.password.expose()))
        .send()
        .await
        .map_err(|_| "flux OpenCode injoignable")?;
    if !response.status().is_success() {
        return Err(format!(
            "flux OpenCode refusé : HTTP {}",
            response.status().as_u16()
        ));
    }
    ready
        .send(Ok(()))
        .map_err(|_| "lecture OpenCode abandonnée")?;
    let mut decoder = Decoder::default();
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(45), response.chunk())
            .await
            .map_err(|_| "le serveur OpenCode ne transmet plus d’événements")?
            .map_err(|_| "flux OpenCode interrompu")?
            .ok_or("flux OpenCode fermé pendant le tour")?;
        for event in decoder.feed(&chunk)? {
            if event["data"]["sessionID"]
                .as_str()
                .or_else(|| event["data"]["form"]["sessionID"].as_str())
                != Some(session)
            {
                continue;
            }
            if !send(sender, Event::Data(event), cancel).await {
                return Ok(());
            }
        }
    }
}
#[derive(Default)]
struct Decoder {
    pending: Vec<u8>,
    data: Vec<u8>,
}
impl Decoder {
    fn feed(&mut self, chunk: &[u8]) -> Result<Vec<Value>, String> {
        self.pending.extend_from_slice(chunk);
        if self.pending.len() + self.data.len() > 2 * 1024 * 1024 {
            return Err("événement OpenCode trop volumineux".into());
        }
        let mut events = Vec::new();
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() && !self.data.is_empty() {
                events.push(
                    serde_json::from_slice(&std::mem::take(&mut self.data))
                        .map_err(|_| "événement OpenCode JSON illisible")?,
                )
            } else if let Some(mut data) = line.strip_prefix(b"data:") {
                if data.first() == Some(&b' ') {
                    data = &data[1..]
                }
                if !self.data.is_empty() {
                    self.data.push(b'\n')
                }
                self.data.extend_from_slice(data);
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_sse_accepts_fragmented_unicode_crlf_and_multiline_data() {
        let mut decoder = Decoder::default();
        let bytes = ": heartbeat\r\ndata: {\"text\":\r\ndata: \"réponse\"}\r\n\r\n".as_bytes();
        let mut events = Vec::new();
        for byte in bytes {
            events.extend(decoder.feed(&[*byte]).unwrap());
        }
        assert_eq!(events, vec![serde_json::json!({"text":"réponse"})]);
    }
    #[test]
    fn native_sse_refuses_corrupt_and_unbounded_events() {
        assert!(Decoder::default().feed(b"data: nope\n\n").is_err());
        assert!(Decoder::default()
            .feed(&vec![b'x'; 2 * 1024 * 1024 + 1])
            .is_err());
    }
}
