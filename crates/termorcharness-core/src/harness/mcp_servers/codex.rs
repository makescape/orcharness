//! The `[mcp_servers.<name>]` tables of Codex's own `config.toml`, turned into the
//! common `mcpServers` format ([`super::format`]). Only the part of TOML these tables
//! are written in is read, without a TOML library: tables and dotted keys, basic and
//! literal strings, arrays of strings (on several lines too), inline tables of
//! strings, booleans and numbers. A server written any other way is left out with its
//! reason, never guessed; the rest of the file is not read.
//!
//! Codex's keys: `command`, `args`, `env`, `env_vars` (variables passed through), `url`,
//! `http_headers`, `env_http_headers` (a header from a variable), `bearer_token_env_var`
//! and `enabled`. Others (timeouts, `cwd`, tool lists) are ignored: every call still
//! goes through the policy. A reason names the line and the field, never any text of
//! the file: a value may be a secret.
//!
//! [`entries`] is the whole of this source, so that another reader (a TOML library,
//! `codex mcp list --json`) can take its place.
use super::format::Entry;
use serde_json::{json, Map, Value};

/// A value as these tables write it.
#[derive(Debug, Clone, PartialEq)]
enum Toml {
    Text(String),
    Bool(bool),
    Number,
    Array(Vec<String>),
    Table(Vec<(String, String)>),
}

/// A server by its name, checked or why not.
pub(super) type Named = (String, Result<Entry, String>);

/// A key of a server, its value and its line.
type Key = (Vec<String>, Toml, usize);
/// A server as read so far: its keys, or why it is left out.
type Found = (String, Result<Vec<Key>, String>);

/// Each server of Codex's `config.toml` `text` in its order, checked as any declared
/// server is ([`Entry::parse`]), or why not, in French.
pub(super) fn entries(text: &str) -> Vec<Named> {
    servers(text)
        .into_iter()
        .map(|(name, server)| {
            let entry = server.and_then(|server| Entry::parse(&name, &server));
            (name, entry)
        })
        .collect()
}

/// Each server of `text` in its order: its `mcpServers` value, or why not.
fn servers(text: &str) -> Vec<(String, Result<Value, String>)> {
    let mut servers: Vec<Found> = Vec::new();
    let mut table: Vec<String> = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let number = index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            table = match header(trimmed) {
                Ok(path) => path,
                Err(reason) => {
                    // An array of tables, or a header not read: of a server, it is left out.
                    let path = trimmed.trim_start_matches('[');
                    if let Some(name) = path
                        .strip_prefix("mcp_servers.")
                        .and_then(|rest| keys(rest.trim_end_matches(']')).ok())
                        .and_then(|keys| keys.first().cloned())
                    {
                        fail(&mut servers, &name, format!("ligne {number} : {reason}"));
                    }
                    vec![String::new()]
                }
            };
            if table.len() >= 2 && table[0] == "mcp_servers" {
                entry(&mut servers, &table[1]);
            }
            continue;
        }
        let in_servers = table.first().is_some_and(|t| t == "mcp_servers");
        let statement = complete(line, &mut lines);
        if !in_servers {
            continue;
        }
        let parsed = statement.and_then(|statement| assignment(&statement));
        let (mut key, value) = match parsed {
            Ok(parsed) => parsed,
            Err(reason) => {
                if let Some(name) = table.get(1) {
                    fail(&mut servers, name, format!("ligne {number} : {reason}"));
                }
                continue;
            }
        };
        let mut path: Vec<String> = table[1..].to_vec();
        path.append(&mut key);
        // `[mcp_servers]` then `name.command = …`.
        let Some(name) = path.first().cloned() else {
            continue;
        };
        entry(&mut servers, &name);
        if let Some((_, Ok(keys))) = servers.iter_mut().find(|(n, _)| *n == name) {
            keys.push((path[1..].to_vec(), value, number));
        }
    }
    servers
        .into_iter()
        .map(|(name, keys)| {
            let server = keys.and_then(|keys| common(&keys));
            (name, server)
        })
        .collect()
}

fn entry(servers: &mut Vec<Found>, name: &str) {
    if !servers.iter().any(|(n, _)| n == name) {
        servers.push((name.to_owned(), Ok(Vec::new())));
    }
}

fn fail(servers: &mut Vec<Found>, name: &str, reason: String) {
    entry(servers, name);
    if let Some((_, keys)) = servers.iter_mut().find(|(n, _)| n == name) {
        if keys.is_ok() {
            *keys = Err(reason);
        }
    }
}

