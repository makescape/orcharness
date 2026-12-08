//! Just enough HTTP/1.1 for MCP: one request per connection (`Connection:
//! close`), bodies by length, chunks or until close, and Server-Sent Events.
//! `http://` and `https://` (TLS in [`crate::tls`]).
use crate::tls::Tls;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `https://`: TLS, certificate checked.
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, always starting with `/`.
    pub path: String,
}

impl Url {
    pub fn parse(text: &str) -> Result<Self, String> {
        // A reason never quotes the URL: any part of it may be a credential.
        let (secure, rest) = match (text.strip_prefix("https://"), text.strip_prefix("http://")) {
            (Some(rest), _) => (true, rest),
            (None, Some(rest)) => (false, rest),
            (None, None) => return Err("URL refusée : http:// ou https:// attendu".into()),
        };
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) if rest[i..].starts_with('/') => (&rest[..i], rest[i..].to_string()),
            Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
            None => (rest, "/".to_string()),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err("URL refusée : hôte absent ou identifiants".to_owned());
        }
        let (host, port) = match authority.strip_prefix('[') {
            Some(bracketed) => {
                let (host, after) = bracketed
                    .split_once(']')
                    .ok_or_else(|| "URL refusée : adresse IPv6 non fermée".to_owned())?;
                (host, after.strip_prefix(':'))
            }
            None => match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        let port = match port {
            Some(port) => port
                .parse::<u16>()
                .map_err(|_| "URL refusée : port invalide".to_owned())?,
            None if secure => 443,
            None => 80,
        };
        if host.is_empty() {
            return Err("URL refusée : hôte absent".to_owned());
        }
        Ok(Self {
            secure,
            host: host.to_string(),
            port,
            path: path.split('#').next().unwrap_or("/").to_string(),
        })
    }

    /// Resolves `reference` (absolute URL, absolute path or relative path) against
    /// this URL. An `https://` server cannot send the client on to plain `http://`.
    pub fn join(&self, reference: &str) -> Result<Self, String> {
        if reference.starts_with("http://") || reference.starts_with("https://") {
            let joined = Self::parse(reference)?;
            if self.secure && !joined.secure {
                return Err(format!(
                    "{reference} : un serveur https ne peut pas renvoyer vers http"
                ));
            }
            return Ok(joined);
        }
        let path = if reference.starts_with('/') {
            reference.to_string()
        } else {
            let base = self.path.split('?').next().unwrap_or("/");
            let dir = &base[..base.rfind('/').map_or(0, |i| i + 1)];
            format!("{dir}{reference}")
        };
        Ok(Self {
            path,
            ..self.clone()
        })
    }

    fn host_header(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match (self.secure, self.port) {
            (false, 80) | (true, 443) => host,
            (_, port) => format!("{host}:{port}"),
        }
    }
}

pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: BufReader<Box<dyn Read + Send>>,
    /// Same socket as the body: closing it ends a reader blocked on an event stream.
    pub socket: TcpStream,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn is_event_stream(&self) -> bool {
        self.header("content-type")
            .is_some_and(|t| t.trim_start().starts_with("text/event-stream"))
    }

    /// The whole body as text, at most `limit` bytes kept.
    pub fn text(mut self, limit: usize) -> io::Result<String> {
        let mut bytes = Vec::new();
        (&mut self.body)
            .take(limit as u64)
            .read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// The connection a request is written to and its response read from.
trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// Longest wait to resolve a host and to connect to one of its addresses, whatever
/// the phase's bound (12 h for a call): a host out of reach fails, and an exchange
/// whose caller left ends, within it.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// How often a resolution in progress looks whether it was abandoned.
const POLL: Duration = Duration::from_millis(50);

/// The socket of an exchange its caller may leave (a stop, the phase's deadline):
/// closing it ends a read or write blocked on it at once, and an exchange not
/// connected yet tries no further address.
#[derive(Clone, Default)]
pub struct Hangup(Arc<Mutex<(bool, Option<TcpStream>)>>);

impl Hangup {
    fn opened(&self, socket: &TcpStream) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.0 {
            let _ = socket.shutdown(Shutdown::Both);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "échange abandonné",
            ));
        }
        state.1 = socket.try_clone().ok();
        Ok(())
    }

    pub fn close(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = true;
        if let Some(socket) = state.1.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub fn closed(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).0
    }
}

