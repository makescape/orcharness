//! OpenRouter: its public catalog is read from the local model catalog cache;
//! what the key used (`GET /api/v1/key`) is read live for the account view.
//! HTTPS only, to the official address; the key goes in the
//! `Authorization` header and nowhere else, never in an error. A failure is an error
//! with its reason, never an invented list.
use orcharness_kernel_core::engine::ModelInfo;
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::Value;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Endpoint used to check an OpenRouter key and read its limits.
pub const KEY_URL: &str = "https://openrouter.ai/api/v1/key";
/// The plan an OpenRouter instance shows instead of a subscription.
pub const PLAN: &str = "OpenRouter · billed per use";
const TIMEOUT: Duration = Duration::from_secs(20);
/// The catalog is a few hundred kilobytes.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// The efforts OpenRouter's `reasoning.effort` takes, for a model that reasons.
const EFFORTS: &[&str] = &["low", "medium", "high"];

/// `GET url` with the key, as JSON. 401 or 403: the key is refused.
fn get(url: &str, key: &SecretValue) -> Result<Value, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("orcharness-desktop")
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT)
        .https_only(true)
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(url)
        .bearer_auth(key.expose())
        .send()
        // Its message names the address, never the headers.
        .map_err(|e| format!("OpenRouter unreachable: {}", e.without_url()))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err("OpenRouter key refused".into());
    }
    if !status.is_success() {
        return Err(format!("OpenRouter answered {status}"));
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("OpenRouter answer unreadable: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("OpenRouter answer over {MAX_BYTES} bytes"));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("OpenRouter answer unreadable: {e}"))
}

/// The OpenAI models OpenRouter offers that Codex can drive: text in and out, with
/// tools. In OpenRouter's order.
pub fn codex_models(data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    codex_catalog(&document(data_dir))
}

/// The official catalog, also used by the independent OpenRouter driver.
pub(crate) fn document(data_dir: &Path) -> Arc<Value> {
    crate::model_catalog::current(data_dir, crate::model_catalog::Source::OpenRouter)
}

/// What the key used, on one line; `limit_remaining` when it has a limit.
pub fn key_note(key: &SecretValue) -> Result<String, String> {
    note(&get(KEY_URL, key)?)
}

fn dollars(value: f64) -> String {
    format!("${value:.2}")
}

pub(super) fn note(answer: &Value) -> Result<String, String> {
    let data = answer
        .get("data")
        .filter(|data| data.is_object())
        .ok_or("OpenRouter answer without key data")?;
    let used = data["usage"].as_f64().unwrap_or(0.0);
    let mut note = format!("Used: {}", dollars(used));
    match data["limit_remaining"].as_f64() {
        Some(left) => note.push_str(&format!(" · {} left", dollars(left))),
        None => note.push_str(" · no limit"),
    }
    if data["is_free_tier"].as_bool() == Some(true) {
        note.push_str(" · free tier");
    }
    Ok(note)
}

pub(super) fn codex_catalog(answer: &Value) -> Result<Vec<ModelInfo>, String> {
    let models = answer["data"]
        .as_array()
        .ok_or("OpenRouter catalog without a model list")?;
    let listed: Vec<ModelInfo> = models
        .iter()
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            let params = model["supported_parameters"].as_array()?;
            let has = |name: &str| params.iter().any(|p| p.as_str() == Some(name));
            let modality = |key: &str| {
                model["architecture"][key]
                    .as_array()
                    .map(|m| m.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            };
            // Text in, text out: an image or audio model takes no conversation.
            let text = modality("output_modalities").is_none_or(|out| out == ["text"])
                && modality("input_modalities").is_none_or(|input| input.contains(&"text"));
            if !id.starts_with("openai/") || !has("tools") || !text {
                return None;
            }
            let reasons = has("reasoning") || has("reasoning_effort");
            let context = model["context_length"]
                .as_u64()
                .map(|tokens| format!("Via OpenRouter · context {} k", tokens / 1000))
                .unwrap_or_else(|| "Via OpenRouter".into());
            Some(ModelInfo {
                input_modalities: Vec::new(),
                resolved_id: None,
                release_date: crate::model_catalog::created_date(model),
                context_options: Default::default(),
                context_window: model["context_length"]
                    .as_u64()
                    .filter(|window| *window > 0),
                id: id.to_owned(),
                name: model["name"].as_str().unwrap_or(id).to_owned(),
                description: context,
                efforts: if reasons {
                    EFFORTS.iter().map(|e| (*e).to_owned()).collect()
                } else {
                    Vec::new()
                },
                default_effort: reasons.then(|| "medium".to_owned()),
                fast: None,
                modes: vec![
                    PermissionMode::Plan,
                    PermissionMode::Auto,
                    PermissionMode::Full,
                ],
            })
        })
        .collect();
    if listed.is_empty() {
        return Err("OpenRouter offers no OpenAI model with tools for Codex".into());
    }
    Ok(listed)
}