/// The server's keys in the common format.
fn common(keys: &[Key]) -> Result<Value, String> {
    let mut server = Map::new();
    let mut env = Map::new();
    let mut headers = Map::new();
    for (path, value, line) in keys {
        // The field only: a key under `env` or a header may say more than its name.
        let key = path.first().map_or("", String::as_str);
        let text = |value: &Toml, key: &str| match value {
            Toml::Text(text) => Ok(text.clone()),
            _ => Err(format!("ligne {line} : {key} attend une chaîne")),
        };
        match (
            path.iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            value,
        ) {
            (["command"], _) => {
                server.insert("command".into(), json!(text(value, key)?));
            }
            (["url"], _) => {
                server.insert("url".into(), json!(text(value, key)?));
            }
            (["args"], Toml::Array(args)) => {
                server.insert("args".into(), json!(args));
            }
            (["enabled"], Toml::Bool(enabled)) => {
                if !enabled {
                    server.insert("disabled".into(), json!(true));
                }
            }
            (["env"], Toml::Table(pairs)) => {
                env.extend(pairs.iter().map(|(k, v)| (k.clone(), json!(v))));
            }
            (["env", variable], _) => {
                env.insert((*variable).to_owned(), json!(text(value, key)?));
            }
            (["env_vars"], Toml::Array(names)) => {
                for variable in names {
                    env.insert(variable.clone(), json!(format!("${{{variable}}}")));
                }
            }
            (["http_headers"], Toml::Table(pairs)) => {
                headers.extend(pairs.iter().map(|(k, v)| (k.clone(), json!(v))));
            }
            (["http_headers", header], _) => {
                headers.insert((*header).to_owned(), json!(text(value, key)?));
            }
            (["env_http_headers"], Toml::Table(pairs)) => {
                for (header, variable) in pairs {
                    headers.insert(header.clone(), json!(format!("${{{variable}}}")));
                }
            }
            (["env_http_headers", header], _) => {
                let variable = text(value, key)?;
                headers.insert((*header).to_owned(), json!(format!("${{{variable}}}")));
            }
            (["bearer_token_env_var"], _) => {
                let variable = text(value, key)?;
                headers.insert(
                    "Authorization".into(),
                    json!(format!("Bearer ${{{variable}}}")),
                );
            }
            (
                ["command" | "url" | "args" | "enabled" | "env" | "env_vars" | "http_headers"
                | "env_http_headers", ..],
                _,
            ) => return Err(format!("ligne {line} : {key} écrit d'une façon non lue")),
            _ => {}
        }
    }
    if !env.is_empty() {
        server.insert("env".into(), Value::Object(env));
    }
    if !headers.is_empty() {
        server.insert("headers".into(), Value::Object(headers));
    }
    Ok(Value::Object(server))
}

/// The keys of a table header `[a."b c".d]`.
fn header(line: &str) -> Result<Vec<String>, String> {
    if line.starts_with("[[") {
        return Err("tableau de tables non lu".into());
    }
    let (inside, rest) = split_closing(&line[1..], ']')?;
    if !is_end(rest) {
        return Err("en-tête illisible".into());
    }
    keys(inside)
}

/// `inside` up to its closing `close` outside any string, and what follows.
fn split_closing(inside: &str, close: char) -> Result<(&str, &str), String> {
    let mut quote = None;
    for (index, c) in inside.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, _) if c == close => return Ok((&inside[..index], &inside[index + 1..])),
            _ => {}
        }
    }
    Err(format!("{close} manquant"))
}

/// Nothing but blanks or a comment.
fn is_end(rest: &str) -> bool {
    let rest = rest.trim();
    rest.is_empty() || rest.starts_with('#')
}

/// The dotted keys of `text`: `a.b`, `"a b".c`, `'a'`.
fn keys(text: &str) -> Result<Vec<String>, String> {
    let mut keys = Vec::new();
    let mut rest = text.trim();
    loop {
        let (key, after) = match rest.chars().next() {
            Some('"') => string(rest)?,
            Some('\'') => literal(rest)?,
            _ => {
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .unwrap_or(rest.len());
                if end == 0 {
                    return Err("clé illisible".into());
                }
                (rest[..end].to_owned(), &rest[end..])
            }
        };
        keys.push(key);
        let after = after.trim_start();
        match after.strip_prefix('.') {
            Some(next) => rest = next.trim_start(),
            None if after.is_empty() => return Ok(keys),
            None => return Err("clé illisible".into()),
        }
    }
}

