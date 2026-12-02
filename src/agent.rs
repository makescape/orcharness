//! The agent loop: call the model, run bash tool calls, send results back,
//! until the model stops calling tools or a turn or tool-call limit is reached.

use crate::sandbox::{Backend, Sandbox};
use crate::{api::Client, bash, context, proxy};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Config {
    pub task: String,
    pub workdir: PathBuf,
    pub skills_dir: PathBuf,
    pub journal: PathBuf,
    pub model: String,
    pub max_turns: u32,
    /// Bash calls run at most; the call past it is not run and the run stops.
    pub max_tool_calls: Option<u32>,
    pub max_tokens: u32,
    pub temperature: Option<f64>,
    pub cache: bool,
    pub max_output_bytes: usize,
    pub default_timeout: u64,
    pub max_timeout: u64,
    pub sandbox: Backend,
    pub policy: Arc<proxy::Policy>,
}

#[derive(Default)]
struct Totals {
    turns: u32,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    tool_calls: u32,
    tool_errors: u32,
    proxy_denied: u32,
}

/// Replaces every known secret value with a marker before text reaches the
/// model or the journal.
struct Redactor(Vec<String>);

impl Redactor {
    /// Mask each raw secret and its JSON-escaped form, which an API error
    /// body echoing the key would contain.
    fn new(secrets: &[&str]) -> Self {
        let mut out = Vec::new();
        for secret in secrets.iter().filter(|s| !s.is_empty()) {
            let escaped = serde_json::to_string(secret).unwrap_or_default();
            let escaped = escaped.trim_matches('"').to_string();
            if escaped != *secret {
                out.push(escaped);
            }
            out.push(secret.to_string());
        }
        Redactor(out)
    }

    fn apply(&self, text: &str) -> String {
        self.0
            .iter()
            .fold(text.to_string(), |acc, s| acc.replace(s, "[REDACTED]"))
    }

    /// Redact every string of `value` before it is serialized: JSON escaping
    /// (quotes, backslashes) would hide the raw secret from `apply`.
    fn apply_json(&self, value: &mut Value) {
        match value {
            Value::String(s) => *s = self.apply(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.apply_json(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.apply_json(v)),
            _ => {}
        }
    }
}

struct RunDir(PathBuf);

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Shared with the proxy, which writes its decisions here before forwarding.
struct Journal {
    out: BufWriter<File>,
    redactor: Redactor,
    /// Turn stamped on proxy lines.
    turn: u32,
    proxy_denied: u32,
}

impl Journal {
    fn write(&mut self, mut record: Value) -> std::io::Result<()> {
        self.redactor.apply_json(&mut record);
        let line = record.to_string();
        writeln!(self.out, "{line}")?;
        self.out.flush()
    }
}

fn tool_definition(cfg: &Config) -> Value {
    json!({
        "name": "bash",
        "description": format!(
            "Run a bash command in the working directory and return its output \
             (stdout and stderr merged) and exit code. Each call starts a fresh shell: \
             chain steps with && in one command. Background processes keep running \
             after the call until the task ends: redirect their output to a file. Output longer than {} bytes is cut \
             in the middle (head and tail kept).",
            cfg.max_output_bytes
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Bash command to run."},
                "timeout": {
                    "type": "integer",
                    "description": format!(
                        "Timeout in seconds (default {}, max {}).",
                        cfg.default_timeout, cfg.max_timeout
                    )
                }
            },
            "required": ["command"]
        }
    })
}

/// Build one request. The prefix (tools, system) is byte-identical on every
/// turn; cache breakpoints sit on the system block and the newest message.
fn request(cfg: &Config, tool: &Value, system: &str, messages: &[Value]) -> Value {
    let mut system = json!([{"type": "text", "text": system}]);
    let mut messages = messages.to_vec();
    if cfg.cache {
        let ephemeral = json!({"type": "ephemeral"});
        system[0]["cache_control"] = ephemeral.clone();
        if let Some(Value::Array(blocks)) = messages.last_mut().map(|m| &mut m["content"])
            && let Some(block) = blocks.last_mut()
        {
            block["cache_control"] = ephemeral;
        }
    }
    let mut body = json!({
        "model": cfg.model,
        "max_tokens": cfg.max_tokens,
        "system": system,
        "tools": [tool],
        "messages": messages,
    });
    if let Some(t) = cfg.temperature {
        body["temperature"] = json!(t);
    }
    body
}

