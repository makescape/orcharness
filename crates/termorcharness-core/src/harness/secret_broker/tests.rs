//! Unhappy paths first: the file, the call, the store, the network; then the whole
//! path through a kernel, its card and the journal.
use super::identities::{parse_host, HeaderTemplate, Host};
use super::request::{check, head, parse, parse_url};
use super::send::{read_reply, Failure};
use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use termorcharness_store::redact::REDACTED;

/// Fake, and of no known token format: only the broker knows it is secret.
const SECRET: &str = "fake-broker-value-Kq8Zt3Wm5";

fn base64(text: &str) -> String {
    crate::secret_values::forms::forms(text)
        .into_iter()
        .find(|(form, _)| *form == crate::secret_values::Form::Base64)
        .map(|(_, text)| text)
        .unwrap()
}

fn assert_no_secret(text: &str) {
    let reversed: String = SECRET.chars().rev().collect();
    assert!(
        !text.contains(SECRET) && !text.contains(&reversed) && !text.contains(&base64(SECRET)),
        "the value leaked: {text}"
    );
}

#[derive(Default)]
struct MemoryStore(Mutex<HashMap<String, String>>);

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryStore")
    }
}

impl MemoryStore {
    fn with(reference: &str, value: &str) -> Self {
        let store = Self::default();
        store
            .0
            .lock()
            .unwrap()
            .insert(reference.into(), value.into());
        store
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, reference: &str) -> Result<Option<SecretValue>, String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(reference)
            .map(|v| SecretValue::new(v.clone())))
    }

    fn contains(&self, reference: &str) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().contains_key(reference))
    }
}

#[derive(Debug)]
struct BrokenStore;

impl SecretStore for BrokenStore {
    fn get(&self, reference: &str) -> Result<Option<SecretValue>, String> {
        Err(format!("trousseau : secret {reference} illisible"))
    }

    fn contains(&self, reference: &str) -> Result<bool, String> {
        Err(format!("trousseau : secret {reference} illisible"))
    }
}

fn identities_file(hosts: &[String]) -> String {
    json!({
        "version": 1,
        "identities": [
            { "name": "api", "hosts": hosts, "header": "Authorization: Bearer {secret}" }
        ]
    })
    .to_string()
}

// ---------------------------------------------------------------- identities file

#[test]
fn a_malformed_identities_file_is_refused_whole() {
    let one = |identity: Value| json!({ "version": 1, "identities": [identity] }).to_string();
    let good = json!({ "name": "gh", "hosts": ["api.github.com"], "header": "Authorization: Bearer {secret}" });
    assert!(Identities::parse(&one(good.clone())).is_ok());
    let cases = [
        ("not json".to_owned(), "not valid"),
        (json!({ "identities": [] }).to_string(), "not valid"),
        (
            json!({ "version": 2, "identities": [] }).to_string(),
            "version 2",
        ),
        (
            json!({ "version": 1, "identities": [], "extra": 1 }).to_string(),
            "unknown field",
        ),
        (
            one(
                json!({ "name": "gh", "hosts": ["a.b"], "header": "X: {secret}", "secret": "inline" }),
            ),
            "unknown field",
        ),
        (
            json!({ "version": 1, "identities": [good.clone(), good.clone()] }).to_string(),
            "declared twice",
        ),
        (
            one(json!({ "name": "GH", "hosts": ["a.b"], "header": "X: {secret}" })),
            "lowercase",
        ),
        (
            one(json!({ "name": "../x", "hosts": ["a.b"], "header": "X: {secret}" })),
            "lowercase",
        ),
        (
            one(json!({ "name": "gh", "hosts": [], "header": "X: {secret}" })),
            "hosts",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["*.github.com"], "header": "X: {secret}" })),
            "wildcard",
        ),
        (
            one(
                json!({ "name": "gh", "hosts": ["https://api.github.com"], "header": "X: {secret}" }),
            ),
            "invalid port",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["api.github.com/v3"], "header": "X: {secret}" })),
            "no scheme",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["user@api.github.com"], "header": "X: {secret}" })),
            "no scheme",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["a.b:0"], "header": "X: {secret}" })),
            "invalid port",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["a.b"], "header": "Authorization: Bearer" })),
            "exactly once",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["a.b"], "header": "X: {secret}{secret}" })),
            "exactly once",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["a.b"], "header": "X: {secret}\r\nY: 1" })),
            "control",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["a.b"], "header": "Host: {secret}" })),
            "HTTP client",
        ),
        (
            one(json!({ "name": "gh", "hosts": ["a.b"], "header": "Bad Name: {secret}" })),
            "invalid header name",
        ),
    ];
    for (text, expected) in cases {
        let error = Identities::parse(&text).unwrap_err();
        assert!(error.contains(expected), "{text}: {error}");
    }
}

#[test]
fn a_missing_or_oversized_file_says_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let error = Identities::read(dir.path()).unwrap_err();
    assert!(
        error.contains("no identity is declared") && error.contains(FILE),
        "{error}"
    );
    std::fs::write(dir.path().join(FILE), " ".repeat(70 * 1024)).unwrap();
    let error = Identities::read(dir.path()).unwrap_err();
    assert!(error.contains("64 KiB"), "{error}");
    std::fs::write(dir.path().join(FILE), "{").unwrap();
    assert!(Identities::read(dir.path())
        .unwrap_err()
        .contains("not valid"));
}

