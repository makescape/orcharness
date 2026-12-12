//! Why a provider refused a turn, as an engine classifies its failure
//! ([`crate::engine::Engine::refusal`]), journaled as `refusal` in `turn.failed`.
//!
//! The kinds call for different answers, so they are never merged:
//! - [`Refusal::Quota`]: a subscription window is used up. No retry helps before it
//!   reopens; only another account (a relay) or a wait until `resetsAtMs` does.
//! - [`Refusal::RateLimited`]: a temporary 429. A bounded number of retries after
//!   `retryAfterMs` (or a short default) may succeed on the same account.
//! - [`Refusal::Overloaded`]: the provider is overloaded or failed on its side (529, any 5xx); same account, later.
//! - [`Refusal::Connection`]: the provider was not reached or the stream broke.
//! - [`Refusal::SpendCap`]: a spending limit (API key, organization, extra usage).
//!   Never retried and never relayed to a billed account without explicit consent.
use serde_json::{json, Value};

/// Provider or local-budget condition that prevented model execution.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// The provider reports exhausted quota for a usage window.
    Quota {
        /// The provider's name of the window (`seven_day`, `five_hour`, `codex-secondary`…).
        limit: Option<String>,
        /// When it reopens, if the provider said so.
        resets_at_ms: Option<i64>,
    },
    /// The provider is throttling requests for a shorter interval.
    RateLimited {
        /// Reported delay before retrying, in milliseconds.
        retry_after_ms: Option<i64>,
    },
    /// The provider was unable to serve a request due to overload.
    Overloaded,
    /// The provider could not be reached or the connection closed.
    Connection,
    /// The account or task spending cap prevented the request.
    SpendCap,
}

impl Refusal {
    /// Stable refusal kind written in the journal and protocol.
    pub fn kind(&self) -> &'static str {
        match self {
            Refusal::Quota { .. } => "quota",
            Refusal::RateLimited { .. } => "rate_limited",
            Refusal::Overloaded => "overloaded",
            Refusal::Connection => "connection",
            Refusal::SpendCap => "spend_cap",
        }
    }

    /// Whether the same account can take the turn again without anyone's action.
    pub fn transient(&self) -> bool {
        matches!(
            self,
            Refusal::RateLimited { .. } | Refusal::Overloaded | Refusal::Connection
        )
    }

    /// Serializes the refusal kind and its available quota or retry metadata.
    pub fn payload(&self) -> Value {
        let mut payload = json!({ "kind": self.kind() });
        match self {
            Refusal::Quota {
                limit,
                resets_at_ms,
            } => {
                payload["limit"] = json!(limit);
                payload["resetsAtMs"] = json!(resets_at_ms);
            }
            Refusal::RateLimited { retry_after_ms } => {
                payload["retryAfterMs"] = json!(retry_after_ms);
            }
            _ => {}
        }
        payload
    }

    /// Reads a `refusal` payload back; `None` for anything this version does not know.
    pub fn from_payload(payload: &Value) -> Option<Self> {
        let int = |key: &str| payload[key].as_i64();
        Some(match payload["kind"].as_str()? {
            "quota" => Refusal::Quota {
                limit: payload["limit"].as_str().map(str::to_owned),
                resets_at_ms: int("resetsAtMs"),
            },
            "rate_limited" => Refusal::RateLimited {
                retry_after_ms: int("retryAfterMs"),
            },
            "overloaded" => Refusal::Overloaded,
            "connection" => Refusal::Connection,
            "spend_cap" => Refusal::SpendCap,
            _ => return None,
        })
    }
}

/// A refusal read from an error's words alone, for an engine that gives nothing better
/// (an ACP agent, an older CLI). Only the words of a used-up window are a quota: a plain
/// "429" or "rate limit" is temporary. `None` when the words say none of the kinds.
pub fn classify_text(detail: &str) -> Option<Refusal> {
    let text = detail.to_ascii_lowercase();
    let has = |needle: &str| text.contains(needle);
    if has("spend limit")
        || has("spending limit")
        || has("credit balance is too low")
        || has("out of extra usage")
    {
        return Some(Refusal::SpendCap);
    }
    if has("usage limit reached")
        || has("hit your usage limit")
        || (has("hit your") && has("limit"))
        || (has("limit reached") && has("resets"))
    {
        let limit = if has("weekly") || has("7-day") {
            Some("seven_day")
        } else if has("session") || has("5-hour") || has("five-hour") {
            Some("five_hour")
        } else {
            None
        };
        return Some(Refusal::Quota {
            limit: limit.map(str::to_owned),
            resets_at_ms: None,
        });
    }
    if has("overloaded") || has(" 529") {
        return Some(Refusal::Overloaded);
    }
    if has("rate limit") || has("too many requests") || has(" 429") || has("(429)") {
        return Some(Refusal::RateLimited {
            retry_after_ms: None,
        });
    }
    if has("connection error")
        || has("econnreset")
        || has("etimedout")
        || has("timed out")
        || has("timeout")
        || has("enotfound")
        || has("eai_again")
        || has("econnrefused")
        || has("fetch failed")
        || has("socket hang up")
        || has("network error")
    {
        return Some(Refusal::Connection);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_reads_back_from_its_payload() {
        for refusal in [
            Refusal::Quota {
                limit: Some("seven_day".into()),
                resets_at_ms: Some(1_800_000_000_000),
            },
            Refusal::Quota {
                limit: None,
                resets_at_ms: None,
            },
            Refusal::RateLimited {
                retry_after_ms: Some(30_000),
            },
            Refusal::Overloaded,
            Refusal::Connection,
            Refusal::SpendCap,
        ] {
            assert_eq!(Refusal::from_payload(&refusal.payload()), Some(refusal));
        }
        assert_eq!(Refusal::from_payload(&json!({ "kind": "later" })), None);
        assert_eq!(Refusal::from_payload(&Value::Null), None);
    }

    #[test]
    fn words_alone_tell_a_used_up_window_from_a_temporary_limit() {
        assert_eq!(
            classify_text("You've hit your weekly limit · resets Nov 30, 4am"),
            Some(Refusal::Quota {
                limit: Some("seven_day".into()),
                resets_at_ms: None
            })
        );
        assert_eq!(
            classify_text("Too Many Requests (429)"),
            Some(Refusal::RateLimited {
                retry_after_ms: None
            })
        );
        assert_eq!(
            classify_text("Spend limit reached"),
            Some(Refusal::SpendCap)
        );
        assert_eq!(
            classify_text("API Error: 529 Overloaded"),
            Some(Refusal::Overloaded)
        );
        assert_eq!(classify_text("fetch failed"), Some(Refusal::Connection));
        assert_eq!(classify_text("prompt is too long"), None);
    }

    #[test]
    fn only_temporary_refusals_are_retried_on_the_same_account() {
        assert!(Refusal::RateLimited {
            retry_after_ms: None
        }
        .transient());
        assert!(Refusal::Overloaded.transient());
        assert!(Refusal::Connection.transient());
        assert!(!Refusal::SpendCap.transient());
        assert!(!Refusal::Quota {
            limit: None,
            resets_at_ms: None
        }
        .transient());
    }
}
