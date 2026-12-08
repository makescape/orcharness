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
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where the credentials of remote servers live: given by the host (the machine's vault).
/// Implementations never put a value in an error or in `Debug`.
pub trait CredentialStore: Send + Sync + std::fmt::Debug {
    fn get(&self, reference: &str) -> Result<Option<String>, String>;
    fn put(&self, reference: &str, value: &str) -> Result<(), String>;
    /// Whether there was one.
    fn remove(&self, reference: &str) -> Result<bool, String>;
}

/// The vault reference of a remote server's credential: `mcp-oauth-` and the first 16
/// hexadecimal digits of SHA-256(name, NUL, URL), as OpenCode keys its `credential` row
/// (sha1 there): two names for one URL hold two accounts, and a new URL needs a new login.
pub fn credential_reference(server: &str, url: &str) -> String {
    let digest = Sha256::digest(format!("{server}\0{url}").as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("mcp-oauth-{hex}")
}

/// How long ahead of its expiry an access token is refreshed (OpenCode's `REFRESH_AHEAD`).
pub const REFRESH_AHEAD: Duration = Duration::from_secs(30);
/// How long the challenge (`initialize` without credentials) may take before the login
/// goes on without it.
const CHALLENGE_TIMEOUT: Duration = Duration::from_secs(5);
/// Each step of a login or a refresh (discovery, registration, token exchange).
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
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

/// The client a login registered or was given.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Client {
    client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redirect_uris: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_endpoint_auth_method: Option<String>,
}

/// A server's credential as the store keeps it, one JSON value.
#[derive(Clone, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issuer: Option<String>,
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
    let url = url::Url::parse(text).map_err(|_| Fail::Failed(format!("{what} : URL invalide")))?;
    let host = url.host_str().unwrap_or_default();
    let fine = match url.scheme() {
        "https" => true,
        "http" => loopback(host),
        _ => false,
    };
    if !fine || !url.username().is_empty() || url.password().is_some() {
        return Err(Fail::Failed(format!(
            "{what} : https:// exigé (http:// seulement en boucle locale)"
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
    .map_err(Fail::from)
}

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
    let base = secure(issuer, "serveur d'autorisation")?;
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
        let url = secure(&candidate, "métadonnées OAuth")?;
        let (status, body) = get_json(&url, tls, wait)?;
        if !(200..300).contains(&status) {
            if status < 500 || status == 502 {
                continue;
            }
            return Err(Fail::Failed(format!(
                "métadonnées du serveur d'autorisation : HTTP {status}"
            )));
        }
        let metadata: Metadata = body
            .and_then(|body| serde_json::from_value(body).ok())
            .ok_or_else(|| {
                Fail::Failed("métadonnées du serveur d'autorisation illisibles".into())
            })?;
        if !same_issuer(&metadata.issuer, issuer) {
            return Err(Fail::IssuerChanged(
                "métadonnées refusées : leur issuer n'est pas le serveur d'autorisation annoncé"
                    .into(),
            ));
        }
        return Ok(metadata);
    }
    Err(Fail::Failed(
        "métadonnées du serveur d'autorisation introuvables (RFC 8414, OpenID Connect)".into(),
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
        let url = secure(&candidate, "métadonnées de la ressource")?;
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
    let server = secure(server_url, "serveur MCP (découverte OAuth)")?;
    if let Some(configured) = configured {
        let url = secure(configured, "auth_server_metadata_url")?;
        let (status, body) = get_json(&url, tls, wait)?;
        if !(200..300).contains(&status) {
            return Err(Fail::Failed(format!(
                "auth_server_metadata_url : HTTP {status}"
            )));
        }
        let metadata: Metadata = body
            .and_then(|body| serde_json::from_value(body).ok())
            .ok_or_else(|| Fail::Failed("auth_server_metadata_url : document illisible".into()))?;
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
            let declared_url = secure(declared, "ressource protégée")?;
            if !covers(&declared_url, &server) {
                return Err(Fail::Failed(
                    "la ressource protégée annoncée ne couvre pas l'URL du serveur".into(),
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
        Fail::Failed("le serveur d'autorisation n'annonce pas de token_endpoint".into())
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
    )?;
    if fetched.status == 429 || fetched.status >= 500 {
        return Err(Fail::Failed(format!(
            "token_endpoint : HTTP {}",
            fetched.status
        )));
    }
    let value: Option<Value> = serde_json::from_str(&fetched.body).ok();
    if !(200..300).contains(&fetched.status) {
        let code = value
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(Value::as_str)
            .filter(|code| code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or("erreur")
            .to_owned();
        let message = format!("token_endpoint : HTTP {} ({code})", fetched.status);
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
        .ok_or_else(|| Fail::Failed("token_endpoint : réponse sans access_token".into()))
}

/// The client of a configuration's static `client_id`.
fn static_client(config: &OAuthClient) -> Option<Client> {
    config.client_id.as_ref().map(|id| Client {
        client_id: id.clone(),
        client_secret: config.client_secret.clone(),
        redirect_uris: None,
        token_endpoint_auth_method: None,
    })
}

/// A refresh: the stored discovery's server (or the configured document, or discovery
/// again), its issuer the credential's, then `grant_type=refresh_token`.
fn refresh(
    config: &OAuthClient,
    current: &Stored,
    challenge: Option<&str>,
    tls: &Tls,
    wait: Wait,
) -> Result<Stored, Fail> {
    let client = static_client(config)
        .or_else(|| current.client.clone())
        .ok_or_else(|| Fail::Rejected("aucun client OAuth enregistré".into()))?;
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
    if let Some(issuer) = &current.issuer {
        if !same_issuer(issuer, &metadata.issuer) {
            return Err(Fail::IssuerChanged(
                "le serveur d'autorisation n'est plus celui qui a émis le jeton : reconnecte-toi"
                    .into(),
            ));
        }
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
    let tokens = token_request(&metadata, &client, form, tls, wait)?;
    Ok(Stored {
        server_url: current.server_url.clone(),
        access: tokens.access_token,
        refresh: tokens
            .refresh_token
            .unwrap_or_else(|| current.refresh.clone()),
        expires: tokens.expires_in.map_or(0, |s| now_ms() + s * 1000),
        scope: tokens.scope.or(scope),
        issuer: Some(metadata.issuer),
        discovery: (!configured).then_some(discovery),
        client: current.client.clone(),
    })
}

/// The bearer token of one remote server's connection: read from the store at each
/// request, refreshed ahead of its expiry or after a 401, never by a new login.
pub(crate) struct Auth {
    store: Arc<dyn CredentialStore>,
    reference: String,
    server_url: String,
    config: OAuthClient,
    tls: Tls,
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
    ) -> Option<Self> {
        if spec.transport == TransportKind::Stdio || spec.oauth == Some(crate::OAuth::Off) {
            return None;
        }
        let url = spec.url.clone()?;
        let config = match &spec.oauth {
            Some(crate::OAuth::Client(client)) => client.clone(),
            _ => OAuthClient::default(),
        };
        Some(Self {
            store: store?.clone(),
            reference: credential_reference(&spec.name, &url),
            server_url: url,
            config,
            tls: tls.clone(),
            presented: None,
            spent: None,
        })
    }

    pub(crate) fn presented(&self) -> Option<&str> {
        self.presented.as_deref()
    }

    fn stored(&self) -> Result<Option<Stored>, Failure> {
        load(&*self.store, &self.reference, &self.server_url)
            .map_err(|e| transport(format!("coffre des identifiants illisible : {e}")))
    }

    /// The access token to send, refreshed first when it expires within
    /// [`REFRESH_AHEAD`]; a refresh refused there still sends the current one.
    pub(crate) fn token(&mut self, wait: Wait) -> Result<Option<String>, Failure> {
        let Some(current) = self.stored()? else {
            self.presented = None;
            return Ok(None);
        };
        let due = current.expires != 0
            && current.expires <= now_ms() + REFRESH_AHEAD.as_millis() as u64
            && !current.refresh.is_empty()
            && self.spent.as_deref() != Some(current.refresh.as_str())
            && (current.discovery.is_some() || self.config.auth_server_metadata_url.is_some());
        let value = match due {
            false => current,
            true => match refresh(&self.config, &current, None, &self.tls, wait) {
                Ok(fresh) => {
                    save(&*self.store, &self.reference, &fresh).map_err(transport)?;
                    fresh
                }
                Err(Fail::Interrupted) => return Err(Failure::Interrupted),
                Err(Fail::Rejected(_)) => {
                    self.spent = Some(current.refresh.clone());
                    current
                }
                Err(_) => current,
            },
        };
        self.presented = Some(value.access.clone());
        Ok(self.presented.clone())
    }

    /// The server refused the token sent: refresh it, unless another connection did
    /// already. `Ok`: send again. A refused refresh removes the credential and ends in
    /// `needs_auth`; a failure for now keeps it.
    pub(crate) fn unauthorized(
        &mut self,
        challenge: Option<&str>,
        wait: Wait,
    ) -> Result<(), Failure> {
        let refused = || {
            Failure::NeedsAuth(
                "le serveur demande une connexion OAuth (HTTP 401) : lance-la depuis l'application (harness_mcp_login)"
                    .into(),
            )
        };
        let Some(current) = self.stored()? else {
            return Err(refused());
        };
        if self.presented.as_deref() != Some(current.access.as_str()) {
            return Ok(());
        }
        if current.refresh.is_empty() {
            return Err(refused());
        }
        let metadata_url = challenge.and_then(|c| challenge_params(c).0);
        match refresh(
            &self.config,
            &current,
            metadata_url.as_deref(),
            &self.tls,
            wait,
        ) {
            Ok(fresh) => save(&*self.store, &self.reference, &fresh).map_err(transport),
            Err(Fail::Rejected(_)) => {
                let _ = self.store.remove(&self.reference);
                Err(refused())
            }
            Err(Fail::IssuerChanged(_)) => Err(refused()),
            Err(Fail::Interrupted) => Err(Failure::Interrupted),
            Err(Fail::Failed(why)) => Err(transport(format!(
                "rafraîchissement du jeton OAuth impossible pour l'instant : {why}"
            ))),
        }
    }
}

/// Removes the stored credential of `spec`; whether there was one.
pub fn logout(store: &dyn CredentialStore, spec: &ServerSpec) -> Result<bool, String> {
    let url = spec
        .url
        .as_deref()
        .ok_or("un serveur stdio n'a pas de connexion OAuth")?;
    store.remove(&credential_reference(&spec.name, url))
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| "aléa du système indisponible".to_owned())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Where a login stands, for `harness_mcp_login_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LoginState {
    /// The URL is to open; the callback or a pasted return URL ends it.
    Waiting,
    Done,
    Failed {
        error: String,
    },
}

/// What a login needs beside the server.
#[derive(Debug, Clone)]
pub struct LoginOptions {
    /// The Client ID Metadata Document termorcharness publishes, if any: used as the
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
    Static,
    Document,
    Reused,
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
        let name = &spec.name;
        let server_url = match (&spec.transport, &spec.url) {
            (TransportKind::Stdio, _) | (_, None) => {
                return Err(format!(
                    "{name} : un serveur stdio n'a pas de connexion OAuth"
                ))
            }
            (_, Some(url)) => url.clone(),
        };
        let config = match &spec.oauth {
            Some(crate::OAuth::Off) => {
                return Err(format!(
                    "{name} : OAuth est coupé pour ce serveur (oauth: false)"
                ))
            }
            Some(crate::OAuth::Client(client)) => client.clone(),
            None => OAuthClient::default(),
        };
        let reference = credential_reference(name, &server_url);
        let previous = load(&*store, &reference, &server_url)
            .ok()
            .flatten()
            .and_then(|stored| stored.client);
        let never = || false;
        let step = |limit: Duration| Wait::new(limit, &never);

        // The callback: callback_port, else redirect_uri's port, else the port the
        // earlier client was registered with, else any; on 127.0.0.1 only.
        let configured_redirect = match &config.redirect_uri {
            Some(uri) => {
                Some(url::Url::parse(uri).map_err(|_| format!("{name} : redirect_uri invalide"))?)
            }
            None => None,
        };
        let path = configured_redirect
            .as_ref()
            .map_or(CALLBACK_PATH.to_owned(), |u| u.path().to_owned());
        let pinned = config
            .callback_port
            .or_else(|| configured_redirect.as_ref().and_then(url::Url::port));
        let reusable = match pinned {
            Some(_) => None,
            None => previous
                .as_ref()
                .and_then(|client| registered_port(client, &path)),
        };
        let listener = match TcpListener::bind(("127.0.0.1", pinned.or(reusable).unwrap_or(0))) {
            Ok(listener) => listener,
            Err(_) if pinned.is_none() && reusable.is_some() => TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| format!("{name} : rappel OAuth : {e}"))?,
            Err(e) => return Err(format!("{name} : port de rappel OAuth indisponible : {e}")),
        };
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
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
        .map_err(|e| format!("{name} : découverte OAuth : {}", e.message()))?;
        let metadata = found.metadata.clone();
        let authorization = metadata.authorization_endpoint.as_deref().ok_or_else(|| {
            format!("{name} : le serveur d'autorisation n'annonce pas d'authorization_endpoint")
        })?;
        let mut authorization = secure(authorization, "authorization_endpoint")
            .map_err(|e| format!("{name} : {}", e.message()))?;
        if !metadata.response_types_supported.is_empty()
            && !metadata
                .response_types_supported
                .iter()
                .any(|t| t == "code")
        {
            return Err(format!(
                "{name} : le serveur d'autorisation ne prend pas response_type=code"
            ));
        }
        if metadata
            .code_challenge_methods_supported
            .as_ref()
            .is_some_and(|methods| !methods.iter().any(|m| m == "S256"))
        {
            return Err(format!(
                "{name} : le serveur d'autorisation ne prend pas PKCE S256"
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
                client_secret: None,
                redirect_uris: None,
                token_endpoint_auth_method: Some("none".into()),
            };
            (client, Registration::Document)
        } else if let Some(client) = previous.filter(|c| covers_redirects(c, &registered)) {
            (client, Registration::Reused)
        } else {
            let client = register(
                &metadata,
                &registered,
                scope.as_deref(),
                &tls,
                step(STEP_TIMEOUT),
            )
            .map_err(|e| format!("{name} : enregistrement du client OAuth : {}", e.message()))?;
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

        let pending = Pending {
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
        };
        let shared = Arc::new(Mutex::new(LoginState::Waiting));
        let cancel = Arc::new(AtomicBool::new(false));
        let (paste, pasted) = mpsc::channel();
        let (thread_state, thread_cancel) = (shared.clone(), cancel.clone());
        let deadline = Instant::now() + options.timeout;
        std::thread::spawn(move || {
            let outcome = wait_for_return(&listener, &pending, &pasted, &thread_cancel, deadline);
            drop(listener);
            *thread_state.lock().unwrap_or_else(|e| e.into_inner()) = match outcome {
                Ok(()) => LoginState::Done,
                Err(error) => LoginState::Failed { error },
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
            .map_err(|_| "cette connexion est terminée".to_owned())?;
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
            "le serveur d'autorisation ne permet pas l'enregistrement dynamique : renseigne oauth.client_id"
                .into(),
        )
    })?;
    let endpoint = secure(endpoint, "registration_endpoint")?;
    let mut body = json!({
        "redirect_uris": registered,
        "client_name": "termorcharness",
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
        .map_err(|_| Fail::Failed("réponse d'enregistrement illisible".into()))?;
    if client.client_id.is_empty() {
        return Err(Fail::Failed(
            "réponse d'enregistrement sans client_id".into(),
        ));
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
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("rappel OAuth : {e}"))?;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("connexion annulée".into());
        }
        if Instant::now() >= deadline {
            return Err("délai de connexion dépassé : aucun retour du navigateur".into());
        }
        if let Ok((text, reply)) = pasted.try_recv() {
            match read_return(&text, &pending.state) {
                Err(refused) => {
                    let _ = reply.send(Err(refused));
                }
                Ok(Returned::Error(error)) => {
                    let _ = reply.send(Ok(()));
                    return Err(error);
                }
                Ok(Returned::Code { code, iss, host }) => {
                    let outcome = finish(pending, &code, iss.as_deref(), host.as_deref(), cancel);
                    let _ = reply.send(Ok(()));
                    return outcome;
                }
            }
        }
        match listener.accept() {
            Ok((socket, _)) => {
                if let Some(outcome) = callback(socket, pending, cancel) {
                    return outcome;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("rappel OAuth : {e}")),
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
        .map_err(|_| "colle l'adresse complète de la barre du navigateur".to_owned())?;
    let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let get = |key: &str| {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    if get("state").as_deref() != Some(state) {
        return Err("cette adresse appartient à une autre connexion (state différent)".into());
    }
    if let Some(error) = get("error") {
        return Ok(Returned::Error(format!(
            "le serveur d'autorisation a refusé : {}",
            printable_code(&error)
        )));
    }
    let code = get("code").ok_or("l'adresse ne contient pas de code d'autorisation")?;
    let host = url
        .host_str()
        .map(|h| format!("{h}:{}", url.port_or_known_default().unwrap_or(0)));
    Ok(Returned::Code {
        code,
        iss: get("iss"),
        host,
    })
}

/// An OAuth error code as shown: its own characters only.
fn printable_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect()
}

/// One request on the callback port. `None`: not a return of this login (another path,
/// no parameters), keep waiting.
fn callback(
    mut socket: TcpStream,
    pending: &Pending,
    cancel: &AtomicBool,
) -> Option<Result<(), String>> {
    let _ = socket.set_nonblocking(false);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(socket.try_clone().ok()?);
    let mut line = String::new();
    reader.by_ref().take(8192).read_line(&mut line).ok()?;
    let mut host = None;
    loop {
        let mut header = String::new();
        if reader.by_ref().take(8192).read_line(&mut header).ok()? == 0 {
            break;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("host") {
                host = Some(value.trim().to_owned());
            }
        }
    }
    let target = line.split_whitespace().nth(1).unwrap_or("/");
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let answer = |socket: &mut TcpStream, status: &str, text: &str| {
        let body = format!(
            "<!doctype html><meta charset=\"utf-8\"><title>termorcharness</title><p>{}</p>",
            text.replace('&', "&amp;")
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
            "Code d'autorisation absent.",
        );
        return None;
    }
    if get("state").as_deref() != Some(pending.state.as_str()) {
        answer(
            &mut socket,
            "400 Bad Request",
            "Connexion refusée : state différent.",
        );
        return Some(Err(
            "retour refusé : state différent de celui de cette connexion".into(),
        ));
    }
    if let Some(error) = get("error") {
        let error = format!(
            "le serveur d'autorisation a refusé : {}",
            printable_code(&error)
        );
        answer(&mut socket, "400 Bad Request", &error);
        return Some(Err(error));
    }
    let Some(code) = get("code") else {
        answer(
            &mut socket,
            "400 Bad Request",
            "Code d'autorisation absent.",
        );
        return Some(Err("retour sans code d'autorisation".into()));
    };
    let outcome = finish(
        pending,
        &code,
        get("iss").as_deref(),
        host.as_deref(),
        cancel,
    );
    match &outcome {
        Ok(()) => answer(
            &mut socket,
            "200 OK",
            "Connexion terminée. Tu peux fermer cet onglet.",
        ),
        Err(error) => answer(
            &mut socket,
            "400 Bad Request",
            &format!("Connexion refusée : {error}"),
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
    cancel: &AtomicBool,
) -> Result<(), String> {
    // RFC 9207: the issuer named in the return, when there is one, is the server's.
    match iss {
        Some(iss) if iss != pending.metadata.issuer => {
            return Err(
                "retour refusé : son issuer n'est pas celui du serveur d'autorisation".into(),
            )
        }
        None if pending
            .metadata
            .authorization_response_iss_parameter_supported =>
        {
            return Err("retour refusé : le paramètre iss annoncé manque".into())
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
    let stop = || cancel.load(Ordering::SeqCst);
    let wait = Wait::new(STEP_TIMEOUT, &stop);
    let form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("code_verifier", pending.verifier.clone()),
        ("redirect_uri", redirect),
        ("resource", pending.resource.clone()),
    ];
    let tokens = token_request(&pending.metadata, &pending.client, form, &pending.tls, wait)
        .map_err(|e| format!("échange du code : {}", e.message()))?;
    let stored = Stored {
        server_url: pending.server_url.clone(),
        access: tokens.access_token,
        refresh: tokens.refresh_token.unwrap_or_default(),
        expires: tokens.expires_in.map_or(0, |s| now_ms() + s * 1000),
        scope: tokens.scope.or_else(|| pending.scope.clone()),
        issuer: Some(pending.metadata.issuer.clone()),
        discovery: pending.discovery.clone(),
        client: Some(pending.client.clone()),
    };
    save(&*pending.store, &pending.reference, &stored)
        .map_err(|e| format!("identifiants non enregistrés : {e}"))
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
        assert_eq!(credential_reference("a", "https://h/").len(), 26);
        assert_ne!(
            credential_reference("a", "https://h/"),
            credential_reference("b", "https://h/")
        );
    }

    #[test]
    fn a_secret_client_authenticates_as_the_sdk_picks() {
        let mut client = Client {
            client_id: "c".into(),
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
