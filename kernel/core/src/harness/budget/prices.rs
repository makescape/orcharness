//! Public API prices per model, the only table of them in orcharness: the cost of a
//! task is an API-equivalent cost even on a subscription (see
//! `docs/agents/budgets-and-places.md#budgets-and-engine-places`). A model absent
//! from the table has no price: never one guessed.
//!
//! A price may have tiers by prompt size: a request whose prompt is over a tier's
//! threshold is billed wholly at that tier's rates.
use crate::usage::TokenUsage;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Latest revision of the compiled price table (`pricesAsOf`).
pub const PRICES_AS_OF: &str = "2026-12-21";

/// Shared with the clients. An absent service tier means the Standard API
/// reference price. No rate is inferred for an unlisted tier such as `@fast`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenAiPrices {
    as_of: String,
    models: BTreeMap<String, OpenAiPrice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenAiPrice {
    standard: Rates,
    long: Option<Tier>,
}

/// Dollars per million tokens. `None`: the provider bills no such tokens, or the
/// price is not known; tokens of that kind then leave the cost unknown.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rates {
    /// Price per million uncached input tokens, in US dollars.
    pub input: f64,
    /// Price per million input tokens read from the cache, in US dollars.
    pub cache_read: f64,
    /// The provider's shorter cache write (5 minutes at Anthropic).
    pub cache_write: Option<f64>,
    /// Its longer cache write (one hour at Anthropic), or of a duration not said.
    pub cache_write_long: Option<f64>,
    /// Price per million output tokens, in US dollars.
    pub output: f64,
}

/// Rates of a request whose prompt (input, cache reads and cache writes) is over
/// `above` tokens.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Tier {
    /// Prompt-token count above which this tier applies.
    pub above: u64,
    /// Rates to use for requests in this tier.
    #[serde(flatten)]
    pub rates: Rates,
}

/// The price of a model: its standard rates, then its tiers by ascending threshold.
#[derive(Debug, Clone, PartialEq)]
pub struct Price {
    /// Rates used when the request does not meet a tier threshold.
    pub standard: Rates,
    /// Alternative rates searched by ascending prompt-token threshold.
    pub tiers: Vec<Tier>,
}

impl Price {
    /// The rates of a request of `prompt` tokens, and whether a tier was applied.
    fn rates_for(&self, prompt: u64) -> (&Rates, bool) {
        match self.tiers.iter().rev().find(|tier| prompt > tier.above) {
            Some(tier) => (&tier.rates, true),
            None => (&self.standard, false),
        }
    }
}

/// What tokens cost. `estimated`: the dollars may be above what the provider bills,
/// never below (a tier applied to a report that may hold several requests, or a
/// request's tier carried within its turn); otherwise the table's prices applied
/// exactly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cost {
    /// API-equivalent cost in US dollars.
    pub usd: f64,
    /// Whether the priced amount is an estimate.
    pub estimated: bool,
}

/// The compiled table, with each model's tiers.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Prices {
    models: Vec<(String, Price)>,
}

