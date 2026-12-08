//! What a display or the journal shows of text a project, a package or a server wrote:
//! one projection, in one order. Every masking runs on the original text first (the
//! task's known secrets, the journal's own redaction of private keys and token formats,
//! both needing the real line breaks and tabs), then [`printable`] writes it on one
//! line, nothing hidden. A value is projected once, where it leaves for a display or
//! the journal: the escaping is injective, not idempotent.
use crate::secret_values::SecretValues;
use serde_json::Value;
use termorcharness_mcp::redact::{printable, printable_value};

/// `text` masked by the journal's redaction, then escaped: for a display outside a
/// task (the window's listings, the probe, the trust views).
pub(crate) fn text(text: &str) -> String {
    printable(&termorcharness_store::redact::redact(text))
}

/// A server's name as a display returns it: a valid name
/// ([`termorcharness_mcp::valid_name`]: letters, digits, `-` and `_`) is an identifier a
/// client sends back to probe, turn off or remove the server, so it comes back exactly
/// as it is, never masked (`sk-…` is a fine name) nor escaped (it has nothing to
/// escape); any other text is projected as [`text`]. Such a name can come only from a
/// file, and no action takes it.
pub(crate) fn identifier(name: &str) -> String {
    match termorcharness_mcp::valid_name(name) {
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

/// `payload` masked with `values` (a task's known secrets, the journal's redaction
/// included) or, without them, by the journal's redaction alone; then escaped.
pub(crate) fn value(payload: &mut Value, values: Option<&SecretValues>) {
    match values {
        Some(values) => {
            values.sanitize_value(payload);
        }
        None => termorcharness_store::redact::redact_value(payload),
    }
    printable_value(payload);
}
