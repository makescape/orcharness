//! The quota windows of an account, as each provider reports them.
use orcharness_kernel_engine_claude::accounts::AccountId;
use orcharness_kernel_store::journal::Event;
use serde_json::Value;

pub use orcharness_rpc::accounts::UsageWindow;

/// `account/rateLimits/read`: one snapshot per limit, each with a primary
/// and a secondary window.
pub fn codex_windows(limits: &Value) -> Vec<UsageWindow> {
    let snapshots: Vec<&Value> = match limits.get("rateLimitsByLimitId").and_then(Value::as_object)
    {
        Some(by_id) if !by_id.is_empty() => by_id.values().collect(),
        _ => limits.get("rateLimits").into_iter().collect(),
    };
    let mut windows = Vec::new();
    for snapshot in snapshots {
        let limit = snapshot
            .get("limitName")
            .or_else(|| snapshot.get("limitId"))
            .and_then(Value::as_str)
            .unwrap_or("codex");
        for slot in ["primary", "secondary"] {
            let Some(window) = snapshot.get(slot).filter(|w| !w.is_null()) else {
                continue;
            };
            let Some(used) = window.get("usedPercent").and_then(Value::as_f64) else {
                continue;
            };
            windows.push(UsageWindow {
                id: format!("{limit}-{slot}"),
                limit: limit.to_string(),
                minutes: window.get("windowDurationMins").and_then(Value::as_i64),
                used: Some(used),
                resets_at_ms: window
                    .get("resetsAt")
                    .and_then(Value::as_i64)
                    .map(|s| s * 1000),
            });
        }
    }
    windows
}

fn claude_minutes(name: &str) -> Option<i64> {
    if name.starts_with("five_hour") {
        Some(300)
    } else if name.starts_with("seven_day") {
        Some(7 * 1440)
    } else {
        None
    }
}

/// Whether a rate-limit event was seen on `account`: older events, signed by no
/// account, were all on the default one.
fn observed_on(event: &Event, account: &AccountId) -> bool {
    match event.payload["account"].as_str() {
        Some(signed) => signed == account.as_str(),
        None => account.is_default(),
    }
}

/// Latest observation of each window of `account`, from `engine.claude.rate_limit`
/// events (newest first). A window whose reset time has passed is reported
/// without a percentage: it is no longer known.
pub fn claude_windows(
    events: &[Event],
    account: &AccountId,
    now_ms: i64,
) -> (Vec<UsageWindow>, Option<i64>) {
    let mut windows: Vec<UsageWindow> = Vec::new();
    let mut observed = None;
    for event in events.iter().filter(|e| observed_on(e, account)) {
        let info = &event.payload["rate_limit_info"];
        let mut found: Vec<(String, &Value)> = info
            .get("unifiedWindows")
            .and_then(Value::as_object)
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v)).collect())
            .unwrap_or_default();
        if found.is_empty() {
            if let Some(name) = info.get("rateLimitType").and_then(Value::as_str) {
                found.push((name.to_string(), info));
            }
        }
        for (name, window) in found {
            if windows.iter().any(|w| w.limit == name) {
                continue;
            }
            let resets_at_ms = window
                .get("resetsAt")
                .and_then(Value::as_i64)
                .map(|s| s * 1000);
            let used = window
                .get("utilization")
                .and_then(Value::as_f64)
                .map(|u| (u * 100.0).round())
                .filter(|_| resets_at_ms.is_none_or(|reset| reset > now_ms));
            observed.get_or_insert(event.ts_ms);
            windows.push(UsageWindow {
                id: name.clone(),
                minutes: claude_minutes(&name),
                limit: name,
                used,
                resets_at_ms,
            });
        }
    }
    windows.sort_by_key(|w| w.minutes.unwrap_or(i64::MAX));
    (windows, observed)
}