fn run_tool(
    cfg: &Config,
    sandbox: &mut Sandbox,
    input: &Value,
    redactor: &Redactor,
) -> (String, bool, Value) {
    let Some(command) = input["command"].as_str() else {
        let msg = "error: missing string field `command`".to_string();
        return (msg, true, json!({"error": "missing command"}));
    };
    let secs = input["timeout"]
        .as_u64()
        .unwrap_or(cfg.default_timeout)
        .clamp(1, cfg.max_timeout);
    match sandbox.exec(command, Duration::from_secs(secs)) {
        Ok(out) => {
            let text = bash::truncate(
                &redactor.apply(&out.text),
                out.dropped,
                cfg.max_output_bytes,
            );
            let code = out.exit_code.map_or("none".into(), |c| c.to_string());
            let record = json!({
                "command": command,
                "exit_code": out.exit_code,
                "timed_out": out.timed_out,
                "duration_ms": out.duration.as_millis() as u64,
                "output_bytes": out.text.len() + out.dropped,
            });
            (
                format!("{text}\n[exit code: {code}]"),
                out.timed_out || out.exit_code != Some(0),
                record,
            )
        }
        Err(e) => (
            format!("error: could not run bash in the sandbox: {e}"),
            true,
            json!({"command": command, "error": e.to_string()}),
        ),
    }
}

