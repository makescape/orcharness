//! Fallback backend (feature `api`): the Anthropic Messages API called
//! directly with `x-api-key`, and the agent loop around it.

use crate::agent::{self, Backend, Config, Harness};
use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{Read, Seek, Write};
use std::time::{Duration, Instant};

const API_VERSION: &str = "2023-06-01";
const MAX_ATTEMPTS: u32 = 7;
const CONTEXT_FILE_LIMIT: usize = 16 * 1024 * 1024;

pub struct Client {
    agent: ureq::Agent,
    url: String,
    api_key: String,
}

impl Client {
    pub fn new(base_url: &str, api_key: String) -> Result<Self, String> {
        let direct = direct_route(base_url)?;
        // No redirects: ureq would resend `x-api-key` to whatever host the
        // Location header names. A 3xx is returned and reported as an error.
        // A loopback base URL never goes through an environment proxy.
        Ok(Client {
            agent: crate::proxy::agent(direct),
            url: format!("{}/v1/messages", base_url.trim_end_matches('/')),
            api_key,
        })
    }

    /// POST the request; retry rate limits, overload and transport errors,
    /// waiting `retry-after` when the server sends it, else an exponential
    /// backoff capped at 60 s. Other errors are returned at once.
    pub fn messages(&self, body: &Value) -> Result<Value, String> {
        let mut last_err = String::new();
        let mut wait = None;
        for attempt in 0..MAX_ATTEMPTS {
            if attempt > 0 {
                let backoff = 2u64.pow(attempt).min(60);
                std::thread::sleep(Duration::from_secs(wait.take().unwrap_or(backoff)));
            }
            let sent = self
                .agent
                .post(&self.url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", API_VERSION)
                .send_json(body);
            let mut resp = match sent {
                Ok(resp) => resp,
                Err(e) => {
                    last_err = format!("transport error: {e}");
                    continue;
                }
            };
            let status = resp.status().as_u16();
            wait = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                .map(|s| s.min(120));
            let text = match resp.body_mut().read_to_string() {
                Ok(text) => text,
                Err(e) => {
                    last_err = format!("reading response: {e}");
                    continue;
                }
            };
            if status == 200 {
                return serde_json::from_str(&text).map_err(|e| format!("bad JSON response: {e}"));
            }
            last_err = format!("HTTP {status}: {text}");
            if !(status == 429 || status >= 500) {
                break;
            }
        }
        Err(last_err)
    }
}

/// The key and the task travel in clear over `http://`: allowed towards the
/// loopback only (local mocks). Returns whether requests bypass any
/// environment proxy, which would see them in clear.
fn direct_route(base_url: &str) -> Result<bool, String> {
    let (https, rest) = match (
        base_url.strip_prefix("https://"),
        base_url.strip_prefix("http://"),
    ) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        (None, None) => {
            return Err(format!(
                "base URL must start with https:// (got {base_url})"
            ));
        }
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    let loopback =
        crate::proxy::is_loopback(&host.to_ascii_lowercase()) && !authority.contains('@');
    if https || loopback {
        Ok(loopback)
    } else {
        Err(format!(
            "base URL {base_url}: http:// is only allowed towards the loopback, use https://"
        ))
    }
}

fn tool_definitions(cfg: &Config) -> Value {
    let mut tools = vec![json!({
        "name": "bash",
        "description": agent::tool_description(cfg),
        "input_schema": agent::input_schema(cfg),
    })];
    if cfg.view_media {
        tools.push(json!({
            "name": "view_media",
            "description": crate::media::description(),
            "input_schema": crate::media::input_schema(),
        }));
    }
    json!(tools)
}

/// `messages` as `context.json` shows them: each image of a tool result is
/// replaced by `[image: <path>]`, the path its `view_media` call asked.
fn without_images(messages: &[Value]) -> Vec<Value> {
    let mut out = messages.to_vec();
    for i in 1..out.len() {
        let (before, after) = out.split_at_mut(i);
        let calls = before[i - 1]["content"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let Some(results) = after[0]["content"].as_array_mut() else {
            continue;
        };
        for result in results {
            let id = &result["tool_use_id"];
            let call = calls.iter().find(|c| c["id"] == *id);
            let path = call.map_or(&Value::Null, |c| &c["input"]["path"]);
            for block in result["content"].as_array_mut().into_iter().flatten() {
                if block["type"] == "image" {
                    let text = format!("[image: {}]", path.as_str().unwrap_or_default());
                    *block = json!({"type": "text", "text": text});
                }
            }
        }
    }
    out
}

/// Build one request. The prefix (tools, system) is byte-identical on every
/// turn; cache breakpoints sit on the system block and the newest message.
fn request(cfg: &Config, tools: &Value, system: &str, messages: &[Value]) -> Value {
    let mut system = json!([{"type": "text", "text": system}]);
    let mut messages = messages.to_vec();
    if cfg.cache {
        let mut ephemeral = json!({"type": "ephemeral"});
        // The API default is 5 min: `ttl` only when 1 h is asked.
        if cfg.cache_ttl == "1h" {
            ephemeral["ttl"] = json!("1h");
        }
        system[0]["cache_control"] = ephemeral.clone();
        let count = if cfg.cache_history { 3 } else { 1 };
        for message in messages
            .iter_mut()
            .rev()
            .filter(|m| m["role"] == "user")
            .take(count)
        {
            if let Some(block) = message["content"].as_array_mut().and_then(|b| b.last_mut()) {
                block["cache_control"] = ephemeral.clone();
            }
        }
    }
    let mut body = json!({
        "model": cfg.model,
        "max_tokens": cfg.max_tokens.unwrap_or(8192),
        "system": system,
        "tools": tools,
        "messages": messages,
    });
    if let Some(t) = cfg.temperature {
        body["temperature"] = json!(t);
    }
    body
}

/// Validate edited history against complete exchanges previously sent. Tool calls,
/// their IDs, and assistant messages stay authentic; tool text can be shortened.
fn edited_history(
    original: &[Value],
    visible: &[Value],
    edit: Value,
    redactor: &agent::Redactor,
) -> Option<Vec<Value>> {
    let protected = |pair: &[Value]| {
        pair[0]["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "refusal"))
            || pair[1]["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|b| b["is_error"] == true))
    };
    let rows = edit.as_array()?;
    let mut previous = original
        .as_chunks::<2>()
        .0
        .iter()
        .zip(visible.as_chunks::<2>().0);
    let mut accepted = Vec::new();
    let (pairs, remainder) = rows.as_chunks::<2>();
    for pair in pairs {
        let (authentic, old) = loop {
            let (authentic, old) = previous.next()?;
            if old[0] == pair[0] {
                break (authentic, old);
            }
            if protected(authentic) {
                return None;
            }
        };
        let results = pair[1]["content"].as_array()?;
        let originals = old[1]["content"].as_array()?;
        if results.len() != originals.len() {
            return None;
        }
        let mut checked = old[1].clone();
        let mut updated = authentic[1].clone();
        for (i, result) in results.iter().enumerate() {
            // An image result is kept whole or the edit is rejected.
            if *result == originals[i] {
                continue;
            }
            let text = result["content"].as_str()?;
            let before = originals[i]["content"].as_str()?;
            if text == before {
                continue;
            }
            let cleaned = redactor.apply(text);
            if originals[i]["is_error"] == true || cleaned.len() >= before.len() {
                return None;
            }
            checked["content"][i]["content"] = json!(text);
            updated["content"][i]["content"] = json!(cleaned);
        }
        if checked != pair[1] {
            return None;
        }
        accepted.push(authentic[0].clone());
        accepted.push(updated);
    }
    (remainder.is_empty() && !previous.any(|(pair, _)| protected(pair))).then_some(accepted)
}

impl Backend for Client {
    fn run(&mut self, h: &mut Harness, system: &str) -> Result<String, String> {
        let cfg = h.cfg;
        let system_with_edit;
        let system = if cfg.editable_context {
            system_with_edit = format!(
                "{system}\nYou can edit /run/lh/context.json in place with bash. It contains completed assistant/tool-result exchanges. Drop whole successful pairs or shorten successful tool result text. Keep errors and refusals. The current exchange, rules and original task stay fixed."
            );
            &system_with_edit
        } else {
            system
        };
        let mut context_file = cfg
            .editable_context
            .then(|| {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(h.run_dir.join("context.json"))
            })
            .transpose()
            .map_err(|e| format!("open editable context: {e}"))?;
        let tools = tool_definitions(cfg);
        let text = h.first_message(true)?;
        h.start(
            json!({"backend": "api", "model": cfg.model, "cache_ttl": cfg.cache_ttl,
                "system_bytes": system.len(), "tools_bytes": tools.to_string().len(),
                "engine_compaction": "none (the harness sends the history)"}),
            &crate::agent::tools(cfg),
        )?;
        let mut messages =
            vec![json!({"role": "user", "content": [{"type": "text", "text": text}]})];
        let mut empty_replies = 0;
        let mut traced: Vec<Value> = Vec::new();
        while h.totals.turns < cfg.max_turns {
            let t0 = Instant::now();
            // Opened before the request: proxy lines meanwhile, and a failure, carry it.
            let turn = h.next_turn();
            let published = context_file
                .as_mut()
                .map(|file| {
                    let mut visible = json!(without_images(&messages[1..]));
                    h.redactor.clean_payload(&mut visible);
                    let mut bytes = serde_json::to_vec(&visible).map_err(std::io::Error::other)?;
                    if bytes.len() > CONTEXT_FILE_LIMIT {
                        bytes = b"null".to_vec();
                        visible = Value::Null;
                    }
                    file.rewind()?;
                    file.write_all(&bytes)?;
                    file.set_len(bytes.len() as u64)?;
                    Ok::<_, std::io::Error>((visible, bytes))
                })
                .transpose()
                .map_err(|e| format!("publish editable context: {e}"))?;
            let body = request(cfg, &tools, system, &messages);
            if cfg.trace {
                let mut frame = body.clone();
                let mut items = frame.as_object_mut().unwrap().remove("messages").unwrap();
                h.redactor.clean_payload(&mut frame);
                h.redactor.clean_payload(&mut items);
                let items = items.as_array().unwrap();
                let keep = traced.iter().zip(items).take_while(|(a, b)| a == b).count();
                h.write(json!({"role":"request_trace","turn":turn,"frame":frame,"keep":keep,"append":items[keep..]}))?;
                traced.clone_from(items);
            }
            let resp = match self.messages(&body) {
                Ok(resp) => resp,
                Err(e) => {
                    h.write(json!({"turn": turn, "role": "error", "error": e}))?;
                    return Ok("api_error".into());
                }
            };
            let stop_reason = resp["stop_reason"]
                .as_str()
                .unwrap_or("unknown")
                .to_string();
            let content = resp["content"].clone();
            let blocks = content.as_array().cloned().unwrap_or_default();
            let text: Vec<&str> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
            // Writes the API does not split have the TTL asked (`request`).
            let usage = &resp["usage"];
            let split = &usage["cache_creation"];
            let written = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
            let one_hour = cfg.cache_ttl == "1h";
            // One response, no stream: its first frame is its last.
            let ms = t0.elapsed().as_millis() as u64;
            let extra = json!({
                "model": resp["model"].as_str().unwrap_or(&cfg.model),
                "stop_reason": stop_reason,
                "duration_ms": ms,
                "wall_ms": ms,
                "text": text.join("\n"),
                "cache_write_5m_tokens": split["ephemeral_5m_input_tokens"].as_u64().unwrap_or(if one_hour { 0 } else { written }),
                "cache_write_1h_tokens": split["ephemeral_1h_input_tokens"].as_u64().unwrap_or(if one_hour { written } else { 0 }),
            });
            h.log_request(turn, usage, &Value::Null, extra)?;
            if matches!(stop_reason.as_str(), "end_turn" | "stop_sequence")
                && text.iter().all(|part| part.trim().is_empty())
                && !blocks.iter().any(|block| block["type"] == "tool_use")
            {
                empty_replies += 1;
                if empty_replies == 3 {
                    return Ok("empty_response".into());
                }
                continue;
            }
            empty_replies = 0;

            let mut results = Vec::new();
            for (i, block) in blocks.iter().enumerate() {
                if block["type"] != "tool_use" {
                    continue;
                }
                // The last block of a reply cut by max_tokens may be a partial command.
                let cut = stop_reason == "max_tokens" && i + 1 == blocks.len();
                let media = block["name"] == "view_media" && cfg.view_media;
                let names = if cfg.view_media {
                    "`bash` and `view_media` exist"
                } else {
                    "`bash` exists"
                };
                let unknown = format!("unknown tool {}; only {names}", block["name"]);
                let refuse = if cut {
                    Some("not run, the reply was cut by max_tokens; send a shorter command")
                } else if block["name"] != "bash" && !media {
                    Some(unknown.as_str())
                } else {
                    None
                };
                // Same event and rule as orcharness-kernel's --max-tool-calls: the call past
                // the limit is not run and the run ends.
                let answer = if media && refuse.is_none() {
                    h.view_media(&block["input"])?.map(|viewed| match viewed {
                        Ok(image) => (
                            json!([{"type": "image", "source": {"type": "base64",
                            "media_type": image.media_type, "data": image.data}}]),
                            false,
                        ),
                        Err(e) => (json!(format!("error: {e}")), true),
                    })
                } else {
                    h.bash(&block["input"], refuse)?
                        .map(|(text, e)| (json!(text), e))
                };
                let Some((content, is_error)) = answer else {
                    return Ok("max_tool_calls".into());
                };
                results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": block["id"],
                    "content": content,
                    "is_error": is_error,
                }));
            }
            if results.is_empty() {
                return Ok(stop_reason);
            }
            let mut edit_note = None;
            if let (Some(file), Some((visible, published))) = (&mut context_file, published) {
                let mut bytes = Vec::new();
                let read = file.rewind().and_then(|_| {
                    file.take(CONTEXT_FILE_LIMIT as u64 + 1)
                        .read_to_end(&mut bytes)
                });
                if read.is_err() || bytes != published {
                    let history = if read.is_ok() && bytes.len() <= CONTEXT_FILE_LIMIT {
                        visible.as_array().and_then(|visible| {
                            let edit = serde_json::from_slice(&bytes).ok()?;
                            edited_history(&messages[1..], visible, edit, &h.redactor)
                        })
                    } else {
                        None
                    };
                    if let Some(history) = history {
                        messages.truncate(1);
                        messages.extend(history);
                    } else {
                        edit_note = Some(
                            "context edit rejected: keep complete original pairs and shorten only successful tool-result text",
                        );
                    }
                    h.write(
                        json!({"role":"context_edit","turn":turn,"accepted":edit_note.is_none()}),
                    )?;
                }
            }
            if let Some(last) = results.last_mut() {
                let mut text = String::new();
                if let Some(note) = edit_note {
                    text.push_str(&format!("\n[harness] {note}"));
                }
                h.append_meter(&mut text)?;
                match &mut last["content"] {
                    Value::String(output) => output.push_str(&text),
                    Value::Array(blocks) if !text.is_empty() => {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    _ => {}
                }
            }
            messages.push(json!({"role": "assistant", "content": content}));
            messages.push(json!({"role": "user", "content": results}));
        }
        Ok("max_turns".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_mode_keeps_the_messages_tool_set() {
        let cfg = agent::tests::code_config();
        let tools = tool_definitions(&cfg);
        assert_eq!(
            tools[0]["input_schema"]["required"],
            json!(["code", "description"])
        );
        assert_eq!(tools[0]["name"], "bash");
        assert_eq!(tools[1]["name"], "view_media");
        assert_eq!(tools.as_array().unwrap().len(), 2);
    }

    #[test]
    fn cache_breakpoints_on_system_and_last_message_only() {
        let c = agent::tests::cfg(true);
        let msgs = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "a"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "b"}]}),
            json!({"role": "user", "content": [{"type": "text", "text": "c"}]}),
        ];
        let body = request(&c, &tool_definitions(&c), "sys", &msgs);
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
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
        let mut bash_only = agent::tests::cfg(true);
        bash_only.view_media = false;
        let body_bash = request(&bash_only, &tool_definitions(&bash_only), "sys", &msgs);
        assert_eq!(body_bash["tools"], json!([tool_definitions(&c)[0]]));