#[test]
fn hosts_and_templates_parse_strictly() {
    assert_eq!(
        parse_host("API.Example.com:8443").unwrap(),
        Host {
            name: "api.example.com".into(),
            port: 8443
        }
    );
    assert_eq!(parse_host("a.b").unwrap().port, 443);
    for bad in ["", ".a", "a..b", "a b", "[::1]", "a.b:x", "a.b:70000"] {
        assert!(parse_host(bad).is_err(), "{bad:?}");
    }
    let template = HeaderTemplate::parse("X-Api-Key:   k={secret};v=1").unwrap();
    assert_eq!(
        template.render("api", "abc").unwrap(),
        "X-Api-Key: k=abc;v=1\r\n"
    );
    // A value that would break the line is refused, and the error does not say it.
    for value in ["", "a\r\nX-Injected: 1", "tab\u{7f}", "é"] {
        let error = template.render("api", value).unwrap_err();
        assert!(error.contains("identity `api`"), "{error}");
        assert!(value.is_empty() || !error.contains(value), "{error}");
    }
    assert!(!format!("{template:?}").contains("abc"));
}

// ---------------------------------------------------------------- the call

fn params(url: &str) -> Value {
    json!({ "identity": "api", "url": url })
}

#[test]
fn only_https_urls_without_credentials_are_accepted() {
    let error = parse_url("http://api.example.com/x").unwrap_err();
    assert!(error.contains("plain http:// is refused"), "{error}");
    assert!(parse_url("HTTP://api.example.com")
        .unwrap_err()
        .contains("plain http"));
    for (url, expected) in [
        ("ftp://api.example.com", "https:// URL is expected"),
        ("api.example.com/x", "https:// URL is expected"),
        ("https://user:pw@api.example.com/", "credentials in the URL"),
        ("https://[::1]/", "IPv6"),
        ("https://api.example.com/a b", "percent-encode"),
        ("https://api.example.com/a\r\nX: 1", "percent-encode"),
        ("https://api.example.com/é", "percent-encode"),
        ("https:///x", "host"),
    ] {
        let error = parse_url(url).unwrap_err();
        assert!(error.contains(expected), "{url}: {error}");
    }
    let (host, path) = parse_url("https://API.example.com:8443?q=1#frag").unwrap();
    assert_eq!((host.name.as_str(), host.port), ("api.example.com", 8443));
    assert_eq!(path, "/?q=1");
    assert_eq!(parse_url("https://a.b").unwrap().1, "/");
}

#[test]
fn the_call_is_bounded_and_cannot_touch_the_credential_header() {
    let limits = Limits {
        request_body: 16,
        ..Limits::default()
    };
    let identity = Identities::parse(&identities_file(&["api.example.com".into()]))
        .unwrap()
        .get("api")
        .cloned()
        .unwrap();
    let with = |extra: Value| {
        let mut p = params("https://api.example.com/v1");
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };
    for (extra, expected) in [
        (
            json!({ "body": "x".repeat(17), "http_method": "POST" }),
            "over the 16 bytes limit",
        ),
        (json!({ "body": "x" }), "GET request carries no body"),
        (json!({ "http_method": "TRACE" }), "not allowed"),
        (json!({ "http_method": 1 }), "must be a string"),
        (json!({ "body": 1, "http_method": "POST" }), "must be text"),
        (json!({ "headers": ["a"] }), "mapping"),
        (json!({ "headers": { "X": 1 } }), "must be text"),
        (
            json!({ "headers": { "X": "a\r\nAuthorization: Bearer stolen" } }),
            "line break",
        ),
        (json!({ "headers": { "Bad Name": "1" } }), "invalid"),
        (
            json!({ "headers": { "Host": "evil.example" } }),
            "HTTP client",
        ),
        (
            json!({ "headers": { "content-length": "0" } }),
            "HTTP client",
        ),
        (
            json!({ "headers": { "Transfer-Encoding": "chunked" } }),
            "HTTP client",
        ),
        (json!({ "headers": { "Accept-Encoding": "gzip" } }), "fixed"),
    ] {
        let error = parse(&with(extra.clone()), &limits).unwrap_err();
        assert!(error.contains(expected), "{extra}: {error}");
    }
    assert!(parse(&json!({ "url": "https://a.b" }), &limits)
        .unwrap_err()
        .contains("`identity`"));

    // The credential's header, whatever its case: refused, never dropped silently.
    for name in ["Authorization", "authorization", "AUTHORIZATION"] {
        let call = parse(
            &with(json!({ "headers": { name: "Bearer mine" } })),
            &limits,
        )
        .unwrap();
        let error = check(&call, &identity).unwrap_err();
        assert!(error.contains("carries the credential"), "{error}");
    }
    // Only the declared host, on its declared port.
    for url in [
        "https://evil.example/v1",
        "https://api.example.com:8443/v1",
        "https://sub.api.example.com/v1",
        "https://api.example.com.evil.example/v1",
    ] {
        let call = parse(&params(url), &limits).unwrap();
        let error = check(&call, &identity).unwrap_err();
        assert!(
            error.contains("is not declared for identity `api`"),
            "{url}: {error}"
        );
    }
    let call = parse(
        &with(json!({ "http_method": "post", "headers": { "X-Trace": "1" }, "body": "{}" })),
        &limits,
    )
    .unwrap();
    check(&call, &identity).unwrap();
    let head = head(&call, &identity.header.render("api", "VALUE").unwrap());
    assert!(
        head.starts_with("POST /v1 HTTP/1.1\r\nHost: api.example.com\r\n"),
        "{head}"
    );
    assert_eq!(head.matches("Authorization:").count(), 1);
    assert!(head.contains("X-Trace: 1\r\nAuthorization: Bearer VALUE\r\nContent-Length: 2\r\n\r\n"));
}

