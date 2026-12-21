//! What may be shown of a server: a command or URL can hold a token (`--api-key
//! sk-…`, `?key=…`, a value resolved from `${TOKEN}`). The journal, the trust card
//! and the window read them through here, never as given.

/// Replaces a masked value.
pub const MASK: &str = "***";

/// Shortest secret that is masked: shorter ones (`1`, `on`, `prod`) would rewrite
/// ordinary words of an answer (`production_status`), and are not masked.
pub const SHORTEST_SECRET: usize = 8;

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

/// A server's secrets as masking applies them, computed once: those of
/// [`SHORTEST_SECRET`] bytes or more, each once, the longest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Masks(Vec<String>);

impl Masks {
    /// Builds the mask set from sufficiently long secrets, preferring longer matches.
    pub fn new(secrets: &[String]) -> Self {
        let mut kept: Vec<String> = secrets
            .iter()
            .filter(|s| s.len() >= SHORTEST_SECRET)
            .cloned()
            .collect();
        kept.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        kept.dedup();
        Self(kept)
    }

    /// Whether there are any candidate values long enough to mask.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `text` with each secret replaced by [`MASK`]; borrowed when none is in it.
    pub fn text<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let mut out = std::borrow::Cow::Borrowed(text);
        for secret in &self.0 {
            if out.contains(secret.as_str()) {
                out = std::borrow::Cow::Owned(out.replace(secret.as_str(), MASK));
            }
        }
        out
    }

    /// Every string and every object key of `value` masked: a server's answer, which
    /// may echo a header or a variable anywhere, a tool's `inputSchema` included.
    pub fn value(&self, value: &mut serde_json::Value) {
        if self.is_empty() {
            return;
        }
        match value {
            serde_json::Value::String(text) => {
                if let std::borrow::Cow::Owned(masked) = self.text(text) {
                    *text = masked;
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|v| self.value(v)),
            serde_json::Value::Object(map) => {
                map.values_mut().for_each(|v| self.value(v));
                if map
                    .keys()
                    .any(|key| matches!(self.text(key), std::borrow::Cow::Owned(_)))
                {
                    let entries = std::mem::take(map);
                    for (key, v) in entries {
                        map.insert(self.text(&key).into_owned(), v);
                    }
                }
            }
            _ => {}
        }
    }
}

/// `text` with each of `secrets` replaced by [`MASK`], the longest first ([`Masks`]).
pub fn mask(text: &str, secrets: &[String]) -> String {
    Masks::new(secrets).text(text).into_owned()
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

/// A character that can rewrite, hide or disguise what a line shows: C0 and C1 controls
/// (line feed, carriage return, ESC…), the line and paragraph separators, bidi marks,
/// embeddings, overrides and isolates, zero-width and invisible characters (space,
/// joiners, word joiner, invisible operators, U+FEFF, soft hyphen, Hangul fillers),
/// variation selectors and the tag block.
fn hides(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{034f}'
                | '\u{061c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{17b4}'
                | '\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
                | '\u{e0100}'..='\u{e01ef}'
        )
}

/// A combining mark, Unicode's general category Mark (`\p{M}`, from the Unicode tables
/// of the `regex` crate already in the workspace): a long run of them can cover a line.
fn combining(c: char) -> bool {
    static MARK: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\p{M}$").expect("a valid pattern"));
    !c.is_ascii() && MARK.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Combining marks shown as they are on one character; the next ones are escaped.
const COMBINING_RUN: usize = 2;

/// `text` as a display or the journal shows text a project, a package or a server
/// wrote: on one line, each character [`hides`] finds, and each combining mark past
/// [`COMBINING_RUN`] in a row, written `\u{…}`, and a backslash written `\\`, so two
/// different texts never show the same (a real U+200B and the six characters
/// `\u{200b}` stay apart) and two keys never merge. Not idempotent, by design: a value
/// is projected once, where it leaves for a display or the journal, after every
/// masking (`harness::shown` in `orcharness-kernel-core`), never again. Only for what is
/// shown: what runs keeps its text as written.
pub fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut run = 0;
    for c in text.chars() {
        run = if combining(c) { run + 1 } else { 0 };
        match c {
            '\\' => shown.push_str("\\\\"),
            _ if hides(c) || run > COMBINING_RUN => {
                shown.push_str(&format!("\\u{{{:x}}}", c as u32))
            }
            _ => shown.push(c),
        }
    }
    shown
}

