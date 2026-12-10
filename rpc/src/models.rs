//! The public catalog of a provider's models (`harness_model_catalog`).
use serde::Serialize;

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub context: Option<u64>,
    /// Engine capability only, never an account access check. Unknown for direct APIs.
    pub compatible: Option<bool>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogView {
    pub source: &'static str,
    pub fetched_at_ms: i64,
    pub error: Option<String>,
    pub models: Vec<CatalogModel>,
}
