//! A turn refused because a window of the subscription is used up: the one failure that another
//! account or another engine answers. Journaled as `{"role": "refusal"}`, then told by the daemon
//! as Kernel does, in `refusal` of the session's `turn.failed` (`kernel/core/src/refusal.rs`).
//! Any other failure, a temporary 429 or a spending limit included, has none.

use serde_json::{Value, json};

fn quota(limit: Option<&str>, resets_at_s: Option<i64>) -> Value {
    json!({"kind": "quota", "limit": limit, "resetsAtMs": resets_at_s.map(|s| s * 1000)})
}

/// Claude Code's failed result: `rejected` is the turn's last `rate_limit_info` that was
/// (extra usage refused is a spending limit, not a window), else the words say it.
pub fn claude(text: &str, rejected: Option<&Value>) -> Option<Value> {
    if let Some(info) = rejected {
        let limit = info["rateLimitType"].as_str();
        return (limit != Some("overage")).then(|| quota(limit, info["resetsAt"].as_i64()));
    }
    words(text)
}

/// Codex's failed turn: its `error`, and the last `rateLimits` the session was told.
pub fn codex(error: &Value, limits: &Value) -> Option<Value> {
    let Some(info) = error["codexErrorInfo"].as_str() else {
        return words(error["message"].as_str()?);
    };
    if info != "usageLimitExceeded" {
        return None;
    }
    // The window at 100 % that reopens last keeps the session out the longest.
    let name = limits["limitId"].as_str().unwrap_or("codex");
    let used = ["primary", "secondary"].into_iter().filter_map(|slot| {
        let window = &limits[slot];
        (window["usedPercent"].as_f64()? >= 100.0).then(|| (slot, window["resetsAt"].as_i64()))
    });
    Some(
        match used.max_by_key(|(_, resets)| resets.unwrap_or(i64::MAX)) {
            Some((slot, resets)) => quota(Some(&format!("{name}-{slot}")), resets),
            None => quota(None, None),
        },
    )
}

/// The words of a used-up window, never those of a spending limit or of a plain 429.
fn words(text: &str) -> Option<Value> {
    let text = text.to_ascii_lowercase();
    let has = |needle: &str| text.contains(needle);
    if has("spend") || has("extra usage") || has("credit balance") {
        return None;
    }
    let used_up = has("usage limit reached")
        || (has("hit your") && has("limit"))
        || (has("limit reached") && has("resets"));
    used_up.then(|| {
        let limit = if has("weekly") {
            Some("seven_day")
        } else if has("session") || has("5-hour") {
            Some("five_hour")
        } else {
            None
        };
        quota(limit, None)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_used_up_window_is_a_quota() {
        let week = json!({"status": "rejected", "rateLimitType": "seven_day", "resetsAt": 1_800});
        assert_eq!(
            claude("whatever", Some(&week)),
            Some(json!({"kind": "quota", "limit": "seven_day", "resetsAtMs": 1_800_000}))
        );
        assert_eq!(claude("", Some(&json!({"rateLimitType": "overage"}))), None);
        assert_eq!(
            claude("You've hit your weekly limit · resets Nov 30, 4am", None).unwrap()["limit"],
            "seven_day"
        );
        for other in [
            "API Error: 429 Too Many Requests",
            "API Error: 529 Overloaded",
            "You've hit your monthly spend limit",
            "Connection error",
        ] {
            assert_eq!(claude(other, None), None, "{other}");
        }
        let limits = json!({"limitId": "codex", "primary": {"usedPercent": 100, "resetsAt": 5},
            "secondary": {"usedPercent": 100.0, "resetsAt": 9}});
        assert_eq!(
            codex(&json!({"codexErrorInfo": "usageLimitExceeded"}), &limits),
            Some(json!({"kind": "quota", "limit": "codex-secondary", "resetsAtMs": 9000}))
        );
        let failed = |info: &str| codex(&json!({"codexErrorInfo": info}), &Value::Null);
        assert_eq!(failed("usageLimitExceeded"), Some(quota(None, None)));
        assert_eq!(failed("rateLimitExceeded"), None);
    }
}
