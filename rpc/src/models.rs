//! The public catalog of a provider's models (`harness_model_catalog`).
use serde::Serialize;

/// One model of a provider's public catalog.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    /// UTC release date (YYYY-MM-DD) when provided by the catalog.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub release_date: Option<String>,
    /// Model identifier as the engine takes it.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Context window in tokens, when the catalog gives it.
    pub context: Option<u64>,
    /// Engine capability only, never an account access check. Unknown for direct APIs.
    pub compatible: Option<bool>,
}

/// The answer of `harness_model_catalog`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogView {
    /// Where the catalog comes from: `models.dev` (embedded, refreshed online) or `OpenRouter`.
    pub source: &'static str,
    /// When it was fetched, in Unix milliseconds.
    pub fetched_at_ms: i64,
    /// Why the refresh failed; the models are then those of the last good copy.
    pub error: Option<String>,
    /// The models, sorted by name.
    pub models: Vec<CatalogModel>,
}