/// The `rate_limits` of `get_usage`, whose `utilization` is a percentage. An
/// inactive window is `null`; the other entries of the answer are not windows.
pub fn claude_usage_windows(usage: &Value) -> Vec<UsageWindow> {
    let mut windows: Vec<UsageWindow> = usage
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, window)| {
            let minutes = claude_minutes(name)?;
            Some(UsageWindow {
                id: name.clone(),
                limit: name.clone(),
                minutes: Some(minutes),
                used: Some(window.get("utilization")?.as_f64()?),
                resets_at_ms: window
                    .get("resets_at")
                    .and_then(Value::as_str)
                    .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                    .map(|at| at.timestamp_millis()),
            })
        })
        .collect();
    windows.sort_by_key(|w| w.minutes);
    windows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_limits_become_windows_with_reset_times() {
        let limits = json!({ "rateLimits": {
            "limitId": "codex",
            "primary": { "usedPercent": 18, "windowDurationMins": 300, "resetsAt": 1_800_000_000 },
            "secondary": { "usedPercent": 79, "windowDurationMins": 10080, "resetsAt": 1_800_300_000 },
        }});
        let windows = codex_windows(&limits);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].id, "codex-primary");
        assert_eq!(windows[0].minutes, Some(300));
        assert_eq!(windows[1].used, Some(79.0));
        assert_eq!(windows[1].resets_at_ms, Some(1_800_300_000_000));
        assert!(codex_windows(&json!({})).is_empty());
    }

    #[test]
    fn the_usage_endpoint_gives_the_active_windows_only() {
        let usage = json!({
            "five_hour": null,
            "seven_day": { "utilization": 57, "resets_at": "2026-11-08T04:00:00.920506+00:00" },
            "seven_day_breakdown": { "rows": [] },
            "extra_usage": { "utilization": null },
        });
        let windows = claude_usage_windows(&usage);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].limit, "seven_day");
        assert_eq!(windows[0].minutes, Some(10080));
        assert_eq!(windows[0].used, Some(57.0));
        assert_eq!(windows[0].resets_at_ms, Some(1_794_110_400_920));
        assert!(claude_usage_windows(&json!({})).is_empty());
    }

    fn event(seq: i64, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq * 1000,
            task_id: "t".into(),
            turn: None,
            kind: "engine.claude.rate_limit".into(),
            payload,
        }
    }

    #[test]
    fn claude_keeps_the_newest_observation_of_each_window() {
        let events = vec![
            event(
                9,
                json!({ "rate_limit_info": { "unifiedWindows": {
                    "seven_day": { "utilization": 0.89, "resetsAt": 2_000_000 },
                }}}),
            ),
            event(
                5,
                json!({ "rate_limit_info": { "rateLimitType": "five_hour", "utilization": 0.4, "resetsAt": 100 }}),
            ),
            event(
                3,
                json!({ "rate_limit_info": { "unifiedWindows": {
                    "seven_day": { "utilization": 0.10, "resetsAt": 2_000_000 },
                }}}),
            ),
        ];
        let (windows, observed) = claude_windows(&events, &AccountId::default(), 500_000);
        assert_eq!(observed, Some(9000));
        assert_eq!(
            windows.iter().map(|w| w.limit.as_str()).collect::<Vec<_>>(),
            vec!["five_hour", "seven_day"]
        );
        // The 5-hour window reset at 100 s, before now: its old percentage is not shown.
        assert_eq!(windows[0].used, None);
        assert_eq!(windows[1].used, Some(89.0));
        assert_eq!(windows[1].minutes, Some(10080));
    }

    #[test]
    fn the_journal_fallback_never_mixes_two_accounts() {
        let window = |used: f64| json!({ "unifiedWindows": { "seven_day": { "utilization": used, "resetsAt": 2_000_000 } } });
        let events = vec![
            event(
                9,
                json!({ "rate_limit_info": window(0.9), "account": "travail-1" }),
            ),
            event(
                7,
                json!({ "rate_limit_info": window(0.5), "account": "default" }),
            ),
            // Older than the accounts: the default one.
            event(5, json!({ "rate_limit_info": window(0.2) })),
        ];
        let used = |account: &str| {
            let account = AccountId::parse(account).unwrap();
            let (windows, observed) = claude_windows(&events, &account, 500_000);
            (windows.first().and_then(|w| w.used), observed)
        };
        assert_eq!(used("travail-1"), (Some(90.0), Some(9000)));
        assert_eq!(used("default"), (Some(50.0), Some(7000)));
        assert_eq!(used("perso-2"), (None, None));
    }
}