/// One request on a new connection. `timeout` bounds the TLS handshake, writing and
/// each read, and connecting within [`CONNECT_LIMIT`]; an event stream clears the read
/// timeout itself. The caller bounds the whole exchange by closing `hangup`.
pub fn request(
    url: &Url,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
    tls: &Tls,
    hangup: &Hangup,
) -> io::Result<Response> {
    let socket = connect(url, timeout.min(CONNECT_LIMIT), hangup)?;
    hangup.opened(&socket)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    let mut stream: Box<dyn Stream> = if url.secure {
        Box::new(tls.wrap(socket.try_clone()?, &url.host)?)
    } else {
        Box::new(socket.try_clone()?)
    };
    // A `Host` among `headers` (a server's declared one) replaces the one derived from
    // the URL, and is written once; the connection still goes to the URL's address.
    let host = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map_or_else(|| url.host_header(), |(_, value)| (*value).to_owned());
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: termorcharness-mcp/{}\r\n",
        url.path,
        env!("CARGO_PKG_VERSION")
    );
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("host") {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if let Some(body) = body {
        stream.write_all(body)?;
    }
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| invalid(format!("ligne de statut HTTP invalide : {}", line.trim())))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(invalid("en-têtes HTTP interrompus".into()));
        }
        let text = line.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        if let Some((name, value)) = text.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let find = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    let body: Box<dyn Read + Send> =
        if find("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
            Box::new(Chunked {
                inner: reader,
                left: 0,
                done: false,
            })
        } else if let Some(length) = find("content-length").and_then(|l| l.parse::<u64>().ok()) {
            Box::new(reader.take(length))
        } else if status == 204 || status == 304 || method == "HEAD" {
            Box::new(io::empty())
        } else {
            Box::new(reader)
        };
    Ok(Response {
        status,
        headers,
        body: BufReader::new(body),
        socket,
    })
}

/// Resolves and connects within `limit` in all, trying no further address once the
/// exchange is abandoned (`hangup`).
fn connect(url: &Url, limit: Duration, hangup: &Hangup) -> io::Result<TcpStream> {
    let deadline = Instant::now() + limit;
    let abandoned = || io::Error::new(io::ErrorKind::Interrupted, "échange abandonné");
    let late = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{} : injoignable", url.host),
        )
    };
    // The system resolver cannot be cancelled: it runs on its own thread, left to
    // end within its own timeouts once nobody waits for it.
    let (found, addresses) = mpsc::channel();
    let target = (url.host.clone(), url.port);
    std::thread::spawn(move || {
        let _ = found.send(target.to_socket_addrs().map(Vec::from_iter));
    });
    let addresses = loop {
        if hangup.closed() {
            return Err(abandoned());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(late());
        }
        match addresses.recv_timeout(left.min(POLL)) {
            Ok(addresses) => break addresses?,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(late()),
        }
    };
    connect_to(addresses, deadline, hangup, &url.host)
}

/// In the resolver's order, one attempt per address, each given an equal share of
/// what is left before `deadline`: a silent first address (an IPv6 one, say) leaves
/// time for the next, and a slow but reachable one keeps its whole share. An abandoned
/// exchange tries no further address; the attempt under way ends within its share.
fn connect_to(
    addresses: Vec<std::net::SocketAddr>,
    deadline: Instant,
    hangup: &Hangup,
    host: &str,
) -> io::Result<TcpStream> {
    let abandoned = || io::Error::new(io::ErrorKind::Interrupted, "échange abandonné");
    let late = || io::Error::new(io::ErrorKind::TimedOut, format!("{host} : injoignable"));
    let mut last = None;
    let count = addresses.len();
    for (tried, address) in addresses.into_iter().enumerate() {
        if hangup.closed() {
            return Err(abandoned());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(last.unwrap_or_else(late));
        }
        let share = left / u32::try_from(count - tried).unwrap_or(u32::MAX);
        match TcpStream::connect_timeout(&address, share.max(Duration::from_millis(1))) {
            Ok(socket) => return Ok(socket),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("{host} : aucune adresse"))
    }))
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// `Transfer-Encoding: chunked` body.
struct Chunked<R> {
    inner: R,
    left: u64,
    done: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            if self.inner.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let size = line.trim().split(';').next().unwrap_or("").trim();
            let size = u64::from_str_radix(size, 16)
                .map_err(|_| invalid(format!("taille de bloc invalide : {size}")))?;
            if size == 0 {
                self.done = true;
                // Trailers, up to the empty line.
                loop {
                    line.clear();
                    if self.inner.read_line(&mut line)? == 0 || line.trim().is_empty() {
                        return Ok(0);
                    }
                }
            }
            self.left = size;
        }
        let max = buf.len().min(self.left as usize);
        let n = self.inner.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        if self.left == 0 {
            let mut crlf = String::new();
            self.inner.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

/// One Server-Sent Event: its type (`message` by default) and its data lines joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: String,
    pub data: String,
}

