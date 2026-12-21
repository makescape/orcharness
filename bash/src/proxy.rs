//! Egress proxy, host side. The sandbox only holds placeholder tokens
//! (`LEAN_SECRET_<NAME>`); for a plain `http://` request to a host declared
//! for a secret, the proxy swaps the token for the real value in credential
//! headers only (never the URL, body or other headers, which an API could store and serve
//! back in another encoding), sends the request over HTTPS and turns the
//! value back into the token in the reply; a reply holding a value in another
//! form (hex, base64, escaped, other case) is refused. Other destinations need
//! an explicit `--allow-host`, a public HTTPS approval, or the limited npm
//! registry grant. Clients must present the per-run proxy credential.
//! Each decision is written to the journal through `events` before the request
//! leaves; request paths are never logged. While `events` is empty (before and
//! after the run) or when that write fails, nothing is forwarded.

use crate::os::{Listener as UnixListener, Stream as UnixStream};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_HEAD: usize = 64 << 10;
const MAX_BODY: u64 = 256 << 20;
/// Bodies held in memory by all connections together.
const MAX_BUFFERED: u64 = 512 << 20;
/// Connections handled at once (each takes a thread, tunnels two).
const MAX_CONNS: usize = 64;
/// Shortest secret value accepted: under it, the encoded forms checked in
/// replies would match ordinary text.
pub const MIN_SECRET_LEN: usize = 8;
/// Journal writer, set once the journal exists and emptied (`take`) when the
/// run ends; it returns once the line is written.
pub type Events = Arc<Mutex<Option<Box<dyn FnMut(Value) -> std::io::Result<()> + Send>>>>;
/// Longest wait for each read of a request head or body from the sandbox.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
/// User name of the proxy credential (`http://lh:<credential>@127.0.0.1:<port>`).
pub const USER: &str = "lh";
pub const NPM_REGISTRY: &str = "registry.npmjs.org";

/// One byte on the private daemon-to-proxy approval socket.
#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum Decision {
    Deny = b'0',
    Allow = b'1',
    AllowNpmTurn = b'2',
}

pub struct Secret {
    pub name: String,
    pub value: String,
    pub hosts: Vec<String>,
}

#[derive(Default)]
pub struct Policy {
    pub secrets: Vec<Secret>,
    pub allow_hosts: Vec<String>,
    /// Only a CONNECT to the public registry on port 443, never a general allow-host.
    pub npm_registry: bool,
}

pub fn token(name: &str) -> String {
    format!("LEAN_SECRET_{name}")
}

impl Policy {
    /// Network section of the system prompt; empty when nothing is reachable.
    pub fn prompt_note(&self) -> String {
        let mut out = String::new();
        if self.npm_registry {
            out.push_str("The public npm registry is reachable via the HTTPS proxy at https://registry.npmjs.org/ for package installs.\n");
        }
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

pub fn base64(data: &[u8]) -> String {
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

#[cfg(feature = "api")]
pub fn agent(loopback: bool) -> ureq::Agent {
    agent_config(loopback).build().into()
}

/// HTTP client configuration without redirects. Loopback destinations bypass any
/// environment proxy (`HTTP_PROXY`...): those requests are plain HTTP and
/// may carry a key, which an outside proxy would then see in clear.
fn agent_config(loopback: bool) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(600)));
    if loopback { config.proxy(None) } else { config }
}

/// Listen on `socket` until the process exits. Returns the random credential
/// clients must send: the relay port on the host (`--sandbox none`) is open
/// to every local user.
pub fn start(
    socket: &Path,
    policy: Arc<Policy>,
    events: Events,
    approval_socket: Option<std::path::PathBuf>,
    mcp_socket: Option<std::path::PathBuf>,
) -> std::io::Result<String> {
    let mut random = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let credential: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let auth = format!(
        "Basic {}",
        base64(format!("{USER}:{credential}").as_bytes())
    );
    let listener = UnixListener::bind(socket)?;
    let shared = Arc::new(Shared {
        policy,
        approval_socket,
        npm_granted: Mutex::new(false),
        mcp_socket,
        // An upstream can close an idle connection just after ureq probes it.
        agents: [false, true].map(|loopback| {
            agent_config(loopback)
                .max_idle_connections(0)
                .build()
                .into()
        }),
        events,
        auth,
        buffered: AtomicU64::new(0),
        active: AtomicUsize::new(0),
    });
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            if shared.active.fetch_add(1, SeqCst) >= MAX_CONNS {
                shared.active.fetch_sub(1, SeqCst);
                reply(
                    &mut conn,
                    "503 Service Unavailable",
                    "too many open connections",
                );
                continue;
            }
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                handle(conn, &shared);
                shared.active.fetch_sub(1, SeqCst);
            });
        }
    });
    Ok(credential)
}

