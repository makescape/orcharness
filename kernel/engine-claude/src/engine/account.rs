//! Who is signed in and what is left of the subscription, as Claude Code answers
//! `initialize` and `get_usage` (the `/usage` of the CLI): no turn, no inference,
//! and orcharness never reads a token. T3 Code reads its quotas the same way.
use super::err;
use super::mcp::answer_outside_turn;
use crate::stream::ClaudeProcess;
use crate::{ClaudeConfig, Mode, MCP_SERVER};
use orcharness_kernel_core::engine::EngineError;
use serde_json::{json, Value};
use std::path::Path;

/// Account and quota details from a Claude Code session probe.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountProbe {
    /// Account address reported by the probe, when available.
    pub email: Option<String>,
    /// Organization name or identifier reported by the probe.
    pub organization: Option<String>,
    /// Subscription plan reported by the probe.
    pub subscription: Option<String>,
    /// The quota windows by name (`five_hour`, `seven_day`…), `utilization` in
    /// percent. `None` when Claude Code has none to give (`rate_limits_available`
    /// false, an API key, an older version): the journal then speaks.
    pub rate_limits: Option<Value>,
}

fn text(value: &Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// `account` of the `initialize` answer, and the `get_usage` answer if any.
fn parse(init: &Value, usage: Option<&Value>) -> AccountProbe {
    let account = &init["account"];
    let organization = &account["organization"];
    let usage = usage.unwrap_or(&Value::Null);
    AccountProbe {
        email: text(&account["email"]),
        organization: text(organization)
            .or_else(|| text(&organization["name"]))
            .or_else(|| text(&organization["uuid"])),
        subscription: text(&account["subscriptionType"])
            .or_else(|| text(&usage["subscription_type"])),
        rate_limits: (usage["rate_limits_available"] == true)
            .then(|| usage["rate_limits"].clone())
            .filter(Value::is_object),
    }
}

/// One short-lived `claude -p`, with orcharness's isolation flags: the account it runs
/// on answers. `get_usage` is optional (older versions refuse it): the account
/// still answers without quotas.
pub fn probe(config: ClaudeConfig, cwd: &Path) -> Result<AccountProbe, EngineError> {
    let timeout = config.request_timeout;
    let command = config.agent_command(cwd, timeout).map_err(err)?;
    let mut process = ClaudeProcess::spawn(command).map_err(err)?;
    let mut request = json!({ "subtype": "initialize" });
    if config.mode == Mode::Orcharness {
        request["sdkMcpServers"] = json!([MCP_SERVER]);
    }
    let mut answer = answer_outside_turn(config.capabilities.clone());
    let init = process
        .control(request, timeout, &mut answer)
        .map_err(err)?;
    let usage = process
        .control(json!({ "subtype": "get_usage" }), timeout, &mut answer)
        .ok();
    Ok(parse(&init, usage.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers of Claude Code 2.1.319 to `initialize` (shortened) and `get_usage`.
    fn recorded() -> (Value, Value) {
        let init = json!({ "models": [], "account": {
            "apiProvider": "firstParty", "email": "kev@exemple.test",
            "organization": "Acme", "subscriptionType": "max" } });
        let usage = json!({
            "session": { "cost_usd": 0 },
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": null,
                "seven_day": { "utilization": 28, "resets_at": "2026-11-12T10:00:00+00:00",
                    "limit_dollars": null, "used_dollars": null, "remaining_dollars": null, "locked_reason": null },
                "seven_day_opus": null,
            },
        });
        (init, usage)
    }

    #[test]
    fn the_probe_keeps_the_account_and_the_quota_windows() {
        let (init, usage) = recorded();
        let probe = parse(&init, Some(&usage));
        assert_eq!(probe.email.as_deref(), Some("kev@exemple.test"));
        assert_eq!(probe.organization.as_deref(), Some("Acme"));
        assert_eq!(probe.subscription.as_deref(), Some("max"));
        let limits = probe.rate_limits.unwrap();
        assert_eq!(limits["seven_day"]["utilization"], 28);
        assert!(limits["five_hour"].is_null());
    }

    #[test]
    fn without_usage_or_quotas_the_journal_speaks() {
        let (init, mut usage) = recorded();
        assert_eq!(parse(&init, None).rate_limits, None);
        usage["rate_limits_available"] = json!(false);
        assert_eq!(parse(&init, Some(&usage)).rate_limits, None);
        let unnamed = parse(
            &json!({ "account": { "organization": { "uuid": "o-1" } } }),
            None,
        );
        assert_eq!(unnamed.organization.as_deref(), Some("o-1"));
        assert_eq!(unnamed.email, None);
    }
}
