//! Why Claude refused a turn ([`orcharness_kernel_core::refusal`]), from what the turn showed:
//! the `rate_limit_event` it saw `rejected` (the surest sign of a used-up window, with its
//! reset time), the `error` of an assistant message, the result's `api_error_status`, and
//! last the result's text, whose wording Claude Code changes between versions.
use orcharness_kernel_core::refusal::{classify_text, Refusal};
use serde_json::Value;

/// What a failed result tells, with what the turn saw before it.
pub(super) struct Failed<'a> {
    pub detail: &'a str,
    pub status: Option<i64>,
    /// `error` of the turn's last assistant message that had one (`rate_limit`, `overloaded`…).
    pub assistant_error: Option<&'a str>,
    /// `rate_limit_info` of the turn's last `rate_limit_event` whose status was `rejected`.
    pub rejected: Option<&'a Value>,
}

pub(super) fn classify(failed: &Failed) -> Option<Refusal> {
    if let Some(info) = failed.rejected {
        let limit = info["rateLimitType"].as_str();
        // Extra usage refused: a spending limit, not a window that reopens by itself.
        if limit == Some("overage") {
            return Some(Refusal::SpendCap);
        }
        return Some(Refusal::Quota {
            limit: limit.map(str::to_owned),
            resets_at_ms: info["resetsAt"].as_i64().map(|s| s * 1000),
        });
    }
    if failed.assistant_error == Some("billing_error") {
        return Some(Refusal::SpendCap);
    }
    // No event seen (an older Claude Code, or one lost): only the words of a used-up
    // window or a spending limit, never a plain 429, are read as either.
    let text = classify_text(failed.detail);
    if matches!(text, Some(Refusal::Quota { .. } | Refusal::SpendCap)) {
        return text;
    }
    // An overloaded or failing server (529, any 5xx, `server_error`), after Claude Code's own
    // retries: the same account, a little later.
    if failed
        .status
        .is_some_and(|status| (500..600).contains(&status))
        || matches!(failed.assistant_error, Some("overloaded" | "server_error"))
        || server_status(failed.detail).is_some()
    {
        return Some(Refusal::Overloaded);
    }
    if failed.status == Some(429) || failed.assistant_error == Some("rate_limit") {
        // Claude Code already retried with the provider's delay; it does not pass it on.
        return Some(Refusal::RateLimited {
            retry_after_ms: None,
        });
    }
    text
}

/// The 5xx status of Claude Code's error text (`API Error: 500 {...}`), when it gives one.
fn server_status(detail: &str) -> Option<u16> {
    let (_, rest) = detail.split_once("API Error: ")?;
    let status: u16 = rest.get(..3)?.parse().ok()?;
    (500..600).contains(&status).then_some(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn failed(detail: &str) -> Failed<'_> {
        Failed {
            detail,
            status: None,
            assistant_error: None,
            rejected: None,
        }
    }

    #[test]
    fn a_rejected_window_is_a_quota_with_its_reset_time() {
        let info = json!({ "status": "rejected", "rateLimitType": "seven_day", "resetsAt": 1_800_000_000 });
        let refusal = classify(&Failed {
            status: Some(429),
            rejected: Some(&info),
            ..failed("You've hit your weekly limit · resets Nov 30, 4am")
        });
        assert_eq!(
            refusal,
            Some(Refusal::Quota {
                limit: Some("seven_day".into()),
                resets_at_ms: Some(1_800_000_000_000)
            })
        );
    }

    #[test]
    fn refused_extra_usage_is_a_spending_limit() {
        let info = json!({ "status": "rejected", "rateLimitType": "overage" });
        assert_eq!(
            classify(&Failed {
                rejected: Some(&info),
                ..failed("")
            }),
            Some(Refusal::SpendCap)
        );
        assert_eq!(
            classify(&failed("Spend limit reached for this month")),
            Some(Refusal::SpendCap)
        );
        assert_eq!(
            classify(&Failed {
                assistant_error: Some("billing_error"),
                ..failed("API Error")
            }),
            Some(Refusal::SpendCap)
        );
    }

    #[test]
    fn the_words_of_a_used_up_window_are_a_quota_without_a_reset_time() {
        assert_eq!(
            classify(&failed(
                "You've hit your weekly limit · resets Nov 30, 4am (Europe/Paris)"
            )),
            Some(Refusal::Quota {
                limit: Some("seven_day".into()),
                resets_at_ms: None
            })
        );
        assert_eq!(
            classify(&failed("Claude AI usage limit reached|1763600000")),
            Some(Refusal::Quota {
                limit: None,
                resets_at_ms: None
            })
        );
        assert_eq!(
            classify(&failed("You've hit your session limit · resets 3pm")),
            Some(Refusal::Quota {
                limit: Some("five_hour".into()),
                resets_at_ms: None
            })
        );
    }

    #[test]
    fn a_plain_429_is_temporary_never_a_quota() {
        assert_eq!(
            classify(&Failed {
                status: Some(429),
                ..failed("API Error: 429 Request rejected (429)")
            }),
            Some(Refusal::RateLimited {
                retry_after_ms: None
            })
        );
        assert_eq!(
            classify(&Failed {
                assistant_error: Some("rate_limit"),
                ..failed("Server is temporarily limiting requests")
            }),
            Some(Refusal::RateLimited {
                retry_after_ms: None
            })
        );
    }

    #[test]
    fn overload_and_connection_are_told_apart_and_anything_else_is_none() {
        assert_eq!(
            classify(&failed(
                r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error"}}"#
            )),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            classify(&Failed {
                status: Some(529),
                ..failed("API Error")
            }),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            classify(&failed("API Error: Connection error. (ECONNRESET)")),
            Some(Refusal::Connection)
        );
        assert_eq!(classify(&failed("prompt is too long")), None);
        assert_eq!(classify(&failed("API Error: 400 bad request")), None);
        assert_eq!(
            classify(&failed(
                "Claude's response exceeded the 128000 output token maximum"
            )),
            None
        );
    }

    #[test]
    fn a_server_error_or_any_5xx_is_an_overload() {
        assert_eq!(
            classify(&failed(
                r#"API Error: 500 {"type":"error","error":{"type":"api_error","message":"Internal server error"}}"#
            )),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            classify(&Failed {
                status: Some(503),
                ..failed("API Error")
            }),
            Some(Refusal::Overloaded)
        );
        assert_eq!(
            classify(&Failed {
                assistant_error: Some("server_error"),
                ..failed("API Error")
            }),
            Some(Refusal::Overloaded)
        );
    }
}
