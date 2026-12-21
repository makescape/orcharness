//! The network edge: one HTTPS request on a new connection, every byte under one
//! deadline, the answer read within its bounds. TLS is `orcharness-kernel-mcp`'s (rustls,
//! platform verification, no switch to turn it off). Nothing here follows a redirect:
//! the status comes back to the caller, who refuses it.
use super::Limits;
use orcharness_kernel_mcp::Tls;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 32 * 1024;
const MAX_RESPONSE_HEADERS: usize = 100;

/// What the service answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Why a request failed. Never holds a byte of what was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Timeout,
    TooLarge,
    Other(String),
}

/// A TLS stream whose every read and write fits in what is left before `deadline`.
///
/// The timeouts go on the socket the TLS stream reads and writes, never on a clone of it:
/// on Windows a duplicated socket keeps its own receive timeout, and the TLS reads then had
/// none (a service that never answered held the call until it closed).
struct Timed<S> {
    inner: S,
    /// The socket `inner` reads and writes.
    socket: fn(&S) -> &TcpStream,
    deadline: Instant,
}

impl<S> Timed<S> {
    fn left(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            Ok(left)
        }
    }
}

impl<S: Read> Read for Timed<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        (self.socket)(&self.inner).set_read_timeout(Some(left))?;
        self.inner.read(buf)
    }
}

impl<S: Write> Write for Timed<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        (self.socket)(&self.inner).set_write_timeout(Some(left))?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let left = self.left()?;
        (self.socket)(&self.inner).set_write_timeout(Some(left))?;
        self.inner.flush()
    }
}

fn failure(error: io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Failure::Timeout,
        _ => Failure::Other(error.to_string()),
    }
}

/// Sends `head` (and `body`) to `host:port` over TLS and reads the answer.
pub fn send(
    host: &str,
    port: u16,
    method: &str,
    head: &[u8],
    body: Option<&[u8]>,
    tls: &Tls,
    limits: &Limits,
) -> Result<Reply, Failure> {
    let deadline = Instant::now() + limits.timeout;
    let socket = connect(host, port, deadline)?;
    let mut stream = Timed {
        inner: tls.wrap(socket, host).map_err(failure)?,
        socket: |tls| &tls.sock,
        deadline,
    };
    stream.write_all(head).map_err(failure)?;
    if let Some(body) = body {
        stream.write_all(body).map_err(failure)?;
    }
    stream.flush().map_err(failure)?;
    read_reply(&mut BufReader::new(stream), method, limits.response_body)
}

/// Longest name resolution, within what is left of the call's own deadline: a
/// resolver that hangs leaves time to say so, never the whole call's.
const MAX_RESOLVE: Duration = Duration::from_secs(10);

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, Failure> {
    let mut last = None;
    let addresses = resolve(host, port, deadline, |host, port| {
        (host.as_str(), port)
            .to_socket_addrs()
            .map(Iterator::collect)
    })?;
    for address in addresses {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::Timeout);
        }
        match TcpStream::connect_timeout(&address, left) {
            Ok(socket) => return Ok(socket),
            Err(error) => last = Some(error),
        }
    }
    Err(last.map_or_else(|| Failure::Other(format!("{host}: no address")), failure))
}

