//! The `mcp` command of the sandbox: the user's MCP servers, reached from bash as Freehand
//! does, with no tool of their own in the model's schema.
//!
//! The command asks the run's proxy (its per-run credential) at [`HOST`]; the proxy hands the
//! request to the daemon's socket, outside the sandbox; the daemon asks the user, then the
//! client that started it, which holds the servers. Nothing of a server's configuration or
//! credentials is in this process tree.

use crate::os::Stream as UnixStream;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The proxy's name for the daemon's MCP socket: never resolved.
pub const HOST: &str = "mcp.orcharness.internal";
/// Set in the sandbox's environment when the session has servers.
pub const ENABLED: &str = "ORCHARNESS_MCP";
/// One request, its arguments included.
pub const MAX_REQUEST: u64 = 4 << 20;
const USAGE: &str = "usage: mcp list [server] | mcp help <server> <tool> | \
                     mcp call <server> <tool> ['<json arguments>' | -]";

/// The section of the system prompt; the names only, sorted: it stays the same across turns.
pub fn prompt(servers: &[String]) -> String {
    format!(
        "\n# MCP servers\n\nThe `mcp` command reaches: {}. `mcp list <server>` lists its tools, \
         `mcp help <server> <tool>` prints the parameters of one, `mcp call <server> <tool> \
         '<json>'` calls it and prints its result (`-` reads the JSON from stdin). A call may \
         wait for the user's approval; if it is refused, continue without it.\n",
        servers.join(", ")
    )
}

/// `orcharness-bash mcp ...`, in the sandbox. `Err` is printed and ends with status 1.
pub fn command(args: &[String]) -> Result<String, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["list"] => {
            let found = ask(HOST, &json!({"op": "servers"}))?;
            let names = found["servers"].as_array().into_iter().flatten();
            let mut out: String = names
                .filter_map(|s| Some(format!("{}\n", s["name"].as_str()?)))
                .collect();
            if found["untrusted"] == true {
                out.push_str("(the project declares other servers the user has not trusted)\n");
            }
            Ok(out)
        }
        ["list", server] => {
            let tools = ask(HOST, &json!({"op": "tools", "server": server}))?;
            Ok(tools.as_array().into_iter().flatten().map(line).collect())
        }
        ["help", server, tool] => {
            let tools = ask(HOST, &json!({"op": "tools", "server": server}))?;
            let mut tools = tools.as_array().into_iter().flatten();
            let found = tools.find(|t| t["name"] == *tool);
            let found = found.ok_or_else(|| format!("{server} has no tool {tool}"))?;
            let schema =
                serde_json::to_string_pretty(&found["inputSchema"]).map_err(|e| e.to_string())?;
            let described = found["description"].as_str().unwrap_or_default();
            Ok(format!(
                "{tool}: {described}\n\nArguments (JSON schema):\n{schema}\n"
            ))
        }
        ["call", server, tool, rest @ ..] if rest.len() < 2 => {
            let text = match rest.first() {
                None => "{}".to_owned(),
                Some(&"-") => {
                    let mut text = String::new();
                    let mut stdin = std::io::stdin().lock().take(MAX_REQUEST);
                    stdin.read_to_string(&mut text).map_err(|e| e.to_string())?;
                    text
                }
                Some(text) => (*text).to_owned(),
            };
            let arguments: Value =
                serde_json::from_str(&text).map_err(|e| format!("arguments: {e}"))?;
            if !arguments.is_object() {
                return Err("arguments: a JSON object is expected".into());
            }
            let call =
                json!({"op": "call", "server": server, "tool": tool, "arguments": arguments});
            result(&ask(HOST, &call)?)
        }
        _ => Err(USAGE.into()),
    }
}

/// `name: the first line of its description`.
fn line(tool: &Value) -> String {
    let described = tool["description"].as_str().unwrap_or_default();
    let first: String = described
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect();
    let mark = if tool["readOnly"] == true {
        " (read-only)"
    } else {
        ""
    };
    format!(
        "{}{mark}: {first}\n",
        tool["name"].as_str().unwrap_or_default()
    )
}