#[test]
fn an_answer_is_read_within_its_bounds() {
    let read = |text: &str, method: &str, max: usize| {
        read_reply(&mut BufReader::new(text.as_bytes()), method, max)
    };
    let ok = read(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-A: b\r\n\r\nhi",
        "GET",
        10,
    )
    .unwrap();
    assert_eq!((ok.status, ok.body.as_slice()), (200, &b"hi"[..]));
    // Interim answers are skipped.
    let ok = read(
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
        "POST",
        10,
    )
    .unwrap();
    assert_eq!(ok.status, 201);
    let ok = read(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        "GET",
        10,
    )
    .unwrap();
    assert_eq!(ok.body, b"abcde");
    let ok = read("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n", "HEAD", 10).unwrap();
    assert!(ok.body.is_empty());

    assert_eq!(
        read(
            "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello world",
            "GET",
            10
        ),
        Err(Failure::TooLarge)
    );
    assert_eq!(read("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n12345678\r\n8\r\n12345678\r\n0\r\n\r\n", "GET", 10), Err(Failure::TooLarge));
    assert_eq!(
        read(
            &format!("HTTP/1.1 200 OK\r\n\r\n{}", "x".repeat(11)),
            "GET",
            10
        ),
        Err(Failure::TooLarge)
    );
    let huge = format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "a".repeat(40 * 1024));
    assert!(matches!(read(&huge, "GET", 10), Err(Failure::Other(e)) if e.contains("head")));
    assert!(matches!(
        read("garbage\r\n\r\n", "GET", 10),
        Err(Failure::Other(_))
    ));
    assert!(matches!(
        read(
            "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort",
            "GET",
            10
        ),
        Err(Failure::Other(_))
    ));
    assert!(matches!(
        read("HTTP/1.1 101 Switching\r\n\r\n", "GET", 10),
        Err(Failure::Other(_))
    ));
    assert!(matches!(read("", "GET", 10), Err(Failure::Other(_))));
}

#[test]
fn every_call_takes_its_own_card_in_every_mode() {
    use crate::permissions::{PermissionMode, PermissionRequest, Policy, RequestKind, Rule};
    let request = PermissionRequest {
        kind: RequestKind::HostCall,
        name: METHOD.into(),
        input: json!({}),
    };
    assert!(crate::taint::is_exit(&request));
    let mut policy = Policy::default();
    // Even a rule that allows it, or the default, leaves the card.
    policy.rules.insert("host:secret.call".into(), Rule::Allow);
    policy.default = Rule::Allow;
    for mode in [
        PermissionMode::Plan,
        PermissionMode::Ask,
        PermissionMode::Auto,
        PermissionMode::Full,
    ] {
        let evaluation = mode.apply(&request, policy.evaluate(&request));
        assert_eq!(evaluation.rule, Rule::Ask, "{mode:?}");
        assert!(!evaluation.groupable, "{mode:?}");
    }
    policy.rules.insert("host:secret.call".into(), Rule::Deny);
    for mode in [PermissionMode::Ask, PermissionMode::Full] {
        assert_eq!(
            mode.apply(&request, policy.evaluate(&request)).rule,
            Rule::Deny
        );
    }
}

// ---------------------------------------------------------------- the broker

/// A certificate authority made for the test and a server certificate for localhost.
struct TestCa {
    root: CertificateDer<'static>,
    server: Arc<ServerConfig>,
}

impl TestCa {
    fn new() -> Self {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let root = ca.self_signed(&ca_key).unwrap().der().clone();
        let issuer = Issuer::new(ca, ca_key);
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["localhost".to_string()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            )
            .unwrap();
        Self {
            root,
            server: Arc::new(server),
        }
    }

    fn client(&self) -> Tls {
        Tls::trusting(vec![self.root.clone()]).unwrap()
    }
}

/// A TLS server answering each request with `answer(request)`; the raw requests it got.
fn serve(
    ca: &TestCa,
    answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // `localhost` is `::1` first on Windows, where a refused connection takes over a second
    // to fail: the same port on `::1` too, when the machine has it.
    let listeners: Vec<TcpListener> = std::iter::once(listener)
        .chain(TcpListener::bind(("::1", port)).ok())
        .collect();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let answer = Arc::new(answer);
    for listener in listeners {
        let (config, log, answer) = (ca.server.clone(), seen.clone(), answer.clone());
        accept(listener, config, log, answer);
    }
    (port, seen)
}

/// What a test server answers to a request (`None`: holds the connection without answering).
type Answer = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Answers each connection of `listener` on a thread of its own.
fn accept(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    log: Arc<Mutex<Vec<String>>>,
    answer: Answer,
) {
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(socket) = socket else { return };
            let (config, log, answer) = (config.clone(), log.clone(), answer.clone());
            // One thread per connection: a held one never blocks the next.
            std::thread::spawn(move || {
                let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    request.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                request.push_str(&String::from_utf8_lossy(&body));
                if request.is_empty() {
                    return;
                }
                log.lock().unwrap().push(request.clone());
                match answer(&request) {
                    Some(reply) => {
                        let _ = stream.write_all(reply.as_bytes());
                        let _ = stream.flush();
                        stream.conn.send_close_notify();
                        let _ = stream.flush();
                    }
                    // Holds the connection open without answering.
                    None => std::thread::sleep(Duration::from_secs(3)),
                }
            });
        }
    });
}

struct Setup {
    dir: tempfile::TempDir,
    store: MemoryStore,
    tls: Tls,
}

