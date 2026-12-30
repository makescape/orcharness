//! OAuth of remote servers, as OpenCode does it (`packages/core/src/mcp/oauth.ts` and the
//! MCP SDK's `auth`): the server's challenge (`WWW-Authenticate`), discovery by RFC 9728
//! (protected resource metadata) then RFC 8414 or OpenID Connect discovery (or the
//! configured `auth_server_metadata_url`), the client (a static `client_id`, else a Client
//! ID Metadata Document when the authorization server announces it and accepts `none`,
//! else the client an earlier login registered, else dynamic registration), PKCE S256, a
//! random `state`, a loopback callback, the token exchange, and the refresh 30 s before
//! expiry or after a 401.
//!
//! A connection never starts a login ([`Auth`]): without a credential it reaches the
//! server without one, and a 401 the stored credential cannot answer ends in
//! `needs_auth`. A login starts only from [`Login::start`] (`harness_mcp_login`).
//!
//! Where credentials live is the host's choice ([`CredentialStore`]): the machine's vault,
//! under [`credential_reference`]. A token never goes into an error, a listing or the
//! journal; `Debug` never shows one.
//!
//! Every URL of the flow (discovery, metadata, authorization, token and registration
//! endpoints) is `https://`, or `http://` on a loopback host (RFC 8252 §7.3), as the SDK
//! requires of the token endpoint. A refresh rediscovers the authorization server and
//! refuses one whose issuer is not the one that issued the credential, so a token goes
//! nowhere else; the MCP server's own requests carry the access token only to its origin.
use crate::http::{request, Url};
use crate::{off_thread, transport, Failure, OAuthClient, ServerSpec, Tls, TransportKind, Wait};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where the credentials of remote servers live: given by the host (the machine's vault).
/// Implementations never put a value in an error or in `Debug`.
pub trait CredentialStore: Send + Sync + std::fmt::Debug {
    /// Reads the stored credential by reference; absence is distinct from a vault error.
    fn get(&self, reference: &str) -> Result<Option<String>, String>;
    /// Stores the complete serialized credential at its reference, replacing any previous value.
    fn put(&self, reference: &str, value: &str) -> Result<(), String>;
    /// Whether there was one.
    fn remove(&self, reference: &str) -> Result<bool, String>;
    /// Whether there is one. A store that can tell without reading the value does: a keychain may
    /// ask the user before it gives one.
    fn contains(&self, reference: &str) -> Result<bool, String> {
        Ok(self.get(reference)?.is_some())
    }
    /// An unlocked handle to the stable lock file for a credential shared across
    /// processes. An in-memory store can use the default process-local lock.
    fn lock_file(&self, _reference: &str) -> Result<Option<std::fs::File>, String> {
        Ok(None)
    }
}

/// The vault reference of a remote server's credential: `mcp-oauth-` and the first 16
/// hexadecimal digits of SHA-256(scope, NUL, name, NUL, URL). OpenCode keys its
/// `credential` row by name and URL (sha1 there): two names for one URL hold two
/// accounts, and a new URL needs a new login. The scope ([`ServerSpec::credential_scope`])
/// is orcharness's own: a project's server never reads the credential of a user's
/// server of the same name and URL, nor the reverse.
pub fn credential_reference(spec: &ServerSpec) -> String {
    let url = spec.url.as_deref().unwrap_or_default();
    let key = format!("{}\0{}\0{url}", spec.credential_scope, spec.name);
    let digest = Sha256::digest(key.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("mcp-oauth-{hex}")
}

/// Tokens a connection read or received, shared with its hub, which masks each in what
/// the server answers before the token is first sent ([`crate::Hub`]).
pub(crate) type Seen = Arc<Mutex<Vec<String>>>;

fn note(seen: &Seen, values: &[&str]) {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    for value in values {
        if !value.is_empty() && !seen.iter().any(|known| known == value) {
            seen.push((*value).to_owned());
        }
    }
}

/// The one way out of the OAuth code: every text a login or a refresh shows leaves through
/// here (an error of [`Login::start`], each [`LoginState`], the callback's page, the answer
/// to a pasted return URL, a connection's error, so `mcp.status` and the journal). Raw bytes
/// of an answer never reach it: [`fetch`] keeps an HTTP status and a fixed reason, and an
/// authorization server's error is reduced to a standard code ([`oauth_error`]). Then each
/// value of `known` (code, verifier, state, client secret, tokens) is masked, however short,
/// the longest first; masking comes after that reduction, so a secret that equals a
/// standard error code is masked too.
fn shown(text: &str, known: &[String]) -> String {
    let mut values: Vec<&String> = known.iter().filter(|v| !v.is_empty()).collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    values.iter().fold(text.to_owned(), |text, value| {
        text.replace(value.as_str(), crate::redact::MASK)
    })
}

/// Serializes changes made through a store with no cross-process lock.
static CHANGING: Mutex<std::collections::BTreeSet<String>> =
    Mutex::new(std::collections::BTreeSet::new());

/// The right to change one credential, held until dropped.
enum Turn {
    File(std::fs::File),
    InProcess(String),
}

impl Turn {
    /// Waits its turn within `wait`: a stop or the phase's deadline ends the wait.
    fn take(store: &dyn CredentialStore, reference: &str, wait: Wait) -> Result<Self, Failure> {
        wait.left()?;
        let file = store.lock_file(reference).map_err(transport)?;
        loop {
            wait.left()?;
            if let Some(lock) = &file {
                match lock.try_lock() {
                    Ok(()) => return Ok(Self::File(file.expect("file lock exists"))),
                    Err(std::fs::TryLockError::WouldBlock) => {}
                    Err(error) => return Err(transport(error)),
                }
            } else {
                let mut busy = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
                if busy.insert(reference.to_owned()) {
                    return Ok(Self::InProcess(reference.to_owned()));
                }
            }
            #[cfg(test)]
            let _waiting = Waiting::enter(reference);
            wait.pause(Duration::from_millis(20))?;
        }
    }
}

/// Who waits for a [`Turn`], so a test can hold an exchange until the other change is
/// known to wait.
#[cfg(test)]
static WAITING: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(test)]
struct Waiting(String);

#[cfg(test)]
impl Waiting {
    fn enter(reference: &str) -> Self {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        waiting.push(reference.to_owned());
        Self(reference.to_owned())
    }
}

#[cfg(test)]
impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = waiting.iter().position(|r| *r == self.0) {
            waiting.remove(at);
        }
    }
}

/// Whether a change of `reference` waits for its turn.
#[cfg(test)]
pub(crate) fn waits(reference: &str) -> bool {
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|r| r == reference)
}

impl Drop for Turn {
    fn drop(&mut self) {
        match self {
            Self::File(file) => {
                let _ = file.unlock();
            }
            Self::InProcess(reference) => {
                CHANGING
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(reference);
            }
        }
    }
}

/// How long ahead of its expiry an access token is refreshed (OpenCode's `REFRESH_AHEAD`).
pub const REFRESH_AHEAD: Duration = Duration::from_secs(30);
/// How long the challenge (`initialize` without credentials) may take before the login
/// goes on without it.
const CHALLENGE_TIMEOUT: Duration = Duration::from_secs(5);
/// Each step of a login or a refresh (discovery, registration, token exchange).
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// An independent bound for a refresh (discovery and token exchange together).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a login waits for the browser or a pasted return URL.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The callback's path, unless `redirect_uri` names another.
const CALLBACK_PATH: &str = "/callback";
const BODY_LIMIT: usize = 1024 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Where a login found its authorization server and which resource it named.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Discovery {
    authorization_server: String,
    resource: String,
}

/// The authority a credential was obtained from: the metadata's `issuer`, the origin of
/// its token endpoint, and the configured metadata document, if any. A refresh whose
/// discovery finds another one is refused: the refresh token and the client's secret
/// never go elsewhere.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Authority {
    issuer: String,
    token_origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata_url: Option<String>,
}

impl Authority {
    fn of(metadata: &Metadata, configured: Option<&str>) -> Result<Self, Fail> {
        Ok(Self {
            issuer: metadata.issuer.trim_end_matches('/').to_owned(),
            token_origin: token_endpoint(metadata)?.origin().ascii_serialization(),
            metadata_url: configured.map(str::to_owned),
        })
    }
}

/// The client a login registered or was given.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Client {
    client_id: String,
    /// The authority it was registered with (issuer, token endpoint origin, configured
    /// metadata document): its id and secret are never shown to another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authority: Option<Authority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redirect_uris: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_endpoint_auth_method: Option<String>,
}

