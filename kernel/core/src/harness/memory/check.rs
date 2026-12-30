//! What a note may say: one line of plain text, with no secret this machine knows of. Run
//! again at every approval, on the exact text that would be kept. A refusal never repeats it.
use super::MemoryError;
use crate::harness::secrets;
use crate::secret_values::SecretValues;
use orcharness_kernel_mcp::redact::printable;
use orcharness_kernel_store::redact;
use std::path::Path;
use std::sync::Arc;

/// UTF-8 bytes of one note.
pub(super) const NOTE_LIMIT: usize = 1024;

/// Whether a display shows `text` as it is: on one line, nothing hidden. A backslash is not
/// hidden, only doubled by [`printable`].
pub(super) fn plain(text: &str) -> bool {
    printable(text) == text.replace('\\', "\\\\")
}

/// `text` as it would be kept, without the blanks around it, or why it is refused.
pub(super) fn note(text: &str, known: &[Arc<SecretValues>]) -> Result<String, MemoryError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(MemoryError::Text("a note needs a text"));
    }
    if text.len() > NOTE_LIMIT {
        return Err(MemoryError::Long(text.len()));
    }
    // Before the shape: a private key pasted whole is a secret first.
    if !redact::ranges(text).is_empty() || known.iter().any(|values| !values.find(text).is_empty())
    {
        return Err(MemoryError::Secret);
    }
    if !plain(text) {
        return Err(MemoryError::Text(
            "a note is one line of plain text: remove its line breaks, control and invisible characters",
        ));
    }
    Ok(text.to_owned())
}

/// The values of the secret files of `project`, for a note that no open session checks. A
/// secret file that cannot be read refuses the note: it could hold what the note says.
pub(super) fn known(project: &Path) -> Result<Arc<SecretValues>, MemoryError> {
    let mut found = secrets::values_strict(project).map_err(|_| MemoryError::Unchecked)?;
    found.extend(secrets::remote_passwords(project));
    Ok(Arc::new(SecretValues::new(&found)))
}
