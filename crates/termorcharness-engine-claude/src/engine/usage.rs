//! Tokens of a turn and of a session, in the shape the bench reads, and for the
//! budget of the task ([`TokenUsage`]).
use serde_json::{json, Value};
use termorcharness_core::usage::{self, TokenUsage, FAST_SUFFIX};

/// An Anthropic `usage` object as termorcharness counts it. Cache writes whose duration it
/// does not split are counted at the one hour price, the dearer one.
fn split(usage: &Value, model: Option<&str>) -> TokenUsage {
    let field = |key: &str| usage[key].as_u64().unwrap_or(0);
    let creation = &usage["cache_creation"];
    let short = creation["ephemeral_5m_input_tokens"].as_u64().unwrap_or(0);
    let long = creation["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0);
    let unsplit = field("cache_creation_input_tokens").saturating_sub(short + long);
    let model = model.map(|model| match usage["speed"].as_str() {
        Some("fast") => format!("{model}{FAST_SUFFIX}"),
        _ => model.to_owned(),
    });
    TokenUsage {
        model,
        input: field("input_tokens"),
        cache_read: field("cache_read_input_tokens"),
        cache_write: short,
        cache_write_long: long + unsplit,
        output: field("output_tokens"),
        cost_usd: None,
    }
}

/// The cumulative usage from an assistant frame or the stream's message_start.
/// Claude Code can repeat the same API request across several frames.
pub(super) fn request_tokens(message: &Value) -> Option<(&str, TokenUsage)> {
    let inner = &message["message"];
    let model = inner["model"].as_str().filter(|m| *m != "<synthetic>")?;
    let usage = inner.get("usage")?;
    Some((inner["id"].as_str()?, split(usage, Some(model))))
}

pub(super) fn merge_stream_delta(known: &mut TokenUsage, delta: &Value) {
    let observed = split(
        delta,
        known
            .model
            .as_deref()
            .map(|model| model.strip_suffix(FAST_SUFFIX).unwrap_or(model)),
    );
    merge_request(known, &observed);
}

pub(super) fn merge_request(known: &mut TokenUsage, observed: &TokenUsage) {
    if observed
        .model
        .as_deref()
        .is_some_and(|m| m.ends_with(FAST_SUFFIX))
    {
        known.model.clone_from(&observed.model);
    }
    known.input = known.input.max(observed.input);
    known.cache_read = known.cache_read.max(observed.cache_read);
    known.output = known.output.max(observed.output);
    let writes = (known.cache_write + known.cache_write_long)
        .max(observed.cache_write + observed.cache_write_long);
    known.cache_write = known.cache_write.max(observed.cache_write);
    known.cache_write_long = writes - known.cache_write;
}

/// The turn's tokens once its result came: the requests seen, per model, and what
/// the result counts beyond them (the output, a request never seen) for `model`,
/// the model of the turn.
pub(super) fn turn_tokens(
    requests: &[TokenUsage],
    result_usage: &Value,
    model: Option<&str>,
) -> Vec<TokenUsage> {
    let total = split(result_usage, model);
    let mut seen = TokenUsage::default();
    for request in requests {
        seen.add(request);
    }
    let mut extra = total.since(&seen);
    // Writes the result does not split may be those the requests split: compared whole.
    let writes = |u: &TokenUsage| u.cache_write + u.cache_write_long;
    let missing = writes(&total).saturating_sub(writes(&seen));
    extra.cache_write = extra.cache_write.min(missing);
    extra.cache_write_long = missing - extra.cache_write;
    let mut turn = requests.to_vec();
    usage::add_to(&mut turn, &extra);
    turn.retain(|u| u.total() > 0);
    turn
}

/// Tokens of one Claude turn, in the shape the bench reads for Codex.
pub(super) fn usage_total(usage: &Value) -> Value {
    let field = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cached = field("cache_read_input_tokens");
    let input = field("input_tokens") + field("cache_creation_input_tokens") + cached;
    json!({
        "totalTokens": input + field("output_tokens"),
        "inputTokens": input,
        "cachedInputTokens": cached,
    })
}

/// Prompt of one API request, in the shape of Codex's `last` usage, from an
/// assistant message: the bench follows the cache request by request.
pub(super) fn request_usage(message: &Value) -> Option<Value> {
    let inner = &message["message"];
    let id = inner["id"].as_str()?;
    let usage = inner.get("usage")?;
    let field = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cached = field("cache_read_input_tokens");
    let written = field("cache_creation_input_tokens");
    Some(json!({
        "id": id,
        "parent": message["parent_tool_use_id"],
        "model": inner["model"],
        "inputTokens": field("input_tokens") + written + cached,
        "cachedInputTokens": cached,
        "cacheWriteTokens": written,
    }))
}

/// A streamed request once its stream ended: [`request_usage`]'s fields from what its
/// frames and its `message_delta` said, with its output and when its stream started
/// (`message_start`, Unix ms), which the cache's expiry is measured from.
pub(super) fn ended_request(id: &str, model: &Value, started_ms: i64, usage: &TokenUsage) -> Value {
    let written = usage.cache_write + usage.cache_write_long;
    json!({
        "id": id,
        "parent": null,
        "model": model,
        "inputTokens": usage.input + written + usage.cache_read,
        "cachedInputTokens": usage.cache_read,
        "cacheWriteTokens": written,
        "outputTokens": usage.output,
        "startedAtMs": started_ms,
    })
}

/// Session tokens from `modelUsage`, cumulative and per model: unlike the
/// turn `usage`, it counts every request, other models included. `None`
/// when Claude Code does not report it.
pub(super) fn session_total(model_usage: &Value) -> Option<Value> {
    let models = model_usage.as_object().filter(|m| !m.is_empty())?;
    let (mut input, mut output, mut cached) = (0, 0, 0);
    for usage in models.values() {
        let field = |key: &str| usage[key].as_u64().unwrap_or(0);
        cached += field("cacheReadInputTokens");
        input += field("inputTokens")
            + field("cacheCreationInputTokens")
            + field("cacheReadInputTokens");
        output += field("outputTokens");
    }
    Some(
        json!({ "totalTokens": input + output, "inputTokens": input, "cachedInputTokens": cached }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_counts_cache_reads_and_writes_as_input() {
        let total = usage_total(&json!({
            "input_tokens": 10, "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 1000, "output_tokens": 5,
        }));
        assert_eq!(
            total,
            json!({ "totalTokens": 1115, "inputTokens": 1110, "cachedInputTokens": 1000 })
        );
        let session = session_total(&json!({
            "a": { "inputTokens": 1, "cacheCreationInputTokens": 10, "cacheReadInputTokens": 100, "outputTokens": 2 },
            "b": { "inputTokens": 3, "cacheReadInputTokens": 30, "outputTokens": 4 },
        }));
        assert_eq!(
            session,
            Some(json!({ "totalTokens": 150, "inputTokens": 144, "cachedInputTokens": 130 }))
        );
        assert_eq!(session_total(&json!({})), None);
    }

    #[test]
    fn the_budget_gets_each_request_then_the_turn_completed_by_its_result() {
        let request = |model: &str, input: u64, written: u64| {
            json!({ "message": { "id": "m", "model": model, "usage": {
                "input_tokens": input, "cache_creation_input_tokens": written,
                "cache_creation": { "ephemeral_5m_input_tokens": written },
                "cache_read_input_tokens": 100, "output_tokens": 3,
            }}})
        };
        let (_, first) = request_tokens(&request("claude-opus-5-5", 10, 50)).unwrap();
        assert_eq!(
            first,
            TokenUsage {
                model: Some("claude-opus-5-5".into()),
                input: 10,
                cache_read: 100,
                cache_write: 50,
                cache_write_long: 0,
                output: 3,
                cost_usd: None,
            }
        );
        assert_eq!(request_tokens(&request("<synthetic>", 1, 0)), None);
        let (_, small) = request_tokens(&request("claude-haiku-5-5", 5, 0)).unwrap();
        // The result counts the whole turn: its output, and writes it does not split.
        let result = json!({
            "input_tokens": 15, "cache_read_input_tokens": 200, "output_tokens": 40,
            "cache_creation_input_tokens": 80, "speed": "standard",
        });
        let turn = turn_tokens(
            &[first.clone(), small.clone()],
            &result,
            Some("claude-opus-5-5"),
        );
        assert_eq!(turn.len(), 2);
        assert_eq!(turn[1], small);
        let opus = &turn[0];
        assert_eq!((opus.input, opus.cache_read, opus.output), (10, 100, 37));
        assert_eq!((opus.cache_write, opus.cache_write_long), (50, 30));
        // Fast mode is billed apart.
        let fast = turn_tokens(
            &[],
            &json!({ "output_tokens": 1, "speed": "fast" }),
            Some("m"),
        );
        assert_eq!(fast[0].model.as_deref(), Some("m@fast"));
    }
}