        assert!(body["system"][0]["cache_control"].get("ttl").is_none());
        let mut hour = agent::tests::cfg(true);
        hour.cache_ttl = "1h".into();
        let body = request(&hour, &tool_definitions(&c), "sys", &msgs);
        assert_eq!(body["system"][0]["cache_control"]["ttl"], "1h");
        assert_eq!(
            body["messages"][2]["content"][0]["cache_control"]["ttl"],
            "1h"
        );

        let no_cache = agent::tests::cfg(false);
        let body = request(&no_cache, &tool_definitions(&c), "sys", &msgs);
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn http_only_towards_loopback() {
        assert_eq!(direct_route("https://api.anthropic.com"), Ok(false));
        for url in [
            "https://LOCALHOST:8443",
            "http://127.0.0.1:8080",
            "http://localhost/x",
            "http://[::1]:9",
        ] {
            assert_eq!(direct_route(url), Ok(true), "{url}");
        }
        for url in [
            "http://api.example.com",
            "http://10.0.0.1:80",
            "http://127.0.0.1.evil.com",
            "http://127.0.0.1@evil.com",
            "http://172.17.0.1:8787",
            "ftp://127.0.0.1",
        ] {
            assert!(direct_route(url).is_err(), "{url}");
        }
    }

    #[test]
    fn an_image_result_reaches_the_request_but_context_json_gets_its_path() {
        let image = json!({"type": "image", "source": {"type": "base64",
            "media_type": "image/png", "data": "iVBORw0KGgo="}});
        let history = vec![
            json!({"role": "assistant", "content": [{"type": "tool_use", "id": "t1",
                "name": "view_media", "input": {"path": "chart.png"}}]}),
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1",
                "content": [image], "is_error": false}]}),
        ];
        let c = agent::tests::cfg(false);
        let body = request(&c, &tool_definitions(&c), "sys", &history);
        assert_eq!(body["messages"][1]["content"][0]["content"][0], image);
        let visible = without_images(&history);
        let shown = json!(visible).to_string();
        assert!(!shown.contains("iVBORw0KGgo") && shown.contains("[image: chart.png]"));
        // Kept as published, the image pair is accepted and the request keeps the image.
        let redactor = agent::Redactor::new(&[]);
        let kept = edited_history(&history, &visible, json!(visible), &redactor).unwrap();
        assert_eq!(kept, history);
        // Its placeholder turned into a string: rejected.
        let mut edited = visible.clone();
        edited[1]["content"][0]["content"] = json!("x");
        assert!(edited_history(&history, &visible, json!(edited), &redactor).is_none());
    }
}