/// Next event of the stream; `None` at the end of the stream.
pub fn next_event(reader: &mut impl BufRead) -> io::Result<Option<Event>> {
    let (mut kind, mut data) = (String::new(), Vec::<String>::new());
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let text = line.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            if data.is_empty() && kind.is_empty() {
                continue;
            }
            return Ok(Some(Event {
                kind: if kind.is_empty() {
                    "message".into()
                } else {
                    kind
                },
                data: data.join("\n"),
            }));
        }
        if text.starts_with(':') {
            continue;
        }
        let (field, value) = match text.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (text, ""),
        };
        match field {
            "event" => kind = value.to_string(),
            "data" => data.push(value.to_string()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first address that never answers (a non-routable one: silent, or refused at
    /// once where no route exists) leaves the second its share of the budget.
    #[test]
    fn a_silent_first_address_leaves_time_for_the_next() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live = listener.local_addr().unwrap();
        let silent: std::net::SocketAddr = "10.255.255.1:9".parse().unwrap();
        let begun = Instant::now();
        let deadline = begun + Duration::from_secs(4);
        let socket = connect_to(vec![silent, live], deadline, &Hangup::default(), "h");
        assert_eq!(socket.unwrap().peer_addr().unwrap(), live);
        assert!(
            begun.elapsed() < Duration::from_secs(3),
            "{:?}",
            begun.elapsed()
        );
    }

    #[test]
    fn a_refused_url_never_shows_its_credentials() {
        for url in [
            "https://user:hunter2pass@host/mcp",
            "https://user:hunter2pass@[::1/mcp",
            "https://user:hunter2pass@/mcp",
            "user:hunter2pass@host/mcp",
            "https://host:port?key=hunter2pass",
            "https://me:hunter2#pass@host/mcp",
        ] {
            let error = Url::parse(url).unwrap_err();
            assert!(error.starts_with("URL refusée : "), "{url}: {error}");
            assert!(
                !error.contains("hunter2") && !error.contains("host"),
                "{url}: {error}"
            );
        }
    }

    #[test]
    fn urls_resolve_like_a_browser_and_refuse_what_the_client_cannot_do() {
        let url = Url::parse("http://playwright-mcp:3080/sse").unwrap();
        assert_eq!(
            (url.host.as_str(), url.port, url.path.as_str()),
            ("playwright-mcp", 3080, "/sse")
        );
        assert_eq!(
            url.join("/message?sessionId=a").unwrap().path,
            "/message?sessionId=a"
        );
        assert_eq!(url.join("message?x=1").unwrap().path, "/message?x=1");
        assert_eq!(Url::parse("http://h").unwrap().path, "/");
        assert_eq!(Url::parse("http://[::1]:9/m").unwrap().host, "::1");
        let secure = Url::parse("https://mcp.example.com/sse").unwrap();
        assert!(secure.secure && secure.port == 443);
        assert_eq!(secure.host_header(), "mcp.example.com");
        assert_eq!(
            Url::parse("https://h:8443/m").unwrap().host_header(),
            "h:8443"
        );
        assert!(secure.join("/message").unwrap().secure);
        assert!(secure
            .join("http://mcp.example.com/message")
            .unwrap_err()
            .contains("https"));
        assert!(Url::parse("ftp://h/").is_err());
        assert!(Url::parse("https://:443/").is_err());
        assert!(Url::parse("http://u:p@h/").is_err());
    }

    #[test]
    fn chunked_bodies_and_events_are_decoded_across_chunk_boundaries() {
        let mut wire: String = ["event: ", "endpoint\nd", "ata: /m?s", "=1\n\n"]
            .iter()
            .map(|piece| format!("{:x}\r\n{piece}\r\n", piece.len()))
            .collect();
        wire.push_str("0\r\n\r\n");
        let body = Chunked {
            inner: BufReader::new(wire.as_bytes()),
            left: 0,
            done: false,
        };
        let mut reader = BufReader::new(body);
        let event = next_event(&mut reader).unwrap().unwrap();
        assert_eq!(
            event,
            Event {
                kind: "endpoint".into(),
                data: "/m?s=1".into()
            }
        );
        assert_eq!(next_event(&mut reader).unwrap(), None);
    }
}
