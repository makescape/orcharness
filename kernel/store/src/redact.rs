//! Secret redaction applied to every journaled payload, before writing.
//! Heuristics for token prefixes, PEM private keys and URL passwords.
use serde_json::Value;
use std::ops::Range;

/// Replacement printed in place of secret content matched by the filters.
pub const REDACTED: &str = "[secret expurgé]";

/// (prefix, minimum length of the token body after the prefix)
///
/// The formats `orcharness-kernel-mcp` masks (`TOKEN_PREFIXES`), with a body long enough that
/// a word of code (`hf_model`, `npm_config_cache`) is not one. Left out, as words of free
/// text would match them: `eyJ` (any base64 JSON), `ASIA` (`ASIA_PACIFIC_...`), and the bare
/// `sk_` and `rk_` (`desk_...`); Stripe's live keys are here by their full prefix.
const PREFIXES: &[(&str, usize)] = &[
    ("sk-ant-", 16),
    ("sk-proj-", 16),
    ("sk-", 32),
    ("sk_live_", 24),
    ("rk_live_", 24),
    ("ghp_", 30),
    ("gho_", 30),
    ("ghu_", 30),
    ("ghs_", 30),
    ("ghr_", 30),
    ("github_pat_", 30),
    ("glpat-", 20),
    ("xoxb-", 20),
    ("xoxp-", 20),
    ("xoxa-", 20),
    ("xapp-", 20),
    ("AKIA", 16),
    ("AIza", 35),
    ("ya29.", 30),
    ("npm_", 36),
    ("hf_", 34),
    ("Bearer ", 20),
];

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
}

/// Letters in a row that no word of an address reaches.
const LONGEST_WORD: usize = 20;

/// Whether the bare `sk-` at `at` ends a word ("task-specific-ai-agents-by-2026-…" in an address)
/// and only words follow it: lowercase letters or digits, never both in one. Both are needed: a key
/// glued to a letter mixes them or holds a long run, and stays one. Read as a secret, such an
/// address taints the whole session.
fn inside_a_slug(text: &str, at: usize, body: &str) -> bool {
    let word = |word: &str| {
        word.len() < LONGEST_WORD
            && (word.bytes().all(|b| b.is_ascii_lowercase())
                || word.bytes().all(|b| b.is_ascii_digit()))
    };
    text[..at].ends_with(|c: char| c.is_ascii_lowercase())
        && body.split(|c: char| !c.is_ascii_alphanumeric()).all(word)
}

/// Returns the input with recognized private keys, token formats and URL passwords masked.
pub fn redact(text: &str) -> String {
    replace(text, &ranges(text))
}

/// Where [`redact`] replaces in `text`: the byte ranges of its private keys and
/// tokens of a known format, found in `text` as it is, sorted, and merged when
/// they overlap or touch. Another masking (the known values of `orcharness-kernel-core`)
/// adds its own ranges to these before [`replace`], so that neither cuts what the
/// other would have found.
pub fn ranges(text: &str) -> Vec<Range<usize>> {
    let mut found = pem_ranges(text);
    found.extend(url_password_ranges(text));
    for (prefix, min) in PREFIXES {
        // The run of token characters last measured: a body that starts in it ends
        // where it ends, so each run is read once however many prefixes it holds.
        let mut run: Range<usize> = 0..0;
        let mut from = 0;
        while let Some(at) = text[from..].find(prefix).map(|at| from + at) {
            let body_start = at + prefix.len();
            if body_start < run.start || body_start > run.end {
                let len = text[body_start..]
                    .char_indices()
                    .find(|(_, c)| !is_token_char(*c))
                    .map_or(text.len() - body_start, |(i, _)| i);
                run = body_start..body_start + len;
            }
            // A token glued to a preceding word ("task-sk-…") is still a token.
            let slug = *prefix == "sk-" && inside_a_slug(text, at, &text[body_start..run.end]);
            if run.end - body_start >= *min && !slug {
                found.push(at..run.end);
            }
            // Every occurrence, even inside a body: `Bearer Bearer <token>` holds two
            // candidates, and the second is the token. Every prefix starts in ASCII.
            from = at + 1;
        }
    }
    merge(found)
}

/// The authority ends at the path, query or fragment, or where a URL in prose ends.
fn authority_end(text: &str) -> usize {
    text.find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\\' | '"' | '<' | '>'))
        .unwrap_or(text.len())
}