/// Claude Code's catalog through the gateway, in the names OpenRouter takes: its
/// aliases (`opus`, `sonnet[1m]`…), which the gateway's environment maps to
/// OpenRouter's (`ANTHROPIC_DEFAULT_*_MODEL`). A pinned Anthropic id becomes the alias
/// of its family; one of no known family is left out. No fast mode through it.
pub fn claude_aliases(models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    const FAMILIES: &[&str] = &["opus", "sonnet", "haiku", "fable"];
    let mut kept: Vec<ModelInfo> = Vec::new();
    for mut model in models {
        let id = model.id.to_ascii_lowercase();
        let long = id.ends_with("[1m]");
        let base = id.trim_end_matches("[1m]");
        let alias = if base == "default" || FAMILIES.contains(&base) {
            id.clone()
        } else {
            match FAMILIES.iter().find(|family| base.contains(*family)) {
                Some(family) if long => format!("{family}[1m]"),
                Some(family) => (*family).to_owned(),
                None => continue,
            }
        };
        if kept.iter().any(|known| known.id == alias) {
            continue;
        }
        model.id = alias;
        model.fast = None;
        kept.push(model);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            input_modalities: Vec::new(),
            resolved_id: None,
            release_date: None,
            context_options: Default::default(),
            context_window: None,
            id: id.into(),
            name: id.into(),
            description: String::new(),
            efforts: Vec::new(),
            default_effort: None,
            fast: Some(orcharness_kernel_core::engine::FastTier {
                id: "fast".into(),
                description: String::new(),
            }),
            modes: vec![PermissionMode::Auto],
        }
    }

    #[test]
    fn codex_gets_the_openai_text_models_with_tools() {
        let answer = json!({ "data": [
            { "id": "openai/gpt-sol", "name": "OpenAI: GPT Sol", "context_length": 400000,
              "supported_parameters": ["tools", "reasoning", "max_tokens"],
              "architecture": { "input_modalities": ["text", "image"], "output_modalities": ["text"] },
              "pricing": { "prompt": "0.000001" } },
            { "id": "openai/gpt-mini", "name": "OpenAI: GPT Mini",
              "supported_parameters": ["tools"] },
            // No tools: Codex cannot drive it.
            { "id": "openai/gpt-chat", "supported_parameters": ["max_tokens"] },
            // An image model.
            { "id": "openai/gpt-image", "supported_parameters": ["tools"],
              "architecture": { "input_modalities": ["text"], "output_modalities": ["image"] } },
            // Another maker.
            { "id": "anthropic/claude-opus", "supported_parameters": ["tools"] },
        ]});
        let listed = codex_catalog(&answer).unwrap();
        let ids: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["openai/gpt-sol", "openai/gpt-mini"]);
        assert_eq!(listed[0].name, "OpenAI: GPT Sol");
        assert_eq!(listed[0].description, "Via OpenRouter · context 400 k");
        assert_eq!(listed[0].efforts, ["low", "medium", "high"]);
        assert!(listed[1].efforts.is_empty() && listed[1].fast.is_none());
        // Nothing usable, or no list: an error, never an invented list.
        assert!(codex_catalog(&json!({ "data": [] })).is_err());
        assert!(codex_catalog(&json!({ "error": "x" })).is_err());
    }

    #[test]
    fn the_key_note_says_what_was_spent_and_what_is_left() {
        let limited = json!({ "data": { "usage": 3.2, "limit": 10.0, "limit_remaining": 6.8, "is_free_tier": false } });
        assert_eq!(note(&limited).unwrap(), "Used: $3.20 · $6.80 left");
        let open = json!({ "data": { "usage": 0.0, "limit": null, "limit_remaining": null, "is_free_tier": true } });
        assert_eq!(note(&open).unwrap(), "Used: $0.00 · no limit · free tier");
        assert!(note(&json!({})).is_err());
    }

    #[test]
    fn claude_code_through_openrouter_offers_its_aliases_only() {
        let listed = claude_aliases(vec![
            model("default"),
            model("opus[1m]"),
            model("claude-opus-5[1m]"),
            model("claude-sonnet-5"),
            model("haiku"),
            model("gpt-sol"),
        ]);
        let ids: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["default", "opus[1m]", "sonnet", "haiku"]);
        assert!(listed.iter().all(|m| m.fast.is_none()));
    }

    /// A request with a key OpenRouter refuses says so; the key is in no error. An
    /// address other than https is never read.
    #[test]
    fn a_refused_or_unreachable_request_never_shows_the_key() {
        let key = SecretValue::new("sk-or-v1-never-shown-0123".into());
        for url in [
            "http://openrouter.ai/api/v1/key",
            "https://127.0.0.1:9/api/v1/key",
        ] {
            let error = get(url, &key).unwrap_err();
            assert!(!error.contains("never-shown"), "{error}");
        }
    }
}