/// [`printable`] on every string of `value`, object keys included (being injective, two
/// keys never become one): the projection of a whole display or journal payload.
pub fn printable_value(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => *text = printable(text),
        Value::Array(items) => items.iter_mut().for_each(printable_value),
        Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut item) in entries {
                printable_value(&mut item);
                map.insert(printable(&key), item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character that can rewrite or hide a line is shown escaped, a run of
    /// combining marks is bounded, plain text and its accents are kept.
    #[test]
    fn printable_shows_what_could_hide_or_rewrite_a_line() {
        let hidden = [
            '\n',
            '\r',
            '\u{1b}',
            '\u{85}',
            '\u{2028}',
            '\u{2029}',
            '\u{202e}',
            '\u{2066}',
            '\u{200b}',
            '\u{200c}',
            '\u{200d}',
            '\u{2060}',
            '\u{feff}',
            '\u{ad}',
            '\u{e0041}',
            '\u{fe0f}',
        ];
        for c in hidden {
            let shown = printable(&format!("a{c}b"));
            assert_eq!(shown, format!("a\\u{{{:x}}}b", c as u32));
        }
        assert_eq!(printable("déjà vu: ./safe-mcp"), "déjà vu: ./safe-mcp");
        assert_eq!(printable("e\u{301}"), "e\u{301}");
        assert_eq!(
            printable("a\u{301}\u{302}\u{303}\u{304}"),
            "a\u{301}\u{302}\\u{303}\\u{304}"
        );
        let mut value = serde_json::json!({ "k\ney": ["x\u{202e}y", 1, { "z": "\r" }] });
        printable_value(&mut value);
        assert_eq!(
            value,
            serde_json::json!({ "k\\u{a}ey": ["x\\u{202e}y", 1, { "z": "\\u{d}" }] })
        );
    }

    /// Two different texts never show the same: a real U+200B and the six characters
    /// `\u{200b}`, as paths of two executables; as keys, both entries stay.
    #[test]
    fn printable_never_shows_two_texts_alike_nor_merges_two_keys() {
        let (real, written) = ("./safe\u{200b}-mcp", "./safe\\u{200b}-mcp");
        assert_eq!(printable(real), "./safe\\u{200b}-mcp");
        assert_eq!(printable(written), "./safe\\\\u{200b}-mcp");
        assert_eq!(printable("C:\\tools"), "C:\\\\tools");
        let mut value = serde_json::json!({ real: 1, written: 2 });
        printable_value(&mut value);
        let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 2, "{value}");
        assert_eq!(value["./safe\\u{200b}-mcp"], 1);
        assert_eq!(value["./safe\\\\u{200b}-mcp"], 2);
    }

    /// Every mark of Unicode's category Mark counts in a run, those a hand list missed
    /// (U+05C4, U+0670, U+1CD0) included, alone or mixed with others.
    #[test]
    fn a_run_of_any_combining_marks_is_bounded() {
        for mark in ['\u{5c4}', '\u{670}', '\u{1cd0}'] {
            let run: String = std::iter::repeat_n(mark, 128).collect();
            let shown = printable(&format!("a{run}"));
            assert_eq!(shown.chars().filter(|c| *c == mark).count(), 2, "{mark:?}");
            assert_eq!(shown.matches("\\u{").count(), 126, "{mark:?}");
        }
        let mixed = "a\u{301}\u{5c4}\u{670}\u{1cd0}\u{302}";
        assert_eq!(printable(mixed), "a\u{301}\u{5c4}\\u{670}\\u{1cd0}\\u{302}");
        assert_eq!(
            printable("e\u{301}x\u{302}"),
            "e\u{301}x\u{302}",
            "a new letter starts a new run"
        );
    }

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

    #[test]
    fn masks_reach_keys_and_leave_short_values_and_untouched_text_alone() {
        let masks = Masks::new(&[
            "prod".into(),
            "secret-token-1".into(),
            "secret-token-1".into(),
        ]);
        assert!(matches!(
            masks.text("production_status"),
            std::borrow::Cow::Borrowed(_)
        ));
        let mut value = serde_json::json!({
            "secret-token-1": { "x": "a secret-token-1 b" }, "production_status": [1, "prod"],
        });
        masks.value(&mut value);
        assert_eq!(
            value,
            serde_json::json!({ "***": { "x": "a *** b" }, "production_status": [1, "prod"] })
        );
        assert!(Masks::new(&["short".into()]).is_empty());
    }
}