/// The password of a kernel's proxy URL (`http://<credential>:orcharness@127.0.0.1:<port>`),
/// a word that hides nothing: its credential opens the proxy to that kernel alone. Read as a
/// secret, it would taint every cell that prints its environment.
pub const PROXY_PASSWORD: &str = "orcharness";

/// Password byte ranges in explicit URLs. Git's scp-style paths have no scheme
/// separator, and an authority without a password contributes no range.
pub fn url_password_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    text.match_indices("://").filter_map(|(separator, _)| {
        let start = separator + 3;
        let rest = &text[start..];
        let (userinfo, host) = rest[..authority_end(rest)].rsplit_once('@')?;
        let (user, password) = userinfo.split_once(':')?;
        let end = start + userinfo.len();
        let proxy = password == PROXY_PASSWORD && host.starts_with("127.0.0.1:");
        (!password.is_empty() && !host.is_empty() && !proxy).then_some(start + user.len() + 1..end)
    })
}

/// The password in a URL authority may still be growing until a delimiter arrives.
fn url_password_start(text: &str) -> Option<usize> {
    let (before, authority) = text.rsplit_once("://")?;
    let colon = authority.find(':')?;
    (authority_end(authority) == authority.len() && !authority[..colon].contains('@'))
        .then_some(before.len() + 3 + colon + 1)
}

/// The earliest place a token of a known format that reaches `at` in `text` may start:
/// the start of the run of token characters that ends at `at`, moved back over each
/// prefix that holds a character outside a token (`Bearer `) and the run before it,
/// or an unfinished URL password.
/// Text cut there and redacted piece by piece, as a stream does, hides every token
/// [`ranges`] would find in the whole text up to `at`, wherever the next pieces cut it.
/// `at` must be a char boundary of `text`.
pub fn token_start(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let url = url_password_start(&text[..at]).unwrap_or(at);
    let mut start = at;
    loop {
        while start > 0 && is_token_char(char::from(bytes[start - 1])) {
            start -= 1;
        }
        // Only `Bearer ` holds a character outside a token, and only as its last one
        // (`a_prefix_leaves_a_token_only_at_its_end`): the run before it is all that remains.
        let bridged = PREFIXES
            .iter()
            .map(|(prefix, _)| *prefix)
            .filter(|prefix| !prefix.chars().all(is_token_char))
            .find(|prefix| text[..start].ends_with(prefix));
        match bridged {
            Some(prefix) => start -= prefix.len(),
            None => return start.min(url),
        }
    }
}

/// `ranges` sorted, those that overlap or touch made one.
pub fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// `text` with each of `ranges` (sorted, apart, on char boundaries) replaced by [`REDACTED`].
pub fn replace(text: &str, ranges: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for range in ranges {
        out.push_str(&text[last..range.start]);
        out.push_str(REDACTED);
        last = range.end;
    }
    out.push_str(&text[last..]);
    out
}

/// The first occurrence of `needle` at or after a position, for positions that
/// only grow: the text after the last answer is not read again.
struct Finder<'a> {
    text: &'a str,
    needle: &'static str,
    /// The last position asked from, and the answer.
    last: Option<(usize, Option<usize>)>,
}

impl<'a> Finder<'a> {
    fn new(text: &'a str, needle: &'static str) -> Self {
        Self {
            text,
            needle,
            last: None,
        }
    }

    fn from(&mut self, from: usize) -> Option<usize> {
        if let Some((asked, found)) = self.last {
            if asked <= from && found.is_none_or(|at| at >= from) {
                return found;
            }
        }
        let found = self.text[from..].find(self.needle).map(|at| from + at);
        self.last = Some((from, found));
        found
    }
}

