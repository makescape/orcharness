//! Public API prices per model, the only table of them in codeharness: the cost of a
//! task is an API-equivalent cost, as `harness/BENCH.md` computes it, even on a
//! subscription. A model absent from the table has no price: never one guessed.
use crate::usage::TokenUsage;

/// When the prices below were read, journaled with every cost (`pricesAsOf`).
pub const PRICES_AS_OF: &str = "2026-11-26";

/// Dollars per million tokens. `None`: the provider bills no such tokens, or the
/// price is not known; tokens of that kind then leave the cost unknown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub cache_read: f64,
    /// 5 minute cache write (Anthropic).
    pub cache_write: Option<f64>,
    /// One hour cache write (Anthropic), or of a duration not said.
    pub cache_write_long: Option<f64>,
    pub output: f64,
}

/// Sources: Anthropic first-party API prices (the pricing page of the Claude
/// platform documentation, read 2026-11-13: every Claude row below, cache reads
/// included; Claude Opus 5 and Claude Opus 4.8 added 2026-11-22, the models Claude
/// Code fell back to after Opus 5.5 refusals with `claude.refusal_fallback` (Opus 4.8
/// for a `cyber` refusal); cache writes at 1.25× the input for 5 minutes and 2× for one hour,
/// which the costs Claude Code journaled confirm for Opus 5.5 in `BENCH.md`),
/// OpenAI through LiteLLM as Harbor counts Codex (`BENCH.md`, Terminal-Bench);
/// gpt-6.2-sol and gpt-6.2-astra from OpenAI's API pricing page and model pages,
/// read 2026-11-26 (standard tier). Not modelled for either: the long-context rate of
/// a request over 272K input tokens (input and cache doubled, output 1.5×), so such a
/// request is priced too low and a dollar budget crossed later than it should; and
/// their cache writes (30 min and 12 h), whose tokens leave the cost unknown.
/// Claude Haiku 5.5 is left out: its price depends on the size of each prompt,
/// which a turn's total does not tell. Fast tiers are left out too.
const PRICES: &[(&str, Price)] = &[
    (
        "claude-opus-5-5",
        Price {
            input: 4.0,
            cache_read: 0.20,
            cache_write: Some(5.0),
            cache_write_long: Some(8.0),
            output: 20.0,
        },
    ),
    (
        "claude-opus-5",
        Price {
            input: 5.0,
            cache_read: 0.50,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-opus-4-8",
        Price {
            input: 5.0,
            cache_read: 0.50,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-sonnet-5-5",
        Price {
            input: 2.0,
            cache_read: 0.10,
            cache_write: Some(2.5),
            cache_write_long: Some(4.0),
            output: 10.0,
        },
    ),
    (
        "claude-fable-5-2",
        Price {
            input: 8.0,
            cache_read: 0.20,
            cache_write: Some(10.0),
            cache_write_long: Some(16.0),
            output: 40.0,
        },
    ),
    (
        "claude-fable-5-1",
        Price {
            input: 10.0,
            cache_read: 0.25,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        },
    ),
    (
        "gpt-6.1-sol",
        Price {
            input: 2.0,
            cache_read: 0.10,
            cache_write: None,
            cache_write_long: None,
            output: 10.0,
        },
    ),
    (
        "gpt-6.2-sol",
        Price {
            input: 2.0,
            cache_read: 0.10,
            cache_write: None,
            cache_write_long: None,
            output: 10.0,
        },
    ),
    (
        "gpt-6.2-astra",
        Price {
            input: 8.0,
            cache_read: 0.40,
            cache_write: None,
            cache_write_long: None,
            output: 40.0,
        },
    ),
];

/// The price of `model`, named as the provider does or after a provider prefix
/// (`anthropic/claude-opus-5-5`, as an ACP agent names it).
pub fn price(model: &str) -> Option<Price> {
    let bare = model.rsplit('/').next().unwrap_or(model);
    PRICES
        .iter()
        .find(|(id, _)| *id == bare)
        .map(|(_, price)| *price)
}

/// What `usage` costs in dollars; `None` when its model or one of its kinds of
/// tokens has no price.
pub fn cost(usage: &TokenUsage) -> Option<f64> {
    let price = price(usage.model.as_deref()?)?;
    let billed = |tokens: u64, per_million: Option<f64>| match tokens {
        0 => Some(0.0),
        n => per_million.map(|p| n as f64 * p / 1_000_000.0),
    };
    Some(
        billed(usage.input, Some(price.input))?
            + billed(usage.cache_read, Some(price.cache_read))?
            + billed(usage.cache_write, price.cache_write)?
            + billed(usage.cache_write_long, price.cache_write_long)?
            + billed(usage.output, Some(price.output))?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(model: Option<&str>) -> TokenUsage {
        TokenUsage {
            model: model.map(str::to_owned),
            input: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 0,
            cache_write_long: 1_000_000,
            output: 1_000_000,
        }
    }

    #[test]
    fn a_known_model_is_priced_by_kind_of_token() {
        // 4 + 0.20 + 8 + 20, BENCH.md's decomposition of Opus 5.5.
        let opus = cost(&usage(Some("claude-opus-5-5"))).unwrap();
        assert!((opus - 32.2).abs() < 1e-9, "{opus}");
        let prefixed = cost(&usage(Some("anthropic/claude-opus-5-5"))).unwrap();
        assert!((prefixed - opus).abs() < 1e-9);
        // 5 + 0.50 + 10 + 25: Opus 5, which answers after an Opus 5.5 refusal, is priced too
        // (a whole Terminal-Bench task had no cost without it, 22/11/2026).
        let fallback = cost(&usage(Some("claude-opus-5"))).unwrap();
        assert!((fallback - 40.5).abs() < 1e-9, "{fallback}");
        // Same prices for Opus 4.8, the fallback of a `cyber` refusal.
        let cyber = cost(&usage(Some("claude-opus-4-8"))).unwrap();
        assert!((cyber - 40.5).abs() < 1e-9, "{cyber}");
        // 8 + 0.20 + 16 + 40: workers and sub-agents of a Fable session are priced too.
        let fable = cost(&usage(Some("claude-fable-5-2"))).unwrap();
        assert!((fable - 64.2).abs() < 1e-9, "{fable}");
        // 2 + 0.10 + 4 + 10: Sonnet 5.5 reads its cache at half the price of Opus 5.5.
        let sonnet = cost(&usage(Some("claude-sonnet-5-5"))).unwrap();
        assert!((sonnet - 16.1).abs() < 1e-9, "{sonnet}");
    }

    #[test]
    fn an_unknown_price_is_never_guessed() {
        assert_eq!(cost(&usage(None)), None);
        assert_eq!(cost(&usage(Some("claude-opus-5-5@fast"))), None);
        assert_eq!(cost(&usage(Some("llama-local"))), None);
        // OpenAI bills no cache write: such tokens leave the cost unknown.
        assert_eq!(cost(&usage(Some("gpt-6.1-sol"))), None);
        let codex = TokenUsage {
            cache_write_long: 0,
            ..usage(Some("gpt-6.1-sol"))
        };
        assert!((cost(&codex).unwrap() - 12.1).abs() < 1e-9);
        // 2 + 0.10 + 10: GPT-6.2 Sol keeps 6.1's prices; 8 + 0.40 + 40 for Astra.
        let sol = TokenUsage {
            model: Some("gpt-6.2-sol".into()),
            ..codex.clone()
        };
        assert!((cost(&sol).unwrap() - 12.1).abs() < 1e-9);
        let astra = TokenUsage {
            model: Some("gpt-6.2-astra".into()),
            ..codex
        };
        assert!((cost(&astra).unwrap() - 48.4).abs() < 1e-9);
    }
}
