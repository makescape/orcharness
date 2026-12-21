//! What each route reads from the journal. Read-only by construction: the
//! journal is opened `query_only`, and only GET reaches this module.
use crate::query::Query;
use crate::reply::{error, ok, reply, Fault, Reply};
use crate::{DEFAULT_LIMIT, MAX_LIMIT, MAX_WAIT, VERSION};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, ALLOW};
use hyper::{Method, Request, StatusCode};
use orcharness_kernel_core::analysis::{self, Severity};
use orcharness_kernel_store::journal::{Event, Journal, JournalError};
use orcharness_kernel_store::transcript;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Polls SQLite: the writer may be another process (`run`, `usecase`).
const POLL: Duration = Duration::from_millis(200);

pub struct State {
    journal: Arc<Journal>,
    transcripts: PathBuf,
}

impl State {
    pub fn new(journal: Journal, transcripts: PathBuf) -> Self {
        Self {
            journal: Arc::new(journal),
            transcripts,
        }
    }
}

/// Runs a journal query off the async threads.
async fn read<T: Send + 'static>(
    state: &State,
    query: impl FnOnce(&Journal) -> Result<T, JournalError> + Send + 'static,
) -> Result<T, Fault> {
    let journal = state.journal.clone();
    match tokio::task::spawn_blocking(move || query(&journal)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(Fault::internal("journal", e.to_string())),
        Err(e) => Err(Fault::internal("internal", e.to_string())),
    }
}

fn page(events: Vec<Event>, after: i64) -> Reply {
    let next = events.last().map_or(after, |e| e.seq);
    ok(json!({ "events": events, "nextAfter": next }))
}

pub async fn handle(state: &State, request: Request<Incoming>) -> Reply {
    if request.method() != Method::GET {
        let mut response = error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "the API is read-only: GET only",
        );
        response
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET"));
        return response;
    }
    let uri = request.uri().clone();
    route(state, uri.path(), uri.query())
        .await
        .unwrap_or_else(Fault::into_reply)
}

async fn route(state: &State, path: &str, query: Option<&str>) -> Result<Reply, Fault> {
    let query = Query::parse(query)?;
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["v1", "health"] => health(state).await,
        ["v1", "tasks"] => tasks(state, &query).await,
        ["v1", "tasks", task, "events"] => task_events(state, task, &query).await,
        ["v1", "tasks", task, "transcript"] => task_transcript(state, task).await,
        ["v1", "check"] => check(state, &query).await,
        ["v1", "outcomes"] => outcomes(state, &query).await,
        ["v1", "search"] => search(state, &query).await,
        ["v1", "events"] => follow(state, &query).await,
        _ => Err(Fault::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown route",
        )),
    }
}

async fn health(state: &State) -> Result<Reply, Fault> {
    let last = read(state, |j| j.last_seq()).await?;
    Ok(ok(json!({
        "api": VERSION, "orcharnessVersion": orcharness_kernel_core::VERSION,
        "readOnly": true, "lastSeq": last.unwrap_or(0),
    })))
}

async fn tasks(state: &State, query: &Query) -> Result<Reply, Fault> {
    let since = query.since()?.unwrap_or(0);
    let events = read(state, move |j| j.events_since(since)).await?;
    Ok(ok(json!({ "tasks": analysis::analyze(&events).tasks })))
}

async fn task_events(state: &State, task: &str, query: &Query) -> Result<Reply, Fault> {
    let after = query.number("after", 0i64, i64::MAX)?;
    let limit = query.number("limit", DEFAULT_LIMIT, MAX_LIMIT)?;
    let id = task.to_owned();
    let events = read(state, move |j| j.events(&id, after, limit)).await?;
    if events.is_empty() && after == 0 {
        return Err(Fault::unknown_task());
    }
    Ok(page(events, after))
}

/// Projected from the journal on each call: always in sync, even when the
/// file on disk is behind.
async fn task_transcript(state: &State, task: &str) -> Result<Reply, Fault> {
    let id = task.to_owned();
    let events = read(state, move |j| j.task_events(&id)).await?;
    if events.is_empty() {
        return Err(Fault::unknown_task());
    }
    let mut body = Vec::new();
    for entry in transcript::project(&events) {
        body.extend(serde_json::to_vec(&entry).unwrap_or_default());
        body.push(b'\n');
    }
    Ok(reply(StatusCode::OK, "application/x-ndjson", body))
}

async fn check(state: &State, query: &Query) -> Result<Reply, Fault> {
    let since = query.since()?;
    let task = query.get("task").map(str::to_owned);
    let dir = state.transcripts.clone();
    let (report, _) = read(state, move |j| {
        analysis::check(j, &dir, since, task.as_deref())
    })
    .await?;
    Ok(ok(json!({
        "errors": report.count(Severity::Error),
        "warnings": report.count(Severity::Warning),
        "report": report,
    })))
}

async fn outcomes(state: &State, query: &Query) -> Result<Reply, Fault> {
    let since = query.since()?.unwrap_or(0);
    let events = read(state, move |j| j.events_since(since)).await?;
    Ok(ok(json!(analysis::outcomes(&events))))
}

async fn search(state: &State, query: &Query) -> Result<Reply, Fault> {
    let Some(text) = query.get("q").filter(|q| !q.trim().is_empty()) else {
        return Err(Fault::bad_query("`q` is required"));
    };
    let limit = query.number("limit", 50, MAX_LIMIT)?;
    let text = text.to_owned();
    let journal = state.journal.clone();
    // A failed query is the caller's FTS5 syntax: 400, not 500.
    match tokio::task::spawn_blocking(move || journal.search(&text, limit)).await {
        Ok(Ok(events)) => Ok(ok(json!({ "events": events }))),
        Ok(Err(e)) => Err(Fault::new(
            StatusCode::BAD_REQUEST,
            "bad_search",
            format!("FTS5 query: {e}"),
        )),
        Err(e) => Err(Fault::internal("internal", e.to_string())),
    }
}

/// Long poll: answers as soon as an event follows `after`, or after `wait` s.
async fn follow(state: &State, query: &Query) -> Result<Reply, Fault> {
    let after = query.number("after", 0i64, i64::MAX)?;
    let limit = query.number("limit", DEFAULT_LIMIT, MAX_LIMIT)?;
    let wait = query.number("wait", 0u64, MAX_WAIT.as_secs())?;
    let deadline = Instant::now() + Duration::from_secs(wait);
    loop {
        let events = read(state, move |j| j.events_after(after, limit)).await?;
        let left = deadline.saturating_duration_since(Instant::now());
        if !events.is_empty() || left.is_zero() {
            return Ok(page(events, after));
        }
        tokio::time::sleep(POLL.min(left)).await;
    }
}
