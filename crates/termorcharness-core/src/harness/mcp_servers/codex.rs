//! The `mcp_servers` of Codex's own `config.toml`, turned into the common
//! `mcpServers` format ([`super::format`]). The file is read by the `toml` crate, so
//! every TOML form Codex reads is read here too: `[mcp_servers.<name>]` tables, dotted
//! keys at any level, inline tables, multi-line strings. A file that is not TOML is
//! refused whole, as Codex refuses it; a server written otherwise than Codex's schema
//! is left out with its reason, never guessed.
//!
//! Codex's keys: `command`, `args`, `env`, `env_vars` (variables passed through, each
//! a name or a `{ name, source = "local" }` table), `url`, `http_headers`,
//! `env_http_headers` (a header from a variable), `bearer_token_env_var` and
//! `enabled`. Others (timeouts, `cwd`, tool lists) are ignored: every call still goes
//! through the policy. A reason names the line, the column or the field, never any
//! text of the file: a value may be a secret.
//!
//! [`entries`] is the whole of this source, so that another reader
//! (`codex mcp list --json`) can take its place.
use super::format::Entry;
use serde_json::{json, Map, Value};
use termorcharness_mcp::redact;
use toml::de::{DeTable, DeValue};
use toml::Spanned;

/// A server by its name, checked or why not.
pub(super) type Named = (String, Result<Entry, String>);

/// Each server of Codex's `config.toml` `text` in its order, checked as any declared
/// server is ([`Entry::parse`]), or why not, in French. A `text` that is not TOML, or
/// whose `mcp_servers` is not a table, has no server: the reason gives its position.
pub(super) fn entries(text: &str) -> Result<Vec<Named>, String> {
    // Never the parser's message: it may quote a key or a value of the file.
    let root = DeTable::parse(text).map_err(|error| match error.span() {
        Some(span) => {
            let (line, column) = position(text, span.start);
            format!("TOML illisible ligne {line}, colonne {column}")
        }
        None => "TOML illisible".to_owned(),
    })?;
    let Some((_, servers)) = root
        .get_ref()
        .iter()
        .find(|(k, _)| *k.get_ref() == "mcp_servers")
    else {
        return Ok(Vec::new());
    };
    let DeValue::Table(table) = servers.get_ref() else {
        return Err(format!(
            "{} : mcp_servers n'est pas une table",
            line(text, servers)
        ));
    };
    Ok(table
        .iter()
        .map(|(name, server)| {
            let name = name.get_ref().to_string();
            // The server's line on the common check's refusals too, and on its
            // variables' ([`Entry::resolve`]).
            let entry = common(text, server).and_then(|value| {
                let mut entry = Entry::parse(&name, &value)
                    .map_err(|e| format!("{} : {e}", line(text, server)))?;
                entry.line = Some(position(text, server.span().start).0);
                Ok(entry)
            });
            (name, entry)
        })
        .collect())
}

/// Line and column, from 1, of the byte `offset` of `text`.
fn position(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let start = before.rfind('\n').map_or(0, |n| n + 1);
    (
        before.matches('\n').count() + 1,
        before[start..].chars().count() + 1,
    )
}

/// `ligne N` of a value of `text`.
fn line(text: &str, value: &Spanned<DeValue>) -> String {
    format!("ligne {}", position(text, value.span().start).0)
}

