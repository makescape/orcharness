//! The secret values of a file marked secret ([`crate::taint::is_secret_path`]),
//! read from its text by its kind: every value of a `.env`; in the other files,
//! what has the shape of a secret (a value under a key named like one, a URL
//! password, a password field, a private key's body). A value is kept only if
//! masking it cannot hide ordinary text ([`banal`]).

/// Shorter, a value would match ordinary text.
pub const MIN_VALUE_CHARS: usize = 8;
/// Longer, a value is masked by pieces: its lines, or slices of this size.
pub const MAX_VALUE_BYTES: usize = 4096;
const PIECE_BYTES: usize = 1024;
/// A value of a key that is not named like a secret must look drawn at random.
const MIN_PLAIN_CHARS: usize = 16;
/// Values of one file.
pub const MAX_VALUES: usize = 256;
const JSON_DEPTH: usize = 16;

/// Words of a key that name a secret (`OPENAI_API_KEY`, `_authToken`, `client_secret`).
const SECRET_KEY_WORDS: &[&str] = &[
    "key",
    "token",
    "secret",
    "pass",
    "pwd",
    "auth",
    "credential",
    "private",
    "dsn",
    "cookie",
    "session",
    "signature",
    "salt",
];
/// Configuration words that would mask ordinary text.
const BANAL: &[&str] = &[
    "localhost",
    "development",
    "production",
    "staging",
    "undefined",
    "disabled",
    "enabled",
    "password",
    "username",
    "changeme",
];

/// The values of `text`, the content of the file `path` (relative, `/` or `\`).
pub fn values_of(path: &str, text: &str) -> Vec<String> {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    let mut found = Found::default();
    found.private_keys(text);
    if name == ".env" || name.starts_with(".env.") {
        dotenv(text, &mut found);
    } else if name == ".netrc" || name == "_netrc" {
        netrc(text, &mut found);
    } else if name == ".git-credentials" {
        text.lines().for_each(|line| found.url(None, line.trim()));
    } else if name == ".pgpass" {
        pgpass(text, &mut found);
    } else if name == ".htpasswd" {
        let hashes = text.lines().filter_map(|line| line.split_once(':'));
        hashes.for_each(|(_, hash)| found.secret(hash.trim()));
    } else if name.ends_with(".json") || name == ".dockercfg" {
        match serde_json::from_str(text) {
            Ok(json) => found.json(None, &json, 0),
            Err(_) => ini(text, &mut found),
        }
    } else {
        // `.npmrc`, `.pypirc`, `credentials`; key files have only their key.
        ini(text, &mut found);
    }
    found.values
}

#[derive(Default)]
struct Found {
    values: Vec<String>,
}

impl Found {
    /// A value of `key`, kept by the rules of the module.
    fn keyed(&mut self, key: Option<&str>, value: &str) {
        let value = value.trim();
        if contains_private_key(value) {
            self.private_keys(value);
        } else if value.contains("://") {
            self.url(key, value);
        } else if key.is_some_and(secret_key) || looks_drawn(value) {
            self.secret(value);
        }
    }

    /// A URL keeps its password, and itself when it has one or its key names a secret
    /// (a DSN carries its key as the user).
    fn url(&mut self, key: Option<&str>, url: &str) {
        let password = url_password(url);
        if let Some(password) = password {
            self.secret(password);
            if let Some(decoded) = percent_decoded(password) {
                self.secret(&decoded);
            }
        }
        if password.is_some() || key.is_some_and(secret_key) {
            self.secret(url);
        }
    }

    /// A value known to be a secret, unless it is banal; a long one by pieces.
    fn secret(&mut self, value: &str) {
        let value = value.trim();
        if value.lines().nth(1).is_some() {
            for line in value.lines() {
                self.secret(line);
            }
            return;
        }
        if banal(value) || self.values.len() >= MAX_VALUES {
            return;
        }
        if value.len() <= MAX_VALUE_BYTES {
            if !self.values.iter().any(|v| v == value) {
                self.values.push(value.to_owned());
            }
            return;
        }
        let mut rest = value;
        while !rest.is_empty() {
            let mut cut = rest.len().min(PIECE_BYTES);
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            self.secret(&rest[..cut]);
            rest = &rest[cut..];
        }
    }

