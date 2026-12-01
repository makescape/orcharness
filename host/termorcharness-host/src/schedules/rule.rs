//! RETIRED(wp6): a schedule's rule as `schedules.json` states it, checked by the retired
//! `harness_schedules_save` handler. Nothing computes a slot from it any more.
use chrono::NaiveTime;

/// The days a rule covers, Monday first.
pub(crate) const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// A rule as `schedules.json` states it, once checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    /// Sorted, without duplicates.
    pub(crate) times: Vec<NaiveTime>,
    /// Monday first.
    pub(crate) days: [bool; 7],
}