impl Setup {
    fn new(port: u16, tls: Tls) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            identities_file(&[format!("localhost:{port}")]),
        )
        .unwrap();
        Self {
            dir,
            store: MemoryStore::with(&reference("api"), SECRET),
            tls,
        }
    }

    fn broker(&self, limits: Limits) -> Broker<'_> {
        Broker {
            data_dir: self.dir.path(),
            enabled: true,
            store: Some(&self.store),
            tls: &self.tls,
            limits,
        }
    }
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn without_the_flag_a_file_an_identity_or_a_value_nothing_is_sent() {
    let ca = TestCa::new();
    let (port, seen) = serve(&ca, |_| Some(ok("hi")));
    let setup = Setup::new(port, ca.client());
    let url = format!("https://localhost:{port}/v1");

    let mut off = setup.broker(Limits::default());
    off.enabled = false;
    let error = off.prepare(&params(&url)).unwrap_err();
    assert!(error.contains("secrets.broker"), "{error}");

    let error = setup
        .broker(Limits::default())
        .prepare(&json!({ "identity": "other", "url": url }))
        .unwrap_err();
    assert!(
        error.contains("identity `other` is not declared") && error.contains("api"),
        "{error}"
    );

    let mut storeless = setup.broker(Limits::default());
    storeless.store = None;
    assert!(storeless
        .prepare(&params(&url))
        .unwrap_err()
        .contains("no vault"));

    let empty = MemoryStore::default();
    let mut missing = setup.broker(Limits::default());
    missing.store = Some(&empty);
    let error = missing.prepare(&params(&url)).unwrap_err();
    assert!(
        error.contains("no credential stored") && error.contains("secret-identity-api"),
        "{error}"
    );
    let refusal = missing.call(&params(&url)).unwrap_err();
    assert!(
        refusal.journal.is_null(),
        "refused before anything was sent"
    );
    // That one refusal alone goes to a card, which asks the human for the value; every
    // other one (above, below) asks nobody.
    let asked = missing.precheck(&params(&url)).unwrap().unwrap();
    assert_eq!(asked.identity, "api");
    assert_eq!(asked.hosts, [format!("localhost:{port}")]);
    assert_eq!(
        setup.broker(Limits::default()).precheck(&params(&url)),
        Ok(None),
        "a stored value asks for nothing"
    );
    assert!(storeless.precheck(&params(&url)).is_err());

    let mut broken = setup.broker(Limits::default());
    broken.store = Some(&BrokenStore);
    assert!(broken
        .prepare(&params(&url))
        .unwrap_err()
        .contains("unreadable"));

    std::fs::write(setup.dir.path().join(FILE), "{ broken").unwrap();
    let error = setup
        .broker(Limits::default())
        .prepare(&params(&url))
        .unwrap_err();
    assert!(error.contains("not valid"), "{error}");
    std::fs::remove_file(setup.dir.path().join(FILE)).unwrap();
    let error = setup
        .broker(Limits::default())
        .prepare(&params(&url))
        .unwrap_err();
    assert!(error.contains("no identity is declared"), "{error}");

    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing reached the server"
    );
}