struct Shared {
    policy: Arc<Policy>,
    approval_socket: Option<std::path::PathBuf>,
    /// A proxy lives for one turn. Serialize the registry's parallel requests
    /// only while a card is pending, never while transferring packages.
    npm_granted: Mutex<bool>,
    /// The daemon's socket for the MCP calls of the turn (`mcp`).
    mcp_socket: Option<std::path::PathBuf>,
    agents: [ureq::Agent; 2],
    events: Events,
    auth: String,
    /// Body bytes held by all connections, at most `MAX_BUFFERED`.
    buffered: AtomicU64,
    active: AtomicUsize,
}

/// One connection's share of `Shared::buffered`, given back on drop.
struct Held<'a>(&'a AtomicU64, u64);

impl Held<'_> {
    fn take(&mut self, n: u64) -> bool {
        if self.0.fetch_add(n, SeqCst) + n > MAX_BUFFERED {
            self.0.fetch_sub(n, SeqCst);
            return false;
        }
        self.1 += n;
        true
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, SeqCst);
    }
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
    let body = format!("orcharness-bash proxy: {text}\n");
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
        // The budget bounds each read, not only the total after it.
        let mut line = String::new();
        let budget = (MAX_HEAD - size) as u64 + 1;
        size += (&mut *reader).take(budget).read_line(&mut line).ok()?;
        if size > MAX_HEAD || !line.ends_with('\n') {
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
fn host_port(authority: &str) -> Option<(String, Option<u16>)> {
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h, Some(p.parse().ok()?)),
        _ => (authority, None),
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

pub fn is_loopback(host: &str) -> bool {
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

/// Forms a reply could carry a secret value in once exact copies are swapped
/// back: other letter case, reversed, hex, base64 (each alignment, standard
/// and URL alphabets), percent and JSON escapes (`\/`, `\u` for `<>&` as Go
/// does, or for non-ASCII as Python does). Matched
/// without regard to case. Values are at least `MIN_SECRET_LEN` bytes, so
/// every form is long enough not to match ordinary text. A partial copy (a
/// few characters of the value) or any other transformation is not detected.
fn encoded_forms(value: &[u8]) -> Vec<Vec<u8>> {
    let mut forms = vec![
        value.to_vec(),
        value
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into_bytes(),
    ];
    for k in 0..3 {
        let mut padded = vec![0u8; k];
        padded.extend_from_slice(value);
        let enc = base64(&padded);
        let core = &enc[(8 * k).div_ceil(6)..8 * (k + value.len()) / 6];
        forms.push(core.as_bytes().to_vec());
        forms.push(core.replace('+', "-").replace('/', "_").into_bytes());
    }
    let percent: String = value
        .iter()
        .map(|&b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    forms.push(percent.into_bytes());
    let json = serde_json::to_string(&String::from_utf8_lossy(value)).unwrap_or_default();
    let json = json.trim_matches('"');
    forms.push(json.as_bytes().to_vec());
    forms.push(json.replace('/', "\\/").into_bytes());
    for escaped in [|c: char| "<>&".contains(c), |c: char| !c.is_ascii()] {
        let text: String = json
            .chars()
            .map(|c| match c {
                // UTF-16 units: a pair of surrogates past U+FFFF.
                c if escaped(c) => c
                    .encode_utf16(&mut [0; 2])
                    .iter()
                    .map(|u| format!("\\u{u:04x}"))
                    .collect(),
                c => c.to_string(),
            })
            .collect();
        forms.push(text.into_bytes());
    }
    forms.push(value.iter().rev().copied().collect());
    forms.retain(|f| f.len() >= MIN_SECRET_LEN);
    forms
}

fn contains_ci(data: &[u8], needle: &[u8]) -> bool {
    data.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Bind or connect an approval socket within the Unix socket path limit.
pub use crate::os::at_socket_path as at_approval_socket;

pub fn valid_approval_host(host: &str) -> bool {
    host.len() <= 253
        && host
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.bytes().any(|byte| byte.is_ascii_alphabetic()))
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn approved(path: &Path, host: &str, npm_granted: &Mutex<bool>) -> std::io::Result<bool> {
    let grant = (host == NPM_REGISTRY).then(|| npm_granted.lock().unwrap());
    if grant.as_deref() == Some(&true) {
        return Ok(true);
    }
    let mut socket = at_approval_socket(path, |path| UnixStream::connect(path))?;
    socket.set_write_timeout(Some(READ_TIMEOUT))?;
    socket.set_read_timeout(Some(APPROVAL_TIMEOUT + READ_TIMEOUT))?;
    writeln!(socket, "{host}")?;
    let mut decision = [0];
    socket.read_exact(&mut decision)?;
    if decision[0] == Decision::AllowNpmTurn as u8
        && let Some(mut granted) = grant
    {
        *granted = true;
        return Ok(true);
    }
    Ok(decision[0] == Decision::Allow as u8)
}

fn public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || a == 100 && (64..=127).contains(&b)
        || a == 192 && b == 0 && c == 0
        || a == 198 && (18..=19).contains(&b))
}

fn connect_public(host: &str) -> std::io::Result<TcpStream> {
    // Resolve only after approval and connect to a checked IP. This also keeps
    // the proxy from reaching local services through a public-looking DNS name.
    let addresses = (host, 443).to_socket_addrs()?;
    for address in addresses {
        if matches!(address, SocketAddr::V4(v4) if public_ipv4(*v4.ip()))
            && let Ok(socket) = TcpStream::connect_timeout(&address, Duration::from_secs(5))
        {
            return Ok(socket);
        }
    }
    Err(std::io::Error::other("no reachable public IPv4 address"))
}

fn handle(mut client: UnixStream, shared: &Shared) {
    let (policy, auth) = (&*shared.policy, shared.auth.as_str());
    let Ok(read_half) = client.try_clone() else {
        return;
    };
    // A client that stalls must not hold this thread forever.
    let _ = client.set_read_timeout(Some(READ_TIMEOUT));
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
    let Some((host, port)) = authority.and_then(host_port) else {
        let msg = "only absolute http:// URLs and CONNECT are supported";
        return reply(&mut client, "400 Bad Request", msg);
    };
    // Requests to a remote secret host go out over HTTPS: log that port.
    let tls = !connect && policy.secret_host(&host) && !is_loopback(&host);
    let port = port.unwrap_or(if connect || tls { 443 } else { 80 });
    // Written under the lock: either the line is in the journal before the
    // run ends, or the run is over and the request goes nowhere.
    let log = |decision: &str, reason: &str, secrets: &[&str]| {
        let mut events = shared.events.lock().unwrap();
        let Some(write) = events.as_mut() else {
            return false;
        };
        write(json!({
            "role": "proxy",
            "method": req.method,
            "host": host,
            "port": port,
            "decision": decision,
            "reason": reason,
            "secrets": secrets,
        }))
        .is_ok()
    };
    // Logged before anything leaves; `false` when nothing may be forwarded.
    let decide = |client: &mut UnixStream, allowed: bool, reason: &str, secrets: &[&str]| {
        if !log(if allowed { "allowed" } else { "denied" }, reason, secrets) {
            let msg = "no journal to record the request (run over or write failed)";
            reply(client, "503 Service Unavailable", msg);
            return false;
        }
        if !allowed {
            reply(client, "403 Forbidden", reason);
        }
        allowed
    };

    if connect {
        let preset = policy.allowed(&host);
        let npm = policy.npm_registry && host == NPM_REGISTRY && port == 443;
        let approvable = shared
            .approval_socket
            .as_ref()
            .filter(|_| port == 443 && valid_approval_host(&host));
        if !preset && !npm && approvable.is_none() {
            let reason = if policy.secret_host(&host) {
                "HTTPS tunnels cannot carry secrets: use a plain http:// URL, the proxy adds TLS"
            } else {
                "host not allowed"
            };
            decide(&mut client, false, reason, &[]);
            return;
        }
        let allowed = preset
            || npm
            || approvable.is_some_and(|socket| {
                matches!(approved(socket, &host, &shared.npm_granted), Ok(true))
            });
        let reason = match (preset, npm, allowed) {
            (true, _, _) => "allow-host tunnel",
            (_, true, _) => "public npm registry tunnel",
            (_, _, true) => "user approved HTTPS tunnel",
            _ => "HTTPS access was refused",
        };
        if !decide(&mut client, allowed, reason, &[]) {
            return;
        }
        let _ = client.set_read_timeout(None);
        let upstream = if preset {
            TcpStream::connect((host.as_str(), port))
        } else {
            connect_public(&host)
        };
        match upstream {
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
    if len > MAX_BODY {
        return reply(&mut client, "413 Content Too Large", "request body");
    }

    if let Some(socket) = shared
        .mcp_socket
        .as_ref()
        .filter(|_| host == crate::mcp::HOST)
    {
        if len > crate::mcp::MAX_REQUEST {
            return reply(&mut client, "413 Content Too Large", "MCP request");
        }
        let mut body = Vec::new();
        let read = (&mut reader).take(len).read_to_end(&mut body);
        if read.is_err() || body.len() as u64 != len || body.contains(&b'\n') {
            return reply(&mut client, "400 Bad Request", "invalid MCP request");
        }
        let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
        let word = |name: &str| asked[name].as_str().unwrap_or_default().to_owned();
        let reason = format!("mcp {} {} {}", word("op"), word("server"), word("tool"));
        if decide(&mut client, true, reason.trim_end(), &[])
            && let Err(error) = crate::mcp::forward(socket, &body, &mut client)
        {
            reply(&mut client, "502 Bad Gateway", &format!("MCP: {error}"));
        }
        return;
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

    let mut held = Held(&shared.buffered, 0);
    if !held.take(len) {
        let msg = "proxy memory budget used by other requests, retry later";
        return reply(&mut client, "503 Service Unavailable", msg);
    }
    // The headers passed: a client waiting for this sends its body now.
    if header("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        && client.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err()
    {
        return;
    }
    // A body cut short (client closed or stalled) is never forwarded.
    let mut body = Vec::new();
    let read = (&mut reader).take(len).read_to_end(&mut body);
    if read.is_err() || body.len() as u64 != len {
        return reply(&mut client, "400 Bad Request", "incomplete request body");
    }

    // Swap tokens for real values only now, and send them over TLS.
    let swap = |text: &[u8]| {
        used.iter().fold(text.to_vec(), |acc, s| {
            replace_bytes(&acc, token(&s.name).as_bytes(), s.value.as_bytes())
        })
    };
    let scheme = if tls { "https" } else { "http" };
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
            "expect",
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
    let request = match builder.body(body) {
        Ok(r) => r,
        Err(e) => return reply(&mut client, "400 Bad Request", &e.to_string()),
    };
    if !decide(&mut client, true, "forwarded", &names) {
        return;
    }
    // What happens to the reply is logged apart; its errors may name the path.
    let refuse = |client: &mut UnixStream, outcome: &str, logged: &str, shown: &str| {
        log(outcome, logged, &names);
        reply(client, "502 Bad Gateway", shown);
    };
    let agent = &shared.agents[usize::from(is_loopback(&host))];
    let mut resp = match agent.run(request) {
        Ok(resp) => resp,
        Err(e) => return refuse(&mut client, "failed", "upstream error", &e.to_string()),
    };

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
        let reason = "reply withheld: unsupported content-encoding";
        return refuse(&mut client, "withheld", reason, reason);
    }
    // Read in chunks, each counted against the budget shared by all connections.
    let mut data = Vec::new();
    let mut body = resp.body_mut().with_config().limit(MAX_BODY).reader();
    let mut chunk = vec![0u8; 64 << 10];
    let read = loop {
        match body.read(&mut chunk) {
            Ok(0) => break Ok(()),
            Ok(n) if held.take(n as u64) => data.extend_from_slice(&chunk[..n]),
            Ok(_) => break Err("reply larger than the proxy memory budget left".to_string()),
            Err(e) => break Err(e.to_string()),
        }
    };
    drop(body);
    if let Err(e) = read {
        return refuse(&mut client, "failed", "reply unreadable", &e);
    }
    let data = unswap(&data);
    let status = resp.status();
    // HEAD and 304 announce the length of a body they do not carry: keep it.
    let bodiless = req.method.eq_ignore_ascii_case("HEAD") || status.as_u16() == 304;
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )
    .into_bytes();
    for (k, v) in resp.headers() {
        let skip = ["transfer-encoding", "connection"].contains(&k.as_str())
            || (k.as_str() == "content-length" && !bodiless);
        if skip {
            continue;
        }
        head.extend_from_slice(format!("{k}: ").as_bytes());
        head.extend_from_slice(&unswap(v.as_bytes()));
        head.extend_from_slice(b"\r\n");
    }
    // 1xx and 204 never carry a length.
    let relayed = !bodiless && !status.is_informational() && status.as_u16() != 204;
    if relayed {
        head.extend_from_slice(format!("Content-Length: {}\r\n", data.len()).as_bytes());
    }
    head.extend_from_slice(b"Connection: close\r\n\r\n");
    let data = if relayed { data } else { Vec::new() };
    // A value the upstream sent back transformed would escape `unswap`.
    let leaked = policy.secrets.iter().any(|s| {
        encoded_forms(s.value.as_bytes())
            .iter()
            .any(|f| contains_ci(&head, f) || contains_ci(&data, f))
    });
    if leaked {
        let reason = "reply withheld: it holds a secret value in another form";
        return refuse(&mut client, "withheld", reason, reason);
    }
    let _ = client
        .write_all(&head)
        .and_then(|_| client.write_all(&data));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::mpsc;

    #[test]
    fn host_port_parsing() {
        assert_eq!(host_port("Api.X.com"), Some(("api.x.com".into(), None)));
        assert_eq!(host_port("a.b:8080"), Some(("a.b".into(), Some(8080))));
        assert_eq!(host_port("[::1]:9"), Some(("::1".into(), Some(9))));
        assert_eq!(host_port("[::1]"), Some(("::1".into(), None)));
        assert_eq!(host_port("u:p@evil"), None);
        assert!(is_loopback("127.0.0.1") && is_loopback("localhost") && !is_loopback("a.b"));
        assert_eq!(replace_bytes(b"xTOKyTOK", b"TOK", b"v"), b"xvyv");
        assert_eq!(base64(b"lh:ab"), "bGg6YWI=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"M"), "TQ==");
        // Python's ensure_ascii: one \u per UTF-16 unit, surrogate pairs included.
        let forms = encoded_forms("clé-secrète-😀".as_bytes());
        let python = br"cl\u00e9-secr\u00e8te-\ud83d\ude00";
        assert!(forms.iter().any(|f| f == python));
    }

    #[test]
    fn auto_approvals_accept_only_dns_names_and_public_ipv4_destinations() {
        assert!(valid_approval_host("downloads.example.com"));
        for forbidden in [
            "localhost",
            "127.0.0.1",
            "2001:db8::1",
            "example.com/path",
            "example.com\n",
        ] {
            assert!(!valid_approval_host(forbidden), "{forbidden}");
        }
        for forbidden in [
            "127.0.0.1",
            "10.1.2.3",
            "172.20.1.1",
            "192.168.0.1",
            "169.254.169.254",
            "100.64.1.2",
            "198.18.0.1",
            "224.1.2.3",
            "0.1.2.3",
        ] {
            assert!(!public_ipv4(forbidden.parse().unwrap()), "{forbidden}");
        }
        assert!(public_ipv4("93.184.216.34".parse().unwrap()));
    }

    /// Upstream that reports "<target> <authorization>|<user-agent>", then
    /// "|<method> <body>" when a body came, and echoes the header. `/hold`
    /// answers once released; HEAD and `/204` answer without a body.
    fn upstream() -> (u16, mpsc::Receiver<String>, mpsc::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let (release, hold) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let req = read_head(&mut reader).unwrap();
                let get = |name: &str| {
                    req.headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(name))
                        .map_or(String::new(), |(_, v)| v.clone())
                };
                let (auth, ua) = (get("authorization"), get("user-agent"));
                let mut body = String::new();
                let len = get("content-length").parse().unwrap_or(0);
                (&mut reader).take(len).read_to_string(&mut body).unwrap();
                if !body.is_empty() {
                    body = format!("|{} {body}", req.method);
                }
                tx.send(format!("{} {auth}|{ua}{body}", req.target))
                    .unwrap();
                if req.target == "/hold" {
                    hold.recv().unwrap();
                }
                if req.method == "HEAD" {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 1234\r\n\r\n").unwrap();
                    continue;
                }
                if req.target == "/204" {
                    write!(stream, "HTTP/1.1 204 No Content\r\n\r\n").unwrap();
                    continue;
                }
                // Echo the credential back as sent, or transformed.
                let echoed = match req.target.as_str() {
                    "/b64" => base64(auth.as_bytes()),
                    "/hex" => auth.bytes().map(|b| format!("{b:02x}")).collect(),
                    "/upper" => auth.to_uppercase(),
                    "/json" => serde_json::to_string(&auth).unwrap().replace('/', "\\/"),
                    "/rev" => auth.chars().rev().collect(),
                    "/go" => serde_json::to_string(&auth)
                        .unwrap()
                        .replace('&', "\\u0026"),
                    _ => auth.clone(),
                };
                let body = format!("you sent {echoed}");
                let enc = if req.target == "/br" {
                    "Content-Encoding: br\r\n"
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nX-Echo: {echoed}\r\n{enc}Content-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                if req.target == "/close-on-reuse" {
                    // Keep the connection open through ureq's idle probes, then
                    // close with the next request still unread to trigger a reset.
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    stream.peek(&mut [0]).unwrap();
                }
            }
        });
        (port, rx, release)
    }

    /// Proxy on a fresh socket: (socket, credential header, events, sender slot).
    fn start_proxy(name: &str, policy: Policy) -> (PathBuf, String, mpsc::Receiver<Value>, Events) {
        let dir = std::env::temp_dir().join(format!("lh-proxy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("p.sock");
        let (tx, rx) = mpsc::channel();
        let journal = move |line| tx.send(line).map_err(std::io::Error::other);
        let events: Events = Arc::new(Mutex::new(Some(Box::new(journal))));
        let credential = start(&socket, Arc::new(policy), Arc::clone(&events), None, None).unwrap();
        let auth = format!("Basic {}", base64(format!("lh:{credential}").as_bytes()));
        (socket, auth, rx, events)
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
    fn npm_registry_never_allows_cleartext_other_hosts_or_other_ports() {
        let policy = Policy {
            npm_registry: true,
            ..Policy::default()
        };
        let (socket, auth, events, _slot) = start_proxy("npm-only", policy);
        for head in [
            "GET http://registry.npmjs.org/hono HTTP/1.1",
            "CONNECT registry.npmjs.org:8443 HTTP/1.1",
            "CONNECT registry.npmjs.org.example:443 HTTP/1.1",
            "CONNECT example.org:443 HTTP/1.1",
            "CONNECT 127.0.0.1:443 HTTP/1.1",
        ] {
            assert!(
                send(&socket, head, &auth).starts_with("HTTP/1.1 403"),
                "{head}"
            );
            assert_eq!(events.try_recv().unwrap()["decision"], "denied");
        }
        std::fs::remove_dir_all(socket.parent().unwrap()).unwrap();
    }

    #[test]
    fn npm_registry_turn_grant_cannot_approve_another_host_or_a_fresh_turn() {
        let missing = Path::new("/dev/null/approval.sock");
        let granted = Mutex::new(true);
        assert!(approved(missing, NPM_REGISTRY, &granted).unwrap());
        assert!(approved(missing, "example.org", &granted).is_err());
        assert!(approved(missing, NPM_REGISTRY, &Mutex::new(false)).is_err());
    }

    #[test]
    fn relays_next_request_when_upstream_closes_on_reuse() {
        let policy = Policy {
            allow_hosts: vec!["127.0.0.1".into()],
            ..Policy::default()
        };
        let (socket, auth, _events, _slot) = start_proxy("close-on-reuse", policy);
        let (port, _seen, _release) = upstream();

        for path in ["/close-on-reuse", "/next"] {
            let head = format!("GET http://127.0.0.1:{port}{path} HTTP/1.1");
            let out = send(&socket, &head, &auth);
            assert!(out.starts_with("HTTP/1.1 200"), "{path}: {out}");
        }
        std::fs::remove_dir_all(socket.parent().unwrap()).unwrap();
    }

    #[test]
    fn swaps_token_only_on_declared_host_and_denies_the_rest() {
        let value = "real/value&for-unit-test";
        let policy = Policy {
            secrets: vec![
                Secret {
                    name: "TOK".into(),
                    value: value.into(),
                    hosts: vec!["127.0.0.1".into()],
                },
                Secret {
                    name: "OTHER".into(),
                    value: "other-value-for-unit-test".into(),
                    hosts: vec!["api.example".into()],
                },
            ],
            allow_hosts: vec!["localhost".into()],
            ..Policy::default()
        };
        let (socket, auth, events, _slot) = start_proxy("swap", policy);
        let (port, seen, _) = upstream();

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
        assert_eq!(events.recv().unwrap()["decision"], "allowed");
        assert_eq!(events.recv().unwrap()["decision"], "withheld");
        // A value echoed back in another form is refused, never relayed.
        for path in ["/b64", "/hex", "/upper", "/json", "/rev", "/go"] {
            let head = format!(
                "GET http://127.0.0.1:{port}{path} HTTP/1.1\r\nAuthorization: Bearer LEAN_SECRET_TOK"
            );
            let out = send(&socket, &head, &auth);
            assert!(
                out.starts_with("HTTP/1.1 502") && out.contains("another form"),
                "{path}: {out}"
            );
            assert!(!out.contains(value) && !out.contains("for-unit"), "{out}");
            assert!(seen.recv().unwrap().starts_with(path));
            // Logged as sent, then the withheld reply apart.
            assert_eq!(events.recv().unwrap()["decision"], "allowed");
            let ev = events.recv().unwrap();
            assert_eq!(ev["decision"], "withheld");
            assert!(ev["reason"].as_str().unwrap().contains("another form"));
        }
        // A body shorter than its Content-Length never reaches upstream.
        let mut s = UnixStream::connect(&socket).unwrap();
        let head = format!("POST http://127.0.0.1:{port}/cut HTTP/1.1\r\nContent-Length: 10");
        write!(s, "{head}\r\nProxy-Authorization: {auth}\r\n\r\nabc").unwrap();
        s.shutdown(Shutdown::Write).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(
            out.starts_with("HTTP/1.1 400") && out.contains("incomplete"),
            "{out}"
        );
        // A head line past the size budget is refused without waiting for its end.
        let mut s = UnixStream::connect(&socket).unwrap();
        s.write_all(&vec![b'a'; MAX_HEAD + 2]).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 400"), "{out}");

        // Allowed host, but not declared for this secret.
        let head = format!("GET http://localhost:{port}/ HTTP/1.1\r\nX-Api-Key: LEAN_SECRET_TOK");
        let out = send(&socket, &head, &auth);
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("secret TOK"));
        // Undeclared host, and tunnels to a secret host.
        let out = send(&socket, "GET http://evil.example/ HTTP/1.1", &auth);
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("host not allowed"));
        let out = send(&socket, "CONNECT 127.0.0.1:443 HTTP/1.1", &auth);
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("http://"));
        // Remote secret host without a port: logged on 443, where it would go.
        let head = "GET http://api.example/ HTTP/1.1\r\nX-Api-Key: LEAN_SECRET_TOK";
        assert!(send(&socket, head, &auth).starts_with("HTTP/1.1 403"));
        let denied: Vec<Value> = events.try_iter().collect();
        assert_eq!(denied.len(), 4);
        assert_eq!(denied[3]["port"], 443);
        assert!(denied.iter().all(|e| e["decision"] == "denied"));
        assert!(
            seen.try_recv().is_err(),
            "a denied request reached upstream"
        );
        std::fs::remove_dir_all(socket.parent().unwrap()).unwrap();
    }

    #[test]
    fn relays_valid_exchanges_and_logs_before_sending() {
        let policy = Policy {
            allow_hosts: vec!["127.0.0.1".into()],
            ..Policy::default()
        };
        let (socket, auth, events, slot) = start_proxy("exchanges", policy);
        let (port, seen, release) = upstream();
        let allowed = || assert_eq!(events.recv().unwrap()["decision"], "allowed");

        // A body on GET (a search API) reaches upstream whole.
        let mut s = UnixStream::connect(&socket).unwrap();
        let head = format!("GET http://127.0.0.1:{port}/search HTTP/1.1\r\nContent-Length: 7");
        write!(
            s,
            "{head}\r\nProxy-Authorization: {auth}\r\n\r\n{{\"q\":1}}"
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(seen.recv().unwrap().ends_with("|GET {\"q\":1}"));
        allowed();

        // Expect: 100-continue gets its interim reply before the body is sent.
        let mut s = UnixStream::connect(&socket).unwrap();
        let head = format!(
            "POST http://127.0.0.1:{port}/up HTTP/1.1\r\nContent-Length: 5\r\nExpect: 100-continue"
        );
        write!(s, "{head}\r\nProxy-Authorization: {auth}\r\n\r\n").unwrap();
        let mut interim = [0u8; 25];
        s.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        s.write_all(b"hello").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(seen.recv().unwrap().ends_with("|POST hello"));
        allowed();

        // HEAD keeps the announced length; 204 gets none.
        let head = format!("HEAD http://127.0.0.1:{port}/f HTTP/1.1");
        let out = send(&socket, &head, &auth);
        assert!(
            out.to_ascii_lowercase()
                .contains("content-length: 1234\r\n"),
            "{out}"
        );
        assert!(out.ends_with("\r\n\r\n"), "{out}");
        seen.recv().unwrap();
        allowed();
        let out = send(
            &socket,
            &format!("GET http://127.0.0.1:{port}/204 HTTP/1.1"),
            &auth,
        );
        assert!(out.starts_with("HTTP/1.1 204"), "{out}");
        assert!(
            !out.to_ascii_lowercase().contains("content-length"),
            "{out}"
        );
        seen.recv().unwrap();
        allowed();

        // Already in the journal when upstream receives it, before any reply.
        let (sock, a) = (socket.clone(), auth.clone());
        let head = format!("GET http://127.0.0.1:{port}/hold HTTP/1.1");
        let client = std::thread::spawn(move || send(&sock, &head, &a));
        let got = seen.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(got.starts_with("/hold |"), "{got}");
        assert_eq!(events.try_recv().unwrap()["decision"], "allowed");
        release.send(()).unwrap();
        assert!(client.join().unwrap().starts_with("HTTP/1.1 200"));

        // A journal write that fails, then the run over: nothing leaves.
        let failing = |_| Err(std::io::Error::other("disk full"));
        *slot.lock().unwrap() = Some(Box::new(failing));
        for _ in 0..2 {
            let late = format!("GET http://127.0.0.1:{port}/late HTTP/1.1");
            let out = send(&socket, &late, &auth);
            assert!(out.starts_with("HTTP/1.1 503"), "{out}");
            assert!(
                seen.try_recv().is_err(),
                "a request left without a journal line"
            );
            slot.lock().unwrap().take();
        }
        std::fs::remove_dir_all(socket.parent().unwrap()).unwrap();
    }

    #[test]
    fn bounds_connections_and_buffered_bytes() {
        let total = AtomicU64::new(0);
        let mut a = Held(&total, 0);
        assert!(a.take(MAX_BUFFERED - 1));
        let mut b = Held(&total, 0);
        assert!(!b.take(2) && b.take(1));
        drop((a, b));
        assert_eq!(total.load(SeqCst), 0);

        let (socket, auth, _events, _slot) = start_proxy("limits", Policy::default());
        let idle: Vec<UnixStream> = (0..MAX_CONNS)
            .map(|_| UnixStream::connect(&socket).unwrap())
            .collect();
        // Refused at once, before any byte is read: the client sends nothing.
        let mut out = String::new();
        let mut s = UnixStream::connect(&socket).unwrap();
        s.read_to_string(&mut out).unwrap();
        let probe = "GET http://denied.example/ HTTP/1.1";
        assert!(
            out.starts_with("HTTP/1.1 503") && out.contains("too many"),
            "{out}"
        );
        // Slots come back once their connections close.
        drop(idle);
        let freed = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            send(&socket, probe, &auth).starts_with("HTTP/1.1 403")
        });
        assert!(freed, "connection slots never released");
        std::fs::remove_dir_all(socket.parent().unwrap()).unwrap();
    }
}