    /// Each body line of a `PRIVATE KEY` block, wherever it is.
    fn private_keys(&mut self, text: &str) {
        let mut inside = false;
        for line in text.lines() {
            let line = line.trim().trim_matches(['"', '\'', ',']);
            if line.starts_with("-----BEGIN ") && line.contains("PRIVATE KEY") {
                inside = true;
            } else if line.starts_with("-----END ") {
                inside = false;
            } else if inside && !line.contains(':') {
                // `Proc-Type:` and its kind are headers, not the key.
                for part in line.split("\\n") {
                    self.secret(part);
                }
            }
        }
    }

    fn json(&mut self, key: Option<&str>, value: &serde_json::Value, depth: usize) {
        use serde_json::Value;
        match value {
            Value::String(text) => self.keyed(key, text),
            Value::Array(items) if depth < JSON_DEPTH => {
                items
                    .iter()
                    .for_each(|item| self.json(key, item, depth + 1));
            }
            Value::Object(map) if depth < JSON_DEPTH => {
                for (name, item) in map {
                    self.json(Some(name), item, depth + 1);
                }
            }
            _ => {}
        }
    }
}

/// `KEY=VALUE` lines: `export`, comments, quotes (a double-quoted value may
/// span lines and holds escapes), an unquoted value ends at ` #`.
fn dotenv(text: &str, found: &mut Found) {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim_start();
        let line = line.strip_prefix("export ").unwrap_or(line);
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim_start());
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'' | '`')) => {
                let mut quoted = value[1..].to_owned();
                while !closes(&quoted, quote) {
                    match lines.next() {
                        Some(next) => {
                            quoted.push('\n');
                            quoted.push_str(next);
                        }
                        None => break,
                    }
                }
                let end = closing(&quoted, quote).unwrap_or(quoted.len());
                let inner = &quoted[..end];
                if quote == '"' {
                    unescape(inner)
                } else {
                    inner.to_owned()
                }
            }
            _ => match value.find(" #").or_else(|| value.find("\t#")) {
                Some(comment) => value[..comment].trim().to_owned(),
                None => value.trim().to_owned(),
            },
        };
        // Every value of a `.env` counts, a key named like a secret or not.
        if !value.is_empty() {
            found.keyed(Some(key), &value);
            if !secret_key(key) && !value.contains("://") && !banal(&value) {
                dotenv_plain(&value, found);
            }
        }
    }
}

/// A value of a `.env` under a plain key, shorter than [`looks_drawn`] asks: kept
/// when it mixes lowercase, uppercase and digits, as a password does and a region,
/// a name or a level (`us-east-1`, `MyApplication`, `info`) does not.
fn dotenv_plain(value: &str, found: &mut Found) {
    let has = |class: fn(&char) -> bool| value.chars().any(|c| class(&c));
    if !has(char::is_ascii_whitespace)
        && has(char::is_ascii_lowercase)
        && has(char::is_ascii_uppercase)
        && has(char::is_ascii_digit)
    {
        found.secret(value);
    }
}

fn closing(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        match c {
            '\\' if quote == '"' && !escaped => escaped = true,
            c if c == quote && !escaped => return Some(at),
            _ => escaped = false,
        }
    }
    None
}

fn closes(text: &str, quote: char) -> bool {
    closing(text, quote).is_some()
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `key = value` or `key: value` lines (`.npmrc`, `.pypirc`, `~/.aws/credentials`).
fn ini(text: &str, found: &mut Found) {
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';', '[']) {
            continue;
        }
        let Some((key, value)) = line.split_once('=').or_else(|| line.split_once(": ")) else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        found.keyed(Some(key.trim()), value);
    }
}