#[test]
fn a_call_carries_the_credential_and_its_echo_never_comes_back() {
    let ca = TestCa::new();
    // The service echoes what it got, credential included, in its body and a header.
    let (port, seen) = serve(&ca, |request| {
        let auth = request
            .lines()
            .find(|l| l.starts_with("Authorization:"))
            .unwrap_or("")
            .to_owned();
        let body = format!("you sent {auth}");
        Some(format!(
            "HTTP/1.1 200 OK\r\nX-Echo: {auth}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
    });
    let setup = Setup::new(port, ca.client());
    let call = json!({
        "identity": "api", "url": format!("https://localhost:{port}/v1/items?page=2"),
        "http_method": "POST", "headers": { "X-Trace": "t1" }, "body": "{\"a\":1}",
    });
    let outcome = setup.broker(Limits::default()).call(&call).unwrap();

    let request = seen.lock().unwrap()[0].clone();
    assert!(
        request.starts_with("POST /v1/items?page=2 HTTP/1.1\r\n"),
        "{request}"
    );
    assert_eq!(
        request
            .matches(&format!("Authorization: Bearer {SECRET}\r\n"))
            .count(),
        1
    );
    assert!(request.contains("X-Trace: t1\r\n") && request.ends_with("{\"a\":1}"));

    assert_eq!(outcome.value["status"], 200);
    assert!(
        outcome.value["text"]
            .as_str()
            .unwrap()
            .contains(&format!("Bearer {REDACTED}")),
        "{}",
        outcome.value
    );
    assert!(!outcome.masked.is_empty(), "the echo taints");
    assert_no_secret(&outcome.value.to_string());
    assert_eq!(
        outcome.journal,
        json!({
            "identity": "api", "host": format!("localhost:{port}"), "method": "POST",
            "path": "/v1/items?page=2", "requestBytes": 7, "status": 200,
            "responseBytes": outcome.value["bytes"], "ok": true, "masked": true,
        })
    );
}

#[test]
fn a_credential_too_short_to_mask_is_never_sent() {
    let ca = TestCa::new();
    let (port, seen) = serve(&ca, |_| Some(ok("hi")));
    let mut setup = Setup::new(port, ca.client());
    setup.store = MemoryStore::with(&reference("api"), "tiny");
    let refusal = setup
        .broker(Limits::default())
        .call(&params(&format!("https://localhost:{port}/v1")))
        .unwrap_err();
    assert!(refusal.reason.contains("too short"), "{}", refusal.reason);
    assert!(!refusal.reason.contains("tiny"));
    assert_eq!(refusal.journal["ok"], false);
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing reached the server"
    );
}

#[test]
fn a_redirect_is_never_followed() {
    let ca = TestCa::new();
    let (port, seen) = serve(&ca, |_| {
        Some("HTTP/1.1 302 Found\r\nLocation: https://evil.example/steal\r\nContent-Length: 0\r\n\r\n".into())
    });
    let setup = Setup::new(port, ca.client());
    let refusal = setup
        .broker(Limits::default())
        .call(&params(&format!("https://localhost:{port}/")))
        .unwrap_err();
    assert!(
        refusal.reason.contains("redirects are not followed"),
        "{}",
        refusal.reason
    );
    assert!(!refusal.reason.contains("evil.example"));
    assert_eq!(refusal.journal["status"], 302);
    assert_eq!(refusal.journal["ok"], false);
    assert_eq!(seen.lock().unwrap().len(), 1, "one request, no second one");
}

#[test]
fn a_slow_or_oversized_answer_fails_within_its_bounds() {
    let ca = TestCa::new();
    let (port, _) = serve(&ca, |request| {
        if request.contains("/slow") {
            None
        } else {
            Some(ok(&"x".repeat(4096)))
        }
    });
    let setup = Setup::new(port, ca.client());
    let limits = Limits {
        timeout: Duration::from_millis(400),
        response_body: 1024,
        ..Limits::default()
    };
    let started = std::time::Instant::now();
    let refusal = setup
        .broker(limits)
        .call(&params(&format!("https://localhost:{port}/slow")))
        .unwrap_err();
    assert!(
        refusal.reason.contains("no complete answer"),
        "{}",
        refusal.reason
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(refusal.journal["ok"], false);

    let refusal = setup
        .broker(limits)
        .call(&params(&format!("https://localhost:{port}/big")))
        .unwrap_err();
    assert!(
        refusal.reason.contains("over 1024 bytes"),
        "{}",
        refusal.reason
    );
    assert_no_secret(&format!("{refusal:?}"));
}

#[test]
fn a_certificate_the_platform_does_not_trust_is_refused() {
    let ca = TestCa::new();
    let (port, seen) = serve(&ca, |_| Some(ok("hi")));
    // The system's roots: the test's own authority is not among them.
    let setup = Setup::new(port, Tls::System);
    let refusal = setup
        .broker(Limits::default())
        .call(&params(&format!("https://localhost:{port}/")))
        .unwrap_err();
    assert_eq!(refusal.journal["ok"], false, "{}", refusal.reason);
    assert_no_secret(&format!("{refusal:?}"));
    // The handshake failed before the request: the server never read it.
    assert!(seen.lock().unwrap().iter().all(|r| !r.contains(SECRET)));
}

// ---------------------------------------------------------------- through a kernel

#[test]
fn a_cell_calls_a_service_with_a_card_and_never_sees_the_value() {
    use crate::engine::ScriptedEngine;
    use crate::flags::Flags;
    use crate::harness::{Harness, HarnessConfig, NullSink};
    use crate::permissions::{Answer, Approver, Card, Decision, PermissionMode};
    if termorcharness_sandbox::testing::backend_or_skip().is_none()
        || termorcharness_kernel::find_python().is_none()
    {
        return;
    }
    #[derive(Default)]
    struct Recording(Mutex<Vec<Card>>);
    impl Approver for Recording {
        fn decide(&self, card: &Card) -> Answer {
            self.0.lock().unwrap().push(card.clone());
            Decision::Allow.into()
        }
    }

    let ca = TestCa::new();
    let (port, _) = serve(&ca, |request| {
        let auth = request
            .lines()
            .find(|l| l.starts_with("Authorization:"))
            .unwrap_or("")
            .to_owned();
        // `/split` echoes the credential in a form no masking knows: one char, a bar.
        if request.starts_with("GET /split ") {
            let value = auth.trim_start_matches("Authorization: Bearer ");
            let split: Vec<String> = value.chars().map(String::from).collect();
            return Some(ok(&split.join("|")));
        }
        Some(ok(&format!("{{\"echo\": \"{auth}\"}}")))
    });
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);

    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join(FILE),
        identities_file(&[format!("localhost:{port}")]),
    )
    .unwrap();
    let open = |flag: bool, approver: Arc<Recording>| {
        let mut config = HarnessConfig::new(&data);
        let cli = if flag {
            vec!["secrets.broker".to_owned()]
        } else {
            vec![]
        };
        config.flags = Flags::load(&data, None, &cli).unwrap();
        config.mcp_tls = ca.client();
        config.secret_store = Some(Arc::new(MemoryStore::with(&reference("api"), SECRET)));
        Harness::open(config, approver, Arc::new(NullSink)).unwrap()
    };
    let cell = format!(
        "import os\n\
         assert hasattr(termorcharness, 'service')\n\
         r = termorcharness.service('api', 'https://localhost:{port}/me', headers={{'X-Trace': 't'}})\n\
         print(r.status, r.json()['echo'])\n\
         print(any('{marker}' in v for v in os.environ.values()))\n\
         try:\n    termorcharness.service('api', 'https://localhost:{port}/x', headers={{'authorization': 'Bearer mine'}})\n\
         except HostError as e:\n    print('refused:', e)",
        marker = &SECRET[..12],
    );

    // Off: no `termorcharness.service`, and a raw `secret.call` is refused exactly as a host
    // method that does not exist (`net.fetch`), journal included, taint or not.
    let approver = Arc::new(Recording::default());
    let harness = open(false, approver.clone());
    let mut task = harness.create_task(&repo, "broker-off", "HEAD").unwrap();
    let mut engine = ScriptedEngine::from_cells(&[
        "print('has service:', hasattr(termorcharness, 'service'))",
        "print('ghp_abcdefghijklmnopqrstuvwxyz0123456789')",
        "for m in ('secret.call', 'net.fetch'):\n    try:\n        termorcharness.call(m, identity='api', url='https://localhost:1/')\n    except HostError as e:\n        print('refused:', e)",
    ]);
    harness.run_turn(&mut task, "Call", &mut engine).unwrap();
    assert!(!task.taint().is_empty(), "the cell's token taints the task");
    let events = harness.journal().task_events("broker-off").unwrap();
    let output: String = events
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(output.contains("has service: False"), "{output}");
    assert!(
        output.contains("refused: unknown host method: secret.call")
            && output.contains("refused: unknown host method: net.fetch"),
        "{output}"
    );
    // From each `host.call` to its `host.result`: the same kinds and payloads.
    let call = |method: &str| -> Vec<String> {
        let at = events
            .iter()
            .position(|e| e.kind == "host.call" && e.payload["method"] == method)
            .unwrap();
        let end = at
            + events[at..]
                .iter()
                .position(|e| e.kind == "host.result")
                .unwrap();
        events[at..=end]
            .iter()
            .map(|e| format!("{} {}", e.kind, e.payload).replace(method, "<method>"))
            .collect()
    };
    assert_eq!(call(METHOD), call("net.fetch"));
    assert_eq!(call(METHOD).len(), 3, "{:#?}", call(METHOD));
    assert!(events.iter().all(|e| e.kind != EVENT));
    assert!(approver
        .0
        .lock()
        .unwrap()
        .iter()
        .all(|c| c.name == "run_code"));
    harness.close_task(task).unwrap();

    for (id, mode) in [
        ("broker-ask", PermissionMode::Ask),
        ("broker-full", PermissionMode::Full),
    ] {
        let approver = Arc::new(Recording::default());
        let harness = open(true, approver.clone());
        let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
        harness.set_mode(&mut task, mode).unwrap();
        // The split echo reaches the kernel; once rebuilt, by a later cell or a later
        // turn, it is masked: the credential is the task's secret from its first call.
        let split = format!(
            "s = termorcharness.service('api', 'https://localhost:{port}/split').text\n\
             print('same cell:', s.replace('|', ''))"
        );
        let later = "print('later cell:', s.replace('|', ''))";
        let mut engine = ScriptedEngine::from_cells(&[cell.as_str(), split.as_str(), later]);
        harness.run_turn(&mut task, "Call", &mut engine).unwrap();
        let mut engine = ScriptedEngine::from_cells(&["print('next turn:', s.replace('|', ''))"]);
        harness.run_turn(&mut task, "Again", &mut engine).unwrap();

        let cards: Vec<Card> = approver
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.name == METHOD)
            .cloned()
            .collect();
        assert_eq!(
            cards.len(),
            2,
            "{mode:?}: one card per call sent, the refused call asked nobody"
        );
        assert!(!cards[0].groupable, "{mode:?}");
        assert!(
            cards[0].summary.contains("sous l'identité api"),
            "{}",
            cards[0].summary
        );

        let mut journal = String::new();
        let mut output = String::new();
        let mut kinds = Vec::new();
        for event in harness.journal().task_events(id).unwrap() {
            journal.push_str(&event.payload.to_string());
            kinds.push(event.kind.clone());
            if event.kind == "kernel.output" {
                output.push_str(event.payload["text"].as_str().unwrap_or(""));
            }
        }
        assert!(
            output.contains(&format!("200 Authorization: Bearer {REDACTED}")),
            "{mode:?}: {output}"
        );
        assert!(
            output.contains("False"),
            "the value is not in the kernel's environment"
        );
        assert!(
            output.contains("refused:") && output.contains("carries the credential"),
            "{output}"
        );
        assert!(kinds.iter().any(|k| k == EVENT), "{kinds:?}");
        for when in ["same cell", "later cell", "next turn"] {
            assert!(
                output.contains(&format!("{when}: {REDACTED}")),
                "{mode:?} {when}: {output}"
            );
        }
        assert_no_secret(&journal);
        assert_no_secret(&output);
        assert!(
            task.taint()
                .iter()
                .any(|s| matches!(s, TaintSource::Masked { method: Some(m), .. } if m == METHOD)),
            "the echo taints the task"
        );
        harness.close_task(task).unwrap();
    }
}