/// Sources: Anthropic first-party API prices (the pricing page of the Claude
/// platform documentation, read 2026-11-13: every Claude row below, cache reads
/// included; Claude Opus 5 and Claude Opus 4.8 added 2026-11-22, the models Claude
/// Code fell back to after Opus 5.5 refusals with `claude.refusal_fallback` (Opus 4.8
/// for a `cyber` refusal); cache writes at 1.25× the input for 5 minutes and 2× for one hour).
/// OpenAI's rates and thresholds are compiled from `openai-prices.json` in [`Prices::compiled`].
///
/// Claude Code's journaled Opus 5.5 costs matched the one-hour cache rate.
///
/// Read 2026-12-01 on https://platform.claude.com/docs/en/about-claude/pricing (model
/// pricing, fast mode pricing, prompt caching): Claude Haiku 5.5 (with its tier over
/// 100 000 prompt tokens, [`LONG_CONTEXT`]) and the fast mode of Claude Opus 5.5, Opus 5
/// Fable 5.2 and Mythos 5.2 (`@fast`, [`crate::usage::FAST_SUFFIX`]): the page gives their
/// input and output, and says the caching multipliers apply on top, so their cache rates
/// are the model's multipliers of the fast input (reads at 0.05× for Opus 5.5, 0.1× for
/// Opus 5, 0.025× for Fable and Mythos 5.2; writes at 1.25× and 2×). Every other model the
/// page lists and does not mark retired is here too, read the same day: Mythos 5.2 and
/// 5.1, Fable and Mythos 5, Sonnet 5 and 4.6, Haiku 4.5, Opus 4.7, 4.6 and 4.5. Codex's fast tiers stay without a
/// price: Codex names any service tier `@fast`, and OpenAI's Ultrafast tier
/// (https://developers.openai.com/api/docs/pricing, read 2026-12-01) costs more than its
/// Fast one, so one price could bill too little.
///
/// Read 2026-12-21 on the same page: Claude Opus 5.6 and Claude Sonnet 5.6, the models the
/// installed Claude Code 2.1.354 lists (Opus 5.6 its default), at the rates of Opus 5.5 and
/// Sonnet 5.5 (cache reads at 0.05× their input), and the fast mode of Opus 5.6 ($8 and $40,
/// the caching multipliers on top, as for Opus 5.5).
const STANDARD: &[(&str, Rates)] = &[
    (
        "claude-opus-5-6",
        Rates {
            input: 4.0,
            cache_read: 0.20,
            cache_write: Some(5.0),
            cache_write_long: Some(8.0),
            output: 20.0,
        },
    ),
    (
        "claude-opus-5-6@fast",
        Rates {
            input: 8.0,
            cache_read: 0.40,
            cache_write: Some(10.0),
            cache_write_long: Some(16.0),
            output: 40.0,
        },
    ),
    (
        "claude-sonnet-5-6",
        Rates {
            input: 2.0,
            cache_read: 0.10,
            cache_write: Some(2.5),
            cache_write_long: Some(4.0),
            output: 10.0,
        },
    ),
    (
        "claude-opus-5-5",
        Rates {
            input: 4.0,
            cache_read: 0.20,
            cache_write: Some(5.0),
            cache_write_long: Some(8.0),
            output: 20.0,
        },
    ),
    (
        "claude-opus-5",
        Rates {
            input: 5.0,
            cache_read: 0.50,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-opus-4-8",
        Rates {
            input: 5.0,
            cache_read: 0.50,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-opus-5-5@fast",
        Rates {
            input: 8.0,
            cache_read: 0.40,
            cache_write: Some(10.0),
            cache_write_long: Some(16.0),
            output: 40.0,
        },
    ),
    (
        "claude-opus-5@fast",
        Rates {
            input: 10.0,
            cache_read: 1.0,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        },
    ),
    (
        "claude-haiku-5-5",
        Rates {
            input: 0.10,
            cache_read: 0.01,
            cache_write: Some(0.125),
            cache_write_long: Some(0.20),
            output: 0.50,
        },
    ),
    (
        "claude-fable-5-2@fast",
        Rates {
            input: 16.0,
            cache_read: 0.40,
            cache_write: Some(20.0),
            cache_write_long: Some(32.0),
            output: 80.0,
        },
    ),
    (
        "claude-mythos-5-2@fast",
        Rates {
            input: 16.0,
            cache_read: 0.4,
            cache_write: Some(20.0),
            cache_write_long: Some(32.0),
            output: 80.0,
        },
    ),
    (
        "claude-mythos-5-2",
        Rates {
            input: 8.0,
            cache_read: 0.2,
            cache_write: Some(10.0),
            cache_write_long: Some(16.0),
            output: 40.0,
        },
    ),
    (
        "claude-mythos-5-1",
        Rates {
            input: 10.0,
            cache_read: 0.25,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        },
    ),
    (
        "claude-fable-5",
        Rates {
            input: 10.0,
            cache_read: 1.0,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        },
    ),
    (
        "claude-mythos-5",
        Rates {
            input: 10.0,
            cache_read: 1.0,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        },
    ),
    (
        "claude-sonnet-5",
        Rates {
            input: 2.0,
            cache_read: 0.2,
            cache_write: Some(2.5),
            cache_write_long: Some(4.0),
            output: 10.0,
        },
    ),
    (
        "claude-sonnet-4-6",
        Rates {
            input: 3.0,
            cache_read: 0.3,
            cache_write: Some(3.75),
            cache_write_long: Some(6.0),
            output: 15.0,
        },
    ),
    (
        "claude-haiku-4-5",
        Rates {
            input: 1.0,
            cache_read: 0.1,
            cache_write: Some(1.25),
            cache_write_long: Some(2.0),
            output: 5.0,
        },
    ),
    (
        "claude-opus-4-7",
        Rates {
            input: 5.0,
            cache_read: 0.5,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-opus-4-6",
        Rates {
            input: 5.0,
            cache_read: 0.5,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-opus-4-5",
        Rates {
            input: 5.0,
            cache_read: 0.5,
            cache_write: Some(6.25),
            cache_write_long: Some(10.0),
            output: 25.0,
        },
    ),
    (
        "claude-sonnet-5-5",
        Rates {
            input: 2.0,
            cache_read: 0.10,
            cache_write: Some(2.5),
            cache_write_long: Some(4.0),
            output: 10.0,
        },
    ),
    (
        "claude-fable-5-2",
        Rates {
            input: 8.0,
            cache_read: 0.20,
            cache_write: Some(10.0),
            cache_write_long: Some(16.0),
            output: 40.0,
        },
    ),
    (
        "claude-fable-5-1",
        Rates {
            input: 10.0,
            cache_read: 0.25,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        },
    ),
];

/// Claude Haiku 5.5 (same reading as its standard rates, 2026-12-01): a request whose
/// prompt, cache reads and writes included, is over 100 000 tokens pays 5× every rate.
const LONG_CONTEXT: &[(&str, Tier)] = &[(
    "claude-haiku-5-5",
    Tier {
        above: 100_000,
        rates: Rates {
            input: 0.50,
            cache_read: 0.05,
            cache_write: Some(0.625),
            cache_write_long: Some(1.0),
            output: 2.50,
        },
    },
)];

/// The dated Claude API IDs of a model the table names by its alias: before the 4.6
/// generation an alias resolves to a pinned, dated snapshot, which an engine may report
/// (model pages of https://platform.claude.com/docs/en/models, read 2026-12-01; later
/// models have dateless IDs only).
const DATED: &[(&str, &str)] = &[
    ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
    ("claude-opus-4-5-20251101", "claude-opus-4-5"),
];

impl Prices {
    /// The compiled table, built once.
    pub(super) fn table() -> &'static Self {
        static TABLE: OnceLock<Prices> = OnceLock::new();
        TABLE.get_or_init(Self::compiled)
    }

    fn compiled() -> Self {
        let mut models: Vec<_> = STANDARD
            .iter()
            .map(|(id, standard)| {
                let tiers = LONG_CONTEXT
                    .iter()
                    .filter(|(tiered, _)| tiered == id)
                    .map(|(_, tier)| *tier)
                    .collect();
                (
                    (*id).to_owned(),
                    Price {
                        standard: *standard,
                        tiers,
                    },
                )
            })
            .collect();
        let openai: OpenAiPrices = serde_json::from_str(include_str!("openai-prices.json"))
            .expect("invalid embedded OpenAI price table");
        assert_eq!(openai.as_of, PRICES_AS_OF, "stale OpenAI price revision");
        models.extend(openai.models.into_iter().map(|(id, price)| {
            (
                id,
                Price {
                    standard: price.standard,
                    tiers: price.long.into_iter().collect(),
                },
            )
        }));
        Self { models }
    }

    /// The price of `model`, named as the provider does or after a provider prefix
    /// (`anthropic/claude-opus-5-5`, as an ACP agent names it).
    pub(super) fn price(&self, model: &str) -> Option<&Price> {
        let bare = model.rsplit('/').next().unwrap_or(model);
        let bare = DATED
            .iter()
            .find(|(dated, _)| *dated == bare)
            .map_or(bare, |(_, alias)| *alias);
        self.models
            .iter()
            .find(|(id, _)| id == bare)
            .map(|(_, price)| price)
    }

    /// What `usage` costs, its requests taken as at least `floor` prompt tokens each
    /// when that is more than its own prompt: `None` when its model or one of its
    /// kinds of tokens has no price.
    pub(super) fn cost(&self, usage: &TokenUsage, floor: u64) -> Option<Cost> {
        let price = self.price(usage.model.as_deref()?)?;
        let prompt = prompt_tokens(usage);
        let (rates, tiered) = price.rates_for(prompt.max(floor));
        let billed = |tokens: u64, per_million: Option<f64>| match tokens {
            0 => Some(0.0),
            n => per_million.map(|p| n as f64 * p / 1_000_000.0),
        };
        let usd = billed(usage.input, Some(rates.input))?
            + billed(usage.cache_read, Some(rates.cache_read))?
            + billed(usage.cache_write, rates.cache_write)?
            + billed(usage.cache_write_long, rates.cache_write_long)?
            + billed(usage.output, Some(rates.output))?;
        // A cost that is not a number is no cost: unknown, never journaled as `null`.
        if !usd.is_finite() {
            return None;
        }
        Some(Cost {
            usd,
            estimated: tiered,
        })
    }
}

/// The tokens of the prompt, which a tier's threshold measures.
pub(super) fn prompt_tokens(usage: &TokenUsage) -> u64 {
    // Saturating: a wrapped sum would pick a cheaper tier.
    [usage.cache_read, usage.cache_write, usage.cache_write_long]
        .into_iter()
        .fold(usage.input, u64::saturating_add)
}

/// The compiled price of `model` ([`Prices::price`]).
pub fn price(model: &str) -> Option<Price> {
    Prices::table().price(model).cloned()
}

/// What `usage` costs in dollars at the compiled prices; `None` when its model or
/// one of its kinds of tokens has no price.
pub fn cost(usage: &TokenUsage) -> Option<f64> {
    Prices::table().cost(usage, 0).map(|cost| cost.usd)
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
            cost_usd: None,
        }
    }

    fn request(model: &str, input: u64, cache_read: u64, output: u64) -> TokenUsage {
        TokenUsage {
            model: Some(model.into()),
            input,
            cache_read,
            output,
            ..TokenUsage::default()
        }
    }

    #[test]
    fn a_known_model_is_priced_by_kind_of_token() {
        // Opus 5.5 costs $4 for input, $0.20 for cache reads, $8 for one-hour cache writes
        // and $20 for output per million tokens.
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
        // Opus 5.6, Claude Code's default since 2.1.354, and Sonnet 5.6: the prices of 5.5
        // (the live run of 21/12/2026 showed $0 without them).
        let current = cost(&usage(Some("claude-opus-5-6"))).unwrap();
        assert!((current - opus).abs() < 1e-9, "{current}");
        let sonnet_next = cost(&usage(Some("claude-sonnet-5-6"))).unwrap();
        assert!((sonnet_next - sonnet).abs() < 1e-9, "{sonnet_next}");
        let fast = cost(&usage(Some("claude-opus-5-6@fast"))).unwrap();
        let fast_before = cost(&usage(Some("claude-opus-5-5@fast"))).unwrap();
        assert!((fast - fast_before).abs() < 1e-9, "{fast}");
    }

    #[test]
    fn a_cache_write_is_priced_at_its_duration() {
        let prices = Prices::table();
        let write = |short: u64, long: u64| TokenUsage {
            model: Some("claude-opus-5-5".into()),
            cache_write: short,
            cache_write_long: long,
            ..TokenUsage::default()
        };
        // 1.25× the input for 5 minutes, 2× for an hour (or a duration not said).
        let short = prices.cost(&write(1_000_000, 0), 0).unwrap();
        assert_eq!(
            short,
            Cost {
                usd: 5.0,
                estimated: false
            }
        );
        let long = prices.cost(&write(0, 1_000_000), 0).unwrap();
        assert_eq!(
            long,
            Cost {
                usd: 8.0,
                estimated: false
            }
        );
    }

    #[test]
    fn haiku_and_claude_fast_modes_have_a_price() {
        let near = |model: &str, expected: f64| {
            let got = cost(&usage(Some(model))).unwrap();
            assert!((got - expected).abs() < 1e-9, "{model}: {got}");
        };
        // 1 M each of input, cache read, 1 h write and output: 0.10 + 0.01 + 0.20 + 0.50.
        // The table's 3 M token prompt is over Haiku's 100 000: its tier, 5× each rate.
        let haiku = Prices::table()
            .cost(&usage(Some("claude-haiku-5-5")), 0)
            .unwrap();
        assert!(
            (haiku.usd - 4.05).abs() < 1e-9 && haiku.estimated,
            "{haiku:?}"
        );
        let short = Prices::table()
            .cost(&request("claude-haiku-5-5", 50_000, 50_000, 10_000), 0)
            .unwrap();
        assert!(
            (short.usd - (0.005 + 0.0005 + 0.005)).abs() < 1e-12,
            "{short:?}"
        );
        assert!(!short.estimated);
        // 8 + 0.40 + 16 + 40; 10 + 1 + 20 + 50; 16 + 0.40 + 32 + 80.
        near("claude-opus-5-5@fast", 64.4);
        near("claude-opus-5@fast", 81.0);
        near("claude-fable-5-2@fast", 128.4);
        near("claude-mythos-5-2@fast", 128.4);
        // Every model of the pricing page not retired (2026-12-01) has a price.
        for model in [
            "claude-mythos-5-2",
            "claude-mythos-5-1",
            "claude-fable-5",
            "claude-mythos-5",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-opus-4-5",
        ] {
            assert!(Prices::table().price(model).is_some(), "{model}");
        }
        // Their dated official IDs too, as an engine may report them: 1 + 0.10 + 2 + 5.
        near("claude-haiku-4-5-20251001", 8.1);
        near("claude-opus-4-5-20251101", 40.5);
        for (dated, alias) in DATED {
            assert_eq!(
                Prices::table().price(dated),
                Prices::table().price(alias),
                "{dated}"
            );
            assert!(Prices::table()
                .price(&format!("anthropic/{dated}"))
                .is_some());
        }
        // Sonnet 5: 2 + 0.20 + 4 + 10.
        near("claude-sonnet-5", 16.2);
    }

    #[test]
    fn an_unknown_price_is_never_guessed() {
        assert_eq!(cost(&usage(None)), None);
        assert_eq!(cost(&usage(Some("gpt-6.2-sol@fast"))), None);
        assert_eq!(cost(&usage(Some("claude-sonnet-5-5@fast"))), None);
        assert_eq!(cost(&usage(Some("llama-local"))), None);
        // The long write of 6.1 Sol has no price at either prompt size.
        assert_eq!(cost(&usage(Some("gpt-6.1-sol"))), None);
        assert_eq!(
            cost(&TokenUsage {
                cache_write_long: 1,
                ..request("gpt-6.1-sol", 0, 0, 0)
            }),
            None
        );
        for tier in ["fast", "priority", "ultrafast", "unknown"] {
            assert_eq!(
                cost(&request(&format!("gpt-6.3-astra@{tier}"), 1, 0, 0)),
                None
            );
        }
    }

    #[test]
    fn shared_openai_prices_include_writes_and_apply_to_the_whole_prompt() {
        let prices = Prices::table();
        for model in [
            "gpt-6.1-sol",
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.3-astra",
        ] {
            let price = price(model).unwrap();
            assert_eq!(price.tiers.len(), 1);
            assert_eq!(price.tiers[0].above, 272_000);
            assert!(price.standard.cache_write.is_some());
            assert_eq!(
                price.standard.cache_write_long.is_none(),
                model == "gpt-6.1-sol"
            );
        }
        let mut astra = TokenUsage {
            cache_write: 1_000,
            cache_write_long: 1_000,
            ..request("openai/gpt-6.3-astra", 70_000, 200_000, 1_000)
        };
        let at = prices.cost(&astra, 0).unwrap();
        assert!((at.usd - (0.56 + 0.08 + 0.01 + 0.02 + 0.04)).abs() < 1e-12);
        assert!(!at.estimated);
        astra.cache_write += 1;
        let over = prices.cost(&astra, 0).unwrap();
        assert!((over.usd - (1.12 + 0.16 + 0.02002 + 0.04 + 0.06)).abs() < 1e-12);
        assert!(over.estimated);
        assert_eq!(cost(&request("gpt-6.1-sol", 300_000, 0, 0)), Some(1.2));
        assert!((cost(&usage(Some("gpt-6.2-sol"))).unwrap() - 29.2).abs() < 1e-12);
    }

    #[test]
    fn a_request_over_the_threshold_is_billed_wholly_at_its_tier() {
        let prices = Prices::table();
        // 272 000 prompt tokens: the standard rate, exact. 0.272 × 2 + 0.01 × 10.
        let at = prices
            .cost(&request("gpt-6.2-sol", 272_000, 0, 10_000), 0)
            .unwrap();
        assert!((at.usd - 0.644).abs() < 1e-9, "{at:?}");
        assert!(!at.estimated);
        // 300 000 uncached input tokens of Sol: 1.20 $ at the doubled rate, not 0.60 $,
        // and the output at 1.5×: 0.01 × 15.
        let over = prices
            .cost(&request("gpt-6.2-sol", 300_000, 0, 10_000), 0)
            .unwrap();
        assert!((over.usd - 1.35).abs() < 1e-9, "{over:?}");
        assert!(over.estimated, "a report may hold more than one request");
        // Cache reads count in the prompt and are doubled too: 0.1 × 4 + 0.2 × 0.20.
        let cached = prices
            .cost(&request("gpt-6.2-sol", 100_000, 200_000, 0), 0)
            .unwrap();
        assert!((cached.usd - 0.44).abs() < 1e-9, "{cached:?}");
        // Astra: 16 + 60 per million at the tier.
        let astra = prices
            .cost(&request("gpt-6.2-astra", 300_000, 0, 1_000), 0)
            .unwrap();
        assert!((astra.usd - (4.8 + 0.06)).abs() < 1e-9, "{astra:?}");
        // A report without prompt, after a request over the threshold: its floor.
        let rest = prices
            .cost(&request("gpt-6.2-sol", 0, 0, 1_000_000), 300_000)
            .unwrap();
        assert_eq!(
            rest,
            Cost {
                usd: 15.0,
                estimated: true
            }
        );
    }

    #[test]
    fn the_compiled_tiers_never_cost_less() {
        for (id, price) in &Prices::table().models {
            let mut before = &price.standard;
            for tier in &price.tiers {
                assert!(not_cheaper(before, &tier.rates), "{id}");
                before = &tier.rates;
            }
        }
        assert!(Prices::table().price("gpt-6.2-sol").unwrap().tiers.len() == 1);
    }

    #[test]
    fn a_cost_that_is_not_a_number_is_unknown() {
        // The largest counts a report can hold: prompt sizes saturate, never wrap.
        let usage = TokenUsage {
            model: Some("m".into()),
            input: u64::MAX,
            cache_read: u64::MAX,
            cache_write: u64::MAX,
            cache_write_long: u64::MAX,
            output: u64::MAX,
            cost_usd: None,
        };
        assert_eq!(prompt_tokens(&usage), u64::MAX);
        let rates = Rates {
            input: 10.0,
            cache_read: 1.0,
            cache_write: Some(12.5),
            cache_write_long: Some(20.0),
            output: 50.0,
        };
        let mut prices = Prices {
            models: vec![(
                "m".into(),
                Price {
                    standard: rates,
                    tiers: Vec::new(),
                },
            )],
        };
        assert!(prices.cost(&usage, 0).unwrap().usd.is_finite());
        prices.models[0].1.standard.input = f64::MAX;
        assert_eq!(prices.cost(&usage, 0), None);
    }

    /// Whether `next` bills each kind of token at least as much as `before`: with a
    /// floor carried within a turn, a cheaper higher tier would bill a short request
    /// below its price. An unknown rate (`None`) is above any: a known one may not follow.
    fn not_cheaper(before: &Rates, next: &Rates) -> bool {
        let known = |before: Option<f64>, next: Option<f64>| match (before, next) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(before), Some(next)) => next >= before,
        };
        next.input >= before.input
            && next.cache_read >= before.cache_read
            && known(before.cache_write, next.cache_write)
            && known(before.cache_write_long, next.cache_write_long)
            && next.output >= before.output
    }
}
