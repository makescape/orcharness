//! Why Codex refused a turn ([`orcharness_kernel_core::refusal`]), from the `codexErrorInfo`
//! of the failed turn's `error` (app-server v2 `TurnError`), and for a used-up window
//! its name and reset time from the last `account/rateLimits/updated` of the session.
use orcharness_kernel_core::refusal::Refusal;
use serde_json::Value;

/// `error` is the failed turn's `TurnError`; `limits` the last `RateLimitSnapshot` seen.
pub(crate) fn classify(error: &Value, limits: Option<&Value>) -> Option<Refusal> {
    classify_info(&error["codexErrorInfo"], limits)
        .or_else(|| orcharness_kernel_core::refusal::classify_text(error["message"].as_str()?))
}

pub(crate) fn context_overflow(error: &Value) -> bool {
    error["codexErrorInfo"] == "contextWindowExceeded"
}

fn classify_info(info: &Value, limits: Option<&Value>) -> Option<Refusal> {
    let name = match info {
        Value::String(name) => name.as_str(),
        Value::Object(map) => map.keys().next().map(String::as_str)?,
        _ => return None,
    };
    Some(match name {
        "usageLimitExceeded" => {
            let (limit, resets_at_ms) = limits.and_then(used_up).unzip();
            Refusal::Quota {
                limit,
                resets_at_ms: resets_at_ms.flatten(),
            }
        }
        "apiKeySpendLimitExceeded"
        | "projectSpendLimitExceeded"
        | "organizationSpendLimitExceeded"
        | "sessionBudgetExceeded" => Refusal::SpendCap,
        "rateLimitExceeded" => Refusal::RateLimited {
            retry_after_ms: None,
        },
        "serverOverloaded"
        | "internalServerError"
        | "flexUnavailable"
        | "policyCapacityUnavailable" => Refusal::Overloaded,
        // `responseTooManyFailedAttempts`: Codex's own retries spent, on the status they met.
        "httpConnectionFailed"
        | "responseStreamConnectionFailed"
        | "responseStreamDisconnected"
        | "responseTooManyFailedAttempts" => match http_status(info, name) {
            Some(429) => Refusal::RateLimited {
                retry_after_ms: None,
            },
            Some(500..=599) => Refusal::Overloaded,
            _ => Refusal::Connection,
        },
        _ => return None,
    })
}

fn http_status(info: &Value, name: &str) -> Option<i64> {
    info[name]["httpStatusCode"].as_i64()
}

/// The used-up window of a snapshot: the one at 100 % that reopens last (a weekly window
/// used up keeps the task out longer than a five-hour one). Named as the account's
/// windows are (`<limit>-<primary|secondary>`).
fn used_up(snapshot: &Value) -> Option<(String, Option<i64>)> {
    let limit = snapshot["limitId"]
        .as_str()
        .or_else(|| snapshot["limitName"].as_str())
        .unwrap_or("codex");
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|slot| {
            let window = &snapshot[slot];
            (window["usedPercent"].as_f64()? >= 100.0).then(|| {
                (
                    format!("{limit}-{slot}"),
                    window["resetsAt"].as_i64().map(|s| s * 1000),
                )
            })
        })
        .max_by_key(|(_, reset)| reset.unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_used_up_limit_names_its_window_and_reset_time() {
        let limits = json!({
            "limitId": "codex",
            "primary": { "usedPercent": 100, "resetsAt": 1_800_000_000 },
            "secondary": { "usedPercent": 100, "resetsAt": 1_800_500_000 },
        });
        assert_eq!(
            classify(
                &json!({ "message": "limit", "codexErrorInfo": "usageLimitExceeded" }),
                Some(&limits)
            ),
            Some(Refusal::Quota {
                limit: Some("codex-secondary".into()),
                resets_at_ms: Some(1_800_500_000_000)
            })
        );
        assert_eq!(
            classify(&json!({ "codexErrorInfo": "usageLimitExceeded" }), None),
            Some(Refusal::Quota {
                limit: None,
                resets_at_ms: None
            })
        );
    }

    #[test]
    fn each_error_info_has_its_kind() {
        let kind = |info: Value| classify(&json!({ "codexErrorInfo": info }), None);
        assert_eq!(
            kind(json!("apiKeySpendLimitExceeded")),
            Some(Refusal::SpendCap)
        );
        assert_eq!(
            kind(json!("rateLimitExceeded")),
            Some(Refusal::RateLimited {
                retry_after_ms: None
            })
        );
        assert_eq!(kind(json!("serverOverloaded")), Some(Refusal::Overloaded));
        assert_eq!(
            kind(json!({ "httpConnectionFailed": { "httpStatusCode": null } })),
            Some(Refusal::Connection)
        );
        assert_eq!(
            kind(json!({ "responseStreamConnectionFailed": { "httpStatusCode": 429 } })),
            Some(Refusal::RateLimited {
                retry_after_ms: None
            })
        );
        assert_eq!(
            kind(json!("internalServerError")),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            kind(json!({ "responseStreamDisconnected": { "httpStatusCode": 500 } })),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            kind(json!({ "responseTooManyFailedAttempts": { "httpStatusCode": 502 } })),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            kind(json!({ "responseTooManyFailedAttempts": { "httpStatusCode": null } })),
            Some(Refusal::Connection)
        );
        assert_eq!(kind(json!("contextWindowExceeded")), None);
        assert_eq!(kind(json!("unauthorized")), None);
        assert_eq!(classify(&json!({ "message": "boom" }), None), None);
    }
}
