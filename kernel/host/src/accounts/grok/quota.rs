//! The plan's usage limit of a Grok subscription, read where the official CLI's `/usage`
//! reads it: the billing route of the proxy that serves the model, with the same login.
//! Only the period and the share used are kept: balances and payment settings are not.
use super::super::UsageWindow;
use chrono::DateTime;
use serde::Deserialize;

pub(super) const PATH: &str = "/v1/billing?format=credits";
const WEEK: i64 = 7 * 1440;
const INVALID: &str = "xAI sent an unreadable usage limit.";

/// The plan's window. A week takes the name Claude gives its own (`seven_day`), which every
/// client already words; another period keeps the provider's name and its length.
pub(super) fn windows(body: &[u8]) -> Result<Vec<UsageWindow>, String> {
    #[derive(Deserialize)]
    struct Reply {
        config: Config,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Config {
        current_period: Option<Period>,
        credit_usage_percent: Option<f64>,
    }
    #[derive(Deserialize)]
    struct Period {
        start: String,
        end: String,
    }
    let config = serde_json::from_slice::<Reply>(body)
        .map_err(|_| INVALID)?
        .config;
    let Some(period) = config.current_period else {
        return Err("xAI reports no usage limit for this Grok plan.".into());
    };
    let at = |text: &str| DateTime::parse_from_rfc3339(text).map_err(|_| INVALID);
    let (start, end) = (at(&period.start)?, at(&period.end)?);
    let minutes = (end - start).num_minutes();
    if minutes <= 0 {
        return Err(INVALID.into());
    }
    let limit = if minutes == WEEK { "seven_day" } else { "grok" };
    Ok(vec![UsageWindow {
        id: limit.into(),
        limit: limit.into(),
        minutes: Some(minutes),
        used: config
            .credit_usage_percent
            .filter(|used| used.is_finite() && *used >= 0.0),
        resets_at_ms: Some(end.timestamp_millis()),
    }])
}
