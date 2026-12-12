//! `secret-identities.json`: the identities this machine declares, read again on every
//! call (applied without restart). A file that cannot be read whole is refused whole:
//! no identity of it is used, and the reason says so. It holds no secret: each value
//! lives in the machine's vault under [`super::reference`].
use serde::Deserialize;
use std::io::Read;
use std::path::Path;

/// The file, in the data directory.
pub const FILE: &str = "secret-identities.json";
/// Where the value goes in a header template.
pub const PLACEHOLDER: &str = "{secret}";
const VERSION: u32 = 1;
const MAX_FILE: u64 = 64 * 1024;
const MAX_IDENTITIES: usize = 64;
const MAX_HOSTS: usize = 16;
const MAX_NAME: usize = 64;
const MAX_TEMPLATE: usize = 1024;
/// Headers the HTTP client writes itself: neither an identity nor a call sets them.
pub(super) const CLIENT_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "user-agent",
    "te",
    "upgrade",
    "expect",
    "trailer",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
];

/// One identity: a name, the hosts it may reach, and the header carrying its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub hosts: Vec<Host>,
    pub header: HeaderTemplate,
}

/// A host an identity may reach: a DNS name (or IPv4 address) and a port, 443 by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub name: String,
    pub port: u16,
}

impl std::fmt::Display for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.port == 443 {
            write!(f, "{}", self.name)
        } else {
            write!(f, "{}:{}", self.name, self.port)
        }
    }
}

/// `Name: prefix{secret}suffix`: the header the broker adds, whose name a call
/// can never set.
#[derive(Clone, PartialEq, Eq)]
pub struct HeaderTemplate {
    pub name: String,
    prefix: String,
    suffix: String,
}

impl std::fmt::Debug for HeaderTemplate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {}{PLACEHOLDER}{}",
            self.name, self.prefix, self.suffix
        )
    }
}

/// The declared identities, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identities(Vec<Identity>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    version: u32,
    identities: Vec<RawIdentity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIdentity {
    name: String,
    hosts: Vec<String>,
    header: String,
}

/// An HTTP token (RFC 9110): what a header name may be made of.
pub(super) fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// A header value: visible ASCII, spaces and tabs; never a line break.
pub(super) fn is_header_value(text: &str) -> bool {
    text.bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
}

/// An identity's name: lowercase letters, digits, `-` and `_`, starting with a letter.
/// It becomes part of a vault reference and nothing else.
fn check_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "identity name {name:?}: lowercase letters, digits, `-` and `_`, starting with a letter, {MAX_NAME} characters at most"
        ))
    }
}

/// `api.example.com` or `api.example.com:8443`: no scheme, path, user or wildcard.
pub(super) fn parse_host(text: &str) -> Result<Host, String> {
    let lower = text.to_ascii_lowercase();
    let (name, port) = match lower.rsplit_once(':') {
        Some((name, port)) => {
            let port: u16 = port
                .parse()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| format!("host {text:?}: invalid port"))?;
            (name.to_owned(), port)
        }
        None => (lower, 443),
    };
    let valid = !name.is_empty()
        && name.len() <= 253
        && !name.starts_with(['.', '-'])
        && !name.ends_with(['.', '-'])
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if !valid {
        return Err(format!(
            "host {text:?}: a host name such as api.example.com, optionally with :port (no scheme, path or wildcard)"
        ));
    }
    Ok(Host { name, port })
}

impl HeaderTemplate {
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad = |why: &str| Err(format!("header template {text:?}: {why}"));
        if text.len() > MAX_TEMPLATE {
            return bad("too long");
        }
        let Some((name, value)) = text.split_once(':') else {
            return bad("expected `Name: value with {secret}`");
        };
        let name = name.trim();
        if !is_token(name) {
            return bad("invalid header name");
        }
        if CLIENT_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return bad("this header is written by the HTTP client itself");
        }
        let value = value.trim_start();
        if value.matches(PLACEHOLDER).count() != 1 {
            return bad("the value must hold `{secret}` exactly once");
        }
        if !is_header_value(value) {
            return bad("the value holds a control or non-ASCII character");
        }
        let (prefix, suffix) = value.split_once(PLACEHOLDER).unwrap_or((value, ""));
        Ok(Self {
            name: name.to_owned(),
            prefix: prefix.to_owned(),
            suffix: suffix.to_owned(),
        })
    }

    /// The header line with `secret` in place: `Name: value\r\n`. A value that would
    /// break the line is refused, without saying it.
    pub(super) fn render(&self, identity: &str, secret: &str) -> Result<String, String> {
        if secret.is_empty() || !is_header_value(secret) {
            return Err(format!(
                "the credential of identity `{identity}` holds a character a header cannot carry: store it again"
            ));
        }
        Ok(format!(
            "{}: {}{secret}{}\r\n",
            self.name, self.prefix, self.suffix
        ))
    }
}

impl Identities {
    /// Parses the identity configuration and validates its version and entries.
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: RawFile =
            serde_json::from_str(text).map_err(|e| format!("{FILE} is not valid: {e}"))?;
        if raw.version != VERSION {
            return Err(format!(
                "{FILE}: version {} is not supported (expected {VERSION})",
                raw.version
            ));
        }
        if raw.identities.len() > MAX_IDENTITIES {
            return Err(format!("{FILE}: more than {MAX_IDENTITIES} identities"));
        }
        let mut identities: Vec<Identity> = Vec::new();
        for entry in raw.identities {
            let invalid = |why: String| format!("{FILE}: identity {:?}: {why}", entry.name);
            check_name(&entry.name).map_err(invalid)?;
            if identities.iter().any(|i| i.name == entry.name) {
                return Err(invalid("declared twice".into()));
            }
            if entry.hosts.is_empty() || entry.hosts.len() > MAX_HOSTS {
                return Err(invalid(format!("between 1 and {MAX_HOSTS} hosts")));
            }
            let hosts = entry
                .hosts
                .iter()
                .map(|h| parse_host(h))
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid)?;
            let header = HeaderTemplate::parse(&entry.header).map_err(invalid)?;
            identities.push(Identity {
                name: entry.name,
                hosts,
                header,
            });
        }
        Ok(Self(identities))
    }

    /// The file of `data_dir`. Absent, unreadable or malformed: an error that says what
    /// to do, and no identity at all.
    pub fn read(data_dir: &Path) -> Result<Self, String> {
        let path = data_dir.join(FILE);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "no identity is declared on this machine: the user declares them in {}",
                    path.display()
                ))
            }
            Err(e) => return Err(format!("{} is unreadable: {e}", path.display())),
        };
        let mut text = String::new();
        file.take(MAX_FILE + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("{} is unreadable: {e}", path.display()))?;
        if text.len() as u64 > MAX_FILE {
            return Err(format!("{} is over 64 KiB", path.display()));
        }
        Self::parse(&text)
    }

    /// Finds a configured identity by the name accepted by the secret broker.
    pub fn get(&self, name: &str) -> Option<&Identity> {
        self.0.iter().find(|identity| identity.name == name)
    }

    /// Lists configured identity names without loading any credential values.
    pub fn names(&self) -> Vec<&str> {
        self.0
            .iter()
            .map(|identity| identity.name.as_str())
            .collect()
    }
}
