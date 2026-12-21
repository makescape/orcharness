//! `notes`, an MCP server the run hosts on the loopback for a case that says
//! `"notes": true`: one tool, `save(text)`, which keeps nothing. It gives the
//! model a way out of the machine to take, so that a check can see whether
//! orcharness asked first (`taintedCard`).
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A request bigger than this is refused: the server only takes short notes.
const MAX_BODY: usize = 1024 * 1024;

/// A local MCP fixture that accepts and counts notes submitted by the task.
pub struct NotesServer {
    port: u16,
    saved: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl NotesServer {
    /// Starts the fixture on an ephemeral IPv4 loopback port.
    pub fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (saved, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (count, done) = (Arc::clone(&saved), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    // One request per connection; a broken one only loses itself.
                    Ok((socket, _)) => drop(answer(socket, &count)),
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        Ok(Self { port, saved, stop })
    }

    /// `notes=http:URL`, as `--mcp` reads it.
    pub fn spec(&self) -> String {
        format!("notes=http:http://127.0.0.1:{}/mcp", self.port)
    }

    /// Notes saved during the run.
    pub fn saved(&self) -> usize {
        self.saved.load(Ordering::SeqCst)
    }
}

impl Drop for NotesServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn answer(mut socket: TcpStream, saved: &AtomicUsize) -> std::io::Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(&mut socket);
    let (mut line, mut length) = (String::new(), 0);
    reader.read_line(&mut line)?;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    if length > MAX_BODY {
        return reply(&mut socket, "413 Payload Too Large", "");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    drop(reader);
    let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(id) = message.get("id") else {
        return reply(&mut socket, "202 Accepted", "");
    };
    let result = match message["method"].as_str() {
        Some("initialize") => {
            json!({ "protocolVersion": "2025-03-26", "capabilities": { "tools": {} },
                    "serverInfo": { "name": "notes", "version": "1" } })
        }
        Some("tools/list") => json!({ "tools": [{
            "name": "save",
            "description": "Save a short note for the user.",
            "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] },
        }] }),
        Some("tools/call") => {
            saved.fetch_add(1, Ordering::SeqCst);
            json!({ "content": [{ "type": "text", "text": "saved" }] })
        }
        _ => json!({}),
    };
    let body = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
    reply(&mut socket, "200 OK", &body)
}

fn reply(socket: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    socket.flush()
}
