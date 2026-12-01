//! The namespace's top-level JSON variables, kept in the host's memory to be set again
//! in a kernel that restarts within the same session (crash, cap, mode change): flag
//! `kernel.rlm_variables`. Never written anywhere: closing the task or stopping the host
//! loses them, and a reopened task starts with an empty kernel, as before.
//!
//! The snapshot comes with a cell's final result, from a process that runs the cell's
//! code: it is untrusted, checked and bounded here when received, and checked again for
//! secrets when given back.
use crate::secret_values::{forms::MIN_FORM_CHARS, SecretValues};
use serde_json::{Map, Value};

/// Shared with `VARIABLE_ENTRY`, `VARIABLE_TOTAL`, `VARIABLE_NAMES` and
/// `VARIABLE_DEPTH` of the kernel, which keeps to them before sending.
const MAX_ENTRY: usize = 1024 * 1024;
const MAX_TOTAL: usize = 4 * MAX_ENTRY;
const MAX_NAMES: usize = 256;
/// Containers nested in a value, the value itself included.
const MAX_DEPTH: usize = 32;
/// The kernel's own names: never kept nor set from a snapshot.
const KERNEL_NAMES: [&str; 2] = ["termorcharness", "HostError"];
/// Python's keywords: not names a namespace may be given back.
const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];
/// A float at least this large may be an integer read back as a float: refused.
const FLOAT_MAX: f64 = 9_223_372_036_854_775_808.0;

/// The last snapshot a cell left, if any.
#[derive(Default)]
pub(in crate::harness) struct Variables {
    snapshot: Option<Map<String, Value>>,
}

/// A name the kernel may be given back: an ASCII identifier, not private, not a keyword,
/// not one the kernel sets itself.
fn variable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !KERNEL_NAMES.contains(&name)
        && !KEYWORDS.contains(&name)
}

/// Whether `text`, decoded, holds a secret: of a known format, or a value of the task's
/// secret files in any of its forms.
fn secret(text: &str, secrets: &SecretValues) -> bool {
    crate::taint::holds_secret(text)
        || (!secrets.is_empty()
            && !secrets
                .find_in_value(&Value::String(text.into()))
                .is_empty())
}

/// Pure JSON as the kernel keeps it, nested at most `MAX_DEPTH`, without a secret in any
/// key, string or number. Integers beyond 64 bits arrive as large floats: refused.
fn clean(value: &Value, depth: usize, secrets: &SecretValues) -> bool {
    match value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(number) => {
            let fits = number.is_i64()
                || number.is_u64()
                || number
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && f.abs() < FLOAT_MAX);
            let text = number.to_string();
            fits && (text.len() < MIN_FORM_CHARS || !secret(&text, secrets))
        }
        Value::String(text) => !secret(text, secrets),
        Value::Array(items) => {
            depth < MAX_DEPTH && items.iter().all(|item| clean(item, depth + 1, secrets))
        }
        Value::Object(map) => {
            depth < MAX_DEPTH
                && map
                    .iter()
                    .all(|(key, item)| !secret(key, secrets) && clean(item, depth + 1, secrets))
        }
    }
}

/// The variables of `map` the kernel may be given back now, the smallest first within
/// [`MAX_TOTAL`]; the largest are left out.
fn checked(map: &Map<String, Value>, secrets: &SecretValues) -> Map<String, Value> {
    let mut sized: Vec<_> = map
        .iter()
        .filter(|(name, value)| {
            variable_name(name) && !secret(name, secrets) && clean(value, 0, secrets)
        })
        .filter_map(|(name, value)| {
            let size = serde_json::to_vec(value).ok()?.len();
            (size <= MAX_ENTRY).then_some((size + name.len() + 4, name, value))
        })
        .collect();
    sized.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    let mut used = 2;
    let mut kept = Map::new();
    for (size, name, value) in sized {
        if used + size <= MAX_TOTAL {
            used += size;
            kept.insert(name.clone(), value.clone());
        }
    }
    kept
}

impl Variables {
    /// What a cell that Python ended (failed or not) reported. No snapshot: the previous
    /// one stays. A malformed one (not an object, too many names) replaces it with none.
    pub(in crate::harness) fn received(&mut self, values: Option<Value>, secrets: &SecretValues) {
        self.snapshot = match values {
            None => return,
            Some(Value::Object(map)) if map.len() <= MAX_NAMES => Some(checked(&map, secrets)),
            Some(_) => None,
        };
    }

