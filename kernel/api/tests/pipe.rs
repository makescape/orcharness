//! The API over its Windows transport: a named pipe for the current user.
#![cfg(windows)]
use orcharness_kernel_api::{bind, get, ApiError};
use orcharness_kernel_store::journal::Journal;

#[tokio::test]
async fn the_pipe_answers_and_a_second_server_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    drop(Journal::open(dir.path().join("journal.sqlite3")).unwrap());
    let server = bind(dir.path(), None).unwrap();
    let path = server.path().to_path_buf();
    assert!(path
        .to_string_lossy()
        .starts_with(r"\\.\pipe\orcharness-kernel-api-"));
    assert!(matches!(
        bind(dir.path(), None),
        Err(ApiError::AlreadyRunning(_))
    ));

    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.run(async move {
        let _ = stopped.await;
    }));
    for _ in 0..3 {
        let response = get(&path, "/v1/health").await.unwrap();
        assert_eq!(response.status, 200);
    }
    let _ = stop.send(());
    serving.await.unwrap().unwrap();
}
