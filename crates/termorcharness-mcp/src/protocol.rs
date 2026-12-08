//! The revisions of the MCP protocol termorcharness speaks, as OpenCode negotiates them
//! (`packages/core/src/mcp/client.ts`, `protocol` of `packages/schema/src/mcp.ts`).
//!
//! - **legacy**: the `initialize` handshake and its `notifications/initialized`, for the
//!   revisions up to [`LEGACY_VERSION`]; the server's `protocolVersion` must be one of
//!   [`LEGACY_VERSIONS`]. Over streamable HTTP, `MCP-Protocol-Version` goes with every
//!   request after the handshake from 2025-06-18 on, and the `Mcp-Session-Id` the server
//!   gave.
//! - **2026-07-28** ([`MODERN_VERSION`]): no handshake and no session. `server/discover`
//!   says which revisions the server speaks; every request carries the per-request
//!   envelope in its `_meta` (protocol version, client info, client capabilities), and
//!   over HTTP the headers `MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name` (the tool of a
//!   `tools/call`) and one `Mcp-Param-*` per argument a tool's schema annotates with
//!   `x-mcp-header` (SEP-2243). A result names its `resultType`.
use serde_json::{json, Map, Value};
use std::time::Duration;

/// The newest revision of the `initialize` era, the one termorcharness asks for.
pub const LEGACY_VERSION: &str = "2025-11-25";
/// The `initialize` revisions termorcharness accepts from a server, newest first.
pub const LEGACY_VERSIONS: [&str; 5] = [
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];
/// The revision without handshake, negotiated by `server/discover`.
pub const MODERN_VERSION: &str = "2026-07-28";
/// How long `auto` waits for `server/discover` before taking the server for a legacy one
/// (OpenCode's `ProbeTimeout`), within the startup bound.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

const PROTOCOL_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
/// The first legacy revision whose HTTP requests carry `MCP-Protocol-Version`.
const VERSION_HEADER_SINCE: &str = "2025-06-18";

/// What termorcharness says of itself.
pub(crate) fn client_info() -> Value {
    json!({ "name": "termorcharness", "version": env!("CARGO_PKG_VERSION") })
}

/// The revision a connection speaks, once negotiated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Era {
    /// The `initialize` era, with the version the server answered.
    Legacy(String),
    Modern,
}

impl Era {
    /// `params` with the 2026-07-28 envelope in its `_meta`; legacy params as they are.
    pub(crate) fn envelop(&self, params: &mut Value) {
        if *self != Era::Modern {
            return;
        }
        envelope(params, MODERN_VERSION);
    }

    /// The HTTP headers of one request (stdio ignores them).
    pub(crate) fn headers(&self, method: &str, params: &Value) -> Vec<(String, String)> {
        match self {
            Era::Legacy(version) if version.as_str() >= VERSION_HEADER_SINCE => {
                vec![("MCP-Protocol-Version".into(), version.clone())]
            }
            Era::Legacy(_) => Vec::new(),
            Era::Modern => modern_headers(method, params),
        }
    }
}

/// Puts the per-request envelope of `version` into `params._meta`, keeping what is there.
pub(crate) fn envelope(params: &mut Value, version: &str) {
    if !params.is_object() {
        *params = json!({});
    }
    let meta = params
        .as_object_mut()
        .expect("made an object above")
        .entry("_meta")
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(meta) = meta.as_object_mut() {
        meta.insert(PROTOCOL_KEY.into(), json!(version));
        meta.insert(CLIENT_INFO_KEY.into(), client_info());
        meta.insert(CAPABILITIES_KEY.into(), json!({}));
    }
}

/// `MCP-Protocol-Version`, `Mcp-Method` and, for the methods that name something,
/// `Mcp-Name`.
pub(crate) fn modern_headers(method: &str, params: &Value) -> Vec<(String, String)> {
    let mut headers = vec![
        ("MCP-Protocol-Version".to_owned(), MODERN_VERSION.to_owned()),
        ("Mcp-Method".to_owned(), method.to_owned()),
    ];
    let field = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(value) = field
        .and_then(|field| params.get(field))
        .and_then(Value::as_str)
    {
        headers.push(("Mcp-Name".into(), header_value(value)));
    }
    headers
}

