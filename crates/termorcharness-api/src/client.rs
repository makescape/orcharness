//! One GET over the socket, for the CLI (`api get`, `api follow`) and tests.
use crate::transport::connect;
use crate::ApiError;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::CONTENT_TYPE;
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::path::Path;

/// Answer of the API, as read by [`get`].
#[derive(Debug, Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

impl ApiResponse {
    pub fn json(&self) -> Result<Value, ApiError> {
        serde_json::from_str(&self.body).map_err(|e| ApiError::Response(e.to_string()))
    }
}

/// One GET over the socket (`target`: path and query, e.g. `/v1/health`).
pub async fn get(socket: &Path, target: &str) -> Result<ApiResponse, ApiError> {
    let stream = connect(socket).await?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let request = Request::get(target)
        .header(hyper::header::HOST, "termorcharness")
        .body(Full::new(Bytes::new()))
        .map_err(|e| ApiError::Response(e.to_string()))?;
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = response.into_body().collect().await?.to_bytes();
    Ok(ApiResponse {
        status,
        content_type,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// [`get`] from synchronous code (the CLI).
pub fn get_blocking(socket: &Path, target: &str) -> Result<ApiResponse, ApiError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(get(socket, target))
}