/// A server's credential as the store keeps it, one JSON value.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Stored {
    server_url: String,
    access: String,
    #[serde(default)]
    refresh: String,
    /// Unix milliseconds; 0: no lifetime given, refreshed after a 401 only.
    #[serde(default)]
    expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    /// Who issued it: a refresh goes to that authority only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authority: Option<Authority>,
    /// `None` when the configuration names the metadata document (read at each refresh).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery: Option<Discovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client: Option<Client>,
}

impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Stored(***)")
    }
}

fn load(store: &dyn CredentialStore, reference: &str, url: &str) -> Result<Option<Stored>, String> {
    let Some(text) = store.get(reference)? else {
        return Ok(None);
    };
    // A value this version cannot read, or for another URL, is no credential.
    Ok(serde_json::from_str::<Stored>(&text)
        .ok()
        .filter(|stored| stored.server_url == url && !stored.access.is_empty()))
}

fn save(store: &dyn CredentialStore, reference: &str, stored: &Stored) -> Result<(), String> {
    let text = serde_json::to_string(stored).map_err(|e| e.to_string())?;
    store.put(reference, &text)
}

/// The digest of the access token stored for `reference`: a `needs_auth` server tries
/// again once it changed (a login).
pub(crate) fn credential_digest(
    store: &dyn CredentialStore,
    reference: &str,
    url: &str,
) -> Option<[u8; 32]> {
    let stored = load(store, reference, url).ok()??;
    Some(Sha256::digest(stored.access.as_bytes()).into())
}

/// Why an OAuth step failed.
#[derive(Debug)]
enum Fail {
    /// The authorization server refused the refresh token or the client: only a new
    /// login helps.
    Rejected(String),
    /// Discovery named another issuer than the one of the credential.
    IssuerChanged(String),
    Failed(String),
    Interrupted,
}

impl Fail {
    fn message(self) -> String {
        match self {
            Fail::Rejected(m) | Fail::IssuerChanged(m) | Fail::Failed(m) => m,
            Fail::Interrupted => crate::INTERRUPTED.to_owned(),
        }
    }
}

impl From<Failure> for Fail {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Interrupted => Fail::Interrupted,
            other => Fail::Failed(other.message()),
        }
    }
}

/// Whether `host` is a loopback name or address.
pub(crate) fn loopback(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `text` as a URL of the flow: `https://`, or `http://` on a loopback host. The reason
/// never quotes the URL.
fn secure(text: &str, what: &str) -> Result<url::Url, Fail> {
    let url = url::Url::parse(text).map_err(|_| Fail::Failed(format!("{what}: invalid URL")))?;
    let host = url.host_str().unwrap_or_default();
    let fine = match url.scheme() {
        "https" => true,
        "http" => loopback(host),
        _ => false,
    };
    if !fine || !url.username().is_empty() || url.password().is_some() {
        return Err(Fail::Failed(format!(
            "{what}: https:// required (http:// only on loopback)"
        )));
    }
    Ok(url)
}

/// One HTTP answer of the flow.
struct Fetched {
    status: u16,
    challenge: Option<String>,
    body: String,
}

/// One request of the flow, within `wait`, on a thread of its own as every MCP exchange.
fn fetch(
    url: &url::Url,
    method: &'static str,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    tls: &Tls,
    wait: Wait,
) -> Result<Fetched, Fail> {
    let target = Url::parse(url.as_str()).map_err(Fail::Failed)?;
    let tls = tls.clone();
    off_thread(wait, move |hangup, left| {
        let sent: Vec<(&str, &str)> = headers
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        let response = request(&target, method, &sent, body.as_deref(), left, &tls, hangup)
            .map_err(transport)?;
        let status = response.status;
        let challenge = response.header("www-authenticate").map(str::to_owned);
        let body = response.text(BODY_LIMIT).map_err(transport)?;
        Ok(Fetched {
            status,
            challenge,
            body,
        })
    })
    // A transport or parse error may quote the answer's bytes (an echoed code or secret):
    // only a fixed reason leaves; an HTTP status is read from `Fetched` by each step.
    .map_err(|failure| match failure {
        Failure::Interrupted => Fail::Interrupted,
        _ => Fail::Failed(UNREADABLE.into()),
    })
}

/// Why an OAuth request failed without an HTTP status to show.
const UNREADABLE: &str = "OAuth server unreachable or HTTP answer unreadable";

fn get_json(url: &url::Url, tls: &Tls, wait: Wait) -> Result<(u16, Option<Value>), Fail> {
    let headers = vec![("Accept".to_owned(), "application/json".to_owned())];
    let fetched = fetch(url, "GET", headers, None, tls, wait)?;
    Ok((fetched.status, serde_json::from_str(&fetched.body).ok()))
}

/// `resource_metadata` and `scope` of a `WWW-Authenticate: Bearer …` challenge.
pub(crate) fn challenge_params(header: &str) -> (Option<String>, Option<String>) {
    let (scheme, rest) = header.trim().split_once(' ').unwrap_or((header, ""));
    if !matches!(scheme.to_ascii_lowercase().as_str(), "bearer" | "dpop") {
        return (None, None);
    }
    let field = |name: &str| {
        let at = rest.find(&format!("{name}="))?;
        let value = &rest[at + name.len() + 1..];
        match value.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().map(str::to_owned),
            None => value
                .split([',', ' '])
                .next()
                .map(str::to_owned)
                .filter(|v| !v.is_empty()),
        }
    };
    (field("resource_metadata"), field("scope"))
}