/// An image of a result, written where bash writes its own temporary files: its bytes would be
/// noise in the output, and `view_media` shows the file. `None` leaves the block as it is.
fn image(block: &Value) -> Option<PathBuf> {
    let kind = block["mimeType"].as_str()?.strip_prefix("image/")?;
    let known = ["png", "jpeg", "gif", "webp"];
    let extension = known.into_iter().find(|known| *known == kind)?;
    let bytes = crate::media::decode(block["data"].as_str()?)?;
    let dir = std::env::temp_dir();
    // A new file each time: an image already shown is never replaced.
    (0..1000).find_map(|n| {
        let path = dir.join(format!("mcp-{}-{n}.{extension}", std::process::id()));
        let mut file = std::fs::File::create_new(&path).ok()?;
        file.write_all(&bytes).ok()?;
        Some(path)
    })
}

/// The text of a result as it is, an image as the path of its file, anything else as JSON; a
/// tool's own error ends with status 1.
fn result(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    for block in value["content"].as_array().into_iter().flatten() {
        match (block["type"].as_str(), block["text"].as_str()) {
            (Some("text"), Some(text)) => out.push_str(text),
            (Some("image"), _) => match image(block) {
                Some(path) => out.push_str(&format!("[image: {}]", path.display())),
                None => out.push_str(&block.to_string()),
            },
            _ => out.push_str(&block.to_string()),
        }
        out.push('\n');
    }
    if out.is_empty() && !value["structuredContent"].is_null() {
        out = format!("{}\n", value["structuredContent"]);
    }
    if value["isError"] == true {
        return Err(out.trim_end().into());
    }
    Ok(out)
}

/// Sends `body` to `host`, one of the names only the run's proxy knows, with the run's
/// credential. The answer comes on the stream.
pub fn post(host: &str, body: &str) -> Result<std::net::TcpStream, String> {
    let gone = "the harness is not reachable from here: keep the http_proxy variable as given";
    let proxy = std::env::var("http_proxy").map_err(|_| gone)?;
    let (credential, address) = proxy
        .strip_prefix("http://")
        .and_then(|rest| rest.rsplit_once('@'))
        .ok_or(gone)?;
    let mut stream = std::net::TcpStream::connect(address).map_err(|e| format!("{gone} ({e})"))?;
    write!(
        stream,
        "POST http://{host}/ HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Basic {}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        crate::proxy::base64(credential.as_bytes()),
        body.len()
    )
    .map_err(|e| e.to_string())?;
    Ok(stream)
}

/// One request through the run's proxy to the daemon, by one of its names (`put` has its own),
/// waiting as long as the answer takes.
pub fn ask(host: &str, request: &Value) -> Result<Value, String> {
    let mut stream = post(host, &request.to_string())?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).map_err(|e| e.to_string())?;
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer
        .split_once("\r\n\r\n")
        .ok_or("no answer from the harness")?;
    if !head.starts_with("HTTP/1.1 200") {
        return Err(body.trim().into());
    }
    let answer: Value = serde_json::from_str(body).map_err(|_| "the call was interrupted")?;
    match answer["error"].as_str() {
        Some(error) => Err(error.into()),
        None => Ok(answer["result"].clone()),
    }
}

