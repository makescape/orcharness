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