/// Authorization server metadata (RFC 8414, or OpenID Connect discovery).
#[derive(Clone, Deserialize)]
struct Metadata {
    issuer: String,
    #[serde(default)]
    authorization_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint: Option<String>,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    response_types_supported: Vec<String>,
    #[serde(default)]
    code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    client_id_metadata_document_supported: bool,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

/// Protected resource metadata (RFC 9728).
#[derive(Deserialize)]
struct Resource {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
}

/// What discovery found.
struct Discovered {
    authorization_server: String,
    metadata: Metadata,
    /// The resource indicator (RFC 8707) sent with every request.
    resource: String,
    resource_scopes: Option<Vec<String>>,
    /// Read from `auth_server_metadata_url`.
    configured: bool,
}

fn same_issuer(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// RFC 8414 then OpenID Connect discovery for `issuer`, its `issuer` checked against it
/// (RFC 8414 §3.3; a trailing slash forgiven, as OpenCode does).
fn authorization_metadata(issuer: &str, tls: &Tls, wait: Wait) -> Result<Metadata, Fail> {
    let base = secure(issuer, "authorization server")?;
    let path = base.path().trim_end_matches('/').to_owned();
    let origin = base.origin().ascii_serialization();
    let candidates = match path.is_empty() {
        true => vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ],
        false => vec![
            format!("{origin}/.well-known/oauth-authorization-server{path}"),
            format!("{origin}/.well-known/openid-configuration{path}"),
            format!("{origin}{path}/.well-known/openid-configuration"),
        ],
    };
    for candidate in candidates {
        let url = secure(&candidate, "OAuth metadata")?;
        let (status, body) = get_json(&url, tls, wait)?;
        if !(200..300).contains(&status) {
            if status < 500 || status == 502 {
                continue;
            }
            return Err(Fail::Failed(format!(
                "authorization server metadata: HTTP {status}"
            )));
        }
        let metadata: Metadata = body
            .and_then(|body| serde_json::from_value(body).ok())
            .ok_or_else(|| Fail::Failed("authorization server metadata unreadable".into()))?;
        if !same_issuer(&metadata.issuer, issuer) {
            return Err(Fail::IssuerChanged(
                "metadata refused: their issuer is not the announced authorization server".into(),
            ));
        }
        return Ok(metadata);
    }
    Err(Fail::Failed(
        "authorization server metadata not found (RFC 8414, OpenID Connect)".into(),
    ))
}

/// RFC 9728's document for `server`: at `metadata` when the challenge named it, else at
/// its well-known path, then at the origin's.
fn protected_resource(
    server: &url::Url,
    metadata: Option<&str>,
    tls: &Tls,
    wait: Wait,
) -> Result<Option<Resource>, Fail> {
    let origin = server.origin().ascii_serialization();
    let path = server.path().trim_end_matches('/').to_owned();
    let candidates = match metadata {
        Some(url) => vec![url.to_owned()],
        None if path.is_empty() => vec![format!("{origin}/.well-known/oauth-protected-resource")],
        None => vec![
            format!("{origin}/.well-known/oauth-protected-resource{path}"),
            format!("{origin}/.well-known/oauth-protected-resource"),
        ],
    };
    for candidate in candidates {
        let url = secure(&candidate, "resource metadata")?;
        let (status, body) = get_json(&url, tls, wait)?;
        if (200..300).contains(&status) {
            return Ok(body.and_then(|body| serde_json::from_value(body).ok()));
        }
    }
    Ok(None)
}

/// Whether `resource` covers `server`: same origin, and the server's path under its own.
fn covers(resource: &url::Url, server: &url::Url) -> bool {
    let dir = |path: &str| format!("{}/", path.trim_end_matches('/'));
    resource.origin() == server.origin() && dir(server.path()).starts_with(&dir(resource.path()))
}

/// The server's URL without its fragment: the default resource indicator.
fn identity(server: &url::Url) -> String {
    let mut url = server.clone();
    url.set_fragment(None);
    url.to_string()
}

fn discover(
    server_url: &str,
    challenge: Option<&str>,
    configured: Option<&str>,
    tls: &Tls,
    wait: Wait,
) -> Result<Discovered, Fail> {
    let server = secure(server_url, "MCP server (OAuth discovery)")?;
    if let Some(configured) = configured {
        let url = secure(configured, "auth_server_metadata_url")?;
        let (status, body) = get_json(&url, tls, wait)?;
        if !(200..300).contains(&status) {
            return Err(Fail::Failed(format!(
                "auth_server_metadata_url: HTTP {status}"
            )));
        }
        let metadata: Metadata = body
            .and_then(|body| serde_json::from_value(body).ok())
            .ok_or_else(|| Fail::Failed("auth_server_metadata_url: unreadable document".into()))?;
        secure(&metadata.issuer, "issuer")?;
        return Ok(Discovered {
            authorization_server: metadata.issuer.clone(),
            metadata,
            resource: identity(&server),
            resource_scopes: None,
            configured: true,
        });
    }
    let resource = protected_resource(&server, challenge, tls, wait)?;
    let authorization_server = resource
        .as_ref()
        .and_then(|r| r.authorization_servers.first().cloned())
        .unwrap_or_else(|| format!("{}/", server.origin().ascii_serialization()));
    let metadata = authorization_metadata(&authorization_server, tls, wait)?;
    let selected = match resource.as_ref().and_then(|r| r.resource.as_deref()) {
        Some(declared) => {
            let declared_url = secure(declared, "protected resource")?;
            if !covers(&declared_url, &server) {
                return Err(Fail::Failed(
                    "the announced protected resource does not cover the server URL".into(),
                ));
            }
            declared.to_owned()
        }
        None => identity(&server),
    };
    Ok(Discovered {
        authorization_server,
        metadata,
        resource: selected,
        resource_scopes: resource.and_then(|r| r.scopes_supported),
        configured: false,
    })
}

/// The token endpoint of `metadata`.
fn token_endpoint(metadata: &Metadata) -> Result<url::Url, Fail> {
    let endpoint = metadata.token_endpoint.as_deref().ok_or_else(|| {
        Fail::Failed("the authorization server announces no token_endpoint".into())
    })?;
    secure(endpoint, "token_endpoint")
}

/// The client authentication the SDK picks: `client_secret_basic`, then
/// `client_secret_post` when there is a secret, else `none`.
fn client_auth(client: &Client, supported: &[String]) -> &'static str {
    let secret = client.client_secret.is_some();
    if let Some(method) = client.token_endpoint_auth_method.as_deref() {
        let known = ["client_secret_basic", "client_secret_post", "none"];
        if let Some(found) = known.iter().find(|k| **k == method) {
            if supported.is_empty() || supported.iter().any(|s| s == method) {
                return found;
            }
        }
    }
    match (secret, supported.is_empty()) {
        (true, true) => "client_secret_basic",
        (false, true) => "none",
        (true, false) if supported.iter().any(|s| s == "client_secret_basic") => {
            "client_secret_basic"
        }
        (true, false) if supported.iter().any(|s| s == "client_secret_post") => {
            "client_secret_post"
        }
        (_, false) if supported.iter().any(|s| s == "none") => "none",
        (true, false) => "client_secret_post",
        (false, false) => "none",
    }
}

/// A token answer.
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

