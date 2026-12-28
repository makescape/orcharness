//! The engine of a task that goes on in a conversation of its CLI (`native_import`): each one
//! that starts is put back in it, or the session says why and stays closed. Never a recap of
//! the task's own turns in its place, which would pass for the whole conversation.
use super::Launch;
use orcharness_kernel_core::engine::{AdoptedConversation, Engine};
use orcharness_kernel_core::harness::{adopted_session, left_behind, Adopted};
use orcharness_kernel_core::{Harness, Task};
use serde_json::json;

/// An engine in the conversation its task took in.
pub(super) struct InConversation {
    pub engine: Box<dyn Engine>,
    /// It loaded the session the task already had there, rather than open one.
    pub loaded: bool,
}

/// The engine of a task that took a conversation in, connected by `launch` and put in it.
/// `None`: an ordinary task, for the caller to start.
/// `recap`: the task's own turns, read only by a new session, which starts from the
/// conversation as it was imported.
pub(super) fn connect(
    launch: &Launch,
    harness: &Harness,
    task: &mut Task,
    recap: Option<String>,
) -> Result<Option<InConversation>, String> {
    let adopted = harness
        .adopted_conversation(&task.id)
        .map_err(|error| error.to_string())?;
    let Some(adopted) = adopted else {
        return Ok(None);
    };
    let events = harness
        .journal()
        .task_events(&task.id)
        .map_err(|error| error.to_string())?;
    let engine_id = launch.engine.id();
    // Never one of an engine that keeps none (Codex, whose threads are ephemeral): each one it
    // opens starts from the copy, with the recap.
    let own = adopted_session(&events, engine_id);
    let notes = match &own {
        // Its turns are in its session: only what never will be is left to say.
        Some(_) => Some(left_behind(&events).trim().to_owned()),
        None => recap,
    };
    let mut engine = launch.connect(harness, task, notes, false)?;
    let session = own.as_ref().map(|own| own.id.as_str());
    let cost = own.as_ref().and_then(|own| own.cost).or(adopted.cost_usd);
    if let Some(usd) = cost {
        engine.set_session_cost(usd);
    }
    engine
        .adopt_conversation(AdoptedConversation {
            copy: &adopted.copy,
            session,
            account: &adopted.account,
        })
        .map_err(|error| lost(&error.0))?;
    record(harness, task, engine_id, engine.as_ref(), &adopted, session)
        .map_err(|error| lost(&error))?;
    let loaded = session.is_some();
    Ok(Some(InConversation { engine, loaded }))
}

/// Journaled before the first message: which session, and which conversation it comes from.
fn record(
    harness: &Harness,
    task: &Task,
    engine_id: &str,
    engine: &dyn Engine,
    adopted: &Adopted,
    loaded: Option<&str>,
) -> Result<(), String> {
    let text = |error: orcharness_kernel_core::HarnessError| error.to_string();
    harness
        .record_engine_session(&task.id, engine)
        .map_err(text)?;
    let (kind, fact) = match loaded {
        Some(session) => ("resume", json!({ "sessionId": session, "loaded": true })),
        None => (
            "adopted",
            json!({ "sessionId": engine.runtime_session(), "externalId": adopted.external_id }),
        ),
    };
    harness
        .record_engine_fact(&task.id, engine_id, kind, fact)
        .map(drop)
        .map_err(text)
}

fn lost(error: &str) -> String {
    format!(
        "the imported conversation could not be resumed ({error}). Your message was not sent, \
         and no summary takes the conversation's place"
    )
}
