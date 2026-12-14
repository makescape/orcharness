//! What each model of the subscription accepts: its context windows and its efforts. The official
//! CLI keeps that catalog on disk; on a machine without it, the harness asks the same route with
//! the account's login and keeps the answer a day. Neither document holds a secret, and only the
//! public choices of a matching entry are kept.
use super::{proxy, storage, AccountId};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::path::Path;

const PATH: &str = "/v1/models";
const FRESH_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ModelOptions {
    pub window: u64,
    pub windows: Vec<u64>,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

type Options = BTreeMap<String, ModelOptions>;

#[derive(Serialize, Deserialize)]
struct Kept {
    read_at_ms: i64,
    models: Options,
}

/// The settings of the models `wanted`, for a connected `account`. The CLI's catalog answers when
/// it knows them all, then the harness's own, read again after a day. An older one is better than
/// none. `Err` when nothing is known and xAI cannot be asked: a turn would fail the same way.
pub(crate) fn model_options(
    data_dir: &Path,
    account: &AccountId,
    wanted: &[&str],
) -> Result<Options, String> {
    let cli = orcharness_kernel_platform::home_dir()
        .and_then(|home| cached_options(&home))
        .unwrap_or_default();
    options(data_dir, account, wanted, cli, proxy::Client::production)
}

pub(super) fn options(
    data_dir: &Path,
    account: &AccountId,
    wanted: &[&str],
    cli: Options,
    client: impl FnOnce() -> Result<proxy::Client, proxy::Failure>,
) -> Result<Options, String> {
    if wanted.iter().all(|id| cli.contains_key(*id)) {
        return Ok(cli);
    }
    let now = super::super::now_ms();
    let kept = kept(data_dir);
    let own = match kept {
        Some(kept) if (0..FRESH_MS).contains(&(now - kept.read_at_ms)) => kept.models,
        kept => {
            let read = client()
                .and_then(|client| client.read(data_dir, account, PATH, "model catalog"))
                .and_then(|body| {
                    listed(&body).ok_or_else(|| {
                        proxy::Failure::Refused("xAI sent an unreadable model catalog.".into())
                    })
                });
            match (read, kept) {
                (Ok(models), _) => {
                    let fresh = Kept {
                        read_at_ms: now,
                        models,
                    };
                    // Not kept: asked again next time, nothing else is lost.
                    let _ = storage::write_catalog(data_dir, &fresh);
                    fresh.models
                }
                (Err(_), Some(old)) => old.models,
                // The models still answer without their settings.
                (Err(proxy::Failure::Refused(_)), None) => Options::new(),
                (Err(_), None) if !cli.is_empty() => Options::new(),
                (Err(failure), None) => return Err(failure.text()),
            }
        }
    };
    let mut options = cli;
    options.extend(own);
    Ok(options)
}

/// Old usage events may be annotated only with their exact model's default. Reads this machine's
/// files alone.
pub(crate) fn model_windows(data_dir: &Path) -> BTreeMap<String, u64> {
    let mut options = kept(data_dir).map(|kept| kept.models).unwrap_or_default();
    options.extend(
        orcharness_kernel_platform::home_dir()
            .and_then(|home| cached_options(&home))
            .unwrap_or_default(),
    );
    options
        .into_iter()
        .map(|(id, entry)| (id, entry.window))
        .collect()
}

fn kept(data_dir: &Path) -> Option<Kept> {
    let bytes = storage::read_catalog(data_dir).ok()??;
    serde_json::from_slice(&bytes).ok()
}

/// The catalog the CLI keeps. Never exposes the private document or a parse error.
pub(super) fn cached_options(home: &Path) -> Option<Options> {
    #[derive(Deserialize)]
    struct Catalog<'a> {
        #[serde(borrow)]
        models: BTreeMap<&'a str, &'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Entry<'a> {
        #[serde(borrow)]
        info: &'a RawValue,
    }
    let bytes = storage::read_model_cache(&home.join(".grok")).ok()??;
    let catalog: Catalog<'_> = serde_json::from_slice(&bytes).ok()?;
    Some(
        catalog
            .models
            .into_iter()
            .filter_map(|(id, raw)| {
                let entry: Entry<'_> = serde_json::from_str(raw.get()).ok()?;
                model(entry.info).filter(|(named, _)| named == id)
            })
            .collect(),
    )
}

/// The catalog the proxy sends.
pub(super) fn listed(body: &[u8]) -> Option<Options> {
    #[derive(Deserialize)]
    struct Catalog<'a> {
        #[serde(borrow)]
        data: Vec<&'a RawValue>,
    }
    let catalog: Catalog<'_> = serde_json::from_slice(body).ok()?;
    let models: Options = catalog.data.into_iter().filter_map(model).collect();
    (!models.is_empty()).then_some(models)
}

fn model(raw: &RawValue) -> Option<(String, ModelOptions)> {
    #[derive(Deserialize)]
    struct Info<'a> {
        id: &'a str,
        context_window: u64,
        #[serde(default)]
        context_windows: Vec<u64>,
        #[serde(default)]
        supports_reasoning_effort: bool,
        reasoning_effort: Option<&'a str>,
        #[serde(default, borrow)]
        reasoning_efforts: Vec<Effort<'a>>,
    }
    #[derive(Deserialize)]
    struct Effort<'a> {
        value: &'a str,
        #[serde(default)]
        default: bool,
    }
    let info: Info<'_> = serde_json::from_str(raw.get()).ok()?;
    let mut windows = info.context_windows;
    let window = info.context_window;
    if window == 0
        || window > i64::MAX as u64
        || (!windows.is_empty() && !windows.contains(&window))
    {
        return None;
    }
    windows.retain(|n| *n > 0 && *n <= i64::MAX as u64);
    windows.sort_unstable();
    windows.dedup();
    if windows.len() < 2 {
        windows.clear();
    }
    let efforts: Vec<_> = ["low", "medium", "high", "xhigh"]
        .into_iter()
        .filter(|value| {
            info.supports_reasoning_effort
                && info
                    .reasoning_efforts
                    .iter()
                    .any(|entry| entry.value == *value)
        })
        .map(str::to_owned)
        .collect();
    let default_effort = info
        .reasoning_effort
        .or_else(|| {
            info.reasoning_efforts
                .iter()
                .find(|e| e.default)
                .map(|e| e.value)
        })
        .filter(|default| efforts.iter().any(|effort| effort == default))
        .map(str::to_owned);
    Some((
        info.id.to_owned(),
        ModelOptions {
            window,
            windows,
            efforts,
            default_effort,
        },
    ))
}
