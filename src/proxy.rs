//! Egress proxy, host side. The sandbox only holds placeholder tokens
//! (`LEAN_SECRET_<NAME>`); for a plain `http://` request to a host declared
//! for a secret, the proxy swaps the token for the real value in credential
//! headers only (never the URL, body or other headers, which an API could store and serve
//! back in another encoding), sends the request over HTTPS and turns the
//! value back into the token in the reply. Every other destination is
//! refused, except `--allow-host` hosts, reachable without any secret (CONNECT
//! tunnels included). Clients must present the per-run proxy credential.
//! Each decision is reported on `events` for the journal; request paths are
//! never logged.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

const MAX_HEAD: usize = 64 << 10;
const MAX_BODY: u64 = 256 << 20;
/// User name of the proxy credential (`http://lh:<credential>@127.0.0.1:<port>`).
pub const USER: &str = "lh";

pub struct Secret {
    pub name: String,
    pub value: String,
    pub hosts: Vec<String>,
}

#[derive(Default)]
pub struct Policy {
    pub secrets: Vec<Secret>,
    pub allow_hosts: Vec<String>,
}

pub fn token(name: &str) -> String {
    format!("LEAN_SECRET_{name}")
}

impl Policy {
    /// Network section of the system prompt; empty when nothing is reachable.
    pub fn prompt_note(&self) -> String {
        let mut out = String::new();
        if !self.allow_hosts.is_empty() {
            out.push_str(&format!(
                "Reachable hosts (through the proxy, HTTPS allowed): {}.\n",
                self.allow_hosts.join(", ")
            ));
        }
        if !self.secrets.is_empty() {
            out.push_str(
                "These environment variables hold placeholder tokens, not real values. Call the \
                 listed hosts with plain http:// URLs and put the token in the Authorization \
                 header or an API key header (X-Api-Key...): the proxy adds TLS and swaps the \
                 token for the real value there, on those hosts only.\n",
            );
            for s in &self.secrets {
                out.push_str(&format!("- {}: {}\n", s.name, s.hosts.join(", ")));
            }
        }
        if !out.is_empty() {
            out.push_str("Any other destination is refused.\n");
        }
        out
    }

    fn allowed(&self, host: &str) -> bool {
        self.allow_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(host))
    }

    fn secret_host(&self, host: &str) -> bool {
        self.secrets
            .iter()
            .any(|s| s.hosts.iter().any(|h| h.eq_ignore_ascii_case(host)))
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            let sextet = (n >> (18 - 6 * i)) as usize & 63;
            out.push(if i <= c.len() { T[sextet] as char } else { '=' });
        }
    }
    out
}

/// Listen on `socket` until the process exits. Returns the random credential
/// clients must send: the relay port on the host (`--sandbox none`) is open
/// to every local user.
pub fn start(socket: &Path, policy: Arc<Policy>, events: Sender<Value>) -> std::io::Result<String> {
    let mut random = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let credential: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let auth = format!(
        "Basic {}",
        base64(format!("{USER}:{credential}").as_bytes())
    );
    let listener = UnixListener::bind(socket)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let (policy, agent, events) = (Arc::clone(&policy), agent.clone(), events.clone());
            let auth = auth.clone();
            std::thread::spawn(move || handle(conn, &policy, &agent, &events, &auth));
        }
    });
    Ok(credential)
}

/// Copy bytes both ways until each side closes.
pub fn splice(unix: UnixStream, tcp: TcpStream) {
    let (Ok(mut unix_r), Ok(mut tcp_w)) = (unix.try_clone(), tcp.try_clone()) else {
        return;
    };
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut unix_r, &mut tcp_w);
        let _ = tcp_w.shutdown(Shutdown::Write);
    });
    let (mut tcp_r, mut unix_w) = (tcp, unix);
    let _ = std::io::copy(&mut tcp_r, &mut unix_w);
    let _ = unix_w.shutdown(Shutdown::Write);
    let _ = up.join();
}