/// A server's table in the common format. As Codex, a stdio field next to `url`, or
/// a remote one next to `command`, refuses the server.
fn common(text: &str, server: &Spanned<DeValue>) -> Result<Value, String> {
    let at = |value: &Spanned<DeValue>| line(text, value);
    let fields = match server.get_ref() {
        DeValue::Table(fields) => fields,
        DeValue::Array(_) => return Err(format!("{} : tableau de tables non lu", at(server))),
        _ => return Err(format!("{} : une table est attendue", at(server))),
    };
    // The field only: a key under `env` or a header may say more than its name.
    let string = |value: &Spanned<DeValue>, key: &str| match value.get_ref().as_str() {
        Some(text) => Ok(text.to_owned()),
        None => Err(format!("{} : {key} attend une chaîne", at(value))),
    };
    let strings = |value: &Spanned<DeValue>, key: &str| -> Result<Vec<(String, String)>, String> {
        match value.get_ref() {
            DeValue::Table(pairs) => pairs
                .iter()
                .map(|(name, value)| Ok((name.get_ref().to_string(), string(value, key)?)))
                .collect(),
            _ => Err(format!("{} : {key} attend une table de chaînes", at(value))),
        }
    };
    // A variable's name, never quoted: it may be a value written in the wrong place.
    let variable = |name: String, value: &Spanned<DeValue>, key: &str| {
        if redact::variable_name(&name) {
            Ok(name)
        } else {
            Err(format!("{} : {key}, nom de variable invalide", at(value)))
        }
    };
    let mut out = Map::new();
    let mut env = Map::new();
    let mut passed = Vec::new();
    let mut headers = Map::new();
    let mut present: Vec<(&str, String)> = Vec::new();
    for (key, value) in fields {
        let key = key.get_ref().as_ref();
        present.push((key, at(value)));
        match key {
            "command" | "url" => {
                out.insert(key.into(), json!(string(value, key)?));
            }
            "args" => {
                let DeValue::Array(args) = value.get_ref() else {
                    return Err(format!("{} : args attend un tableau de chaînes", at(value)));
                };
                let args = args
                    .iter()
                    .map(|arg| string(arg, key))
                    .collect::<Result<Vec<_>, _>>()?;
                out.insert("args".into(), json!(args));
            }
            "enabled" => match value.get_ref().as_bool() {
                Some(true) => {}
                Some(false) => {
                    out.insert("disabled".into(), json!(true));
                }
                None => return Err(format!("{} : enabled attend un booléen", at(value))),
            },
            "env" => {
                let DeValue::Table(pairs) = value.get_ref() else {
                    return Err(format!("{} : env attend une table de chaînes", at(value)));
                };
                for (name, text) in pairs {
                    let name = variable(name.get_ref().to_string(), text, key)?;
                    env.insert(name, json!(string(text, key)?));
                }
            }
            // termorcharness's own key, passed on only so that `Entry::parse` refuses an
            // unsandboxed server aloud: only the user's `mcp.json` grants it.
            "termorcharness" => {
                if let DeValue::Table(own) = value.get_ref() {
                    let asked = own.iter().any(|(name, flag)| {
                        name.get_ref().as_ref() == "unsandboxed"
                            && flag.get_ref().as_bool() == Some(true)
                    });
                    if asked {
                        out.insert("termorcharness".into(), json!({ "unsandboxed": true }));
                    }
                }
            }
            "env_vars" => {
                let DeValue::Array(names) = value.get_ref() else {
                    return Err(format!("{} : env_vars attend un tableau", at(value)));
                };
                for item in names.iter() {
                    passed.push(variable(env_var(text, item)?, item, key)?);
                }
            }
            "http_headers" => {
                for (header, text) in strings(value, key)? {
                    headers.insert(header, json!(text));
                }
            }
            "env_http_headers" => {
                let DeValue::Table(pairs) = value.get_ref() else {
                    return Err(format!("{} : {key} attend une table de chaînes", at(value)));
                };
                for (header, name) in pairs {
                    let name = variable(string(name, key)?, name, key)?;
                    headers.insert(header.get_ref().to_string(), json!(format!("${{{name}}}")));
                }
            }
            "bearer_token_env_var" => {
                let name = variable(string(value, key)?, value, key)?;
                headers.insert("Authorization".into(), json!(format!("Bearer ${{{name}}}")));
            }
            _ => {}
        }
    }
    // Codex 0.171.0's whole check (`config/src/mcp_types.rs`, `TryFrom<RawMcpServerConfig>`).
    let (transport, conflicts): (&str, &[&str]) = if out.contains_key("command") {
        let stdio: &[&str] = &[
            "url",
            "bearer_token_env_var",
            "bearer_token",
            "http_headers_helper",
            "http_headers",
            "env_http_headers",
            "oauth",
            "oauth_resource",
            "auth",
        ];
        ("command", stdio)
    } else if out.contains_key("url") {
        ("url", &["args", "env", "env_vars", "cwd", "bearer_token"])
    } else {
        ("", &[])
    };
    if let Some((key, at)) = present.iter().find(|(k, _)| conflicts.contains(k)) {
        return Err(format!("{at} : {key} ne va pas avec {transport}"));
    }
    // What Codex can do and this harness cannot: never run in its place otherwise.
    let field = |wanted: &str| fields.iter().find(|(k, _)| *k.get_ref() == wanted);
    if let Some((_, id)) = field("environment_id") {
        if id.get_ref().as_str() != Some("local") {
            return Err(format!(
                "{} : environment_id, exécuteur distant non pris en charge",
                at(id)
            ));
        }
    }
    if let Some((_, helper)) = field("http_headers_helper") {
        return Err(format!(
            "{} : http_headers_helper non pris en charge par termorcharness",
            at(helper)
        ));
    }
    // As Codex, a value written in `env` wins over the same variable passed through.
    for name in passed {
        let reference = json!(format!("${{{name}}}"));
        env.entry(name).or_insert(reference);
    }
    if !env.is_empty() {
        out.insert("env".into(), Value::Object(env));
    }
    if !headers.is_empty() {
        out.insert("headers".into(), Value::Object(headers));
    }
    Ok(Value::Object(out))
}

