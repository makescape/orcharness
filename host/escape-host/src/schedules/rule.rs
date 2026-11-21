//! When a schedule is due: pure functions over a rule, the last slot handled, the
//! current instant and a time zone, so every case is tested without sleeping.
//!
//! A rule is a set of local wall-clock times on some weekdays. A time the clock skips
//! (spring forward) fires at the first instant after the gap; a time the clock repeats
//! (fall back) fires once, at its first occurrence.
use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDateTime, NaiveTime, TimeZone, Utc};

/// The days a rule covers, Monday first.
pub(crate) const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
/// Past this, a last slot ahead of the clock is taken for a clock that was wrong, and
/// the schedule starts over from now instead of waiting that long.
pub(crate) const CLOCK_SLACK: Duration = Duration::hours(48);
/// A rule covers at least one day a week: a week and a day back always finds its slot.
const LOOKBACK_DAYS: i64 = 8;
/// Longest gap of a clock change searched for the first instant after it.
const GAP_MINUTES: i64 = 180;

/// A rule as `schedules.json` states it, once checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    /// Sorted, without duplicates.
    pub(crate) times: Vec<NaiveTime>,
    /// Monday first.
    pub(crate) days: [bool; 7],
}

/// A time zone as the scheduler needs it. Every `chrono` zone is one; tests add a zone
/// with daylight saving time of their own.
pub(crate) trait Zone {
    fn to_local(&self, at: DateTime<Utc>) -> NaiveDateTime;
    fn resolve(&self, local: NaiveDateTime) -> LocalResult<DateTime<Utc>>;
}

impl<Tz: TimeZone> Zone for Tz {
    fn to_local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        at.with_timezone(self).naive_local()
    }

    fn resolve(&self, local: NaiveDateTime) -> LocalResult<DateTime<Utc>> {
        self.from_local_datetime(&local)
            .map(|at| at.with_timezone(&Utc))
    }
}

/// The instant a local time fires at: the first of two, or the first after a gap.
fn instant(zone: &impl Zone, local: NaiveDateTime) -> Option<DateTime<Utc>> {
    for minute in 0..=GAP_MINUTES {
        match zone.resolve(local + Duration::minutes(minute)) {
            LocalResult::Single(at) => return Some(at),
            LocalResult::Ambiguous(first, second) => return Some(first.min(second)),
            LocalResult::None => {}
        }
    }
    None
}

/// The latest instant of `rule` at or before `now`.
pub(crate) fn latest_slot(
    rule: &Rule,
    zone: &impl Zone,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let today = zone.to_local(now).date();
    (0..=LOOKBACK_DAYS)
        .filter_map(|back| today.checked_sub_signed(Duration::days(back)))
        .filter(|date| rule.days[date.weekday().num_days_from_monday() as usize])
        .flat_map(|date| rule.times.iter().map(move |time| date.and_time(*time)))
        .filter_map(|local| instant(zone, local))
        .filter(|at| *at <= now)
        .max()
}

pub(super) fn next_slot(
    rule: &Rule,
    zone: &impl Zone,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let today = zone.to_local(now).date();
    (0..=LOOKBACK_DAYS)
        .filter_map(|ahead| today.checked_add_signed(Duration::days(ahead)))
        .filter(|date| rule.days[date.weekday().num_days_from_monday() as usize])
        .flat_map(|date| rule.times.iter().map(move |time| date.and_time(*time)))
        .filter_map(|local| instant(zone, local))
        .filter(|at| *at > now)
        .min()
}

/// What the scheduler does with a schedule now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Nothing is due since `anchor`.
    Wait,
    /// `slot` is due: the latest one only, however many were missed.
    Fire(DateTime<Utc>),
    /// `anchor` is far ahead of the clock: start over from now, firing nothing.
    ResetClock,
}

/// `anchor`: the later of the last slot handled and the moment the schedule was first
/// seen as it is. A clock moved back never fires a slot again; one moved far back
/// restarts the schedule from now rather than stalling it.
pub(crate) fn decide(
    rule: &Rule,
    zone: &impl Zone,
    anchor: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Decision {
    if anchor > now + CLOCK_SLACK {
        return Decision::ResetClock;
    }
    match latest_slot(rule, zone, now) {
        Some(slot) if slot > anchor => Decision::Fire(slot),
        _ => Decision::Wait,
    }
}
