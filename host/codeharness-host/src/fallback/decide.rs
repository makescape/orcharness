//! The decision, a pure function of the flag, the policy, where the task stands and what
//! was observed of each instance just now. No account, no network, no journal here: the
//! host reads ([`super`]) and this decides, so every path is tested without them.
use super::policy::{Policy, PolicyRead};
use crate::accounts::UsageWindow;
use crate::providers::InstanceId;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// A window is exhausted from this share of it used.
pub const EXHAUSTED_AT: f64 = 100.0;

/// What the host observed of one instance, now.
#[derive(Debug, Clone, PartialEq)]
pub enum Observed {
    /// Not an instance of this machine (removed since the policy was written).
    Unknown,
    Disabled,
    /// Listed unavailable, with its reason (a key missing from the vault…).
    Unavailable(String),
    SignedOut,
    /// Its engine's program is not on this machine.
    ProgramMissing,
    /// Signed in, its program present: sessions may start on it.
    Ready {
        driver: String,
        usage: Usage,
        /// The subscription its account signs in to (provider, address, organization),
        /// when read: two instances of one subscription share its windows.
        subscription: Option<String>,
    },
}

/// What is known of an instance's quota.
#[derive(Debug, Clone, PartialEq)]
pub enum Usage {
    /// Its windows as the provider reported them (`live`), or as the journal last saw them.
    Windows {
        windows: Vec<UsageWindow>,
        live: bool,
    },
    /// Billed to the API: it has no subscription window to exhaust.
    NoQuota,
    /// Not read: never taken for open, never for exhausted.
    Unknown(String),
}

/// An exhausted window, as journaled.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub limit: String,
    pub used: f64,
    pub resets_at_ms: Option<i64>,
    /// Read from the provider just now, not from the journal.
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Quota {
    Open,
    Exhausted(Window),
    Unknown(String),
}

fn quota(usage: &Usage, now_ms: i64) -> Quota {
    let (windows, live) = match usage {
        Usage::NoQuota => return Quota::Open,
        Usage::Unknown(reason) => return Quota::Unknown(reason.clone()),
        Usage::Windows { windows, live } => (windows, *live),
    };
    let exhausted = windows.iter().find(|w| {
        w.used.is_some_and(|used| used >= EXHAUSTED_AT)
            && w.resets_at_ms.is_none_or(|reset| reset > now_ms)
    });
    if let Some(w) = exhausted {
        return Quota::Exhausted(Window {
            limit: w.limit.clone(),
            used: w.used.unwrap_or(EXHAUSTED_AT),
            resets_at_ms: w.resets_at_ms,
            live,
        });
    }
    // A window without a percentage reset since its reading: open again, not known used.
    if windows.iter().any(|w| w.used.is_some()) {
        Quota::Open
    } else {
        Quota::Unknown("aucune fenêtre de quota lue".into())
    }
}

/// A fallback passed over, and why.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skipped {
    pub instance: InstanceId,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Nothing to decide, nothing journaled: the flag is off, or the policy says nothing
    /// of this instance and the task is not on a fallback.
    Untouched,
    /// A turn runs: nothing switches in the middle of it.
    Busy,
    /// The policy file did not read: the feature is off, and says so.
    PolicyUnreadable(String),
    /// The task stays where it is, for this reason.
    Stay(String),
    /// Switch to `to`; `back` when it is the instance the task fell back from.
    Switch {
        to: InstanceId,
        driver: String,
        back: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub outcome: Outcome,
    pub from: InstanceId,
    /// The instance the task fell back from, after this decision: `None` once home.
    pub home: Option<InstanceId>,
    /// The exhausted window that made the task leave `from`.
    pub window: Option<Window>,
    pub skipped: Vec<Skipped>,
    /// What made the host decide, when it was not a dispatch: the refused turn a relay
    /// answers (`failedSeq`, `refusal`). Journaled as `cause`.
    pub cause: Option<Value>,
}

impl Decision {
    /// Whether the journal hears of it.
    pub fn journaled(&self) -> bool {
        !matches!(self.outcome, Outcome::Untouched | Outcome::Busy)
    }

    /// The payload of `engine.<engine>.quota_fallback`. No secret: ids, windows, reasons.
    pub fn payload(&self) -> Value {
        let (decision, reason, to) = match &self.outcome {
            Outcome::Untouched | Outcome::Busy => ("none", String::new(), None),
            Outcome::PolicyUnreadable(reason) => ("off", reason.clone(), None),
            Outcome::Stay(reason) => ("stay", reason.clone(), None),
            Outcome::Switch { to, back, .. } => {
                let reason = if *back {
                    format!("la fenêtre de {to} est rouverte : retour sur elle")
                } else {
                    format!("quota de {} épuisé : bascule sur {to}", self.from)
                };
                (if *back { "return" } else { "switch" }, reason, Some(to))
            }
        };
        json!({
            "decision": decision,
            "reason": reason,
            "from": self.from,
            "to": to,
            "home": self.home,
            "window": self.window,
            "skipped": self.skipped,
            "cause": self.cause,
        })
    }
}

/// Where the task stands when its turn is about to be dispatched.
#[derive(Debug, Clone, Copy)]
pub struct Standing<'a> {
    pub current: &'a InstanceId,
    /// The instance it fell back from, when it runs on a fallback now (its journal).
    pub home: Option<&'a InstanceId>,
    /// A turn runs, or the task is not in a state to take one.
    pub busy: bool,
    pub now_ms: i64,
}