/// Linear in `text`: each delimiter is searched forward only, so a text that
/// repeats `-----BEGIN ` without an end is read once, not once per occurrence.
fn pem_ranges(text: &str) -> Vec<Range<usize>> {
    let mut begins = Finder::new(text, "-----BEGIN ");
    let mut lf = Finder::new(text, "-----\n");
    let mut crlf = Finder::new(text, "-----\r\n");
    let mut private = Finder::new(text, "PRIVATE KEY");
    let mut ends = Finder::new(text, "-----END ");
    let mut closes = Finder::new(text, "-----");
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(start) = begins.from(from) {
        // The header line ends with LF or CRLF: a key copied from Windows is a key all the same.
        let header_end = [lf.from(start), crlf.from(start)]
            .into_iter()
            .flatten()
            .min();
        let is_private = header_end.is_some_and(|end| {
            private
                .from(start)
                .is_some_and(|at| at + "PRIVATE KEY".len() <= end)
        });
        if !is_private {
            from = start + 11;
            continue;
        }
        // Up to the END line, or the end of the text when it is cut off.
        let end = ends
            .from(start)
            .and_then(|end| closes.from(end + 9).map(|close| close + 5))
            .unwrap_or(text.len());
        found.push(start..end);
        from = end;
    }
    found
}

/// The base64 of an image never reaches the journal: a `data:image/…;base64,`
/// URL, the `data` of an MCP image part, the `source.data` of an image block.
/// Orcharness journals its own images by sha256 (`kernel.image`); this catches what
/// an engine event or a tool result could carry anyway.
pub fn strip_images(value: &mut Value) {
    match value {
        Value::String(text) if is_image_url(text) => {
            let mime = text["data:".len()..text.find(';').unwrap_or(5)].to_owned();
            *text = format!("[image {mime} omitted: {} characters]", text.len());
        }
        Value::Array(items) => items.iter_mut().for_each(strip_images),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") {
                let source = map.get_mut("source").and_then(Value::as_object_mut);
                for data in source.into_iter().map(|s| s.get_mut("data")) {
                    omit(data);
                }
                omit(map.get_mut("data"));
            }
            map.values_mut().for_each(strip_images);
        }
        _ => {}
    }
}

/// `data:image/<type>;base64,` then base64 only, to its end.
fn is_image_url(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("data:image/") else {
        return false;
    };
    rest.split_once(";base64,").is_some_and(|(_, data)| {
        data.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    })
}

fn omit(data: Option<&mut Value>) {
    if let Some(Value::String(text)) = data {
        *text = format!("[image omitted: {} characters]", text.len());
    }
}

/// Masks recognized secrets in JSON string values recursively, leaving object keys in place.
pub fn redact_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            let redacted = redact(s);
            if redacted != *s {
                *s = redacted;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_value),
        Value::Object(map) => map.values_mut().for_each(redact_value),
        _ => {}
    }
}

