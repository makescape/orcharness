//! Orcharness's MCP server, reached by the agent as a stdio server: the transport every ACP
//! agent must support. The agent starts `/bin/sh` with a script that creates a pair of
//! named pipes in a folder of its own and copies its stdio through them; orcharness, which
//! watches that folder, serves each pair. No port is opened: under the engine sandbox an
//! agent reaches no local port, but writes its folder in the data directory.
//!
//! Orcharness opens the pipes under a folder descriptor it holds, never by a path the agent
//! could have replaced with a link, and checks that they are pipes. Everything but
//! `tools/call` is answered here; a call goes to the engine (an [`Incoming::Call`]),
//! which answers it once the harness has run it.
#[cfg(unix)]
mod fifo;

use crate::rpc::Incoming;
use orcharness_kernel_core::engine::{render_result, turn_limit_note, Capabilities, ToolResult};
use serde_json::{json, Value};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// The bridge, run by the agent: `$1` is the folder orcharness watches. A pipe pair is
/// made under a temporary name, then renamed when complete. Requests go to `in`,
/// answers come from `out`; when the agent closes stdin, `in` ends, orcharness closes
/// `out`, and the copy that read it ends too.
pub const SCRIPT: &str = "PATH=/usr/bin:/bin
d=$(mktemp -d \"$1/new.XXXXXX\") && mkfifo -m 600 \"$d/in\" \"$d/out\" || exit 1
n=\"$1/c-${d##*.}\"
mv \"$d\" \"$n\" || exit 1
cat \"$n/out\" &
exec cat > \"$n/in\"";

/// `CallToolResult` of `run_code`: its text, then each image the cell showed as an MCP `ImageContent`
/// (base64 `data`, `mimeType`), as Claude Code receives it (DEV-ESC-34).
pub fn tool_result(result: &ToolResult) -> Value {
    let (success, text) = render_result(result);
    let mut content = vec![json!({ "type": "text", "text": text })];
    for image in result.images() {
        content
            .push(json!({ "type": "image", "data": image.base64(), "mimeType": image.mime_type }));
    }
    // The harness's turn-limit note, a text block apart from what the cell printed.
    if let Some(note) = turn_limit_note(result) {
        content.push(json!({ "type": "text", "text": note }));
    }
    json!({ "content": content, "isError": !success })
}

/// One `tools/call` waiting for the harness.
pub struct McpCall {
    /// Tool name sent by the agent, before harness dispatch.
    pub name: String,
    /// Decoded arguments received in the MCP request.
    pub arguments: Value,
    id: Value,
    out: Arc<Mutex<File>>,
}

impl McpCall {
    fn send(&self, message: Value) {
        let mut line = serde_json::to_vec(&message).expect("JSON values serialize");
        line.push(b'\n');
        // The agent may have closed the connection: nothing waits for it then.
        if let Ok(mut out) = self.out.lock() {
            let _ = out.write_all(&line).and_then(|()| out.flush());
        }
    }

    /// The tool's result, as the model reads it.
    pub fn answer(self, result: &ToolResult) {
        self.send(json!({ "jsonrpc": "2.0", "id": self.id, "result": tool_result(result) }));
    }

    /// Return a file's text or the reason the read was refused.
    pub fn answer_text(self, text: &str, is_error: bool) {
        self.send(json!({ "jsonrpc": "2.0", "id": self.id, "result": {
            "content": [{ "type": "text", "text": text }], "isError": is_error,
        } }));
    }

    /// A call orcharness does not run.
    pub fn fail(self, message: &str) {
        self.send(json!({ "jsonrpc": "2.0", "id": self.id, "error": {
            "code": -32602, "message": message,
        } }));
    }
}

/// The folder of one engine's MCP server, and the threads that serve it.
pub struct Bridge {
    dir: PathBuf,
    #[cfg(unix)]
    serving: unix::Serving,
}

impl Bridge {
    /// A new folder under `work_dir`, served until the bridge is dropped.
    #[cfg(unix)]
    pub fn start(
        work_dir: &Path,
        capabilities: Capabilities,
        calls: Sender<Incoming>,
        read_text: bool,
    ) -> std::io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = work_dir.join(format!("mcp-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        orcharness_kernel_platform::restrict_dir(&dir)?;
        let serving = unix::Serving::start(&dir, capabilities, calls, read_text)?;
        Ok(Self { dir, serving })
    }

    /// Windows has no named pipe a sandboxed agent and orcharness can share yet.
    #[cfg(not(unix))]
    pub fn start(_: &Path, _: Capabilities, _: Sender<Incoming>, _: bool) -> std::io::Result<Self> {
        Err(std::io::Error::other(
            "ACP agents are not supported on Windows yet",
        ))
    }

    /// The server's entry of `mcpServers` in `session/new`: a stdio server.
    pub fn server(&self) -> Value {
        json!({
            "name": crate::MCP_SERVER,
            "command": "/bin/sh",
            "args": ["-c", SCRIPT, crate::MCP_SERVER, self.dir],
            "env": [],
        })
    }

    /// Private runtime directory containing this MCP bridge's socket.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.serving.stop();
        // A link put there by the agent is removed, never followed.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
mod unix {
    use super::{fifo, McpCall};
    use crate::rpc::Incoming;
    use orcharness_kernel_core::engine::Capabilities;
    use serde_json::Value;
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::fd::OwnedFd;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A folder listing per period and engine: the delay of a new connection.
    const POLL: Duration = Duration::from_millis(50);
    /// Time for a bridge to open its end once its pipes are there.
    const OPEN_WAIT: Duration = Duration::from_secs(10);
    /// Connections served at once: an agent opens one, a restart another.
    const MAX_CONNECTIONS: usize = 8;
    const MAX_LINE: u64 = 16 * 1024 * 1024;

    pub(super) struct Serving {
        stop: Arc<AtomicBool>,
        /// Folders of the live connections, to release a reader still waiting.
        live: Arc<Mutex<Vec<Arc<OwnedFd>>>>,
    }

    impl Serving {
        pub(super) fn start(
            dir: &Path,
            capabilities: Capabilities,
            calls: Sender<Incoming>,
            read_text: bool,
        ) -> std::io::Result<Self> {
            let base = Arc::new(fifo::open_dir(dir)?);
            let stop = Arc::new(AtomicBool::new(false));
            let live = Arc::new(Mutex::new(Vec::new()));
            let watch = Watch {
                path: dir.to_path_buf(),
                base,
                stop: Arc::clone(&stop),
                live: Arc::clone(&live),
                capabilities,
                calls,
                read_text,
            };
            std::thread::spawn(move || watch.run());
            Ok(Self { stop, live })
        }

        pub(super) fn stop(&self) {
            self.stop.store(true, Ordering::SeqCst);
            for dir in self.live.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                fifo::release_reader(dir);
            }
        }
    }

    struct Watch {
        path: PathBuf,
        base: Arc<OwnedFd>,
        stop: Arc<AtomicBool>,
        live: Arc<Mutex<Vec<Arc<OwnedFd>>>>,
        capabilities: Capabilities,
        calls: Sender<Incoming>,
        read_text: bool,
    }

    impl Watch {
        fn run(self) {
            let mut seen = HashSet::new();
            while !self.stop.load(Ordering::SeqCst) {
                for name in self.ready() {
                    let count = self.live.lock().map_or(MAX_CONNECTIONS, |l| l.len());
                    if count >= MAX_CONNECTIONS || !seen.insert(name.clone()) {
                        continue;
                    }
                    let Ok(dir) = fifo::open_child_dir(&self.base, &name) else {
                        continue;
                    };
                    let dir = Arc::new(dir);
                    self.live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(Arc::clone(&dir));
                    let connection = Connection {
                        name,
                        dir,
                        base: Arc::clone(&self.base),
                        stop: Arc::clone(&self.stop),
                        live: Arc::clone(&self.live),
                        capabilities: self.capabilities.clone(),
                        calls: self.calls.clone(),
                        read_text: self.read_text,
                    };
                    std::thread::spawn(move || connection.run());
                }
                std::thread::sleep(POLL);
            }
        }

        /// Complete pipe pairs, by name: only a name, opened under `base` afterwards.
        fn ready(&self) -> Vec<String> {
            let Ok(entries) = std::fs::read_dir(&self.path) else {
                return Vec::new();
            };
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("c-"))
                .collect()
        }
    }

    struct Connection {
        name: String,
        dir: Arc<OwnedFd>,
        base: Arc<OwnedFd>,
        stop: Arc<AtomicBool>,
        live: Arc<Mutex<Vec<Arc<OwnedFd>>>>,
        capabilities: Capabilities,
        calls: Sender<Incoming>,
        read_text: bool,
    }

    impl Connection {
        fn run(self) {
            self.serve();
            fifo::remove_connection(&self.base, &self.dir, &self.name);
            self.live
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|dir| !Arc::ptr_eq(dir, &self.dir));
        }

        fn serve(&self) {
            let Ok(out) = fifo::open_writer(&self.dir, OPEN_WAIT) else {
                return;
            };
            let Ok(input) = fifo::open_reader(&self.dir) else {
                return;
            };
            let out = Arc::new(Mutex::new(out));
            let mut reader = BufReader::new(input);
            let mut line = String::new();
            while !self.stop.load(Ordering::SeqCst) {
                line.clear();
                match reader.by_ref().take(MAX_LINE).read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if !line.ends_with('\n') => return,
                    Ok(_) => {}
                }
                let Ok(message) = serde_json::from_str::<Value>(line.trim_end()) else {
                    continue;
                };
                if message["method"] == "tools/call" && message.get("id").is_some() {
                    let call = McpCall {
                        name: message["params"]["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        arguments: message["params"]["arguments"].clone(),
                        id: message["id"].clone(),
                        out: Arc::clone(&out),
                    };
                    if self.calls.send(Incoming::Call(call)).is_err() {
                        return;
                    }
                    continue;
                }
                if let Some(reply) = crate::mcp::reply(&message, &self.capabilities, self.read_text)
                {
                    let mut text = serde_json::to_vec(&reply).expect("JSON values serialize");
                    text.push(b'\n');
                    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
                    if out.write_all(&text).and_then(|()| out.flush()).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod result_tests {
    use super::tool_result;
    use orcharness_kernel_core::engine::ToolResult;
    use orcharness_kernel_core::image::ToolImage;
    use serde_json::json;

    /// A complete 2x1 PNG, enough for `ToolImage::check`.
    pub(crate) fn png() -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], body: &[u8]| {
            data.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data.extend_from_slice(kind);
            data.extend_from_slice(body);
            data.extend_from_slice(&[0; 4]);
        };
        chunk(b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        chunk(b"IDAT", &[0; 10]);
        chunk(b"IEND", &[]);
        data
    }

    #[test]
    fn an_image_of_the_cell_reaches_the_agent_after_its_text() {
        let image = ToolImage::check(png(), "figure 1").unwrap();
        let result = ToolResult::Completed {
            id: "c".into(),
            output: json!({ "status": "ok", "stdout": "drawn\n" }),
            images: vec![image.clone()],
        };
        let reply = tool_result(&result);
        assert_eq!(reply["isError"], false);
        assert_eq!(reply["content"][0]["type"], "text");
        assert_eq!(
            reply["content"][1],
            json!({ "type": "image", "data": image.base64(), "mimeType": "image/png" })
        );
    }
}
