//! The API over a real socket and a real journal, written the way the harness
//! writes it (journal first, then the transcript).
#![cfg(unix)]
use orcharness_kernel_api::{bind, get, ApiError};
use orcharness_kernel_store::journal::Journal;
use orcharness_kernel_store::transcript::{self, Transcripts};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

fn record(data: &Path, task: &str, events: &[(Option<u32>, &str, Value)]) {
    let journal = Journal::open(data.join("journal.sqlite3")).unwrap();
    let transcripts = Transcripts::new(data.join(transcript::DIR));
    for (turn, kind, payload) in events {
        let event = journal.append(task, *turn, kind, payload.clone()).unwrap();
        transcripts.append(&journal, &event);
    }
}

fn data() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    record(
        dir.path(),
        "demo-1",
        &[
            (None, "task.created", json!({ "flags": {} })),
            (
                Some(1),
                "turn.started",
                json!({ "consigne": "Calcule les ventes", "engine": "orcharness" }),
            ),
            (
                Some(1),
                "engine.message",
                json!({ "text": "total sk-ant-api03-ABCDEFGHIJKLMNOPQRST" }),
            ),
            (Some(1), "checkpoint.created", json!({ "commit": "abc" })),
            (
                Some(1),
                "turn.finished",
                json!({ "executed": 0, "denied": 0 }),
            ),
            (None, "task.closed", json!({})),
        ],
    );
    dir
}

struct Running {
    socket: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Result<(), ApiError>>,
}

impl Running {
    async fn get(&self, target: &str) -> (u16, Value) {
        let response = get(&self.socket, target).await.unwrap();
        let body = if response.content_type == "application/json" {
            response.json().unwrap()
        } else {
            Value::String(response.body)
        };
        (response.status, body)
    }

    async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

fn start(data: &Path) -> Running {
    let server = bind(data, None).unwrap();
    let socket = server.path().to_path_buf();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(server.run(async {
        let _ = stopped.await;
    }));
    Running {
        socket,
        stop: Some(stop),
        task,
    }
}

#[tokio::test]
async fn every_route_answers_from_the_journal() {
    let dir = data();
    let api = start(dir.path());
    let mode = std::fs::metadata(&api.socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let (status, health) = api.get("/v1/health").await;
    assert_eq!(status, 200);
    assert_eq!(
        health,
        json!({
            "api": "v1", "orcharnessVersion": orcharness_kernel_core::VERSION,
            "readOnly": true, "lastSeq": 6,
        })
    );

    let (_, tasks) = api.get("/v1/tasks?since=all").await;
    assert_eq!(tasks["tasks"][0]["taskId"], "demo-1");
    assert_eq!(tasks["tasks"][0]["closed"], true);

    let (_, page) = api.get("/v1/tasks/demo-1/events?after=1&limit=2").await;
    let seqs: Vec<i64> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, [2, 3]);
    assert_eq!(page["nextAfter"], 3);
    // Served as stored: redacted before it was written.
    assert_eq!(
        page["events"][1]["payload"]["text"],
        "total [secret expurgé]"
    );

    let response = get(&api.socket, "/v1/tasks/demo-1/transcript")
        .await
        .unwrap();
    assert_eq!(response.content_type, "application/x-ndjson");
    let lines: Vec<transcript::Entry> = response
        .body
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let on_disk = std::fs::read_to_string(
        transcript::path(&dir.path().join("transcripts"), "demo-1").unwrap(),
    )
    .unwrap();
    assert_eq!(response.body, on_disk, "the file and the API agree");
    assert_eq!(lines.len(), 3);

    let (_, check) = api.get("/v1/check?since=all").await;
    assert_eq!(
        (check["errors"].as_u64(), check["warnings"].as_u64()),
        (Some(0), Some(0)),
        "{check:#}"
    );

    let (_, found) = api.get("/v1/search?q=ventes").await;
    assert_eq!(found["events"].as_array().unwrap().len(), 1);
    let (_, found) = api.get("/v1/search?q=Calcule+les").await;
    assert_eq!(found["events"].as_array().unwrap().len(), 1);

    let (_, all) = api.get("/v1/events?after=4").await;
    assert_eq!(all["events"].as_array().unwrap().len(), 2);
    api.stop().await;
}

#[tokio::test]
async fn bad_requests_get_an_error_and_nothing_is_written() {
    let dir = data();
    let api = start(dir.path());
    for (target, status, code) in [
        ("/v1/tasks/inconnue/events", 404, "unknown_task"),
        ("/v1/tasks/inconnue/transcript", 404, "unknown_task"),
        ("/v1/nope", 404, "not_found"),
        ("/v1/tasks?since=1y", 400, "bad_query"),
        ("/v1/tasks/demo-1/events?limit=1001", 400, "bad_query"),
        ("/v1/tasks/demo-1/events?after=-x", 400, "bad_query"),
        ("/v1/events?wait=31", 400, "bad_query"),
        ("/v1/search", 400, "bad_query"),
        ("/v1/search?q=%22", 400, "bad_search"),
        ("/v1/search?q=%ff", 400, "bad_query"),
    ] {
        let (got, body) = api.get(target).await;
        assert_eq!(
            (got, body["error"].as_str()),
            (status, Some(code)),
            "{target}"
        );
    }

    // Raw HTTP: a write method is refused before any route is looked at.
    let mut stream = tokio::net::UnixStream::connect(&api.socket).await.unwrap();
    stream
        .write_all(b"DELETE /v1/tasks/demo-1 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 405"), "{answer}");
    assert!(answer.to_lowercase().contains("allow: get"), "{answer}");

