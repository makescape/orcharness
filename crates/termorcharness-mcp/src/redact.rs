//! What may be shown of a server: a command or URL can hold a token (`--api-key
//! sk-…`, `?key=…`, a value resolved from `${TOKEN}`). The journal, the trust card
//! and the window read them through here, never as given.

/// Replaces a masked value.
pub const MASK: &str = "***";

/// Shortest value of a variable that is masked: shorter ones (`1`, `on`) would
/// cut every other word of the text, and are no secret worth hiding.
const SHORTEST_SECRET: usize = 4;

/// Words that, in a flag or a key, say its value is a secret.
const SECRET_WORDS: [&str; 10] = [
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api-key",
    "api_key",
    "auth",
    "credential",
    "private",
];

/// Prefixes of well-known tokens (OpenAI, Stripe, GitHub, GitLab, Slack, AWS,
/// Google, JWT, npm, PyPI, Hugging Face).
const TOKEN_PREFIXES: [&str; 20] = [
    "sk-",
    "sk_",
    "rk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "eyJ",
    "npm_",
    "hf_",
];

/// `NAME` of `${NAME}` or of a variable given to a server.
pub fn variable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 128
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `text` with each of `secrets` replaced by [`MASK`], the longest first.
pub fn mask(text: &str, secrets: &[String]) -> String {
    let mut secrets: Vec<&String> = secrets
        .iter()
        .filter(|s| s.len() >= SHORTEST_SECRET)
        .collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut text = text.to_owned();
    for secret in secrets {
        if text.contains(secret.as_str()) {
            text = text.replace(secret.as_str(), MASK);
        }
    }
    text
}

/// Every string of `value` masked as [`mask`] does: a server's answer, which may
/// echo a header or a variable, before anything reads or keeps it.
pub fn mask_value(value: &mut serde_json::Value, secrets: &[String]) {
    match value {
        serde_json::Value::String(text) => {
            let masked = mask(text, secrets);
            if masked != *text {
                *text = masked;
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| mask_value(v, secrets)),
        serde_json::Value::Object(map) => map.values_mut().for_each(|v| mask_value(v, secrets)),
        _ => {}
    }
}

fn secret_word(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|word| lower.contains(word))
}

/// A value that reads as a token: a known prefix, or a long run of letters and
/// digits with neither a path nor a package name in it.
pub fn looks_secret(value: &str) -> bool {
    let value = value.trim();
    let value = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("Basic "))
        .unwrap_or(value);
    if value.len() >= 12 && TOKEN_PREFIXES.iter().any(|p| value.starts_with(p)) {
        return true;
    }
    value.len() >= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_+=".contains(&b))
        && value.bytes().any(|b| b.is_ascii_digit())
        && value.bytes().any(|b| b.is_ascii_alphabetic())
}

/// A command as it may be shown: values of variables masked, then each argument
/// that reads as a secret, the value of a `--token=…` or `TOKEN=…`, and the
/// argument after a `--api-key` flag.
pub fn command(argv: &[String], secrets: &[String]) -> Vec<String> {
    let mut shown = Vec::with_capacity(argv.len());
    let mut hide_next = false;
    for arg in argv {
        let masked = mask(arg, secrets);
        if std::mem::take(&mut hide_next) && !arg.starts_with('-') {
            shown.push(MASK.to_owned());
            continue;
        }
        if let Some((key, value)) = masked.split_once('=') {
            if !key.contains('/') && secret_word(key) && !value.is_empty() && value != MASK {
                shown.push(format!("{key}={MASK}"));
                continue;
            }
        }
        if masked.starts_with('-') && !masked.contains('=') && secret_word(&masked) {
            hide_next = true;
            shown.push(masked);
        } else if looks_secret(&masked) {
            shown.push(MASK.to_owned());
        } else {
            shown.push(masked);
        }
    }
    shown
}

/// A URL as it may be shown: values of variables masked, then a password before
/// the host and each query value that reads as a secret or has a secret name.
pub fn url(url: &str, secrets: &[String]) -> String {
    let masked = mask(url, secrets);
    let (base, fragment) = match masked.split_once('#') {
        Some((base, fragment)) => (base.to_owned(), Some(fragment.to_owned())),
        None => (masked.clone(), None),
    };
    let (address, query) = match base.split_once('?') {
        Some((address, query)) => (address.to_owned(), Some(query.to_owned())),
        None => (base, None),
    };
    let mut shown = match address.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            match rest[..end].rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://{MASK}@{host}{}", &rest[end..]),
                None => address.clone(),
            }
        }
        None => address.clone(),
    };
    if let Some(query) = query {
        let pairs: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((key, value))
                    if secret_word(key)
                        || key.eq_ignore_ascii_case("key")
                        || looks_secret(value) =>
                {
                    format!("{key}={MASK}")
                }
                _ => pair.to_owned(),
            })
            .collect();
        shown = format!("{shown}?{}", pairs.join("&"));
    }
    match fragment {
        Some(fragment) => format!("{shown}#{fragment}"),
        None => shown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_command_keeps_its_words_and_loses_its_tokens() {
        let argv = strings(&[
            "npx",
            "-y",
            "@modelcontextprotocol/server-github",
            "--token",
            "abc123",
            "--api-key=sk-live-0123456789",
            "GITHUB_TOKEN=whatever",
            "ghp_0123456789abcdefghij",
            "--verbose",
            "deadbeefdeadbeefdeadbeefdeadbeef00",
            "/usr/local/lib/node_modules/some-server-with-a-long-name-123/index.js",
            "--from-var=resolved-value",
        ]);
        let shown = command(&argv, &strings(&["resolved-value"]));
        assert_eq!(
            shown,
            strings(&[
                "npx",
                "-y",
                "@modelcontextprotocol/server-github",
                "--token",
                MASK,
                "--api-key=***",
                "GITHUB_TOKEN=***",
                MASK,
                "--verbose",
                MASK,
                "/usr/local/lib/node_modules/some-server-with-a-long-name-123/index.js",
                "--from-var=***",
            ])
        );
        // A flag that names a secret, followed by another flag: nothing to hide.
        let shown = command(&strings(&["srv", "--auth", "--port", "8080"]), &[]);
        assert_eq!(shown, strings(&["srv", "--auth", "--port", "8080"]));
    }

    #[test]
    fn a_url_loses_its_password_and_its_secret_query_values() {
        let secrets = strings(&["s3cr3t-from-var"]);
        assert_eq!(
            url(
                "https://user:pw@mcp.example.com/sse?key=abc&page=2&t=s3cr3t-from-var#x",
                &secrets
            ),
            "https://***@mcp.example.com/sse?key=***&page=2&t=***#x"
        );
        assert_eq!(
            url("http://127.0.0.1:8080/mcp", &[]),
            "http://127.0.0.1:8080/mcp"
        );
    }

    #[test]
    fn short_values_of_variables_are_not_masked_everywhere() {
        assert_eq!(
            mask("run on 1 port", &strings(&["1", "on"])),
            "run on 1 port"
        );
        assert_eq!(
            mask("a-long-token here", &strings(&["a-long-token"])),
            "*** here"
        );
    }

    #[test]
    fn variable_names_are_plain() {
        for good in ["TOKEN", "_X", "a1_b"] {
            assert!(variable_name(good), "{good}");
        }
        for bad in ["", "1A", "A-B", "A B", "A$"] {
            assert!(!variable_name(bad), "{bad}");
        }
    }
}