/// An item of `env_vars`: a variable's name, or `{ name, source = "local" }`. A
/// `remote` source (Codex's executors) is not one this harness can pass through.
fn env_var(text: &str, item: &Spanned<DeValue>) -> Result<String, String> {
    let at = line(text, item);
    match item.get_ref() {
        DeValue::String(name) => Ok(name.to_string()),
        DeValue::Table(fields) => {
            if fields
                .iter()
                .any(|(k, _)| !matches!(k.get_ref().as_ref(), "name" | "source"))
            {
                return Err(format!("{at} : env_vars, champ inconnu"));
            }
            let field = |wanted: &str| {
                fields
                    .iter()
                    .find(|(k, _)| *k.get_ref() == wanted)
                    .map(|(_, v)| v.get_ref())
            };
            match (field("name"), field("source")) {
                (Some(DeValue::String(name)), None) => Ok(name.to_string()),
                (Some(DeValue::String(name)), Some(DeValue::String(source)))
                    if source.as_ref() == "local" =>
                {
                    Ok(name.to_string())
                }
                (Some(DeValue::String(_)), Some(_)) => {
                    Err(format!("{at} : env_vars, seule la source local est lue"))
                }
                _ => Err(format!("{at} : env_vars attend un nom en chaîne")),
            }
        }
        _ => Err(format!("{at} : env_vars attend une chaîne ou une table")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn found(text: &str) -> Vec<Named> {
        entries(text).expect("TOML")
    }

    fn server(text: &str, name: &str) -> Result<Value, String> {
        let root = DeTable::parse(text).expect("TOML");
        let (_, servers) = root
            .get_ref()
            .iter()
            .find(|(k, _)| *k.get_ref() == "mcp_servers")
            .expect("mcp_servers");
        let DeValue::Table(table) = servers.get_ref() else {
            panic!("mcp_servers");
        };
        table
            .iter()
            .find(|(n, _)| *n.get_ref() == name)
            .map(|(_, s)| common(text, s))
            .unwrap_or_else(|| Err("absent".into()))
    }

    #[test]
    fn a_reason_never_quotes_any_text_of_a_value() {
        // Not TOML: the whole file is refused, its position only.
        let broken =
            "[mcp_servers.leak]\ncommand = \"x\"\nenv = { A \"secret-value-xyz\", B = \"y\" }\n";
        let reason = entries(broken).unwrap_err();
        assert!(
            reason.starts_with("TOML illisible ligne 3, colonne "),
            "{reason}"
        );
        assert!(!reason.contains("secret-value-xyz"), "{reason}");
        let typed = "[mcp_servers.typed]\ncommand = [\"secret-value-xyz\"]\n[mcp_servers.env]\ncommand = \"x\"\nenv = { A = [\"secret-value-xyz\"] }\n";
        let skipped = found(typed);
        assert_eq!(skipped.len(), 2);
        for (name, entry) in &skipped {
            let reason = entry.as_ref().unwrap_err();
            assert!(reason.starts_with("ligne "), "{name}: {reason}");
            assert!(!reason.contains("secret-value-xyz"), "{name}: {reason}");
        }
        assert_eq!(
            skipped[0].1.as_ref().unwrap_err(),
            "ligne 2 : command attend une chaîne"
        );
        assert_eq!(
            skipped[1].1.as_ref().unwrap_err(),
            "ligne 5 : env attend une chaîne"
        );
        // A server that reads goes through the common check too.
        let checked = found("[mcp_servers.ok]\nurl = \"https://x\"\n[mcp_servers.bad]\nurl = \"https://x\"\ncommand = \"y\"\n");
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
        let names: Vec<String> = found(text).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["docs", "remote one", "bad", "list"]);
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

    #[test]
    fn every_toml_form_of_codex_reads() {
        // Dotted keys at the root.
        let dotted = "mcp_servers.a.command = \"run\"\nmcp_servers.a.args = [\"x\"]\n";
        assert_eq!(
            server(dotted, "a").unwrap(),
            json!({ "command": "run", "args": ["x"] })
        );
        // One inline table at the root.
        let inline =
            "mcp_servers = { b = { url = \"https://b.example\", http_headers = { X = \"1\" } } }\n";
        assert_eq!(
            server(inline, "b").unwrap(),
            json!({ "url": "https://b.example", "headers": { "X": "1" } })
        );
        // Multi-line strings, basic and literal.
        let multiline =
            "[mcp_servers.c]\ncommand = \"\"\"\nrun\"\"\"\nargs = ['''\nline one\nline two''']\n";
        assert_eq!(
            server(multiline, "c").unwrap(),
            json!({ "command": "run", "args": ["line one\nline two"] })
        );
        // `"""` in a comment swallows nothing that follows.
        let comment =
            "[mcp_servers.d]\ncommand = \"d\" # see \"\"\"\n[mcp_servers.e]\ncommand = \"e\"\n";
        let names: Vec<String> = found(comment).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["d", "e"]);
        // `env_vars` as an array of tables, Codex's `{ name, source }`.
        let tables = "[mcp_servers.f]\ncommand = \"f\"\n[[mcp_servers.f.env_vars]]\nname = \"TOKEN\"\nsource = \"local\"\n[[mcp_servers.f.env_vars]]\nname = \"OTHER\"\n";
        assert_eq!(
            server(tables, "f").unwrap(),
            json!({ "command": "f", "env": { "TOKEN": "${TOKEN}", "OTHER": "${OTHER}" } })
        );
        let remote = "[mcp_servers.g]\ncommand = \"g\"\nenv_vars = [{ name = \"T\", source = \"remote\" }]\n";
        assert_eq!(
            server(remote, "g").unwrap_err(),
            "ligne 3 : env_vars, seule la source local est lue"
        );
    }

    #[test]
    fn a_server_codex_would_refuse_is_left_out_with_its_line_only() {
        // A variable's name that is not one is never quoted.
        let names = "[mcp_servers.a]\ncommand = \"a\"\nenv_vars = [{ name = \"synthetic secret\", source = \"local\" }]\n[mcp_servers.b]\ncommand = \"b\"\nenv = { \"synthetic secret\" = \"x\" }\n[mcp_servers.c]\nurl = \"https://c.example\"\nbearer_token_env_var = \"synthetic secret\"\n";
        let refused = found(names);
        assert_eq!(
            refused[0].1.as_ref().unwrap_err(),
            "ligne 3 : env_vars, nom de variable invalide"
        );
        assert_eq!(
            refused[1].1.as_ref().unwrap_err(),
            "ligne 6 : env, nom de variable invalide"
        );
        assert_eq!(
            refused[2].1.as_ref().unwrap_err(),
            "ligne 9 : bearer_token_env_var, nom de variable invalide"
        );
        // The common check's refusal keeps the server's line.
        let empty = found("model = \"x\"\n[mcp_servers.d]\ncommand = \"\"\n");
        let reason = empty[0].1.as_ref().unwrap_err();
        assert!(reason.starts_with("ligne 2 : d : "), "{reason}");
        // An unknown field of an `env_vars` table, a typo of `source` included.
        let typo = "[mcp_servers.e]\ncommand = \"e\"\nenv_vars = [{ name = \"TOKEN\", soruce = \"remote\" }]\n";
        assert_eq!(
            server(typo, "e").unwrap_err(),
            "ligne 3 : env_vars, champ inconnu"
        );
        // Two transports: Codex refuses `url` next to `command`, `args` next to `url`.
        let both = "mcp_servers.f.command = \"f\"\nmcp_servers.f.url = \"https://f.example\"\n";
        assert_eq!(
            server(both, "f").unwrap_err(),
            "ligne 2 : url ne va pas avec command"
        );
        let args = "[mcp_servers.g]\nurl = \"https://g.example\"\nargs = []\n";
        assert_eq!(
            server(args, "g").unwrap_err(),
            "ligne 3 : args ne va pas avec url"
        );
    }

    #[test]
    fn a_token_pasted_as_a_variable_name_is_never_quoted() {
        let token = "ghp_0123456789abcdefABCDEF0123456789abcd";
        let text = format!(
            "model = \"x\"\n[mcp_servers.a]\nurl = \"https://a.example\"\nbearer_token_env_var = \"{token}\"\n"
        );
        let (_, entry) = found(&text).remove(0);
        let reason = entry.unwrap().resolve(&HashMap::new()).unwrap_err();
        assert_eq!(
            reason,
            "ligne 2 : a : headers, variable absente sur cette machine"
        );
    }

    #[test]
    fn every_transport_conflict_of_codex_refuses_the_server() {
        let refused =
            |fields: &str| server(&format!("[mcp_servers.s]\n{fields}\n"), "s").unwrap_err();
        let stdio = [
            "url = \"https://s.example\"",
            "bearer_token_env_var = \"T\"",
            "bearer_token = \"t\"",
            "http_headers_helper = \"h\"",
            "http_headers = { X = \"1\" }",
            "env_http_headers = { X = \"T\" }",
            "oauth = { client_id = \"c\" }",
            "oauth_resource = \"r\"",
            "auth = \"oauth\"",
        ];
        for field in stdio {
            let key = field.split(' ').next().unwrap();
            assert_eq!(
                refused(&format!("command = \"c\"\n{field}")),
                format!("ligne 3 : {key} ne va pas avec command")
            );
        }
        let remote = [
            "args = []",
            "env = {}",
            "env_vars = []",
            "cwd = \"/\"",
            "bearer_token = \"t\"",
        ];
        for field in remote {
            let key = field.split(' ').next().unwrap();
            assert_eq!(
                refused(&format!("url = \"https://s.example\"\n{field}")),
                format!("ligne 3 : {key} ne va pas avec url")
            );
        }
    }

    #[test]
    fn a_server_on_a_remote_executor_is_refused() {
        let text = "[mcp_servers.s]\ncommand = \"s\"\nenvironment_id = \"box\"\n";
        assert_eq!(
            server(text, "s").unwrap_err(),
            "ligne 3 : environment_id, exécuteur distant non pris en charge"
        );
        let local = "[mcp_servers.s]\ncommand = \"s\"\nenvironment_id = \"local\"\n";
        assert!(server(local, "s").is_ok());
    }

    #[test]
    fn a_headers_helper_is_refused_rather_than_ignored() {
        let text = "[mcp_servers.s]\nurl = \"https://s.example\"\nhttp_headers_helper = \"print-headers\"\n";
        assert_eq!(
            server(text, "s").unwrap_err(),
            "ligne 3 : http_headers_helper non pris en charge par termorcharness"
        );
    }

    #[test]
    fn a_value_written_in_env_wins_over_the_variable_passed_through() {
        let text = "[mcp_servers.a]\ncommand = \"a\"\nenv.OTHER = \"stable\"\nenv_vars = [\"TOKEN\", \"HOME_DIR\"]\nenv.TOKEN = \"project-token\"\n";
        assert_eq!(
            server(text, "a").unwrap(),
            json!({
                "command": "a",
                "env": { "OTHER": "stable", "TOKEN": "project-token", "HOME_DIR": "${HOME_DIR}" },
            })
        );
    }

    #[test]
    fn a_file_that_is_not_toml_is_refused_whole() {
        // An array missing a comma.
        let text = "[mcp_servers.a]\ncommand = \"a\"\nargs = [\"x\" \"y\"]\n";
        let reason = entries(text).unwrap_err();
        assert!(
            reason.starts_with("TOML illisible ligne 3, colonne "),
            "{reason}"
        );
        assert_eq!(
            entries("mcp_servers = 1\n").unwrap_err(),
            "ligne 1 : mcp_servers n'est pas une table"
        );
        assert!(entries("model = \"x\"\n").unwrap().is_empty());
    }
}