/// Decides before a dispatch. `observe` is asked at most once per instance, and only for
/// the instances the decision needs: the task's home, its instance, then its fallbacks in
/// the policy's order until one is open.
pub fn decide(
    enabled: bool,
    policy: &PolicyRead,
    standing: Standing<'_>,
    observe: &mut dyn FnMut(&InstanceId) -> Observed,
) -> Decision {
    let current = standing.current;
    let home = standing.home.filter(|home| *home != current);
    let decision = |outcome, home: Option<&InstanceId>| Decision {
        outcome,
        from: current.clone(),
        home: home.cloned(),
        window: None,
        skipped: Vec::new(),
        cause: None,
    };
    if !enabled {
        return decision(Outcome::Untouched, home);
    }
    if standing.busy {
        return decision(Outcome::Busy, home);
    }
    let empty = Policy::default();
    let policy = match policy {
        PolicyRead::Unreadable(reason) => {
            return decision(Outcome::PolicyUnreadable(reason.clone()), home)
        }
        // No file: none falls back, but a task on a fallback still goes home.
        PolicyRead::Absent => &empty,
        PolicyRead::Policy(policy) => policy,
    };
    let mut seen: BTreeMap<InstanceId, Observed> = BTreeMap::new();
    let mut look = |id: &InstanceId| -> Observed {
        seen.entry(id.clone())
            .or_insert_with(|| observe(id))
            .clone()
    };

    // 1. Back home as soon as its window reopened: a recorded exhaustion is read again.
    let mut home_note = None;
    if let Some(home) = home {
        match look(home) {
            Observed::Ready { driver, usage, .. } => match quota(&usage, standing.now_ms) {
                Quota::Open => {
                    return decision(
                        Outcome::Switch {
                            to: home.clone(),
                            driver,
                            back: true,
                        },
                        None,
                    )
                }
                Quota::Exhausted(w) => {
                    home_note = Some(format!("{home} reste épuisée ({} à {} %)", w.limit, w.used))
                }
                Quota::Unknown(reason) => {
                    home_note = Some(format!("usage de {home} inconnu ({reason})"))
                }
            },
            other => home_note = Some(format!("{home} : {}", unavailable(&other))),
        }
    }
    let stay_on_fallback = |note: Option<String>| match note {
        Some(note) => decision(
            Outcome::Stay(format!("reste sur l'instance de secours : {note}")),
            home,
        ),
        None => decision(Outcome::Untouched, home),
    };

    // 2. The task's own instance, when the policy says anything of it.
    let Some(fallbacks) = policy.fallbacks_of(current) else {
        return stay_on_fallback(home_note);
    };
    let (usage, subscription) = match look(current) {
        Observed::Ready {
            usage,
            subscription,
            ..
        } => (usage, subscription),
        other => {
            return decision(
                Outcome::Stay(format!("{current} : {}", unavailable(&other))),
                home,
            )
        }
    };
    let window = match quota(&usage, standing.now_ms) {
        Quota::Open => return stay_on_fallback(home_note),
        Quota::Unknown(reason) => {
            return decision(
                Outcome::Stay(format!(
                "usage de {current} inconnu ({reason}) : aucune bascule sur une lecture manquante"
            )),
                home,
            )
        }
        Quota::Exhausted(window) => window,
    };
    let mut decided = Decision {
        window: Some(window),
        ..decision(Outcome::Untouched, home)
    };
    if fallbacks.is_empty() {
        decided.outcome =
            Outcome::Stay(format!("la politique refuse toute bascule pour {current}"));
        return decided;
    }

    // 3. Its fallbacks, in the policy's order: the first one ready and open.
    for target in fallbacks {
        let reason = match look(target) {
            // Another sign-in to the same subscription: its windows are the ones used up.
            Observed::Ready {
                subscription: Some(theirs),
                ..
            } if subscription.as_ref() == Some(&theirs) => {
                format!("même abonnement que {current} : sa limite est la même")
            }
            Observed::Ready { driver, usage, .. } => match quota(&usage, standing.now_ms) {
                Quota::Open => {
                    decided.outcome = Outcome::Switch {
                        to: target.clone(),
                        driver,
                        back: false,
                    };
                    // The chain keeps the instance it started from.
                    decided.home = Some(home.unwrap_or(current).clone());
                    if decided.home.as_ref() == Some(target) {
                        decided.home = None;
                    }
                    return decided;
                }
                Quota::Exhausted(w) => format!("quota épuisé ({} à {} %)", w.limit, w.used),
                Quota::Unknown(reason) => format!("usage inconnu ({reason})"),
            },
            other => unavailable(&other),
        };
        decided.skipped.push(Skipped {
            instance: target.clone(),
            reason,
        });
    }
    decided.outcome = Outcome::Stay(format!(
        "quota de {current} épuisé, aucune instance de secours disponible"
    ));
    decided
}

fn unavailable(observed: &Observed) -> String {
    match observed {
        Observed::Unknown => "instance inconnue sur cette machine".into(),
        Observed::Disabled => "instance désactivée".into(),
        Observed::Unavailable(reason) => format!("indisponible ({reason})"),
        Observed::SignedOut => "déconnectée".into(),
        Observed::ProgramMissing => "programme du moteur absent".into(),
        Observed::Ready { .. } => "prête".into(),
    }
}
