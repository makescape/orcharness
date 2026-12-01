//! What the kernel asks for, checked before anything leaves: pure functions, no I/O.
//! A call names an identity, an HTTP method (`http_method`), an `https://` URL on one of its hosts, its own
//! headers (never the identity's) and an optional text body.
use super::identities::{is_header_value, is_token, parse_host, Host, Identity, CLIENT_HEADERS};
use super::Limits;
use serde_json::Value;

const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
const MAX_URL: usize = 8 * 1024;
const MAX_HEADERS: usize = 32;
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// A checked call, without its credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub identity: String,
    pub method: &'static str,
    pub host: Host,
    /// Path and query, starting with `/`; the fragment is dropped.
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

/// The call the kernel sent (`identity`, `url`, `http_method`, `headers`, `body`), checked
/// on its own: the identity it names is checked by [`check`].
pub fn parse(params: &Value, limits: &Limits) -> Result<Call, String> {
    let text = |name: &str| params.get(name).and_then(Value::as_str);
    let identity = text("identity").ok_or("missing `identity` parameter")?;
    let url = text("url").ok_or("missing `url` parameter")?;
    // `http_method`: `method` is the host call's own field in the kernel's protocol.
    let method = match params.get("http_method") {
        None | Some(Value::Null) => "GET",
        Some(Value::String(method)) => {
            let upper = method.to_ascii_uppercase();
            METHODS
                .iter()
                .find(|m| **m == upper)
                .copied()
                .ok_or_else(|| {
                    format!(
                        "method {method:?} is not allowed: one of {}",
                        METHODS.join(", ")
                    )
                })?
        }
        Some(_) => return Err("`http_method` must be a string".into()),
    };
    let (host, path) = parse_url(url)?;
    let headers = parse_headers(params.get("headers"))?;
    let body = match params.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(body)) => Some(body.clone()),
        Some(_) => return Err("`body` must be text".into()),
    };
    if let Some(body) = &body {
        if matches!(method, "GET" | "HEAD") {
            return Err(format!("a {method} request carries no body"));
        }
        if body.len() > limits.request_body {
            return Err(format!(
                "request body of {} bytes, over the {} bytes limit",
                body.len(),
                limits.request_body
            ));
        }
    }
    Ok(Call {
        identity: identity.to_owned(),
        method,
        host,
        path,
        headers,
        body,
    })
}

/// `https://host[:port]/path?query`: the only form accepted. Plain `http://` would
/// send the credential in the clear and is refused, never upgraded.
pub fn parse_url(url: &str) -> Result<(Host, String), String> {
    if url.len() > MAX_URL {
        return Err(format!("URL over {MAX_URL} bytes"));
    }
    if !url.bytes().all(|b| (b'!'..=b'~').contains(&b)) {
        return Err(
            "the URL holds a space, a control or a non-ASCII character: percent-encode it".into(),
        );
    }
    let scheme_end = url.find("://").map_or(0, |i| i + 3);
    let scheme = url[..scheme_end].to_ascii_lowercase();
    if scheme == "http://" {
        return Err(
            "plain http:// is refused: a call that carries a credential uses https://".into(),
        );
    }
    if scheme != "https://" {
        return Err(format!("{url}: an https:// URL is expected"));
    }
    let rest = &url[scheme_end..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return Err("credentials in the URL are refused: the identity carries them".into());
    }
    if authority.starts_with('[') {
        return Err("IPv6 addresses are not supported: use the host's name".into());
    }
    let host = parse_host(authority)?;
    let tail = rest[end..].split('#').next().unwrap_or("");
    let path = match tail.chars().next() {
        None => "/".to_owned(),
        Some('?') => format!("/{tail}"),
        Some(_) => tail.to_owned(),
    };
    Ok((host, path))
}

fn parse_headers(value: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let map = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) => map,
        Some(_) => return Err("`headers` must be a mapping of names to text values".into()),
    };
    if map.len() > MAX_HEADERS {
        return Err(format!("more than {MAX_HEADERS} headers"));
    }
    let mut headers = Vec::new();
    let mut bytes = 0;
    for (name, value) in map {
        let value = value
            .as_str()
            .ok_or_else(|| format!("header {name:?}: the value must be text"))?;
        if !is_token(name) {
            return Err(format!("header name {name:?} is invalid"));
        }
        if !is_header_value(value) {
            return Err(format!(
                "header {name}: the value holds a line break, a control or a non-ASCII character"
            ));
        }
        if CLIENT_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!(
                "header {name} is written by the HTTP client itself"
            ));
        }
        // A compressed answer would come back unreadable: the broker asks for none.
        if name.eq_ignore_ascii_case("accept-encoding") {
            return Err("header Accept-Encoding is fixed: the answer is read as plain text".into());
        }
        bytes += name.len() + value.len() + 4;
        headers.push((name.clone(), value.to_owned()));
    }
    if bytes > MAX_HEADER_BYTES {
        return Err(format!("headers over {MAX_HEADER_BYTES} bytes"));
    }
    Ok(headers)
}

/// The call against its identity: a declared host, and no header of its own named as
/// the credential's (any case). A refusal, never a silent drop.
pub fn check(call: &Call, identity: &Identity) -> Result<(), String> {
    if !identity.hosts.contains(&call.host) {
        let hosts: Vec<String> = identity.hosts.iter().map(ToString::to_string).collect();
        return Err(format!(
            "host {} is not declared for identity `{}` (declared: {})",
            call.host,
            identity.name,
            hosts.join(", ")
        ));
    }
    let credential = identity.header.name.as_str();
    if let Some((name, _)) = call
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(credential))
    {
        return Err(format!(
            "header {name} carries the credential of identity `{}`: a call cannot set it",
            identity.name
        ));
    }
    Ok(())
}

/// The request head, credential line included: written to the TLS stream and nowhere else.
pub fn head(call: &Call, credential_line: &str) -> String {
    let host = if call.host.port == 443 {
        call.host.name.clone()
    } else {
        format!("{}:{}", call.host.name, call.host.port)
    };
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: termorcharness-secret-broker/{}\r\nAccept-Encoding: identity\r\n",
        call.method,
        call.path,
        env!("CARGO_PKG_VERSION")
    );
    for (name, value) in &call.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(credential_line);
    if let Some(body) = &call.body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    } else if matches!(call.method, "POST" | "PUT" | "PATCH") {
        head.push_str("Content-Length: 0\r\n");
    }
    head.push_str("\r\n");
    head
}