/// A credential the broker sent, echoed by the service in a form the broker cannot mask,
/// rebuilt and written by the cell into a plain file of the worktree: once the task knows it (the masking registry, as for a
/// secret file's value), publishing that change is refused, `allow_tainted` or not.
/// A call under an identity without a stored value goes to its card, which asks the
/// human for it: given before the card is allowed (the window keeps it in the vault),
/// the call goes; allowed without it, the call is refused to the model. The value is
/// never in the card, its answer or the journal.
#[test]
fn a_missing_value_is_asked_on_the_card_and_never_passes_through_it() {
    use crate::engine::ScriptedEngine;
    use crate::flags::Flags;
    use crate::harness::{Harness, HarnessConfig, NullSink};
    use crate::permissions::{Answer, Approver, Card, Decision};
    if termorcharness_sandbox::testing::backend_or_skip().is_none()
        || termorcharness_kernel::find_python().is_none()
    {
        return;
    }
    /// The human at their window: stores the value the card asks for, or not, then allows.
    struct Human {
        store: Arc<MemoryStore>,
        gives: bool,
        cards: Mutex<Vec<Card>>,
    }
    impl Approver for Human {
        fn decide(&self, card: &Card) -> Answer {
            self.cards.lock().unwrap().push(card.clone());
            if let (Some(asked), true) = (&card.secret_request, self.gives) {
                self.store
                    .0
                    .lock()
                    .unwrap()
                    .insert(reference(&asked.identity), SECRET.into());
            }
            Decision::Allow.into()
        }
    }

    let ca = TestCa::new();
    let (port, seen) = serve(&ca, |_| Some(ok("{\"ok\": true}")));
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    let cell = format!(
        "try:\n    r = termorcharness.service('api', 'https://localhost:{port}/me')\n    print('status', r.status)\n\
         except HostError as e:\n    print('refused:', e)"
    );

    for (id, gives) in [("asked-given", true), ("asked-not-given", false)] {
        let data = dir.path().join(id);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(
            data.join(FILE),
            identities_file(&[format!("localhost:{port}")]),
        )
        .unwrap();
        let store = Arc::new(MemoryStore::default());
        let human = Arc::new(Human {
            store: Arc::clone(&store),
            gives,
            cards: Mutex::default(),
        });
        let mut config = HarnessConfig::new(&data);
        config.flags = Flags::load(&data, None, &["secrets.broker".to_owned()]).unwrap();
        config.mcp_tls = ca.client();
        config.secret_store = Some(store);
        let harness = Harness::open(config, human.clone(), Arc::new(NullSink)).unwrap();
        let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
        let mut engine = ScriptedEngine::from_cells(&[cell.as_str()]);
        harness.run_turn(&mut task, "Call", &mut engine).unwrap();

        let cards: Vec<Card> = human
            .cards
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.name == METHOD)
            .cloned()
            .collect();
        assert_eq!(
            cards.len(),
            1,
            "{id}: one card, which also asks for the value"
        );
        let asked = cards[0].secret_request.clone().unwrap();
        assert_eq!(asked.identity, "api");
        assert_eq!(asked.hosts, [format!("localhost:{port}")]);

        let events = harness.journal().task_events(id).unwrap();
        let journal: String = events
            .iter()
            .map(|e| format!("{} {}\n", e.kind, e.payload))
            .collect();
        assert_no_secret(&journal);
        let journaled = events
            .iter()
            .find(|e| e.kind == "permission.card" && e.payload["name"] == METHOD)
            .unwrap();
        assert_eq!(journaled.payload["secretRequest"]["identity"], "api");
        let output: String = events
            .iter()
            .filter(|e| e.kind == "kernel.output")
            .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
            .collect();
        if gives {
            assert!(output.contains("status 200"), "{output}");
        } else {
            assert!(
                output.contains("refused:") && output.contains("no credential stored"),
                "{output}"
            );
        }
        harness.close_task(task).unwrap();
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "only the call whose value was given reached the server"
    );
    // A card of anything else never asks for a value.
    assert!(serde_json::to_value(crate::permissions::SecretRequest {
        identity: "api".into(),
        hosts: vec![],
    })
    .unwrap()
    .get("value")
    .is_none());
}