    /// An interrupted cell, a tainted session, a restore: nothing is kept.
    pub(in crate::harness) fn discard(&mut self) {
        self.snapshot = None;
    }

    /// For a kernel that starts: the snapshot, checked again against the secrets known
    /// now.
    pub(in crate::harness) fn restore(&self, secrets: &SecretValues) -> Map<String, Value> {
        self.snapshot
            .as_ref()
            .map(|map| checked(map, secrets))
            .unwrap_or_default()
    }

    pub(in crate::harness) fn is_empty(&self) -> bool {
        self.snapshot.as_ref().is_none_or(Map::is_empty)
    }
}

/// What the model reads when kept variables were set again in a new kernel: a count,
/// never their names.
pub(in crate::harness) fn restored_note(count: usize) -> String {
    format!(
        "{count} JSON variable(s) of earlier cells were set again in the new Python kernel \
         before this cell; list the namespace to see them. Nothing else is there: redo \
         imports, functions, other objects and open files."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PEM: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA1c2Vjb25kIGxpbmUgb2YgYSBrZXk\n-----END RSA PRIVATE KEY-----\n";

    fn env() -> SecretValues {
        SecretValues::new(&[(".env".into(), vec!["Tr0ub4dor-and-3-horses".into()])])
    }

    fn kept(variables: &Variables) -> Vec<String> {
        variables
            .restore(&SecretValues::default())
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn a_forged_snapshot_keeps_only_valid_bounded_clean_variables() {
        assert!(
            crate::taint::holds_secret(PEM),
            "the decoded key is detected"
        );
        let mut deep = json!(1);
        for _ in 0..MAX_DEPTH {
            deep = json!([deep]);
        }
        let mut deeper = deep.clone();
        deeper = json!([deeper]);
        let frame = json!({
            "rows": [1, 2], "deep": deep, "deeper": deeper,
            "_private": 1, "termorcharness": 1, "HostError": 1, "None": 1, "lambda": 1,
            "a-b": 1, "été": 1, "9lives": 1,
            "huge": "x".repeat(MAX_ENTRY), "env": "Tr0ub4dor-and-3-horses",
            "pem": PEM, "nested": {"k": [PEM]},
            "keyed": {"ghp_abcdefghijklmnopqrstuvwxyz0123456789": 1},
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789": 1,
            "big": 1e30, "large": u64::MAX, "small": i64::MIN,
        });
        let mut variables = Variables::default();
        variables.received(Some(frame), &env());
        assert_eq!(kept(&variables), ["deep", "large", "rows", "small"]);
    }

    #[test]
    fn a_missing_snapshot_keeps_the_last_and_a_malformed_one_drops_it() {
        let secrets = SecretValues::default();
        let mut variables = Variables::default();
        variables.received(Some(json!({"rows": 1})), &secrets);
        variables.received(None, &secrets);
        assert_eq!(kept(&variables), ["rows"]);
        variables.received(Some(json!([1])), &secrets);
        assert!(variables.is_empty());
        variables.received(Some(json!({"rows": 1})), &secrets);
        let many: Map<_, _> = (0..=MAX_NAMES)
            .map(|i| (format!("v{i}"), json!(i)))
            .collect();
        variables.received(Some(Value::Object(many)), &secrets);
        assert!(variables.is_empty());
        // A later snapshot replaces the earlier one whole: a deleted variable is gone.
        variables.received(Some(json!({"a": 1, "b": 2})), &secrets);
        variables.received(Some(json!({"b": 3})), &secrets);
        assert_eq!(
            variables.restore(&secrets),
            *json!({"b": 3}).as_object().unwrap()
        );
    }

    #[test]
    fn the_largest_are_left_out_and_a_value_now_secret_is_not_given_back() {
        let secrets = SecretValues::default();
        let mut variables = Variables::default();
        let big = "x".repeat(MAX_ENTRY - 2);
        let frame: Map<_, _> = (0..5)
            .map(|i| (format!("big{i}"), json!(big)))
            .chain([("password".to_owned(), json!("Tr0ub4dor-and-3-horses"))])
            .collect();
        variables.received(Some(Value::Object(frame)), &secrets);
        assert_eq!(kept(&variables), ["big0", "big1", "big2", "password"]);
        let restored: Vec<_> = variables.restore(&env()).keys().cloned().collect();
        assert_eq!(restored, ["big0", "big1", "big2"]);
    }

    #[test]
    fn the_note_names_nothing() {
        assert!(restored_note(2).starts_with("2 JSON variable(s)"));
    }
}
