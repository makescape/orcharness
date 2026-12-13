use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Integer amounts used at admission and in usage receipts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MissionAmounts {
    /// Total tokens, including prompts and generated output.
    pub tokens: u64,
    /// Cost in millionths of a US dollar, without floating-point rounding.
    pub micro_dollars: u64,
    /// Time charged while the attempt is active, in seconds.
    pub active_seconds: u64,
}

impl MissionAmounts {
    pub(super) fn all_positive(self) -> bool {
        self.tokens > 0 && self.micro_dollars > 0 && self.active_seconds > 0
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        Some(Self {
            tokens: self.tokens.checked_add(other.tokens)?,
            micro_dollars: self.micro_dollars.checked_add(other.micro_dollars)?,
            active_seconds: self.active_seconds.checked_add(other.active_seconds)?,
        })
    }

    pub(super) fn fits(self, limit: Self) -> bool {
        self.tokens <= limit.tokens
            && self.micro_dollars <= limit.micro_dollars
            && self.active_seconds <= limit.active_seconds
    }

    pub(super) fn exhausted(self, limit: Self) -> bool {
        self.tokens >= limit.tokens
            || self.micro_dollars >= limit.micro_dollars
            || self.active_seconds >= limit.active_seconds
    }

    pub(super) fn nearing(self, limit: Self) -> bool {
        let nearing = |used: u64, max: u64| u128::from(used) * 5 >= u128::from(max) * 4;
        nearing(self.tokens, limit.tokens)
            || nearing(self.micro_dollars, limit.micro_dollars)
            || nearing(self.active_seconds, limit.active_seconds)
    }
}

/// The guarantee an executor can make for the entire approved mission.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "mode",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MissionBudgetPolicy {
    /// Every billable call is priced, measured and bounded before it starts.
    #[default]
    Strict,
    /// Tokens and active time are bounded. The dollar estimate can be exceeded.
    Estimated {
        /// Total additional cost above the mission limit the executor can prove.
        maximum_overrun_micro_dollars: Option<u64>,
    },
}

/// A stopped or interrupted attempt with unknown usage keeps its reservation.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ledger {
    #[serde(default)]
    pub(super) policy: MissionBudgetPolicy,
    #[serde(default)]
    pub(super) violated: bool,
    pub(super) spent: MissionAmounts,
    pub(super) reservations: BTreeMap<String, MissionAmounts>,
    receipts: BTreeMap<String, (String, MissionAmounts)>,
}

impl Ledger {
    pub(super) fn new(policy: MissionBudgetPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }

    pub(super) fn committed(&self) -> Option<MissionAmounts> {
        self.reservations
            .values()
            .try_fold(self.spent, |total, amount| total.checked_add(*amount))
    }

    pub(super) fn reserve(
        &mut self,
        limit: MissionAmounts,
        id: &str,
        amount: MissionAmounts,
    ) -> Result<(), &'static str> {
        if self.violated {
            return Err("the executor exceeded an enforced reservation");
        }
        if self.reservations.contains_key(id) || self.receipts.contains_key(id) {
            return Err("attempt already reserved or settled");
        }
        if !amount.all_positive() {
            return Err("a reservation must cover each dimension");
        }
        if !self
            .committed()
            .and_then(|used| used.checked_add(amount))
            .is_some_and(|next| next.fits(limit))
        {
            return Err("insufficient mission budget for the reservation");
        }
        self.reservations.insert(id.to_owned(), amount);
        Ok(())
    }

    pub(super) fn settled(&self, id: &str) -> bool {
        self.receipts.contains_key(id) && !self.reservations.contains_key(id)
    }

    pub(super) fn settle(
        &mut self,
        id: &str,
        receipt_id: &str,
        actual: MissionAmounts,
    ) -> Result<(), &'static str> {
        if receipt_id.is_empty() {
            return Err("usage receipt must have an identity");
        }
        if let Some((previous, amount)) = self.receipts.get(id) {
            return if previous == receipt_id && *amount == actual {
                Ok(())
            } else {
                Err("conflicting usage receipt")
            };
        }
        let limit = self
            .reservations
            .get(id)
            .ok_or("usage receipt has no reservation")?;
        let dollar_bound = match self.policy {
            MissionBudgetPolicy::Strict => limit.micro_dollars,
            MissionBudgetPolicy::Estimated { .. } => u64::MAX,
        };
        if !actual.fits(MissionAmounts {
            micro_dollars: dollar_bound,
            ..*limit
        }) {
            self.violated = true;
            return Err("actual usage exceeded the enforced reservation");
        }
        if self.receipts.values().any(|(known, _)| known == receipt_id) {
            return Err("a different attempt already used the receipt");
        }
        let spent = self.spent.checked_add(actual).ok_or("usage overflow")?;
        self.reservations.remove(id);
        self.receipts
            .insert(id.to_owned(), (receipt_id.to_owned(), actual));
        self.spent = spent;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amounts(n: u64) -> MissionAmounts {
        MissionAmounts {
            tokens: n,
            micro_dollars: n,
            active_seconds: n,
        }
    }

    #[test]
    fn estimated_cost_is_debited_but_a_breached_token_cap_stops_admission() {
        let mut ledger = Ledger::new(MissionBudgetPolicy::Estimated {
            maximum_overrun_micro_dollars: None,
        });
        ledger.reserve(amounts(100), "a:1", amounts(40)).unwrap();
        ledger
            .settle(
                "a:1",
                "first",
                MissionAmounts {
                    micro_dollars: 60,
                    ..amounts(20)
                },
            )
            .unwrap();
        assert_eq!(ledger.spent.micro_dollars, 60);
        ledger.reserve(amounts(100), "b:1", amounts(40)).unwrap();
        assert!(ledger.settle("b:1", "second", amounts(41)).is_err());
        assert!(ledger.violated);
        assert!(ledger.reserve(amounts(100), "c:1", amounts(5)).is_err());
        assert_eq!(ledger.committed().unwrap().tokens, 60);
    }

    #[test]
    fn reservations_include_unknown_usage_and_receipts_settle_exactly_once() {
        let mut ledger = Ledger::default();
        ledger.reserve(amounts(100), "a:1", amounts(40)).unwrap();
        ledger.reserve(amounts(100), "b:1", amounts(40)).unwrap();
        assert!(ledger.committed().unwrap().nearing(amounts(100)));
        assert!(ledger.reserve(amounts(100), "c:1", amounts(30)).is_err());
        assert_eq!(ledger.committed(), Some(amounts(80)));
        ledger.settle("a:1", "receipt-a", amounts(15)).unwrap();
        ledger.settle("a:1", "receipt-a", amounts(15)).unwrap();
        assert!(ledger.settle("a:1", "receipt-other", amounts(10)).is_err());
        assert!(ledger.settle("b:1", "receipt-a", amounts(15)).is_err());
        ledger.reserve(amounts(100), "c:1", amounts(30)).unwrap();
        assert_eq!(ledger.spent, amounts(15));
        assert_eq!(ledger.committed(), Some(amounts(85)));
    }
}