/// Run the task. Returns the stop reason ("end_turn", "max_turns", ...) and
/// the totals; the summary is also the last journal line.
pub fn run(cfg: &Config, client: &Client, api_key: &str) -> Result<(String, Value), String> {
    let started = Instant::now();
    let mut secrets: Vec<&str> = cfg
        .policy
        .secrets
        .iter()
        .map(|s| s.value.as_str())
        .collect();
    secrets.push(api_key);
    let redactor = Redactor::new(&secrets);

    // Private directory for the proxy socket, removed on every exit path.
    let run_dir = RunDir(std::env::temp_dir().join(format!(
        "leanharness-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    )));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&run_dir.0)
        .map_err(|e| format!("cannot create {}: {e}", run_dir.0.display()))?;
    let socket = run_dir.0.join("proxy.sock");
    // Empty until the journal exists: the proxy forwards nothing before.
    let events: proxy::Events = Arc::new(Mutex::new(None));
    let credential = proxy::start(&socket, Arc::clone(&cfg.policy), Arc::clone(&events))
        .map_err(|e| format!("proxy: {e}"))?;
    let names = cfg.policy.secrets.iter().map(|s| s.name.clone()).collect();
    let (w, s) = (&cfg.workdir, &cfg.skills_dir);
    let mut sandbox = Sandbox::new(cfg.sandbox, w, s, &socket, &credential, names)
        .map_err(|e| format!("sandbox: {e}"))?;
    // Fail before the first API call rather than burn every turn on errors.
    match sandbox.exec("true", Duration::from_secs(30)) {
        Ok(out) if out.exit_code == Some(0) => {}
        Ok(out) => return Err(format!("sandbox check failed: {}", out.text)),
        Err(e) => {
            return Err(format!(
                "sandbox unusable ({e}): install bubblewrap with user namespaces allowed, \
                 or pass --sandbox none (no isolation)"
            ));
        }
    }

    // 0600 from creation: the journal holds commands and outputs.
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&cfg.journal)
        .map_err(|e| format!("cannot create journal {}: {e}", cfg.journal.display()))?;
    let journal = Arc::new(Mutex::new(Journal {
        out: BufWriter::new(file),
        redactor: Redactor::new(&secrets),
        turn: 0,
        proxy_denied: 0,
    }));
    let shared = Arc::clone(&journal);
    *events.lock().unwrap() = Some(Box::new(move |mut ev: Value| {
        let mut journal = shared.lock().unwrap();
        journal.proxy_denied += (ev["decision"] == "denied") as u32;
        ev["turn"] = json!(journal.turn);
        journal.write(ev)
    }));
    let write = |record: Value| {
        let written = journal.lock().unwrap().write(record);
        written.map_err(|e| format!("journal write failed: {e}"))
    };

    let mut note = cfg.policy.prompt_note();
    if note.is_empty() && cfg.sandbox == Backend::Bwrap {
        note = "The sandbox has no network access.\n".into();
    }
    let system = context::system_prompt(&cfg.workdir, &cfg.skills_dir, &note);
    let tool = tool_definition(cfg);
    let mut messages =
        vec![json!({"role": "user", "content": [{"type": "text", "text": cfg.task}]})];
    let mut totals = Totals::default();
    let mut stop = "max_turns".to_string();

    'turns: while totals.turns < cfg.max_turns {
        totals.turns += 1;
        let turn = totals.turns;
        journal.lock().unwrap().turn = turn;
        let t0 = Instant::now();
        let resp = match client.messages(&request(cfg, &tool, &system, &messages)) {
            Ok(resp) => resp,
            Err(e) => {
                write(json!({"turn": turn, "role": "error", "error": e}))?;
                stop = "api_error".into();
                break;
            }
        };
        let usage = &resp["usage"];
        let tokens = |k: &str| usage[k].as_u64().unwrap_or(0);
        totals.input_tokens += tokens("input_tokens");
        totals.output_tokens += tokens("output_tokens");
        totals.cache_read_tokens += tokens("cache_read_input_tokens");
        totals.cache_write_tokens += tokens("cache_creation_input_tokens");
        let stop_reason = resp["stop_reason"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();
        let content = resp["content"].clone();
        let blocks = content.as_array().cloned().unwrap_or_default();
        let text: Vec<&str> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
        write(json!({
            "turn": turn,
            "role": "assistant",
            "stop_reason": stop_reason,
            "input_tokens": tokens("input_tokens"),
            "output_tokens": tokens("output_tokens"),
            "cache_read_tokens": tokens("cache_read_input_tokens"),
            "cache_write_tokens": tokens("cache_creation_input_tokens"),
            "duration_ms": t0.elapsed().as_millis() as u64,
            "text": text.join("\n"),
        }))?;
        messages.push(json!({"role": "assistant", "content": content}));

        let mut results = Vec::new();
        for (i, block) in blocks.iter().enumerate() {
            if block["type"] != "tool_use" {
                continue;
            }
            // Same event and rule as termorcharness's --max-tool-calls: the call past the
            // limit is not run and the run ends.
            if cfg
                .max_tool_calls
                .is_some_and(|max| totals.tool_calls >= max)
            {
                stop = "max_tool_calls".into();
                break 'turns;
            }
            totals.tool_calls += 1;
            // The last block of a reply cut by max_tokens may be a partial command.
            let cut = stop_reason == "max_tokens" && i + 1 == blocks.len();
            let (output, is_error, mut record) = if cut {
                let msg = "error: not run, the reply was cut by max_tokens; send a shorter command";
                (msg.to_string(), true, json!({"error": "cut by max_tokens"}))
            } else if block["name"] == "bash" {
                run_tool(cfg, &mut sandbox, &block["input"], &redactor)
            } else {
                let msg = format!("error: unknown tool {}; only `bash` exists", block["name"]);
                (msg, true, json!({"error": "unknown tool"}))
            };
            totals.tool_errors += is_error as u32;
            record["turn"] = json!(turn);
            record["role"] = json!("tool");
            record["is_error"] = json!(is_error);
            write(record)?;
            results.push(json!({
                "type": "tool_result",
                "tool_use_id": block["id"],
                "content": output,
                "is_error": is_error,
            }));
        }
        if results.is_empty() {
            stop = stop_reason;
            break;
        }
        messages.push(json!({"role": "user", "content": results}));
    }

    // Background processes of the task die with the sandbox, on every exit path.
    drop(sandbox);
    // From here the proxy forwards nothing; every request it let out is already journaled.
    events.lock().unwrap().take();
    totals.proxy_denied = journal.lock().unwrap().proxy_denied;
    let summary = json!({
            "role": "summary",
            "stop": stop,
            "turns": totals.turns,
            "input_tokens": totals.input_tokens,
            "output_tokens": totals.output_tokens,
            "cache_read_tokens": totals.cache_read_tokens,
            "cache_write_tokens": totals.cache_write_tokens,
            "tool_calls": totals.tool_calls,
            "tool_errors": totals.tool_errors,
            "proxy_denied": totals.proxy_denied,
            "duration_s": started.elapsed().as_secs_f64(),
    });
    write(summary.clone())?;
    Ok((stop, summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(cache: bool) -> Config {
        Config {
            task: "t".into(),
            workdir: std::env::temp_dir(),
            skills_dir: std::env::temp_dir(),
            journal: std::env::temp_dir().join("unused.jsonl"),
            model: "m".into(),
            max_turns: 1,
            max_tool_calls: None,
            max_tokens: 10,
            temperature: None,
            cache,
            max_output_bytes: 100,
            default_timeout: 5,
            max_timeout: 10,
            sandbox: Backend::None,
            policy: Arc::default(),
        }
    }

    fn none_sandbox() -> Sandbox {
        let tmp = std::env::temp_dir();
        Sandbox::new(
            Backend::None,
            &tmp,
            &tmp,
            &tmp.join("none.sock"),
            "c",
            vec![],
        )
        .unwrap()
    }

    #[test]
    fn cache_breakpoints_on_system_and_last_message_only() {
        let c = cfg(true);
        let msgs = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "a"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "b"}]}),
            json!({"role": "user", "content": [{"type": "text", "text": "c"}]}),
        ];
        let body = request(&c, &tool_definition(&c), "sys", &msgs);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(
            body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(
            body["messages"][2]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);

        let body = request(&cfg(false), &tool_definition(&c), "sys", &msgs);
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn redactor_masks_secret() {
        let r = Redactor(vec!["sk-abc".into()]);
        assert_eq!(r.apply("key=sk-abc!"), "key=[REDACTED]!");
    }

    #[test]
    fn journal_redacts_secret_needing_json_escape() {
        let secret = "sk-\"q\\b";
        let r = Redactor::new(&[secret, "", "tok-2"]);
        // The second string is an API error body echoing the key, already escaped.
        let echoed = format!("HTTP 400: {}", json!({"key": secret}));
        let mut v = json!({"error": format!("bad key {secret}"), "list": [echoed, "tok-2"]});
        r.apply_json(&mut v);
        let line = v.to_string();
        assert!(!line.contains("sk-") && !line.contains("tok-2"));
        assert_eq!(line.matches("[REDACTED]").count(), 3);
    }

    #[test]
    fn nonzero_exit_is_an_error() {
        let r = Redactor(vec![]);
        let mut sb = none_sandbox();
        let (out, is_error, _) = run_tool(&cfg(false), &mut sb, &json!({"command": "exit 4"}), &r);
        assert!(is_error && out.ends_with("[exit code: 4]"));
    }

    #[test]
    fn tool_rejects_missing_command_and_clamps_timeout() {
        let r = Redactor(vec![]);
        let mut sb = none_sandbox();
        let (out, is_error, _) = run_tool(&cfg(false), &mut sb, &json!({}), &r);
        assert!(is_error && out.contains("command"));
        let (out, is_error, rec) = run_tool(
            &cfg(false),
            &mut sb,
            &json!({"command": "echo hi", "timeout": 0}),
            &r,
        );
        assert!(!is_error && out.contains("hi") && out.ends_with("[exit code: 0]"));
        assert_eq!(rec["exit_code"], 0);
    }
}