fn reply(client: &mut UnixStream, status: &str, text: &str) {
    let body = format!("leanharness proxy: {text}\n");
    let _ = write!(
        client,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

fn read_head(reader: &mut impl BufRead) -> Option<Request> {
    let mut lines = Vec::new();
    let mut size = 0;
    loop {
        let mut line = String::new();
        size += reader.read_line(&mut line).ok()?;
        if size > MAX_HEAD || line.is_empty() {
            return None;
        }
        let line = line.trim_end().to_string();
        if line.is_empty() {
            break;
        }
        lines.push(line);
    }
    let mut first = lines.first()?.split_whitespace();
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let headers = lines[1..]
        .iter()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Some(Request {
        method,
        target,
        headers,
    })
}

/// Split `host[:port]` (IPv6 in brackets); no user info.
fn host_port(authority: &str, default: u16) -> Option<(String, u16)> {
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h, p.parse().ok()?),
        _ => (authority, default),
    };
    Some((host.trim_matches(['[', ']']).to_ascii_lowercase(), port))
}

/// Headers where a token is swapped: `Authorization` and API key headers
/// (`X-Api-Key`, `Private-Token`...). Others (`User-Agent`, `Cookie`,
/// `Referer`) may be stored and served back, so they stay unchanged.
fn credential_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "authorization" || ["key", "token", "secret"].iter().any(|k| n.contains(k))
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn replace_bytes(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if !from.is_empty() && data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

fn handle(
    mut client: UnixStream,
    policy: &Policy,
    agent: &ureq::Agent,
    events: &Sender<Value>,
    auth: &str,
) {
    let Ok(read_half) = client.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let Some(req) = read_head(&mut reader) else {
        return reply(&mut client, "400 Bad Request", "malformed request");
    };
    let header = |name: &str| {
        req.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    if header("proxy-authorization") != Some(auth) {
        let msg = "proxy credential missing: keep the http_proxy variables as given";
        let status = "407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"lh\"";
        return reply(&mut client, status, msg);
    }
    let connect = req.method.eq_ignore_ascii_case("CONNECT");
    let authority = if connect {
        Some(req.target.as_str())
    } else {
        req.target
            .strip_prefix("http://")
            .map(|t| t.split(['/', '?']).next().unwrap_or(t))
    };
    let Some((host, port)) = authority.and_then(|a| host_port(a, if connect { 443 } else { 80 }))
    else {
        let msg = "only absolute http:// URLs and CONNECT are supported";
        return reply(&mut client, "400 Bad Request", msg);
    };
    let decide = |client: &mut UnixStream, allowed: bool, reason: &str, secrets: &[&str]| {
        let _ = events.send(json!({
            "role": "proxy",
            "method": req.method,
            "host": host,
            "port": port,
            "decision": if allowed { "allowed" } else { "denied" },
            "reason": reason,
            "secrets": secrets,
        }));
        if !allowed {
            reply(client, "403 Forbidden", reason);
        }
        allowed
    };

    if connect {
        if !policy.allowed(&host) {
            let reason = if policy.secret_host(&host) {
                "HTTPS tunnels cannot carry secrets: use a plain http:// URL, the proxy adds TLS"
            } else {
                "host not allowed"
            };
            decide(&mut client, false, reason, &[]);
            return;
        }
        decide(&mut client, true, "allow-host tunnel", &[]);
        match TcpStream::connect((host.as_str(), port)) {
            Ok(upstream) => {
                let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
                splice(client, upstream);
            }
            Err(e) => reply(&mut client, "502 Bad Gateway", &e.to_string()),
        }
        return;
    }

    if header("transfer-encoding").is_some() {
        return reply(
            &mut client,
            "411 Length Required",
            "chunked bodies are not supported",
        );
    }
    let len: u64 = header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = Vec::new();
    if len > MAX_BODY || (&mut reader).take(len).read_to_end(&mut body).is_err() {
        return reply(&mut client, "413 Content Too Large", "request body");
    }

    // Tokens count in credential headers only; elsewhere they travel unchanged.
    let carries = |t: &str| {
        let t = t.as_bytes();
        req.headers
            .iter()
            .filter(|(k, _)| credential_header(k))
            .any(|(_, v)| v.as_bytes().windows(t.len()).any(|w| w == t))
    };
    let used: Vec<&Secret> = policy
        .secrets
        .iter()
        .filter(|s| carries(&token(&s.name)))
        .collect();
    let names: Vec<&str> = used.iter().map(|s| s.name.as_str()).collect();
    if let Some(s) = used
        .iter()
        .find(|s| !s.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)))
    {
        let reason = format!("secret {} is not allowed for this host", s.name);
        decide(&mut client, false, &reason, &names);
        return;
    }
    let secret_host = policy.secret_host(&host);
    if !secret_host && !policy.allowed(&host) {
        decide(&mut client, false, "host not allowed", &names);
        return;
    }

    // Swap tokens for real values only now, and send them over TLS.
    let swap = |text: &[u8]| {
        used.iter().fold(text.to_vec(), |acc, s| {
            replace_bytes(&acc, token(&s.name).as_bytes(), s.value.as_bytes())
        })
    };
    let scheme = if secret_host && !is_loopback(&host) {
        "https"
    } else {
        "http"
    };
    let uri = format!("{scheme}://{}", &req.target["http://".len()..]);
    let mut builder = ureq::http::Request::builder()
        .method(req.method.as_str())
        .uri(uri)
        .header("accept-encoding", "identity");
    for (k, v) in &req.headers {
        let hop = [
            "host",
            "connection",
            "proxy-connection",
            "proxy-authorization",
            "keep-alive",
            "te",
            "trailer",
            "upgrade",
            "content-length",
            "accept-encoding",
        ];
        if hop.iter().any(|h| k.eq_ignore_ascii_case(h)) {
            continue;
        }
        let v = if credential_header(k) {
            swap(v.as_bytes())
        } else {
            v.as_bytes().to_vec()
        };
        builder = builder.header(k.as_str(), v);
    }
    let sent = builder
        .body(body)
        .map_err(|e| e.to_string())
        .and_then(|r| agent.run(r).map_err(|e| e.to_string()));
    let mut resp = match sent {
        Ok(resp) => resp,
        Err(e) => {
            decide(&mut client, true, "forwarded", &names);
            return reply(&mut client, "502 Bad Gateway", &e);
        }
    };
    decide(&mut client, true, "forwarded", &names);

    // Never hand a real value back to the sandbox.
    let unswap = |data: &[u8]| {
        policy.secrets.iter().fold(data.to_vec(), |acc, s| {
            replace_bytes(&acc, s.value.as_bytes(), token(&s.name).as_bytes())
        })
    };
    // ureq decodes gzip and drops its header; any other encoding would hide a
    // value from `unswap`.
    if resp
        .headers()
        .get("content-encoding")
        .is_some_and(|v| v != "identity")
    {
        return reply(
            &mut client,
            "502 Bad Gateway",
            "unsupported content-encoding",
        );
    }
    let data = match resp.body_mut().with_config().limit(MAX_BODY).read_to_vec() {
        Ok(data) => unswap(&data),
        Err(e) => return reply(&mut client, "502 Bad Gateway", &e.to_string()),
    };
    let status = resp.status();
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )
    .into_bytes();
    for (k, v) in resp.headers() {
        let skip = ["content-length", "transfer-encoding", "connection"];
        if skip.contains(&k.as_str()) {
            continue;
        }
        head.extend_from_slice(format!("{k}: ").as_bytes());
        head.extend_from_slice(&unswap(v.as_bytes()));
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        )
        .as_bytes(),
    );
    let _ = client
        .write_all(&head)
        .and_then(|_| client.write_all(&data));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn host_port_parsing() {
        assert_eq!(host_port("Api.X.com", 80), Some(("api.x.com".into(), 80)));
        assert_eq!(host_port("a.b:8080", 80), Some(("a.b".into(), 8080)));
        assert_eq!(host_port("[::1]:9", 80), Some(("::1".into(), 9)));
        assert_eq!(host_port("[::1]", 80), Some(("::1".into(), 80)));
        assert_eq!(host_port("u:p@evil", 80), None);
        assert!(is_loopback("127.0.0.1") && is_loopback("localhost") && !is_loopback("a.b"));
        assert_eq!(replace_bytes(b"xTOKyTOK", b"TOK", b"v"), b"xvyv");
        assert_eq!(base64(b"lh:ab"), "bGg6YWI=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"M"), "TQ==");
    }

    /// Upstream that reports "<target> <authorization>" and echoes the header.
    fn upstream() -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let req = read_head(&mut BufReader::new(stream.try_clone().unwrap())).unwrap();
                let auth = req
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map_or(String::new(), |(_, v)| v.clone());
                let ua = req
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                    .map_or(String::new(), |(_, v)| v.clone());
                tx.send(format!("{} {auth}|{ua}", req.target)).unwrap();
                let body = format!("you sent {auth}");
                let enc = if req.target == "/br" {
                    "Content-Encoding: br\r\n"
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nX-Echo: {auth}\r\n{enc}Content-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (port, rx)
    }

    /// Send `head` (request line and headers, no blank line) with `auth`.
    fn send(socket: &Path, head: &str, auth: &str) -> String {
        let mut s = UnixStream::connect(socket).unwrap();
        write!(s, "{head}\r\nProxy-Authorization: {auth}\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn swaps_token_only_on_declared_host_and_denies_the_rest() {
        let dir = std::env::temp_dir().join(format!("lh-proxy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("p.sock");
        let value = "real-value-for-unit-test";
        let policy = Policy {
            secrets: vec![Secret {
                name: "TOK".into(),
                value: value.into(),
                hosts: vec!["127.0.0.1".into()],
            }],
            allow_hosts: vec!["localhost".into()],
        };
        let (tx, events) = mpsc::channel();
        let credential = start(&socket, Arc::new(policy), tx).unwrap();
        let auth = format!("Basic {}", base64(format!("lh:{credential}").as_bytes()));
        let (port, seen) = upstream();

        let head = format!(
            "GET http://127.0.0.1:{port}/x HTTP/1.1\r\nAuthorization: Bearer LEAN_SECRET_TOK\r\nUser-Agent: LEAN_SECRET_TOK"
        );
        let out = send(&socket, &head, &auth);
        // Swapped in Authorization, not in User-Agent.
        assert_eq!(
            seen.recv().unwrap(),
            format!("/x Bearer {value}|LEAN_SECRET_TOK")
        );
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(out.contains("x-echo: Bearer LEAN_SECRET_TOK"), "{out}");
        assert!(out.ends_with("you sent Bearer LEAN_SECRET_TOK") && !out.contains(value));
        let ev = events.recv().unwrap();
        assert_eq!(
            (ev["decision"].as_str(), ev["secrets"][0].as_str()),
            (Some("allowed"), Some("TOK"))
        );
        // Without the proxy credential: refused before any policy check.
        let out = send(&socket, &head, "Basic bGg6eA==");
        assert!(out.starts_with("HTTP/1.1 407") && out.contains("Proxy-Authenticate: Basic"));
        // A token in the URL travels unchanged (headers only).
        let head = format!("GET http://127.0.0.1:{port}/LEAN_SECRET_TOK HTTP/1.1");
        assert!(send(&socket, &head, &auth).starts_with("HTTP/1.1 200"));
        assert!(seen.recv().unwrap().starts_with("/LEAN_SECRET_TOK |"));
        events.recv().unwrap();
        // An encoding the proxy cannot scan is refused.
        let head = format!("GET http://127.0.0.1:{port}/br HTTP/1.1");
        assert!(send(&socket, &head, &auth).starts_with("HTTP/1.1 502"));
        seen.recv().unwrap();
        events.recv().unwrap();

        // Allowed host, but not declared for this secret.
        let head = format!("GET http://localhost:{port}/ HTTP/1.1\r\nX-Api-Key: LEAN_SECRET_TOK");
        let out = send(&socket, &head, &auth);
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("secret TOK"));
        // Undeclared host, and tunnels to a secret host.
        let out = send(&socket, "GET http://evil.example/ HTTP/1.1", &auth);
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("host not allowed"));
        let out = send(&socket, "CONNECT 127.0.0.1:443 HTTP/1.1", &auth);
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("http://"));
        let denied: Vec<Value> = events.try_iter().collect();
        assert_eq!(denied.len(), 3);
        assert!(denied.iter().all(|e| e["decision"] == "denied"));
        assert!(
            seen.try_recv().is_err(),
            "a denied request reached upstream"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