/// `machine … login … password …`, on one line or several.
fn netrc(text: &str, found: &mut Found) {
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        if matches!(word, "password" | "account") {
            if let Some(value) = words.next() {
                found.secret(value);
            }
        }
    }
}

/// `host:port:database:user:password`, `\:` and `\\` escaped.
fn pgpass(text: &str, found: &mut Found) {
    for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let mut fields = vec![String::new()];
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => fields.last_mut().unwrap().extend(chars.next()),
                ':' if fields.len() < 5 => fields.push(String::new()),
                c => fields.last_mut().unwrap().push(c),
            }
        }
        if fields.len() == 5 {
            found.secret(&fields[4]);
        }
    }
}

fn secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SECRET_KEY_WORDS.iter().any(|word| key.contains(word))
}

fn contains_private_key(value: &str) -> bool {
    value.contains("-----BEGIN ") && value.contains("PRIVATE KEY")
}

/// A value of a key not named like a secret: kept when it looks drawn at random.
fn looks_drawn(value: &str) -> bool {
    value.chars().count() >= MIN_PLAIN_CHARS
        && !value.chars().any(char::is_whitespace)
        && value.chars().any(|c| c.is_ascii_digit())
        && value.chars().any(char::is_alphabetic)
        && !banal(value)
}

/// What masking would hide in ordinary text: too short, one repeated character,
/// a number, a date, a version or an address (digits and separators only), a
/// configuration word, a path.
pub fn banal(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    value.chars().count() < MIN_VALUE_CHARS
        || chars.all(|c| c == first)
        || value
            .chars()
            .all(|c| c.is_ascii_digit() || " .,:;/+-_".contains(c))
        || BANAL.contains(&value.to_ascii_lowercase().as_str())
        || (["/", "./", "../", "~/"]
            .iter()
            .any(|p| value.starts_with(p))
            && !value.chars().any(char::is_whitespace))
}

/// The password of `scheme://user:password@host/…`, as written.
fn url_password(url: &str) -> Option<&str> {
    let rest = &url[url.find("://")? + 3..];
    let authority = rest.split(['/', '?', '#']).next()?;
    let (userinfo, _host) = authority.rsplit_once('@')?;
    let (_user, password) = userinfo.split_once(':')?;
    Some(password).filter(|p| !p.is_empty())
}