/// Proxy side: `request` to the daemon's socket and its answer back to `client`. The daemon
/// sees the client leave (its command timed out, the turn stopped) as the end of its socket.
/// It sends spaces while the call waits for the user, before its JSON answer: that time counts
/// in `waits`. Once the user said yes it sends `?`, answered `!` while the client is there:
/// a call is made, and a grant kept, for a command that still waits only.
pub fn forward(
    socket: &Path,
    request: &[u8],
    client: &mut UnixStream,
    waits: &crate::proxy::Waits,
) -> std::io::Result<()> {
    let mut daemon = crate::proxy::at_approval_socket(socket, |path| UnixStream::connect(path))?;
    daemon.set_write_timeout(Some(Duration::from_secs(30)))?;
    daemon.write_all(request)?;
    daemon.write_all(b"\n")?;
    let mut answer = Vec::new();
    let mut card = None;
    let mut chunk = [0; 16 << 10];
    daemon.set_read_timeout(Some(Duration::from_millis(200)))?;
    client.set_read_timeout(Some(Duration::from_millis(1)))?;
    loop {
        // Looked at whatever comes: the spaces of an open card come faster than the timeout.
        // Gone, the daemon sees its socket close and cancels the call or its card.
        if left(client) {
            return Ok(());
        }
        match daemon.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let (mut bytes, mut open) = (&chunk[..n], false);
                while answer.is_empty() && matches!(bytes.first(), Some(b' ' | b'?')) {
                    if bytes[0] == b'?' {
                        if left(client) {
                            return Ok(());
                        }
                        daemon.write_all(b"!")?;
                    }
                    open = bytes[0] == b' ';
                    bytes = &bytes[1..];
                }
                match (open, &card) {
                    (true, None) => card = Some(waits.open()),
                    (true, Some(_)) => waits.count(),
                    (false, _) => card = None,
                }
                answer.extend_from_slice(bytes);
            }
            Err(error) if waiting(&error) => {}
            Err(error) => return Err(error),
        }
    }
    write!(
        client,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        answer.len()
    )?;
    client.write_all(&answer)
}

pub fn waiting(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
    matches!(error.kind(), WouldBlock | TimedOut | Interrupted)
}

/// Whether the other side closed; `stream` has a short read timeout and sends nothing more.
pub fn left(mut stream: &UnixStream) -> bool {
    match stream.read(&mut [0]) {
        Ok(read) => read == 0,
        Err(error) => !waiting(&error),
    }
}

/// Where the daemon listens for the calls of one turn (as `daemon::approval_socket`).
pub fn socket(approval: &Path) -> PathBuf {
    approval.with_extension("mcp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_prints_its_text_and_a_tool_error_fails() {
        let text =
            json!({"content": [{"type": "text", "text": "a"}, {"type": "image", "data": "x"}]});
        assert_eq!(
            result(&text).unwrap(),
            "a\n{\"data\":\"x\",\"type\":\"image\"}\n"
        );
        let structured = json!({"content": [], "structuredContent": {"n": 1}});
        assert_eq!(result(&structured).unwrap(), "{\"n\":1}\n");
        let failed = json!({"isError": true, "content": [{"type": "text", "text": "no"}]});
        assert_eq!(result(&failed).unwrap_err(), "no");
    }

    #[test]
    fn an_image_becomes_a_file_the_model_can_view() {
        let block = json!({"type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo="});
        let shown = result(&json!({"content": [block.clone(), block]})).unwrap();
        let paths: Vec<&str> = shown
            .lines()
            .map(|line| line.strip_prefix("[image: ").unwrap().trim_end_matches(']'))
            .collect();
        assert_ne!(paths[0], paths[1], "each image keeps its own file");
        for path in paths {
            assert!(path.ends_with(".png"));
            assert_eq!(std::fs::read(path).unwrap(), b"\x89PNG\r\n\x1a\n");
            std::fs::remove_file(path).unwrap();
        }
        // Not an image it knows: shown as it came.
        let odd = json!({"type": "image", "mimeType": "image/../x", "data": "AA=="});
        assert!(
            result(&json!({"content": [odd]}))
                .unwrap()
                .contains("image/../x")
        );
    }

    #[test]
    fn wrong_words_and_arguments_are_refused_before_anything_is_asked() {
        let run =
            |words: &[&str]| command(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        for words in [
            &["call", "a"][..],
            &["call", "a", "b", "{}", "x"],
            &["run"],
            &["help", "a"],
        ] {
            assert!(run(words).unwrap_err().starts_with("usage: mcp"));
        }
        assert!(
            run(&["call", "a", "b", "{"])
                .unwrap_err()
                .starts_with("arguments:")
        );
        assert!(
            run(&["call", "a", "b", "[]"])
                .unwrap_err()
                .contains("JSON object")
        );
    }
}