    // Not HTTP at all: the connection is closed, the server keeps serving.
    let mut stream = tokio::net::UnixStream::connect(&api.socket).await.unwrap();
    stream.write_all(b"\x00\x01garbage\r\n\r\n").await.unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    assert_eq!(api.get("/v1/health").await.0, 200);

    let (_, health) = api.get("/v1/health").await;
    assert_eq!(health["lastSeq"], 6, "the API wrote nothing");
    api.stop().await;
}

#[tokio::test]
async fn following_waits_for_the_next_event_of_another_writer() {
    let dir = data();
    let api = start(dir.path());
    let started = Instant::now();
    let (_, empty) = api.get("/v1/events?after=6&wait=0").await;
    assert_eq!(empty, json!({ "events": [], "nextAfter": 6 }));
    assert!(started.elapsed() < Duration::from_secs(1));

    let data = dir.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        record(&data, "demo-2", &[(None, "task.created", json!({}))]);
    });
    let started = Instant::now();
    let (_, next) = api.get("/v1/events?after=6&wait=10").await;
    writer.join().unwrap();
    assert_eq!(next["events"][0]["taskId"], "demo-2");
    assert_eq!(next["nextAfter"], 7);
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_secs(5),
        "{waited:?}"
    );
    api.stop().await;
}

#[tokio::test]
async fn the_socket_is_replaced_only_when_stale_and_removed_on_shutdown() {
    let dir = data();
    let api = start(dir.path());
    let socket = api.socket.clone();
    assert!(matches!(
        bind(dir.path(), None),
        Err(ApiError::AlreadyRunning(_))
    ));
    api.stop().await;
    assert!(!socket.exists(), "removed on shutdown");

    // Left behind by a killed server: nobody listens, it is replaced.
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let api = start(dir.path());
    assert_eq!(api.get("/v1/health").await.0, 200);
    api.stop().await;

    // Anything else at that path is never deleted.
    std::fs::write(&socket, "keep me").unwrap();
    assert!(matches!(
        bind(dir.path(), None),
        Err(ApiError::NotASocket(_))
    ));
    assert_eq!(std::fs::read_to_string(&socket).unwrap(), "keep me");
    std::fs::remove_file(&socket).unwrap();

    let long = dir.path().join("x".repeat(120));
    assert!(matches!(
        bind(dir.path(), Some(&long)),
        Err(ApiError::PathTooLong(_))
    ));
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(
        bind(empty.path(), None),
        Err(ApiError::Journal(_))
    ));
}