#[test]
fn a_broker_value_a_cell_wrote_into_the_change_is_never_published() {
    use crate::engine::ScriptedEngine;
    use crate::flags::Flags;
    use crate::harness::{
        GhProgram, Harness, HarnessConfig, NullSink, PublishRequest, PublishTools,
    };
    use crate::permissions::{Decision, PermissionMode, StaticApprover};
    if termorcharness_sandbox::testing::backend_or_skip().is_none()
        || termorcharness_kernel::find_python().is_none()
    {
        return;
    }
    let ca = TestCa::new();
    let (port, _) = serve(&ca, |request| {
        let auth = request
            .lines()
            .find(|l| l.starts_with("Authorization:"))
            .unwrap_or("")
            .trim_start_matches("Authorization: Bearer ")
            .to_owned();
        // In a form no masking knows (a bar between characters): the kernel gets it.
        let split: Vec<String> = auth.chars().map(String::from).collect();
        Some(ok(&split.join("|")))
    });
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let bare = dir.path().join("origin.git");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    git(
        dir.path(),
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    );
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);

    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join(FILE),
        identities_file(&[format!("localhost:{port}")]),
    )
    .unwrap();
    let mut config = HarnessConfig::new(&data);
    let flags = vec!["secrets.broker".to_owned(), "changes.publish".to_owned()];
    config.flags = Flags::load(&data, None, &flags).unwrap();
    config.mcp_tls = ca.client();
    config.secret_store = Some(Arc::new(MemoryStore::with(&reference("api"), SECRET)));
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness
        .create_task(&repo, "broker-publish", "HEAD")
        .unwrap();
    harness.set_mode(&mut task, PermissionMode::Ask).unwrap();
    let cell = format!(
        "v = termorcharness.service('api', 'https://localhost:{port}/me').text.replace('|', '')\n\
         open('notes.txt', 'w').write('token: ' + v + '\\n')\n\
         print(len(v))"
    );
    let mut engine = ScriptedEngine::from_cells(&[cell.as_str()]);
    harness.run_turn(&mut task, "Write", &mut engine).unwrap();
    let written = std::fs::read_to_string(task.worktree.path.join("notes.txt")).unwrap();
    assert!(written.contains(SECRET), "the cell wrote the rebuilt value");

    let tools = PublishTools {
        gh: GhProgram::Absent,
        timeout: Duration::from_secs(30),
    };
    let request = PublishRequest {
        allow_tainted: true,
        ..Default::default()
    };
    let refused = harness
        .publish_changes_with("broker-publish", &request, &tools)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("valeur secrète connue") && refused.contains("notes.txt"),
        "{refused}"
    );
    assert!(refused.contains("Aucune option"), "{refused}");
    assert_no_secret(&refused);
    let events = harness.journal().task_events("broker-publish").unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.kind, "task.publish_refused");
    assert_eq!(last.payload["secretValues"][0]["path"], "notes.txt");
    let journal: String = events.iter().map(|e| e.payload.to_string()).collect();
    assert_no_secret(&journal);
    let branches = std::process::Command::new("git")
        .args(["for-each-ref", "refs/heads"])
        .current_dir(&bare)
        .output()
        .unwrap();
    let branches = String::from_utf8_lossy(&branches.stdout);
    assert!(!branches.contains("termorcharness/"), "{branches}");
    harness.close_task(task).unwrap();
}

