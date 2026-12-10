//! What a display or the journal shows of text a project, a package or a server wrote:
//! one projection, in one order. Every masking runs on the original text first (the
//! task's known secrets, the journal's own redaction of private keys and token formats,
//! both needing the real line breaks and tabs), then [`printable`] writes it on one
//! line, nothing hidden. A value is projected once, where it leaves for a display or
//! the journal: the escaping is injective, not idempotent.
use crate::secret_values::SecretValues;
use orcharness_kernel_mcp::redact::{printable, printable_value};
use serde_json::Value;

/// `text` masked by the journal's redaction, then escaped: for a display outside a
/// task (the window's listings, the probe, the trust views).
pub(crate) fn text(text: &str) -> String {
    printable(&orcharness_kernel_store::redact::redact(text))
}

/// A server's name as a display returns it: a valid name
/// ([`orcharness_kernel_mcp::valid_name`]: letters, digits, `-` and `_`) is an identifier a
/// client sends back to probe, turn off or remove the server, so it comes back exactly
/// as it is, never masked (`sk-…` is a fine name) nor escaped (it has nothing to
/// escape); any other text is projected as [`text`]. Such a name can come only from a
/// file, and no action takes it.
pub(crate) fn identifier(name: &str) -> String {
    match orcharness_kernel_mcp::valid_name(name) {
        true => name.to_owned(),
        false => text(name),
    }
}

/// [`value`] on `payload`, the string at `key` of each object of `lists` (top-level
/// arrays of `payload`) kept as an [`identifier`].
pub(crate) fn value_with_names(
    payload: &mut Value,
    values: Option<&SecretValues>,
    lists: &[&str],
    key: &str,
) {
    let mut names = Vec::new();
    for list in lists {
        for item in payload[*list].as_array_mut().into_iter().flatten() {
            names.push(item.as_object_mut().and_then(|object| object.remove(key)));
        }
    }
    value(payload, values);
    let mut names = names.into_iter();
    for list in lists {
        for item in payload[*list].as_array_mut().into_iter().flatten() {
            if let Some(Value::String(name)) = names.next().flatten() {
                item[key] = Value::String(identifier(&name));
            }
        }
    }
}

/// `text` masked with `values` (a task's known secrets, the journal's redaction
/// included) or, without them, by the journal's redaction alone.
fn masked(text: &str, values: Option<&SecretValues>) -> String {
    match values {
        Some(values) => values.sanitize(text).text,
        None => orcharness_kernel_store::redact::redact(text),
    }
}

/// `text` [`masked`], then on one line ([`printable`]).
pub(crate) fn line(text: &str, values: Option<&SecretValues>) -> String {
    printable(&masked(text, values))
}

/// `text` [`masked`], then each of its lines [`printable`]: its line breaks kept, every
/// other character that could hide or rewrite a line escaped. For a text meant to be
/// read as several lines (an MCP prompt sent as the user's message).
pub(crate) fn lines(text: &str, values: Option<&SecretValues>) -> String {
    let masked = masked(text, values);
    let lines: Vec<String> = masked.split('\n').map(printable).collect();
    lines.join("\n")
}

/// `text` as one quoted field for the model, as the kernel's `_mcp_quoted` prints a
/// server's text: masked first (with `values`, else by the journal's redaction), then
/// [`printable`] with its quotes escaped, so it can neither end its field nor start a
/// line; past `limit` characters of the escaped form, cut and marked `…" [cut]`.
pub(crate) fn quoted(text: &str, values: Option<&SecretValues>, limit: usize) -> String {
    let escaped = line(text, values).replace('"', "\\\"");
    match escaped.char_indices().nth(limit) {
        Some((cut, _)) => format!("\"{}…\" [cut]", &escaped[..cut]),
        None => format!("\"{escaped}\""),
    }
}

/// `payload` masked with `values` (a task's known secrets, the journal's redaction
/// included) or, without them, by the journal's redaction alone; then escaped.
pub(crate) fn value(payload: &mut Value, values: Option<&SecretValues>) {
    match values {
        Some(values) => {
            values.sanitize_value(payload);
        }
        None => orcharness_kernel_store::redact::redact_value(payload),
    }
    printable_value(payload);
}