/// A value as an MCP header carries it: as it is when it is plain visible ASCII,
/// else `=?base64?…?=` (SEP-2243).
pub(crate) fn header_value(text: &str) -> String {
    use base64::Engine as _;
    let plain = !text.is_empty()
        && text == text.trim()
        && text
            .bytes()
            .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    match plain {
        true => text.to_owned(),
        false => format!(
            "=?base64?{}?=",
            base64::engine::general_purpose::STANDARD.encode(text)
        ),
    }
}

/// One argument a tool's schema mirrors in a header: its path through `properties`,
/// and the header's name after `Mcp-Param-`.
pub(crate) type HeaderParam = (Vec<String>, String);

/// The arguments of `schema` annotated with `x-mcp-header`, reached through `properties`
/// only, of type string, integer or boolean, with a valid header name; an annotation
/// anywhere else is ignored.
pub(crate) fn header_params(schema: &Value) -> Vec<HeaderParam> {
    fn visit(node: &Value, path: &mut Vec<String>, found: &mut Vec<HeaderParam>) {
        let Some(object) = node.as_object() else {
            return;
        };
        if let (false, Some(Value::String(header))) = (path.is_empty(), object.get("x-mcp-header"))
        {
            let token = !header.is_empty()
                && header
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            let typed = matches!(
                object.get("type").and_then(Value::as_str),
                Some("string" | "integer" | "boolean")
            );
            let new = !found
                .iter()
                .any(|(_, seen)| seen.eq_ignore_ascii_case(header));
            if token && typed && new {
                found.push((path.clone(), header.clone()));
            }
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (key, child) in properties {
                path.push(key.clone());
                visit(child, path, found);
                path.pop();
            }
        }
    }
    let mut found = Vec::new();
    visit(schema, &mut Vec::new(), &mut found);
    found
}

/// The `Mcp-Param-*` headers of a call's `arguments`, for the annotated arguments that
/// hold a string, a boolean or a number.
pub(crate) fn param_headers(params: &[HeaderParam], arguments: &Value) -> Vec<(String, String)> {
    params
        .iter()
        .filter_map(|(path, header)| {
            let value = path.iter().try_fold(arguments, |node, key| node.get(key))?;
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Bool(_) | Value::Number(_) => value.to_string(),
                _ => return None,
            };
            Some((format!("Mcp-Param-{header}"), header_value(&text)))
        })
        .collect()
}

/// What `server/discover` answered: whether the server speaks [`MODERN_VERSION`].
pub(crate) fn speaks_modern(result: &Value) -> bool {
    result
        .get("supportedVersions")
        .and_then(Value::as_array)
        .is_some_and(|versions| versions.iter().any(|v| v == MODERN_VERSION))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_values_are_plain_or_base64() {
        assert_eq!(header_value("browser_navigate"), "browser_navigate");
        assert_eq!(header_value(" x"), "=?base64?IHg=?=");
        assert_eq!(header_value("é"), "=?base64?w6k=?=");
        assert_eq!(header_value(""), "=?base64??=");
    }

    #[test]
    fn annotated_arguments_become_param_headers() {
        let schema = json!({
            "type": "object",
            "properties": {
                "repo": { "type": "string", "x-mcp-header": "Repo" },
                "deep": { "type": "object", "properties": {
                    "flag": { "type": "boolean", "x-mcp-header": "Flag" } } },
                "list": { "type": "array", "items": { "type": "string", "x-mcp-header": "No" } },
                "bad": { "type": "object", "x-mcp-header": "Obj" }
            }
        });
        let params = header_params(&schema);
        assert_eq!(params.len(), 2, "{params:?}");
        let headers = param_headers(
            &params,
            &json!({ "repo": "a/b", "deep": { "flag": true }, "list": ["x"] }),
        );
        assert!(headers.contains(&("Mcp-Param-Repo".into(), "a/b".into())));
        assert!(headers.contains(&("Mcp-Param-Flag".into(), "true".into())));
    }
}