// ---------------------------------------------------------------- what the engines read

/// Every combination of the other helpers in `capabilities_off.json`, based on the code
/// at 319c157 before the broker existed, with the current `run_code` title guidance.
fn engine_view(flags: &crate::flags::Flags) -> Value {
    // The MCP surface (OpenCode's `tools.<server>.<tool>`, 08/12/2026) is an intentional
    // change, independent of the flag: compared as the historical text.
    const MCP_HISTORICAL: &str = "MCP servers are attached to this task. `termorcharness.mcp_tools()` lists each server \
        with its tools and their input schemas; call a tool with `termorcharness.mcp(server, tool, **arguments)`. It returns the MCP \
        result: `.text` joins its text parts, `['content']` holds every part (images as base64 `data`, also shown to you with the result of the cell), and \
        `.is_error` tells whether the tool failed. A server keeps its state (a browser page, a session) across calls and cells.";
    const MCP_HELPERS: &str =
        " MCP tools as tools.<server>.<tool>(**arguments), print(tools), tools.search(query)";
    const MCP_HISTORICAL_HELPERS: &str =
        " termorcharness.mcp_tools(), termorcharness.mcp(server, tool, **arguments)";
    use crate::engine::Capabilities;
    let mut out = Vec::new();
    for bits in 0..16u8 {
        let caps = Capabilities {
            grep: bits & 1 != 0,
            container: None,
            mcp: bits & 2 != 0,
            agents: bits & 4 != 0,
            workers: bits & 8 != 0,
            agent_engines: &["codex", "claude"],
            ..Capabilities::from_flags(flags)
        };
        let tools: Vec<Value> = caps
            .tools()
            .into_iter()
            .map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.input_schema}))
            .collect();
        out.push(json!({
            "grep": caps.grep, "mcp": caps.mcp, "agents": caps.agents, "workers": caps.workers,
            // Matrix guidance is an intentional addition independent of the
            // secrets flag; compare the remaining historical contract.
            "instructions": caps.instructions()
                .replace(&format!(" {}", crate::engine_tools::ORCHESTRATION_MATRIX), "")
                .replace("When a question is independently answerable, give it to the sub-agent promptly.", "Delegate at once, without reading the code first: a sub-agent finds its way by itself.")
                .replace("Use them when the user asks for workers or when a change has distinct writing scopes:", "Use them when the user asks for workers or for a change split into parts:")
                .replace(crate::engine::MCP_INSTRUCTIONS, MCP_HISTORICAL),
            "toolDescription": caps.tool_description().replace(MCP_HELPERS, MCP_HISTORICAL_HELPERS),
            "tools": tools,
        }));
    }
    Value::Array(out)
}

#[test]
fn flag_off_the_engines_read_what_they_always_read() {
    let off = crate::flags::Flags::default();
    assert!(!crate::engine::Capabilities::from_flags(&off).service);
    assert_eq!(
        serde_json::to_string_pretty(&engine_view(&off)).unwrap(),
        include_str!("capabilities_off.json"),
        "instructions, run_code's description and tools, byte for byte"
    );
}

#[test]
fn flag_on_the_helper_is_announced_without_its_secret_and_nothing_else_changes() {
    let dir = tempfile::tempdir().unwrap();
    let on = crate::flags::Flags::load(dir.path(), None, &["secrets.broker".to_owned()]).unwrap();
    assert!(crate::engine::Capabilities::from_flags(&on).service);
    // A sub-agent's flags never announce it.
    assert!(!crate::engine::Capabilities::from_flags(&on.without(Flag::SecretsBroker)).service);
    let before: Value = serde_json::from_str(include_str!("capabilities_off.json")).unwrap();
    let after = engine_view(&on);
    for (before, after) in before
        .as_array()
        .unwrap()
        .iter()
        .zip(after.as_array().unwrap())
    {
        assert_eq!(
            before["tools"], after["tools"],
            "no tool is added or changed"
        );
        let added = format!(" {}", crate::engine::SERVICE_INSTRUCTIONS);
        let text = after["instructions"].as_str().unwrap();
        assert_eq!(text.matches(&added).count(), 1, "said once");
        assert_eq!(text.replacen(&added, "", 1), before["instructions"]);
        assert!(added.contains("termorcharness.service(") && added.contains("never visible"));
        let description = after["toolDescription"].as_str().unwrap();
        assert!(
            description.contains("termorcharness.service(identity, url"),
            "{description}"
        );
        for text in [after["instructions"].as_str().unwrap(), description] {
            assert_eq!(
                crate::engine::termorcharness_beside_sandbox(text),
                Vec::<String>::new()
            );
        }
    }
}
