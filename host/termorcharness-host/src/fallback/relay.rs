//! RETIRED(wp6): the quota relay after a refused turn is deleted. Only [`Signals`] stays,
//! inert, because `mail.rs` (WP2) still holds one, with the links below that keep items of
//! other packages' files in use until WP6 deletes them with this file.
#![allow(dead_code)] // RETIRED(wp6)

/// What the sessions used to report to the relay: nothing listens any more.
#[derive(Default)]
pub(crate) struct Signals(());

impl Signals {
    /// Inert: no relay answers a refused turn.
    pub(crate) fn signal(&self, _task: &str) {}
}

/// Keeps `Postman::relays` (`mail.rs`, WP2) in use.
fn retired_relays(postman: &crate::mail::Postman) -> &Signals {
    postman.relays()
}

/// Keeps `sessions::resume_target` (`sessions.rs`, WP2), read by the deleted fallback, in use.
fn retired_resume_target(
    harness: &termorcharness_core::harness::Harness,
    task_id: &str,
    engine: crate::engines::EngineChoice,
) -> Result<crate::providers::InstanceId, String> {
    crate::sessions::resume_target(harness, task_id, engine, &None, &None)
}

/// Keeps `engines::name_for_this_thread` (`engines.rs`, WP1), used by the deleted relay
/// tests, in use.
#[cfg(all(test, unix))]
fn retired_test_engine(choice: crate::engines::EngineChoice) {
    crate::engines::name_for_this_thread(choice);
}
