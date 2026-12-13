//! The socket: bound 0600 in the 0700 data directory, peers with another uid
//! dropped, connections bounded in number and in time.
use crate::routes::{self, State};
use crate::transport::{default_path, Listener};
use crate::ApiError;
use hyper_util::rt::{TokioIo, TokioTimer};
use orcharness_kernel_store::journal::Journal;
use orcharness_kernel_store::transcript;
use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

const MAX_CONNECTIONS: usize = 16;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds a connection, keep-alive included; longer than a full long poll.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(120);

/// Bound local endpoint backed by a read-only journal and its transcripts.
pub struct Server {
    listener: Listener,
    path: PathBuf,
    state: Arc<State>,
}

/// Default socket of a data directory.
pub fn socket_path(data_dir: &Path) -> PathBuf {
    default_path(data_dir)
}

/// Binds the socket of `data_dir` (or `socket`). Must run inside a tokio
/// runtime. A stale socket left by a killed server is replaced; a live one,
/// or anything that is not a socket, is left alone.
pub fn bind(data_dir: &Path, socket: Option<&Path>) -> Result<Server, ApiError> {
    let journal = Journal::open_query_only(data_dir.join("journal.sqlite3"))?;
    let path = socket.map_or_else(|| socket_path(data_dir), Path::to_path_buf);
    Ok(Server {
        listener: Listener::bind(&path)?,
        path,
        state: Arc::new(State::new(journal, data_dir.join(transcript::DIR))),
    })
}

impl Server {
    /// Path of the socket or pipe opened by [`bind`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Serves until `shutdown` completes, then removes the socket.
    pub async fn run(mut self, shutdown: impl Future<Output = ()>) -> Result<(), ApiError> {
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        tokio::pin!(shutdown);
        let result = loop {
            // Waiting for a permit before accepting leaves extra clients in
            // the kernel backlog instead of growing memory.
            let permit = tokio::select! {
                _ = &mut shutdown => break Ok(()),
                permit = permits.clone().acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => break Ok(()),
                },
            };
            let stream = tokio::select! {
                _ = &mut shutdown => break Ok(()),
                accepted = self.listener.accept() => match accepted {
                    Ok(Some(stream)) => stream,
                    Ok(None) => continue,
                    Err(error) => break Err(ApiError::Io(error)),
                },
            };
            let state = self.state.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let service = hyper::service::service_fn(move |request| {
                    let state = state.clone();
                    async move { Ok::<_, Infallible>(routes::handle(&state, request).await) }
                });
                let connection = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(HEADER_TIMEOUT)
                    .max_buf_size(16 * 1024)
                    .serve_connection(TokioIo::new(stream), service);
                let _ = tokio::time::timeout(CONNECTION_TIMEOUT, connection).await;
            });
        };
        self.listener.close(&self.path);
        result
    }
}

/// Serves from a thread of its own for as long as the process lives: the API of
/// the desktop app. Returns once the socket is bound, or why it could not be.
pub fn serve_in_background(data_dir: &Path) -> Result<PathBuf, ApiError> {
    let data_dir = data_dir.to_path_buf();
    let (ready, bound) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("orcharness-kernel-api".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let runtime = match runtime {
                Ok(runtime) => runtime,
                Err(error) => return drop(ready.send(Err(ApiError::Io(error)))),
            };
            runtime.block_on(async move {
                match bind(&data_dir, None) {
                    Ok(server) => {
                        let _ = ready.send(Ok(server.path().to_path_buf()));
                        let _ = server.run(std::future::pending()).await;
                    }
                    Err(error) => drop(ready.send(Err(error))),
                }
            });
        })?;
    bound
        .recv()
        .map_err(|e| ApiError::Io(std::io::Error::other(e)))?
}

/// Serves in the current thread until Ctrl-C or SIGTERM, then removes the
/// socket; `ready` gets its path.
pub fn serve_blocking(
    data_dir: &Path,
    socket: Option<&Path>,
    ready: impl FnOnce(&Path),
) -> Result<(), ApiError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let server = bind(data_dir, socket)?;
        ready(server.path());
        #[cfg(unix)]
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        server
            .run(async move {
                #[cfg(unix)]
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
                #[cfg(windows)]
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
    })
}