/// A statement whole: an array may go on over the next lines.
fn complete<'a>(
    line: &str,
    lines: &mut impl Iterator<Item = (usize, &'a str)>,
) -> Result<String, String> {
    if line.contains("\"\"\"") || line.contains("'''") {
        // A multi-line string: skipped whole, its lines never read as tables.
        let mark = if line.contains("\"\"\"") {
            "\"\"\""
        } else {
            "'''"
        };
        if line.matches(mark).count() < 2 {
            for (_, next) in lines.by_ref() {
                if next.contains(mark) {
                    break;
                }
            }
        }
        return Err("chaîne sur plusieurs lignes non lue".into());
    }
    let mut statement = line.to_owned();
    while open_brackets(&statement) > 0 {
        match lines.next() {
            Some((_, next)) => {
                statement.push('\n');
                statement.push_str(next);
            }
            None => return Err("tableau non fermé".into()),
        }
    }
    Ok(statement)
}

/// `[` not closed yet in `text`, outside strings and comments.
fn open_brackets(text: &str) -> i32 {
    let (mut depth, mut quote, mut comment, mut escaped) = (0, None, false, false);
    for c in text.chars() {
        match (quote, c) {
            _ if comment => {
                if c == '\n' {
                    comment = false;
                }
            }
            _ if escaped => escaped = false,
            (None, '#') => comment = true,
            (None, '"' | '\'') => quote = Some(c),
            (Some('"'), '\\') => escaped = true,
            (Some(q), _) if c == q => quote = None,
            (None, '[') => depth += 1,
            (None, ']') => depth -= 1,
            _ => {}
        }
    }
    depth
}

/// `key = value`.
fn assignment(statement: &str) -> Result<(Vec<String>, Toml), String> {
    let (key, value) = split_closing(statement, '=').map_err(|_| "ligne illisible".to_owned())?;
    let (value, rest) = value_of(value.trim_start())?;
    if !rest.lines().all(is_end) {
        return Err("ligne illisible".into());
    }
    Ok((keys(key)?, value))
}

/// The value at the start of `text`, and what follows it.
fn value_of(text: &str) -> Result<(Toml, &str), String> {
    match text.chars().next() {
        Some('"') => string(text).map(|(s, rest)| (Toml::Text(s), rest)),
        Some('\'') => literal(text).map(|(s, rest)| (Toml::Text(s), rest)),
        Some('[') => {
            let mut items = Vec::new();
            let mut rest = skip_blank(&text[1..]);
            loop {
                if let Some(after) = rest.strip_prefix(']') {
                    return Ok((Toml::Array(items), after));
                }
                let (item, after) = match rest.chars().next() {
                    Some('"') => string(rest)?,
                    Some('\'') => literal(rest)?,
                    _ => return Err("tableau autre que de chaînes non lu".into()),
                };
                items.push(item);
                rest = skip_blank(after);
                if let Some(after) = rest.strip_prefix(',') {
                    rest = skip_blank(after);
                }
            }
        }
        Some('{') => {
            let mut pairs = Vec::new();
            let mut rest = text[1..].trim_start();
            loop {
                if let Some(after) = rest.strip_prefix('}') {
                    return Ok((Toml::Table(pairs), after));
                }
                let (key, after) = split_closing(rest, '=')?;
                let (value, after) = value_of(after.trim_start())?;
                let Toml::Text(value) = value else {
                    return Err("table en ligne autre que de chaînes non lue".into());
                };
                let key = keys(key)?;
                if key.len() != 1 {
                    return Err("clé pointée dans une table en ligne non lue".into());
                }
                pairs.push((key[0].clone(), value));
                rest = after.trim_start();
                if let Some(after) = rest.strip_prefix(',') {
                    rest = after.trim_start();
                }
            }
        }
        Some('t') if text.starts_with("true") => Ok((Toml::Bool(true), &text[4..])),
        Some('f') if text.starts_with("false") => Ok((Toml::Bool(false), &text[5..])),
        Some(c) if c.is_ascii_digit() || c == '-' || c == '+' => {
            let end = text
                .find(|c: char| c.is_whitespace() || c == '#' || c == ',')
                .unwrap_or(text.len());
            Ok((Toml::Number, &text[end..]))
        }
        // Never the value in the reason: it may be a secret.
        _ => Err("valeur non lue".into()),
    }
}

