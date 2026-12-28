//! The plan's usage limit of a Grok subscription, as its program reads it for its own `/usage`.
//! Only the period and the share used are kept: balances and payment settings are not.
use super::super::UsageWindow;
use chrono::DateTime;
use serde::Deserialize;
use serde_json::Value;

const WEEK: i64 = 7 * 1440;
const INVALID: &str = "xAI sent an unreadable usage limit.";

/// The plan's window. A week takes the name Claude gives its own (`seven_day`), which every
/// client already words; another period keeps the provider's name and its length.
pub(super) fn windows(said: &Value) -> Result<Vec<UsageWindow>, String> {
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
    let config = said.get("config").unwrap_or(said);
    let config = Config::deserialize(config).map_err(|_| INVALID)?;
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