#[cfg(test)]
#[test]
fn url_redaction_keeps_usernames_and_scp_paths() {
    let source =
        "https://u:longpassword@host/x user@example.test:o/r.git user@host http://user@host/x";
    assert_eq!(
        redact(source),
        format!(
            "https://u:{REDACTED}@host/x user@example.test:o/r.git user@host http://user@host/x"
        )
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cell that prints its environment shows the proxy of its kernel: no secret in it, and
    /// nothing to taint its task. The same word anywhere else is a password.
    #[test]
    fn the_url_of_a_kernels_proxy_is_no_secret() {
        let url = format!("HTTPS_PROXY=http://0123abcd:{PROXY_PASSWORD}@127.0.0.1:50123\n");
        assert!(ranges(&url).is_empty());
        for secret in [
            url.replace("127.0.0.1:", "example.test:"),
            url.replace(PROXY_PASSWORD, "hunter2hunter2"),
        ] {
            assert_eq!(ranges(&secret).len(), 1, "{secret}");
        }
    }

    #[test]
    fn the_base64_of_an_image_is_left_out_wherever_it_is() {
        let mut value = serde_json::json!({
            "contentItems": [
                { "type": "inputText", "text": "data:image/png;base64, in a sentence" },
                { "type": "inputImage", "imageUrl": "data:image/png;base64,iVBORw0KGgo=" },
            ],
            "content": [{ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" }],
            "block": { "type": "image", "source": { "type": "base64", "data": "/9j/4AAQ" } },
            "other": { "type": "text", "data": "kept" },
        });
        strip_images(&mut value);
        assert_eq!(
            value["contentItems"][0]["text"],
            "data:image/png;base64, in a sentence"
        );
        assert_eq!(
            value["contentItems"][1]["imageUrl"],
            "[image image/png omitted: 34 characters]"
        );
        assert_eq!(
            value["content"][0]["data"],
            "[image omitted: 12 characters]"
        );
        assert_eq!(value["content"][0]["mimeType"], "image/png");
        assert_eq!(
            value["block"]["source"]["data"],
            "[image omitted: 8 characters]"
        );
        assert_eq!(value["other"]["data"], "kept");
    }

    #[test]
    fn known_tokens_are_replaced_and_short_lookalikes_kept() {
        let text = "key sk-ant-api03-AbCdEfGhIjKlMnOpQrStUv end, scikit sk-learn, ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let out = redact(text);
        assert!(!out.contains("AbCdEf"));
        assert!(!out.contains("ghp_abc"));
        assert!(out.contains("sk-learn"));
        assert!(out.starts_with("key [secret expurgé] end"));
    }

    /// A search result read on 25/12/2026 made a session tainted, and its later searches refused.
    #[test]
    fn an_address_with_a_word_that_ends_in_sk_is_no_key() {
        for address in [
            "https://example.com/40-percent-of-apps-will-feature-task-specific-ai-agents-by-2026-up-from",
            "https://example.com/a-risk-based-approach-to-artificial-intelligence-regulation.html",
        ] {
            assert_eq!(redact(address), address);
            assert!(ranges(address).is_empty());
        }
        // Built at run time: no literal token in the source.
        let key = format!("sk-{}", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789");
        let routed = format!("sk-or-v1-{}", "0123456789abcdef".repeat(4));
        // Short runs do not make words of it.
        let chopped = "sk-Q7h2p-Kx7-Wr1-Ua6-Tail9-b4c-d5e-f6g-h7i".to_owned();
        for token in [&key, &routed, &chopped] {
            for before in ["", "key ", "task", "task-", "https://example.com/?k="] {
                let out = redact(&format!("{before}{token} end"));
                assert!(out.ends_with(&format!("{REDACTED} end")), "{before}: {out}");
                assert!(!out.contains(&token[3..]), "{before}: {out}");
            }
        }
        // Words alone are kept only inside another word: on its own, the prefix still counts.
        let alone = "sk-specific-ai-agents-by-2026-up-from-less-than-5";
        assert_eq!(redact(alone), REDACTED);
        // A key further on in the same address is still found.
        let after = format!("task-specific-ai-agents-by-2026-up-from-less/{key}");
        assert!(!redact(&after).contains(&key));
    }

    /// The formats `orcharness-kernel-mcp` masks in a server's command or URL are masked in a
    /// cell's output and the journal too. Built at run time: no literal token in the source.
    #[test]
    fn token_formats_of_the_mcp_masking_are_redacted() {
        let body = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        let formats = [
            ("ghs_", 36),
            ("ghu_", 36),
            ("ghr_", 36),
            ("glpat-", 20),
            ("xoxp-", 24),
            ("xoxa-", 24),
            ("xapp-", 24),
            ("AIza", 35),
            ("ya29.", 36),
            ("npm_", 36),
            ("hf_", 34),
            ("sk_live_", 24),
            ("rk_live_", 24),
        ];
        for (prefix, len) in formats {
            let token = format!("{prefix}{}", &body[..len]);
            let out = redact(&format!("remote https://x:{token}@host end"));
            assert!(!out.contains(&body[..len]), "{prefix}: {out}");
            assert!(out.contains(REDACTED), "{prefix}: {out}");
        }
        // Words of code that only start like one stay.
        let code = "self.hf_model, npm_config_cache, ASIA_PACIFIC_REGION_ENDPOINT, desk_live_view";
        assert_eq!(redact(code), code);
    }

    #[test]
    fn a_private_key_with_windows_line_ends_is_redacted() {
        let pem = "a\r\n-----BEGIN RSA PRIVATE KEY-----\r\nMIIEowIBAAKCAQEA\r\n-----END RSA PRIVATE KEY-----\r\nz";
        assert_eq!(redact(pem), format!("a\r\n{REDACTED}\r\nz"));
        // A certificate is public: left as it is, whatever its line ends.
        let cert = "-----BEGIN CERTIFICATE-----\r\nMIIB\r\n-----END CERTIFICATE-----\r\n";
        assert_eq!(redact(cert), cert);
    }

    #[test]
    fn private_keys_are_removed_even_when_cut_off() {
        let pem = "a\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaA\n-----END OPENSSH PRIVATE KEY-----\nz";
        assert_eq!(redact(pem), format!("a\n{REDACTED}\nz"));
        assert_eq!(
            redact("x -----BEGIN RSA PRIVATE KEY-----\nMIIE"),
            format!("x {REDACTED}")
        );
        let cert = "-----BEGIN CERTIFICATE-----\nMIIB\n";
        assert_eq!(redact(cert), cert);
    }

    #[test]
    fn every_occurrence_of_a_prefix_is_a_candidate() {
        // The first `Bearer` is the short body of the first candidate; the second is a token.
        let text = "sk-ant-abcdefghijklmnopBearer Bearer AbCdEfGhIjKlMnOpQrSt";
        assert_eq!(redact(text), format!("{REDACTED} {REDACTED}"));
        let text = "x Bearer Bearer AbCdEfGhIjKlMnOpQrSt y";
        assert_eq!(redact(text), format!("x Bearer {REDACTED} y"));
        // A body that holds the start of another token: both go, as one.
        let text = "Bearer aaaaaaaaaaaaaaaaaaaaaBearer bbbbbbbbbbbbbbbbbbbbbbbbb end";
        assert_eq!(redact(text), format!("{REDACTED} end"));
    }

    /// These texts were read once per occurrence of a delimiter.
    #[test]
    fn delimiters_repeated_over_a_megabyte_stay_linear() {
        for unit in [
            "-----BEGIN Ab9Cd8 ",
            "-----BEGIN PRIVATE KEY ",
            "-----BEGIN RSA PRIVATE KEY-----\n-----END ",
            "sk-",
            "Bearer ",
        ] {
            let text = unit.repeat(1024 * 1024 / unit.len());
            let started = std::time::Instant::now();
            let _ = ranges(&text);
            let spent = started.elapsed();
            println!("{unit:?} over 1 MB: {spent:?}");
            assert!(spent.as_millis() < 500, "{unit:?}: {spent:?}");
        }
    }

    #[test]
    fn ranges_are_found_in_the_text_as_it_is_and_merged() {
        // Glued to a `Bearer ` token, a `ghp_` one takes the whole token with it.
        let glued = "x Bearer abcghp_abcdefghijklmnopqrstuvwxyz0123456789 y";
        assert_eq!(ranges(glued), vec![(2..glued.len() - 2)]);
        assert_eq!(redact(glued), format!("x {REDACTED} y"));
        // Two tokens apart: two ranges, two labels.
        let apart = "sk-ant-api03-AbCdEfGhIjKlMnOpQrSt, xoxb-abcdefghijklmnopqrstuv";
        assert_eq!(ranges(apart).len(), 2);
        assert!(ranges("nothing, sk-learn, Bearer short").is_empty());
        assert_eq!(merge(vec![5..9, 0..2, 2..4, 8..12]), [0..4, 5..12]);
        assert_eq!(
            replace("abcdef", &[1..2, 4..6]),
            format!("a{REDACTED}cd{REDACTED}")
        );
    }

    /// `token_start` moves back over a prefix only when its one character outside a
    /// token is its last: a prefix with one inside would bridge runs it does not see.
    #[test]
    fn a_prefix_leaves_a_token_only_at_its_end() {
        for (prefix, _) in PREFIXES {
            let inside = prefix.char_indices().filter(|(_, c)| !is_token_char(*c));
            for (at, c) in inside {
                assert_eq!(at + c.len_utf8(), prefix.len(), "{prefix:?}");
            }
        }
    }

    #[test]
    fn a_token_start_is_found_back_over_its_run_and_bearer() {
        let text = "token (sk-ant-abc";
        assert_eq!(token_start(text, text.len()), 7);
        assert_eq!(token_start("end. ", 5), 5);
        assert_eq!(token_start("", 0), 0);
        let text = "x Bearer ";
        assert_eq!(token_start(text, text.len()), 2);
        // Glued to a word, chained: back to the start of the first run.
        let text = "a xyBearer Bearer tok";
        assert_eq!(token_start(text, text.len()), 2);
        // `at` inside a run: the start of that run.
        assert_eq!(token_start("é abc def", 6), 3);
    }

    #[test]
    fn nested_json_values_are_redacted() {
        let mut value = serde_json::json!({"a": ["Bearer abcdefghijklmnopqrstuvwxyz"], "n": 1});
        redact_value(&mut value);
        assert_eq!(value, serde_json::json!({"a": [REDACTED], "n": 1}));
    }
}