/// `%XX` decoded, when there is any and the result is text.
fn percent_decoded(text: &str) -> Option<String> {
    if !text.contains('%') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[at], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                at += 3;
            }
            (byte, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_of_a_dotenv_that_is_not_banal() {
        let env = "# commentaire\n\
                   export OPENAI_API_KEY=sk-proj-FAKEe5c4pE0nly4T3st1ng\n\
                   DB_PASSWORD=\"hunter2 \\\"quoted\\\"\" # comment\n\
                   API_SECRET='raw\\nkept'\n\
                   PLAIN_ID=a1b2c3d4e5f6a7b8c9d0 # inline\n\
                   APP_NAME=MyApplication\n\
                   PORT=8080\n\
                   LOG_LEVEL=info\n\
                   NODE_ENV=production\n\
                   REGION=us-east-1\n\
                   DATABASE_URL=postgres://app@localhost:5432/app\n\
                   CACHE_URL=redis://user:s3cretP4ss@cache:6379/0\n\
                   SENTRY_DSN=https://abc123def456@o1.ingest.sentry.io/1\n\
                   DATA_DIR=/var/lib/app/data\n\
                   FLAG=true\n\
                   ADMIN=Abc12345\n\
                   MULTI_SECRET=\"line one is long\nline two is long\"\n";
        let values = values_of("app/.env", env);
        assert_eq!(
            values,
            [
                "sk-proj-FAKEe5c4pE0nly4T3st1ng",
                "hunter2 \"quoted\"",
                "raw\\nkept",
                "a1b2c3d4e5f6a7b8c9d0",
                "s3cretP4ss",
                "redis://user:s3cretP4ss@cache:6379/0",
                "https://abc123def456@o1.ingest.sentry.io/1",
                "Abc12345",
                "line one is long",
                "line two is long",
            ]
        );
    }

    #[test]
    fn the_secret_shaped_values_of_the_other_files() {
        let json = r#"{"type": "service_account", "project_id": "demo-project",
            "private_key_id": "0123456789abcdef0123",
            "private_key": "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\n",
            "client_email": "bot@demo-project.iam.gserviceaccount.com",
            "nested": {"refresh_token": "1//0gFAKErefreshTOKEN"}}"#;
        let mut values = values_of("credentials.json", json);
        values.sort();
        assert_eq!(
            values,
            [
                "0123456789abcdef0123",
                "1//0gFAKErefreshTOKEN",
                "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC",
            ]
        );
        let npmrc = "registry=https://registry.npmjs.org/\n//registry.npmjs.org/:_authToken=npm_FAKE0123456789abcdef\n";
        assert_eq!(values_of(".npmrc", npmrc), ["npm_FAKE0123456789abcdef"]);
        let aws = "[default]\naws_access_key_id = AKIAFAKE01234567\naws_secret_access_key = wJalrFAKE/K7MDENG/bPxRfiCY\nregion = eu-west-3\n";
        assert_eq!(
            values_of("home/.aws/credentials", aws),
            ["AKIAFAKE01234567", "wJalrFAKE/K7MDENG/bPxRfiCY"]
        );
        let netrc = "machine api.example.com\n  login me\n  password n3tRcPassw0rd\n";
        assert_eq!(values_of(".netrc", netrc), ["n3tRcPassw0rd"]);
        let git = "https://kevin:ghp_FAKEgitCredential0123@github.com\n";
        assert_eq!(
            values_of(".git-credentials", git),
            [
                "ghp_FAKEgitCredential0123",
                "https://kevin:ghp_FAKEgitCredential0123@github.com"
            ]
        );
        let pgpass = "# host:port:db:user:password\ndb:5432:*:app:pg\\:Pass1234\n";
        assert_eq!(values_of(".pgpass", pgpass), ["pg:Pass1234"]);
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nMIIEpAIBAAKCAQEA0FAKEkeyLine1\nZZZZ\n-----END RSA PRIVATE KEY-----\n-----BEGIN CERTIFICATE-----\nMIIBcertificateIsPublic\n-----END CERTIFICATE-----\n";
        assert_eq!(
            values_of("certs/server.pem", pem),
            ["MIIEpAIBAAKCAQEA0FAKEkeyLine1"]
        );
    }

    #[test]
    fn banal_values_mask_nothing() {
        for value in [
            "",
            "short",
            "12345678",
            "2026-11-08",
            "1.2.3.4:8080",
            "localhost",
            "Production",
            "xxxxxxxx",
            "********",
            "/usr/local/bin",
            "./data/cache",
        ] {
            assert!(banal(value), "{value}");
        }
        for value in ["hunter2hunter2", "s3cretP4ss", "correct horse battery"] {
            assert!(!banal(value), "{value}");
        }
        let env = "PORT=8080\nDEBUG=true\nHOST=localhost\nSECRET_KEY=short\nTIMEOUT=30000000\n";
        assert!(values_of(".env", env).is_empty());
    }

    #[test]
    fn a_very_long_value_is_masked_by_pieces() {
        let long: String = (0..2000).map(|i| format!("k{i:04}")).collect();
        let values = values_of(".env", &format!("TOKEN={long}\n"));
        assert_eq!(values.len(), 10);
        assert!(values.iter().all(|v| v.len() <= PIECE_BYTES));
        assert_eq!(values.concat(), long);
    }
}