/// Blanks, line ends and comments, as an array may hold between its items.
fn skip_blank(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        match text.strip_prefix('#') {
            Some(comment) => text = comment.split_once('\n').map_or("", |(_, rest)| rest),
            None => return text,
        }
    }
}

/// A basic string `"…"` at the start of `text`, its escapes read.
fn string(text: &str) -> Result<(String, &str), String> {
    let mut out = String::new();
    let mut chars = text[1..].char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &text[index + 2..])),
            '\\' => {
                let escaped = match chars.next().map(|(_, c)| c) {
                    Some('"') => '"',
                    Some('\\') => '\\',
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('r') => '\r',
                    Some(u @ ('u' | 'U')) => {
                        let len = if u == 'u' { 4 } else { 8 };
                        let digits: String = chars.by_ref().take(len).map(|(_, c)| c).collect();
                        u32::from_str_radix(&digits, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or("échappement \\u invalide")?
                    }
                    _ => return Err("échappement non lu".into()),
                };
                out.push(escaped);
            }
            '\n' => break,
            c => out.push(c),
        }
    }
    Err("chaîne non fermée".into())
}

/// A literal string `'…'` at the start of `text`.
fn literal(text: &str) -> Result<(String, &str), String> {
    let inside = &text[1..];
    match inside.find(['\'', '\n']) {
        Some(end) if inside[end..].starts_with('\'') => {
            Ok((inside[..end].to_owned(), &inside[end + 1..]))
        }
        _ => Err("chaîne non fermée".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(text: &str, name: &str) -> Result<Value, String> {
        servers(text)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s)
            .unwrap_or_else(|| Err("absent".into()))
    }

    #[test]
    fn a_reason_never_quotes_any_text_of_a_value() {
        let text = "[mcp_servers.leak]\ncommand = \"x\"\nenv = { A \"secret-value-xyz\", B = \"y\" }\n\n[mcp_servers.typed]\ncommand = [\"secret-value-xyz\"]\n";
        let found = entries(text);
        assert_eq!(found.len(), 2);
        for (name, entry) in &found {
            let reason = entry.as_ref().unwrap_err();
            assert!(reason.starts_with("ligne "), "{name}: {reason}");
            assert!(!reason.contains("secret-value-xyz"), "{name}: {reason}");
        }
        assert!(found[0].1.as_ref().unwrap_err().starts_with("ligne 3 "));
        // A server that reads goes through the common check too.
        let checked = entries("[mcp_servers.ok]\nurl = \"https://x\"\n[mcp_servers.bad]\nurl = \"https://x\"\ncommand = \"y\"\n");
        assert!(checked[0].1.is_ok());
    }

    #[test]
    fn codex_tables_become_the_common_format() {
        let text = r#"
model = "gpt-6.2-sol"   # not a server
notes = """
[mcp_servers.fake]
"""

[mcp_servers.docs]
command = "npx"
args = [
  "-y", # the package
  'docs-mcp',
]
env = { "API_KEY" = "literal-key", MODE = "fast" }
env_vars = ["HOME_TOKEN"]
startup_timeout_sec = 20

[mcp_servers."remote one"]
url = "https://mcp.example/x"
bearer_token_env_var = "REMOTE_TOKEN"
enabled = false
[mcp_servers."remote one".http_headers]
X-Team = "a\"b"

[mcp_servers.bad]
command = 42

[[mcp_servers.list]]
command = "x"
"#;
        let found: Vec<String> = servers(text).into_iter().map(|(n, _)| n).collect();
        assert_eq!(found, ["docs", "remote one", "bad", "list"]);
        assert_eq!(
            server(text, "docs").unwrap(),
            json!({
                "command": "npx", "args": ["-y", "docs-mcp"],
                "env": { "API_KEY": "literal-key", "MODE": "fast", "HOME_TOKEN": "${HOME_TOKEN}" },
            })
        );
        assert_eq!(
            server(text, "remote one").unwrap(),
            json!({
                "url": "https://mcp.example/x", "disabled": true,
                "headers": { "Authorization": "Bearer ${REMOTE_TOKEN}", "X-Team": "a\"b" },
            })
        );
        assert!(server(text, "bad").unwrap_err().contains("command"));
        assert!(server(text, "list")
            .unwrap_err()
            .contains("tableau de tables"));
        assert!(server(text, "fake").is_err(), "inside a string: no table");
    }
}