/// One request to the token endpoint. A refusal names only its OAuth error code: its
/// description may quote anything.
fn token_request(
    metadata: &Metadata,
    client: &Client,
    mut form: Vec<(&str, String)>,
    tls: &Tls,
    wait: Wait,
) -> Result<Tokens, Fail> {
    let endpoint = token_endpoint(metadata)?;
    let supported = metadata
        .token_endpoint_auth_methods_supported
        .clone()
        .unwrap_or_default();
    let mut headers = vec![
        (
            "Content-Type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        ),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    match client_auth(client, &supported) {
        "client_secret_basic" => {
            let pair = format!(
                "{}:{}",
                client.client_id,
                client.client_secret.as_deref().unwrap_or_default()
            );
            headers.push((
                "Authorization".into(),
                format!("Basic {}", STANDARD.encode(pair)),
            ));
        }
        "client_secret_post" => {
            form.push(("client_id", client.client_id.clone()));
            if let Some(secret) = &client.client_secret {
                form.push(("client_secret", secret.clone()));
            }
        }
        _ => form.push(("client_id", client.client_id.clone())),
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    let fetched = fetch(
        &endpoint,
        "POST",
        headers,
        Some(body.into_bytes()),
        tls,
        wait,
    )
    .map_err(|e| match e {
        Fail::Failed(why) => Fail::Failed(format!("token_endpoint: {why}")),
        other => other,
    })?;
    if fetched.status == 429 || fetched.status >= 500 {
        return Err(Fail::Failed(format!(
            "token_endpoint: HTTP {}",
            fetched.status
        )));
    }
    let value: Option<Value> = serde_json::from_str(&fetched.body).ok();
    if !(200..300).contains(&fetched.status) {
        let code = oauth_error(
            value
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
        .to_owned();
        let message = format!("token_endpoint: HTTP {} ({code})", fetched.status);
        return Err(
            match ["invalid_grant", "invalid_client", "unauthorized_client"]
                .contains(&code.as_str())
            {
                true => Fail::Rejected(message),
                false => Fail::Failed(message),
            },
        );
    }
    value
        .and_then(|v| serde_json::from_value::<Tokens>(v).ok())
        .filter(|t| !t.access_token.is_empty())
        .ok_or_else(|| Fail::Failed("token_endpoint: answer without access_token".into()))
}

/// The client of a configuration's static `client_id`.
fn static_client(config: &OAuthClient) -> Option<Client> {
    config.client_id.as_ref().map(|id| Client {
        client_id: id.clone(),
        authority: None,
        client_secret: config.client_secret.clone(),
        redirect_uris: None,
        token_endpoint_auth_method: None,
    })
}

/// Why a stored credential is not used for a refresh: another authority than its own.
const OTHER_AUTHORITY: &str = "the authorization server (issuer, token endpoint or metadata document) is no longer the one that issued the connection: sign in again (harness_mcp_login)";

/// A refresh: the stored discovery's server (or the configured document, or discovery
/// again), its authority the credential's, then `grant_type=refresh_token`. Each token
/// received is in `seen` before anything else is done with it.
fn refresh(
    config: &OAuthClient,
    current: &Stored,
    challenge: Option<&str>,
    tls: &Tls,
    wait: Wait,
    seen: &Seen,
) -> Result<Stored, Fail> {
    let client = static_client(config)
        .or_else(|| current.client.clone())
        .ok_or_else(|| Fail::Rejected("no OAuth client registered".into()))?;
    let authority = current
        .authority
        .clone()
        .ok_or_else(|| Fail::IssuerChanged(OTHER_AUTHORITY.into()))?;
    // A configured metadata document that is not the one of the login: nothing is asked.
    if authority.metadata_url != config.auth_server_metadata_url {
        return Err(Fail::IssuerChanged(OTHER_AUTHORITY.into()));
    }
    let (metadata, discovery, configured) =
        match (&config.auth_server_metadata_url, &current.discovery) {
            (Some(_), _) | (None, None) => {
                let found = discover(
                    &current.server_url,
                    challenge,
                    config.auth_server_metadata_url.as_deref(),
                    tls,
                    wait,
                )?;
                let discovery = Discovery {
                    authorization_server: found.authorization_server.clone(),
                    resource: found.resource.clone(),
                };
                (found.metadata, discovery, found.configured)
            }
            (None, Some(saved)) => (
                authorization_metadata(&saved.authorization_server, tls, wait)?,
                saved.clone(),
                false,
            ),
        };
    let found = Authority::of(&metadata, config.auth_server_metadata_url.as_deref())?;
    if found != authority {
        return Err(Fail::IssuerChanged(OTHER_AUTHORITY.into()));
    }
    let scope = current.scope.clone().or_else(|| config.scope.clone());
    let mut form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", current.refresh.clone()),
        ("resource", discovery.resource.clone()),
    ];
    if let Some(scope) = &scope {
        form.push(("scope", scope.clone()));
    }
    // Discovery can still stop. After committing to the POST, the provider may
    // rotate the token, so read its answer within the independent deadline.
    wait.left()?;
    let never = || false;
    let exchange = Wait {
        stop: &never,
        ..wait
    };
    let tokens = token_request(&metadata, &client, form, tls, exchange)?;
    note(
        seen,
        &[
            &tokens.access_token,
            tokens.refresh_token.as_deref().unwrap_or_default(),
        ],
    );
    Ok(Stored {
        server_url: current.server_url.clone(),
        access: tokens.access_token,
        refresh: tokens
            .refresh_token
            .unwrap_or_else(|| current.refresh.clone()),
        expires: tokens.expires_in.map_or(0, |s| now_ms() + s * 1000),
        scope: tokens.scope.or(scope),
        authority: Some(authority),
        discovery: (!configured).then_some(discovery),
        client: current.client.clone(),
    })
}

/// OAuth state shared by reconnects to a server in the same hub.
#[derive(Clone, Default)]
pub(crate) struct AuthState {
    pub(crate) seen: Seen,
    pending: Arc<Mutex<Option<(Stored, Stored)>>>,
}

/// The bearer token of one remote server's connection: read from the store at each
/// request, refreshed ahead of its expiry or after a 401, never by a new login.
#[derive(Clone)]
pub(crate) struct Auth {
    store: Arc<dyn CredentialStore>,
    reference: String,
    server_url: String,
    config: OAuthClient,
    tls: Tls,
    state: AuthState,
    /// The token last sent: a 401 refreshes only while the store still holds it.
    presented: Option<String>,
    /// A refresh token rejected ahead of expiry, not tried again until a 401 decides.
    spent: Option<String>,
}

impl Auth {
    /// `None` for a stdio server, `oauth: false`, or no store: then a 401 is `needs_auth`.
    pub(crate) fn of(
        spec: &ServerSpec,
        store: Option<&Arc<dyn CredentialStore>>,
        tls: &Tls,
        state: AuthState,
    ) -> Option<Self> {
        if spec.transport == TransportKind::Stdio || spec.oauth == Some(crate::OAuth::Off) {
            return None;
        }
        let url = spec.url.clone()?;
        let config = match &spec.oauth {
            Some(crate::OAuth::Client(client)) => client.clone(),
            _ => OAuthClient::default(),
        };
        note(
            &state.seen,
            &[config.client_secret.as_deref().unwrap_or_default()],
        );
        Some(Self {
            store: store?.clone(),
            reference: credential_reference(spec),
            server_url: url,
            config,
            tls: tls.clone(),
            state,
            presented: None,
            spent: None,
        })
    }

    /// The stored credential, its tokens and its client's secret known to the masks.
    fn stored(&self) -> Result<Option<Stored>, Failure> {
        let stored = load(&*self.store, &self.reference, &self.server_url)
            .map_err(|e| transport(format!("credentials vault unreadable: {e}")))?;
        if let Some(stored) = &stored {
            let secret = stored
                .client
                .as_ref()
                .and_then(|c| c.client_secret.as_deref());
            note(
                &self.state.seen,
                &[&stored.access, &stored.refresh, secret.unwrap_or_default()],
            );
        }
        Ok(stored)
    }

    /// Rechecks the vault under a turn, retrying any save that failed earlier.
    fn latest(&self) -> Result<Option<Stored>, Failure> {
        let mut pending = self.state.pending.lock().unwrap_or_else(|e| e.into_inner());
        let stored = self.stored();
        let Some((previous, fresh)) = &*pending else {
            return stored;
        };
        match stored {
            Ok(Some(ref value)) if value == previous => {
                let fresh = fresh.clone();
                if save(&*self.store, &self.reference, &fresh).is_ok() {
                    *pending = None;
                }
                Ok(Some(fresh))
            }
            Err(_) => Ok(Some(fresh.clone())),
            other => {
                // A logout or a new credential supersedes the pending one.
                *pending = None;
                other
            }
        }
    }

    /// The caller can stop waiting, but the worker holds the turn until it has read
    /// and stored a rotation. The hub retains a fresh credential if the vault balks.
    fn exchange(
        &self,
        current: &Stored,
        challenge: Option<String>,
        turn: Turn,
        wait: Wait,
    ) -> Result<Result<Stored, Fail>, Failure> {
        wait.left()?;
        let auth = self.clone();
        let current = current.clone();
        let (done, reply) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = cancelled.clone();
        std::thread::spawn(move || {
            let _turn = turn;
            let stopped = || cancellation.load(Ordering::SeqCst);
            let refreshed = refresh(
                &auth.config,
                &current,
                challenge.as_deref(),
                &auth.tls,
                Wait::new(REFRESH_TIMEOUT, &stopped),
                &auth.state.seen,
            );
            let result = match refreshed {
                Ok(fresh) => auth.store_refresh(current, fresh).map(Ok),
                Err(error) => Ok(Err(error)),
            };
            let _ = done.send(result);
        });
        match wait.next(&reply) {
            Ok(Some(result)) => result,
            Ok(None) => Err(transport("OAuth refresh worker lost")),
            Err(error) => {
                cancelled.store(true, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    fn store_refresh(&self, previous: Stored, fresh: Stored) -> Result<Stored, Failure> {
        let mut pending = self.state.pending.lock().unwrap_or_else(|e| e.into_inner());
        let before = match &*pending {
            Some((durable, local)) if *local == previous => durable,
            _ => &previous,
        };
        match self.stored() {
            Ok(Some(ref latest)) if latest == before => {
                if save(&*self.store, &self.reference, &fresh).is_ok() {
                    *pending = None;
                    return Ok(fresh);
                }
            }
            Ok(Some(latest)) => {
                *pending = None;
                return Ok(latest);
            }
            Ok(None) => {
                *pending = None;
                return Err(Failure::NeedsAuth(REMOVED.into()));
            }
            Err(_) => {}
        }
        *pending = Some((before.clone(), fresh.clone()));
        Ok(fresh)
    }

    /// `stored` is sent only while its authority is still the configured one: the
    /// metadata document the configuration names now is the one of its login.
    fn bound(&self, stored: &Stored) -> Result<(), Failure> {
        match &stored.authority {
            Some(authority) if authority.metadata_url == self.config.auth_server_metadata_url => {
                Ok(())
            }
            _ => Err(Failure::NeedsAuth(OTHER_AUTHORITY.into())),
        }
    }

    /// A failure of this credential as it leaves ([`shown`]): every token read or received
    /// and the client's secret masked.
    fn leaving(&self, failure: Failure) -> Failure {
        let known = self
            .state
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match failure {
            Failure::NeedsAuth(m) => Failure::NeedsAuth(shown(&m, &known)),
            Failure::Transport(m) => Failure::Transport(shown(&m, &known)),
            Failure::Timeout(m) => Failure::Timeout(shown(&m, &known)),
            other => other,
        }
    }

    /// [`Auth::current`], its failure through [`Auth::leaving`].
    pub(crate) fn token(&mut self, wait: Wait) -> Result<Option<String>, Failure> {
        let token = self.current(wait);
        token.map_err(|failure| self.leaving(failure))
    }

    /// [`Auth::refreshed`], its failure through [`Auth::leaving`].
    pub(crate) fn unauthorized(
        &mut self,
        challenge: Option<&str>,
        wait: Wait,
    ) -> Result<(), Failure> {
        let refreshed = self.refreshed(challenge, wait);
        refreshed.map_err(|failure| self.leaving(failure))
    }

    /// The access token to send, refreshed first when it expires within
    /// [`REFRESH_AHEAD`]. A refresh that fails there for now (network, HTTP 5xx or 429,
    /// an unreadable answer) or is refused (`invalid_grant`...) still sends the current
    /// one, valid for up to 30 s, and a 401 then decides; another authority is
    /// `needs_auth` and its token is never sent.
    fn current(&mut self, wait: Wait) -> Result<Option<String>, Failure> {
        let pending = self
            .state
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let current = if pending {
            let _turn = Turn::take(&*self.store, &self.reference, wait)?;
            self.latest()?
        } else {
            self.stored()?
        };
        let Some(current) = current else {
            self.presented = None;
            return Ok(None);
        };
        let due = |stored: &Stored| {
            stored.expires != 0
                && stored.expires <= now_ms() + REFRESH_AHEAD.as_millis() as u64
                && !stored.refresh.is_empty()
                && self.spent.as_deref() != Some(stored.refresh.as_str())
                && (stored.discovery.is_some() || self.config.auth_server_metadata_url.is_some())
        };
        let value = match due(&current) {
            false => current,
            true => {
                let turn = Turn::take(&*self.store, &self.reference, wait)?;
                // Another connection may have refreshed it while this one waited.
                match self.latest()? {
                    None => {
                        self.presented = None;
                        return Ok(None);
                    }
                    Some(latest) if !due(&latest) || latest != current => latest,
                    Some(latest) => match self.exchange(&latest, None, turn, wait)? {
                        Ok(fresh) => fresh,
                        Err(Fail::Interrupted) => return Err(Failure::Interrupted),
                        Err(Fail::IssuerChanged(why)) => {
                            self.presented = None;
                            return Err(Failure::NeedsAuth(why));
                        }
                        Err(Fail::Rejected(_)) => {
                            self.spent = Some(latest.refresh.clone());
                            latest
                        }
                        Err(Fail::Failed(_)) => latest,
                    },
                }
            }
        };
        if let Err(refused) = self.bound(&value) {
            self.presented = None;
            return Err(refused);
        }
        self.presented = Some(value.access.clone());
        Ok(self.presented.clone())
    }

    /// The server refused the token sent: refresh it, unless another connection did
    /// already. `Ok`: send again. A refused refresh removes the credential (if it is
    /// still the one refused) and ends in `needs_auth`; a failure for now keeps it.
    fn refreshed(&mut self, challenge: Option<&str>, wait: Wait) -> Result<(), Failure> {
        let refused = |why: &str| Failure::NeedsAuth(why.to_owned());
        const ASK: &str = "the server asks for an OAuth sign-in (HTTP 401): start it from the application (harness_mcp_login)";
        let turn = Turn::take(&*self.store, &self.reference, wait)?;
        let Some(current) = self.latest()? else {
            return Err(refused(ASK));
        };
        if self.presented.as_deref() != Some(current.access.as_str()) {
            return Ok(());
        }
        if current.refresh.is_empty() {
            return Err(refused(ASK));
        }
        let metadata_url = challenge.and_then(|c| challenge_params(c).0);
        match self.exchange(&current, metadata_url, turn, wait)? {
            Ok(_) => Ok(()),
            Err(Fail::Rejected(_)) => {
                let _turn = Turn::take(&*self.store, &self.reference, wait)?;
                match self.latest()? {
                    Some(latest) if latest != current => return Ok(()),
                    Some(_) => {
                        let _ = self.store.remove(&self.reference);
                    }
                    None => {}
                }
                Err(refused(ASK))
            }
            Err(Fail::IssuerChanged(why)) => Err(refused(&why)),
            Err(Fail::Interrupted) => Err(Failure::Interrupted),
            Err(Fail::Failed(why)) => Err(transport(format!(
                "cannot refresh the OAuth token for now: {why}"
            ))),
        }
    }
}

/// Why a refresh's result is not stored: the credential was removed meanwhile.
const REMOVED: &str = "the OAuth credentials of this server were removed during their refresh: sign in again (harness_mcp_login)";

/// How long a logout waits for a refresh or a login completion of the same credential.
const LOGOUT_WAIT: Duration = Duration::from_secs(60);

/// Whether a credential of `spec` is kept. The service is not asked: a credential it no longer
/// accepts is only known at the next call.
pub fn signed_in(store: &dyn CredentialStore, spec: &ServerSpec) -> Result<bool, String> {
    store.contains(&credential_reference(spec))
}

/// Removes the stored credential of `spec`, after any change of it under way; whether
/// there was one.
pub fn logout(store: &dyn CredentialStore, spec: &ServerSpec) -> Result<bool, String> {
    if spec.url.is_none() {
        return Err("a stdio server has no OAuth sign-in".into());
    }
    let reference = credential_reference(spec);
    let never = || false;
    let _turn = Turn::take(store, &reference, Wait::new(LOGOUT_WAIT, &never)).map_err(|_| {
        "a refresh of these credentials is running: try again in a moment".to_owned()
    })?;
    store.remove(&reference)
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    crate::tls::provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| "system randomness unavailable".to_owned())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Where a login stands, for `harness_mcp_login_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LoginState {
    /// The URL is to open; the callback or a pasted return URL ends it.
    Waiting,
    /// The credential exchange completed and the vault saved the resulting credential.
    Done,
    /// The login ended without saving a credential.
    Failed {
        /// Redacted reason the login ended.
        error: String,
    },
}

/// What a login needs beside the server.
#[derive(Debug, Clone)]
pub struct LoginOptions {
    /// The Client ID Metadata Document orcharness publishes, if any: used as the
    /// `client_id` of an authorization server that announces the support and accepts
    /// public clients, when no `client_id` or `redirect_uri` is configured.
    pub client_metadata_url: Option<String>,
    /// How long the login waits for its callback ([`LOGIN_TIMEOUT`]).
    pub timeout: Duration,
}

impl Default for LoginOptions {
    fn default() -> Self {
        Self {
            client_metadata_url: None,
            timeout: LOGIN_TIMEOUT,
        }
    }
}

/// A return URL pasted by the user, and where to say whether it was taken.
type Pasted = (String, mpsc::Sender<Result<(), String>>);

/// One login under way: the URL to open, and a thread waiting for the browser's return
/// on a loopback port, or for a pasted return URL, at most [`LoginOptions::timeout`].
/// Dropped, it ends (its port closed).
pub struct Login {
    url: String,
    redirect: String,
    state: Arc<Mutex<LoginState>>,
    paste: mpsc::Sender<Pasted>,
    cancel: Arc<AtomicBool>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Login({:?})", self.state())
    }
}

/// How the login's client was chosen, in OpenCode's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Registration {
    /// Uses the client ID from the server declaration.
    Static,
    /// Uses the published client metadata document as the client ID.
    Document,
    /// Uses a previous registration whose redirect URIs still match.
    Reused,
    /// Registered a new client with the authorization server.
    Registered,
}

/// Everything the callback thread needs to finish the login.
struct Pending {
    store: Arc<dyn CredentialStore>,
    reference: String,
    server_url: String,
    tls: Tls,
    metadata: Metadata,
    discovery: Option<Discovery>,
    client: Client,
    verifier: String,
    state: String,
    /// The registered redirect URIs: the one the browser came back to is repeated.
    registered: Vec<String>,
    path: String,
    scope: Option<String>,
    resource: String,
    authority: Authority,
    /// Every value of this login to mask in what it shows ([`shown`]): the secrets it
    /// started with, its verifier and state, then each code and token it receives.
    known: Mutex<Vec<String>>,
}

impl Pending {
    fn note(&self, value: &str) {
        self.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(value.to_owned());
    }

    /// `text` as it leaves the login ([`shown`]).
    fn shown(&self, text: &str) -> String {
        shown(text, &self.known.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// A configured `redirect_uri` the callback can receive: `http://127.0.0.1:<port>/…` or
/// `http://localhost:<port>/…`, its port written and, with `callback_port`, the same one
/// (the callback listens on 127.0.0.1 only). Its port and path, or `None` without one.
pub fn check_redirect(config: &OAuthClient) -> Result<Option<(u16, String)>, String> {
    let Some(uri) = &config.redirect_uri else {
        return Ok(None);
    };
    let refused = || {
        "oauth.redirect_uri must be http://127.0.0.1:<port>/<path> or http://localhost:<port>/<path>: the callback only listens on loopback, on 127.0.0.1".to_owned()
    };
    let url = url::Url::parse(uri).map_err(|_| "invalid oauth.redirect_uri".to_owned())?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "http"
        || !matches!(host, "127.0.0.1" | "localhost")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(refused());
    }
    // `url` drops a port that is the scheme's default: one written as `:80` counts too.
    let written = uri.contains(&format!("{host}:"));
    let port = url
        .port_or_known_default()
        .filter(|_| written)
        .ok_or_else(|| {
            "oauth.redirect_uri must spell out its port (http://127.0.0.1:<port>/…)".to_owned()
        })?;
    if let Some(callback) = config.callback_port.filter(|c| *c != port) {
        return Err(format!(
            "oauth.callback_port ({callback}) contradicts the port of oauth.redirect_uri ({port})"
        ));
    }
    Ok(Some((port, url.path().to_owned())))
}

impl Login {
    /// Starts a login for `spec`: binds the callback, asks the server for its challenge,
    /// discovers its authorization server, picks or registers the client, and builds the
    /// authorization URL. Never opens a browser: the client shows or opens the URL.
    pub fn start(
        spec: &ServerSpec,
        store: Arc<dyn CredentialStore>,
        tls: Tls,
        options: LoginOptions,
    ) -> Result<(Self, Registration), String> {
        Self::start_for_connection(spec, store, tls, options, None)
    }

    /// Starts a login that ends when its client reports disconnection.
    pub fn start_for_connection(
        spec: &ServerSpec,
        store: Arc<dyn CredentialStore>,
        tls: Tls,
        options: LoginOptions,
        disconnected: Option<Arc<AtomicBool>>,
    ) -> Result<(Self, Registration), String> {
        // The secrets this login starts with: the configured one, the earlier credential's.
        let mut known = Vec::new();
        if let Some(crate::OAuth::Client(client)) = &spec.oauth {
            known.extend(client.client_secret.clone());
        }
        if let Some(Ok(Some(earlier))) = spec
            .url
            .as_deref()
            .map(|url| load(&*store, &credential_reference(spec), url))
        {
            known.extend([earlier.access, earlier.refresh]);
            known.extend(earlier.client.and_then(|c| c.client_secret));
        }
        Self::begin(spec, store, tls, options, disconnected, known.clone())
            .map_err(|e| shown(&e, &known))
    }

    /// [`Login::start`] before its error leaves.
    fn begin(
        spec: &ServerSpec,
        store: Arc<dyn CredentialStore>,
        tls: Tls,
        options: LoginOptions,
        disconnected: Option<Arc<AtomicBool>>,
        mut known: Vec<String>,
    ) -> Result<(Self, Registration), String> {
        let name = &spec.name;
        let server_url = match (&spec.transport, &spec.url) {
            (TransportKind::Stdio, _) | (_, None) => {
                return Err(format!("{name}: a stdio server has no OAuth sign-in"))
            }
            (_, Some(url)) => url.clone(),
        };
        let config = match &spec.oauth {
            Some(crate::OAuth::Off) => {
                return Err(format!(
                    "{name}: OAuth is off for this server (oauth: false)"
                ))
            }
            Some(crate::OAuth::Client(client)) => client.clone(),
            None => OAuthClient::default(),
        };
        let reference = credential_reference(spec);
        let previous = load(&*store, &reference, &server_url)
            .ok()
            .flatten()
            .and_then(|stored| stored.client);
        let client_closed = || {
            disconnected
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
        };
        let step = |limit: Duration| Wait::new(limit, &client_closed);
        step(STEP_TIMEOUT).left().map_err(Failure::message)?;

        // The callback: callback_port, else redirect_uri's port, else the port the
        // earlier client was registered with, else any; on 127.0.0.1 only.
        let configured_redirect = check_redirect(&config).map_err(|e| format!("{name}: {e}"))?;
        let path = configured_redirect
            .as_ref()
            .map_or(CALLBACK_PATH.to_owned(), |(_, path)| path.clone());
        let pinned = config
            .callback_port
            .or_else(|| configured_redirect.as_ref().map(|(port, _)| *port));
        let reusable = match pinned {
            Some(_) => None,
            None => previous
                .as_ref()
                .and_then(|client| registered_port(client, &path)),
        };
        let listener = match TcpListener::bind(("127.0.0.1", pinned.or(reusable).unwrap_or(0))) {
            Ok(listener) => listener,
            Err(_) if pinned.is_none() && reusable.is_some() => TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| format!("{name}: OAuth callback: {e}"))?,
            Err(e) => return Err(format!("{name}: OAuth callback port unavailable: {e}")),
        };
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        if pinned.is_some_and(|pinned| pinned != port) {
            return Err(format!(
                "{name}: the OAuth callback does not listen on the requested port"
            ));
        }
        let loopback_uri = |host: &str| format!("http://{host}:{port}{path}");
        let registered = match &config.redirect_uri {
            Some(uri) => vec![uri.clone()],
            None => vec![loopback_uri("127.0.0.1"), loopback_uri("localhost")],
        };

        // The challenge: an `initialize` without credentials, 5 s at most.
        let challenge = challenge_of(spec, &tls, step(CHALLENGE_TIMEOUT));
        let (metadata_url, challenge_scope) = challenge
            .as_deref()
            .map(challenge_params)
            .unwrap_or_default();
        let found = discover(
            &server_url,
            metadata_url.as_deref(),
            config.auth_server_metadata_url.as_deref(),
            &tls,
            step(STEP_TIMEOUT),
        )
        .map_err(|e| format!("{name}: OAuth discovery: {}", e.message()))?;
        let metadata = found.metadata.clone();
        let authority = Authority::of(&metadata, config.auth_server_metadata_url.as_deref())
            .map_err(|e| format!("{name}: {}", e.message()))?;
        let authorization = metadata.authorization_endpoint.as_deref().ok_or_else(|| {
            format!("{name}: the authorization server announces no authorization_endpoint")
        })?;
        let mut authorization = secure(authorization, "authorization_endpoint")
            .map_err(|e| format!("{name}: {}", e.message()))?;
        if !metadata.response_types_supported.is_empty()
            && !metadata
                .response_types_supported
                .iter()
                .any(|t| t == "code")
        {
            return Err(format!(
                "{name}: the authorization server does not take response_type=code"
            ));
        }
        if metadata
            .code_challenge_methods_supported
            .as_ref()
            .is_some_and(|methods| !methods.iter().any(|m| m == "S256"))
        {
            return Err(format!(
                "{name}: the authorization server does not take PKCE S256"
            ));
        }

        // The scope: configured, else the challenge's, else the resource's; with
        // `offline_access` when the server offers it, for a refresh token.
        let mut scope = config
            .scope
            .clone()
            .or(challenge_scope)
            .or_else(|| found.resource_scopes.as_ref().map(|s| s.join(" ")))
            .filter(|s| !s.is_empty());
        if let Some(current) = &scope {
            let offered = metadata
                .scopes_supported
                .as_ref()
                .is_some_and(|s| s.iter().any(|s| s == "offline_access"));
            if offered && !current.split(' ').any(|s| s == "offline_access") {
                scope = Some(format!("{current} offline_access"));
            }
        }

        // The client, in OpenCode's order.
        let accepts_public = metadata
            .token_endpoint_auth_methods_supported
            .as_ref()
            .is_some_and(|m| m.iter().any(|m| m == "none"));
        let document = options.client_metadata_url.as_ref().filter(|_| {
            config.client_id.is_none()
                && config.redirect_uri.is_none()
                && metadata.client_id_metadata_document_supported
                && accepts_public
        });
        let (client, registration) = if let Some(client) = static_client(&config) {
            (client, Registration::Static)
        } else if let Some(document) = document {
            let client = Client {
                client_id: document.clone(),
                authority: Some(authority.clone()),
                client_secret: None,
                redirect_uris: None,
                token_endpoint_auth_method: Some("none".into()),
            };
            (client, Registration::Document)
        } else if let Some(client) = previous.filter(|c| {
            // Registered with this whole authority (issuer, token endpoint origin,
            // configured document), for these redirect URIs: its id and secret are never
            // shown to another one (a document repeating the issuer included).
            covers_redirects(c, &registered) && c.authority.as_ref() == Some(&authority)
        }) {
            (client, Registration::Reused)
        } else {
            let mut client = register(
                &metadata,
                &registered,
                scope.as_deref(),
                &tls,
                step(STEP_TIMEOUT),
            )
            .map_err(|e| format!("{name}: OAuth client registration: {}", e.message()))?;
            client.authority = Some(authority.clone());
            (client, Registration::Registered)
        };

        let verifier = random_token()?;
        let state = random_token()?;
        let challenge_value = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let redirect = registered[0].clone();
        {
            let mut query = authorization.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &client.client_id)
                .append_pair("code_challenge", &challenge_value)
                .append_pair("code_challenge_method", "S256")
                .append_pair("redirect_uri", &redirect)
                .append_pair("state", &state);
            if let Some(scope) = &scope {
                query.append_pair("scope", scope);
                if scope.split(' ').any(|s| s == "offline_access") {
                    query.append_pair("prompt", "consent");
                }
            }
            query.append_pair("resource", &found.resource);
        }

        known.extend([verifier.clone(), state.clone()]);
        known.extend(client.client_secret.clone());
        let pending = Pending {
            known: Mutex::new(known),
            store,
            reference,
            server_url,
            tls,
            discovery: (!found.configured).then(|| Discovery {
                authorization_server: found.authorization_server.clone(),
                resource: found.resource.clone(),
            }),
            metadata,
            client,
            verifier,
            state,
            registered,
            path,
            scope,
            resource: found.resource,
            authority,
        };
        let shared = Arc::new(Mutex::new(LoginState::Waiting));
        let cancel = Arc::new(AtomicBool::new(false));
        let (paste, pasted) = mpsc::channel();
        let (thread_state, thread_cancel) = (shared.clone(), cancel.clone());
        let deadline = Instant::now() + options.timeout;
        step(STEP_TIMEOUT).left().map_err(Failure::message)?;
        std::thread::spawn(move || {
            let cancelled = || {
                thread_cancel.load(Ordering::SeqCst)
                    || disconnected
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::SeqCst))
            };
            let outcome = wait_for_return(&listener, &pending, &pasted, &cancelled, deadline);
            drop(listener);
            *thread_state.lock().unwrap_or_else(|e| e.into_inner()) = match outcome {
                Ok(()) => LoginState::Done,
                Err(error) => LoginState::Failed {
                    error: pending.shown(&error),
                },
            };
        });
        Ok((
            Self {
                url: authorization.to_string(),
                redirect,
                state: shared,
                paste,
                cancel,
            },
            registration,
        ))
    }

    /// The URL to open in a browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The redirect URI the authorization server sends the browser back to.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect
    }

    /// Takes a snapshot of the outcome shared with the callback thread.
    pub fn state(&self) -> LoginState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Takes a return URL the user pasted (the browser could not reach this machine):
    /// held to the same checks as the callback. A URL of another login (another `state`)
    /// is refused and the login keeps waiting.
    pub fn paste(&self, text: &str) -> Result<LoginState, String> {
        if self.state() != LoginState::Waiting {
            return Ok(self.state());
        }
        let (reply, answer) = mpsc::channel();
        self.paste
            .send((text.to_owned(), reply))
            .map_err(|_| "this sign-in is over".to_owned())?;
        match answer.recv_timeout(STEP_TIMEOUT * 2) {
            Ok(Ok(())) => {
                // The thread writes the outcome right after it answers.
                for _ in 0..100 {
                    if self.state() != LoginState::Waiting {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(self.state())
            }
            Ok(Err(refused)) => Err(refused),
            Err(_) => Ok(self.state()),
        }
    }

    /// Signals this login's callback thread to stop waiting.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The port of a loopback redirect URI `client` was registered with on `path`.
fn registered_port(client: &Client, path: &str) -> Option<u16> {
    client.redirect_uris.as_ref()?.iter().find_map(|uri| {
        let url = url::Url::parse(uri).ok()?;
        (url.host_str() == Some("127.0.0.1") && url.path() == path)
            .then(|| url.port())
            .flatten()
    })
}

/// A client without registered redirect URIs (a metadata document) is tied to no port.
fn covers_redirects(client: &Client, registered: &[String]) -> bool {
    client
        .redirect_uris
        .as_ref()
        .is_none_or(|uris| registered.iter().all(|r| uris.contains(r)))
}

/// Dynamic client registration (RFC 7591).
fn register(
    metadata: &Metadata,
    registered: &[String],
    scope: Option<&str>,
    tls: &Tls,
    wait: Wait,
) -> Result<Client, Fail> {
    let endpoint = metadata.registration_endpoint.as_deref().ok_or_else(|| {
        Fail::Failed(
            "the authorization server does not allow dynamic registration: set oauth.client_id"
                .into(),
        )
    })?;
    let endpoint = secure(endpoint, "registration_endpoint")?;
    let mut body = json!({
        "redirect_uris": registered,
        "client_name": "orcharness",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    let headers = vec![
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    let fetched = fetch(
        &endpoint,
        "POST",
        headers,
        Some(body.to_string().into_bytes()),
        tls,
        wait,
    )?;
    if !(200..300).contains(&fetched.status) {
        return Err(Fail::Failed(format!("HTTP {}", fetched.status)));
    }
    let mut client: Client = serde_json::from_str(&fetched.body)
        .map_err(|_| Fail::Failed("registration answer unreadable".into()))?;
    if client.client_id.is_empty() {
        return Err(Fail::Failed("registration answer without client_id".into()));
    }
    client
        .redirect_uris
        .get_or_insert_with(|| registered.to_vec());
    Ok(client)
}

/// The `WWW-Authenticate` of an `initialize` sent without credentials, if any.
fn challenge_of(spec: &ServerSpec, tls: &Tls, wait: Wait) -> Option<String> {
    let url = url::Url::parse(spec.url.as_deref()?).ok()?;
    let mut headers = spec.headers.clone();
    headers.push(("Content-Type".into(), "application/json".into()));
    headers.push((
        "Accept".into(),
        "application/json, text/event-stream".into(),
    ));
    let body = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": crate::protocol::LEGACY_VERSION, "capabilities": {},
        "clientInfo": crate::protocol::client_info() } });
    let fetched = fetch(
        &url,
        "POST",
        headers,
        Some(body.to_string().into_bytes()),
        tls,
        wait,
    )
    .ok()?;
    fetched.challenge
}

/// The thread of a login: the browser's return on `listener`, or a pasted URL, until
/// `deadline` or a cancel. One valid return ends it; the listener closes with it.
fn wait_for_return(
    listener: &TcpListener,
    pending: &Pending,
    pasted: &mpsc::Receiver<Pasted>,
    cancel: crate::Stop,
    deadline: Instant,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("OAuth callback: {e}"))?;
    loop {
        if cancel() {
            return Err("sign-in cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("sign-in timed out: no return from the browser".into());
        }
        if let Ok((text, reply)) = pasted.try_recv() {
            match read_return(&text, &pending.state) {
                Err(refused) => {
                    let _ = reply.send(Err(pending.shown(&refused)));
                }
                Ok(Returned::Error(error)) => {
                    let _ = reply.send(Ok(()));
                    return Err(error);
                }
                Ok(Returned::Code { code, iss, host }) => {
                    pending.note(&code);
                    let outcome = finish(pending, &code, iss.as_deref(), host.as_deref(), cancel);
                    let _ = reply.send(Ok(()));
                    return outcome;
                }
            }
        }
        match listener.accept() {
            Ok((socket, _)) => {
                if let Some(outcome) = callback(socket, pending, cancel, deadline) {
                    return outcome;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("OAuth callback: {e}")),
        }
    }
}

/// What a return URL says.
enum Returned {
    Code {
        code: String,
        iss: Option<String>,
        host: Option<String>,
    },
    /// The authorization server's error (`access_denied`…): the login ends.
    Error(String),
}

/// A pasted return URL: it must carry this login's `state`.
fn read_return(text: &str, state: &str) -> Result<Returned, String> {
    let url = url::Url::parse(text.trim())
        .map_err(|_| "paste the full address from the browser bar".to_owned())?;
    let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let get = |key: &str| {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    if get("state").as_deref() != Some(state) {
        return Err("this address belongs to another sign-in (different state)".into());
    }
    if let Some(error) = get("error") {
        return Ok(Returned::Error(format!(
            "the authorization server refused: {}",
            oauth_error(&error)
        )));
    }
    let code = get("code").ok_or("the address holds no authorization code")?;
    let host = url
        .host_str()
        .map(|h| format!("{h}:{}", url.port_or_known_default().unwrap_or(0)));
    Ok(Returned::Code {
        code,
        iss: get("iss"),
        host,
    })
}

/// The error codes an authorization server may return (RFC 6749 4.1.2.1 and 5.2, RFC 8707,
/// OpenID Connect Core 3.1.2.6).
const OAUTH_ERRORS: &[&str] = &[
    "invalid_request",
    "invalid_client",
    "invalid_grant",
    "unauthorized_client",
    "unsupported_grant_type",
    "unsupported_response_type",
    "invalid_scope",
    "invalid_target",
    "access_denied",
    "server_error",
    "temporarily_unavailable",
    "interaction_required",
    "login_required",
    "consent_required",
    "account_selection_required",
];

/// An authorization server's error as shown: a standard code, else a generic word. Its
/// `error` field may quote anything (a secret it was sent included).
fn oauth_error(code: &str) -> &str {
    OAUTH_ERRORS
        .iter()
        .find(|known| **known == code)
        .copied()
        .unwrap_or("non-standard error")
}

/// Longest head of a request on the callback port, and longest wait for it: a client
/// that sends it slowly is cut there, so the browser's return is not held.
const CALLBACK_HEAD_LIMIT: usize = 8192;
const CALLBACK_HEAD_WAIT: Duration = Duration::from_secs(5);

/// The head of one request on the callback port (request line and headers), read until
/// the empty line, at most [`CALLBACK_HEAD_LIMIT`] bytes, before `until`; `None` when the
/// login is cancelled, the time is up or the head is too long or broken.
fn read_head(socket: &mut TcpStream, until: Instant, cancel: crate::Stop) -> Option<String> {
    socket.set_nonblocking(false).ok()?;
    let mut head = Vec::new();
    let mut buffer = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let left = until.saturating_duration_since(Instant::now());
        if cancel() || left.is_zero() || head.len() > CALLBACK_HEAD_LIMIT {
            return None;
        }
        socket
            .set_read_timeout(Some(left.min(Duration::from_millis(100))))
            .ok()?;
        match socket.read(&mut buffer) {
            Ok(0) => return None,
            Ok(n) => head.extend_from_slice(&buffer[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    }
    String::from_utf8(head).ok()
}

/// One request on the callback port. `None`: not a return of this login (another path or
/// method, no parameters, a head too slow or too long), keep waiting.
fn callback(
    mut socket: TcpStream,
    pending: &Pending,
    cancel: crate::Stop,
    deadline: Instant,
) -> Option<Result<(), String>> {
    let until = deadline.min(Instant::now() + CALLBACK_HEAD_WAIT);
    let head = read_head(&mut socket, until, cancel)?;
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let host = lines.find_map(|header| {
        let (name, value) = header.split_once(':')?;
        name.eq_ignore_ascii_case("host")
            .then(|| value.trim().to_owned())
    });
    let mut parts = line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or("/"),
    );
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let answer = |socket: &mut TcpStream, status: &str, text: &str| {
        let body = format!(
            "<!doctype html><meta charset=\"utf-8\"><title>orcharness</title><p>{}</p>",
            pending
                .shown(text)
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        let _ = write!(
            socket,
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    if url.path() != pending.path {
        answer(&mut socket, "404 Not Found", "Introuvable.");
        return None;
    }
    // Only the browser's redirect (a GET) ends the login.
    if method != "GET" {
        answer(&mut socket, "405 Method Not Allowed", "Method refused.");
        return None;
    }
    let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let get = |key: &str| {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    if get("state").is_none() && get("code").is_none() && get("error").is_none() {
        // A prefetch or a reload: only the authorization server's redirect ends the login.
        answer(
            &mut socket,
            "400 Bad Request",
            "Authorization code missing.",
        );
        return None;
    }
    if get("state").as_deref() != Some(pending.state.as_str()) {
        answer(
            &mut socket,
            "400 Bad Request",
            "Sign-in refused: different state.",
        );
        return Some(Err(
            "return refused: state differs from this sign-in's".into()
        ));
    }
    if let Some(error) = get("error") {
        let error = format!("the authorization server refused: {}", oauth_error(&error));
        answer(&mut socket, "400 Bad Request", &error);
        return Some(Err(error));
    }
    let Some(code) = get("code") else {
        answer(
            &mut socket,
            "400 Bad Request",
            "Authorization code missing.",
        );
        return Some(Err("return without an authorization code".into()));
    };
    pending.note(&code);
    let outcome = finish(
        pending,
        &code,
        get("iss").as_deref(),
        host.as_deref(),
        cancel,
    );
    match &outcome {
        Ok(()) => answer(&mut socket, "200 OK", "Signed in. You can close this tab."),
        Err(error) => answer(
            &mut socket,
            "400 Bad Request",
            &format!("Sign-in refused: {error}"),
        ),
    }
    Some(outcome)
}

/// The token exchange of an authorization code, then the credential stored.
fn finish(
    pending: &Pending,
    code: &str,
    iss: Option<&str>,
    host: Option<&str>,
    cancel: crate::Stop,
) -> Result<(), String> {
    // RFC 9207: the issuer named in the return, when there is one, is the server's.
    match iss {
        Some(iss) if iss != pending.metadata.issuer => {
            return Err("return refused: its issuer is not the authorization server's".into())
        }
        None if pending
            .metadata
            .authorization_response_iss_parameter_supported =>
        {
            return Err("return refused: the announced iss parameter is missing".into())
        }
        _ => {}
    }
    // The redirect URI the browser came back to (an authorization server may rewrite
    // 127.0.0.1 to localhost), as registered.
    let redirect = match host {
        Some(host) if host.starts_with("localhost:") && pending.registered.len() > 1 => {
            pending.registered[1].clone()
        }
        _ => pending.registered[0].clone(),
    };
    let wait = Wait::new(STEP_TIMEOUT, cancel);
    let form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("code_verifier", pending.verifier.clone()),
        ("redirect_uri", redirect),
        ("resource", pending.resource.clone()),
    ];
    let tokens = token_request(&pending.metadata, &pending.client, form, &pending.tls, wait)
        .map_err(|e| format!("code exchange: {}", e.message()))?;
    pending.note(&tokens.access_token);
    pending.note(tokens.refresh_token.as_deref().unwrap_or_default());
    // Stored in its turn: a refresh of the earlier credential under way ends first, and
    // never overwrites this one.
    let _turn = Turn::take(&*pending.store, &pending.reference, wait).map_err(Failure::message)?;
    let stored = Stored {
        server_url: pending.server_url.clone(),
        access: tokens.access_token,
        refresh: tokens.refresh_token.unwrap_or_default(),
        expires: tokens.expires_in.map_or(0, |s| now_ms() + s * 1000),
        scope: tokens.scope.or_else(|| pending.scope.clone()),
        authority: Some(pending.authority.clone()),
        discovery: pending.discovery.clone(),
        client: Some(pending.client.clone()),
    };
    save(&*pending.store, &pending.reference, &stored)
        .map_err(|e| format!("credentials not saved: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges_and_urls_are_read_as_the_sdk_reads_them() {
        let (metadata, scope) = challenge_params(
            r#"Bearer error="invalid_token", resource_metadata="https://h/.well-known/oauth-protected-resource/mcp", scope="read write""#,
        );
        assert_eq!(
            metadata.as_deref(),
            Some("https://h/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(scope.as_deref(), Some("read write"));
        assert_eq!(challenge_params("Basic realm=x"), (None, None));
        assert!(secure("https://as.example/token", "t").is_ok());
        assert!(secure("http://127.0.0.1:9/token", "t").is_ok());
        assert!(secure("http://localhost:9/token", "t").is_ok());
        assert!(secure("http://as.example/token", "t").is_err());
        assert!(secure("https://u:p@as.example/token", "t").is_err());
        let server = url::Url::parse("https://h/mcp/v1").unwrap();
        assert!(covers(&url::Url::parse("https://h/mcp").unwrap(), &server));
        assert!(covers(&url::Url::parse("https://h/").unwrap(), &server));
        assert!(!covers(
            &url::Url::parse("https://h/other").unwrap(),
            &server
        ));
        assert!(!covers(&url::Url::parse("https://x/mcp").unwrap(), &server));
        let spec = |name: &str, scope: &str| {
            let mut spec =
                ServerSpec::remote(name, TransportKind::StreamableHttp, "https://h/").unwrap();
            spec.credential_scope = scope.into();
            spec
        };
        assert_eq!(credential_reference(&spec("a", "user")).len(), 26);
        assert_ne!(
            credential_reference(&spec("a", "user")),
            credential_reference(&spec("b", "user"))
        );
        // A project's server of the same name and URL holds its own credential.
        assert_ne!(
            credential_reference(&spec("a", "user")),
            credential_reference(&spec("a", "project:/repo"))
        );
    }

    #[test]
    fn a_secret_client_authenticates_as_the_sdk_picks() {
        let mut client = Client {
            client_id: "c".into(),
            authority: None,
            client_secret: Some("s".into()),
            redirect_uris: None,
            token_endpoint_auth_method: None,
        };
        assert_eq!(client_auth(&client, &[]), "client_secret_basic");
        assert_eq!(
            client_auth(&client, &["client_secret_post".into()]),
            "client_secret_post"
        );
        client.client_secret = None;
        assert_eq!(client_auth(&client, &["none".into()]), "none");
    }
}
