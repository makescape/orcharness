//! The catalog surface for declarative orchestration packages.
use serde::{Deserialize, Serialize};

/// The request that imports a declarative orchestration package from a folder.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct SystemImport {
    /// The package's folder on this machine.
    pub path: String,
}

/// Names one imported package.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct SystemRef {
    /// The package identifier.
    pub id: String,
}

/// One imported orchestration package, as the catalog lists it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SystemView {
    /// The package identifier.
    pub id: String,
    /// Its declared version.
    pub version: String,
    /// Digest of its content: a trust is bound to it.
    pub digest: String,
    /// Display name.
    pub name: String,
    /// When it was imported, in Unix milliseconds.
    pub imported_at_ms: u64,
    /// `true` once revoked: bound executions stop.
    pub revoked: bool,
}