/// The addresses of `host`, given up after [`MAX_RESOLVE`] or at `deadline`, whichever
/// comes first. The system's resolver cannot be cancelled: it goes on in its own thread,
/// which ends with it, and its answer is dropped.
fn resolve(
    host: &str,
    port: u16,
    deadline: Instant,
    lookup: impl FnOnce(String, u16) -> io::Result<Vec<SocketAddr>> + Send + 'static,
) -> Result<Vec<SocketAddr>, Failure> {
    let left = deadline.saturating_duration_since(Instant::now());
    let wait = left.min(MAX_RESOLVE);
    if wait.is_zero() {
        return Err(Failure::Timeout);
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let name = host.to_owned();
    std::thread::Builder::new()
        .name("orcharness-service-dns".into())
        .spawn(move || {
            let _ = sender.send(lookup(name, port));
        })
        .map_err(failure)?;
    match receiver.recv_timeout(wait) {
        Ok(found) => found.map_err(failure),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Failure::Other(format!(
            "the name {host} did not resolve within {} s",
            wait.as_secs_f32()
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Failure::Other(format!(
            "the name {host} could not be resolved"
        ))),
    }
}

/// One line of the head, counted against `budget`.
fn head_line(reader: &mut impl BufRead, budget: &mut usize) -> Result<String, Failure> {
    let mut line = Vec::new();
    let limit = (*budget as u64) + 1;
    reader
        .by_ref()
        .take(limit)
        .read_until(b'\n', &mut line)
        .map_err(failure)?;
    if line.len() > *budget {
        return Err(Failure::Other(format!(
            "the answer's head is over {MAX_HEAD} bytes"
        )));
    }
    if line.is_empty() {
        return Err(Failure::Other(
            "the connection closed before the answer".into(),
        ));
    }
    *budget -= line.len();
    Ok(String::from_utf8_lossy(&line)
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

/// Status line, headers and body, each within its bound. Interim `1xx` answers are skipped.
pub fn read_reply(
    reader: &mut impl BufRead,
    method: &str,
    max_body: usize,
) -> Result<Reply, Failure> {
    let mut budget = MAX_HEAD;
    let (status, headers) = loop {
        let line = head_line(reader, &mut budget)?;
        let status: u16 = line
            .strip_prefix("HTTP/1.")
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .filter(|code| (100..600).contains(code))
            .ok_or_else(|| Failure::Other("invalid HTTP status line".into()))?;
        let mut headers = Vec::new();
        loop {
            let line = head_line(reader, &mut budget)?;
            if line.is_empty() {
                break;
            }
            if headers.len() == MAX_RESPONSE_HEADERS {
                return Err(Failure::Other(format!(
                    "more than {MAX_RESPONSE_HEADERS} headers in the answer"
                )));
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
        if status == 101 {
            return Err(Failure::Other("the service switched protocols".into()));
        }
        if status >= 200 {
            break (status, headers);
        }
    };
    let find = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    let body = if method == "HEAD" || status == 204 || status == 304 {
        Vec::new()
    } else if find("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"))
    {
        chunked(reader, max_body)?
    } else if let Some(length) = find("content-length") {
        let length: u64 = length
            .parse()
            .map_err(|_| Failure::Other("invalid Content-Length".into()))?;
        if length > max_body as u64 {
            return Err(Failure::TooLarge);
        }
        let mut body = Vec::new();
        reader
            .take(length)
            .read_to_end(&mut body)
            .map_err(failure)?;
        if (body.len() as u64) < length {
            return Err(Failure::Other("the answer ended before its length".into()));
        }
        body
    } else {
        let mut body = Vec::new();
        reader
            .take(max_body as u64 + 1)
            .read_to_end(&mut body)
            .map_err(failure)?;
        if body.len() > max_body {
            return Err(Failure::TooLarge);
        }
        body
    };
    Ok(Reply {
        status,
        headers,
        body,
    })
}

/// A `Transfer-Encoding: chunked` body, refused as soon as it passes `max_body`.
fn chunked(reader: &mut impl BufRead, max_body: usize) -> Result<Vec<u8>, Failure> {
    let mut body = Vec::new();
    let mut budget = MAX_HEAD;
    loop {
        let line = head_line(reader, &mut budget)?;
        let size = line.split(';').next().unwrap_or("").trim();
        let size = u64::from_str_radix(size, 16)
            .map_err(|_| Failure::Other("invalid chunk size".into()))?;
        if size == 0 {
            // Trailers, up to the empty line.
            while !head_line(reader, &mut budget)?.is_empty() {}
            return Ok(body);
        }
        if body.len() as u64 + size > max_body as u64 {
            return Err(Failure::TooLarge);
        }
        let start = body.len();
        reader.take(size).read_to_end(&mut body).map_err(failure)?;
        if ((body.len() - start) as u64) < size {
            return Err(Failure::Other("the answer ended inside a chunk".into()));
        }
        let mut crlf = String::new();
        reader
            .by_ref()
            .take(2)
            .read_line(&mut crlf)
            .map_err(failure)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hanging_resolver_is_given_up_within_the_deadline() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(200);
        let failed = resolve("slow.example", 443, deadline, |_, _| {
            std::thread::sleep(Duration::from_secs(3));
            Ok(Vec::new())
        })
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2), "bounded");
        assert!(
            matches!(&failed, Failure::Other(why) if why.contains("did not resolve within")),
            "{failed:?}"
        );
        // A deadline already past asks no resolver.
        let past = resolve("x.example", 443, started, |_, _| panic!("never asked"));
        assert_eq!(past.unwrap_err(), Failure::Timeout);
        // An answer in time is the resolver's own; a failure, its error.
        let address: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let soon = Instant::now() + Duration::from_secs(5);
        assert_eq!(
            resolve("ok.example", 443, soon, move |_, _| Ok(vec![address])).unwrap(),
            vec![address]
        );
        let refused = resolve("no.example", 443, soon, |_, _| {
            Err(io::Error::other("no such host"))
        });
        assert!(matches!(refused, Err(Failure::Other(why)) if why.contains("no such host")));
    }
}
