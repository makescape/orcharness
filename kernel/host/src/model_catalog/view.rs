//! `harness_model_catalog`: the models of a provider's catalog, marked compatible with the
//! engine when the host can tell.
use super::*;
use crate::api::{CatalogModel, ModelCatalogView};
use crate::engines::EngineChoice;
use crate::HarnessHost;
use std::collections::HashSet;

impl HarnessHost {
    /// Public catalog preview before connecting: local data only, no key or engine process.
    pub fn model_catalog(
        &self,
        engine: EngineChoice,
        provider: &str,
    ) -> Result<ModelCatalogView, String> {
        if !engine.instances().endpoints.iter().any(|api| {
            serde_json::to_value(api.endpoint)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .as_deref()
                == Some(provider)
        }) {
            return Err(format!(
                "{} declares no {provider} API connection",
                engine.id()
            ));
        }
        preview(&self.ready_ref()?.data_dir, engine, provider)
    }
}

fn preview(
    data_dir: &Path,
    engine: EngineChoice,
    provider: &str,
) -> Result<ModelCatalogView, String> {
    let source = if provider == "openrouter" {
        Source::OpenRouter
    } else {
        Source::ModelsDev
    };
    let (document, fetched_at_ms, error) = with_state(data_dir, source, |state| {
        (
            Arc::clone(&state.document),
            state.cached.fetched_at_ms,
            state.cached.error.clone(),
        )
    });
    let mut models = if source == Source::OpenRouter {
        let supported: Option<HashSet<String>> = if engine.id() == "openrouter" {
            Some(
                openrouter::models(&document)?
                    .into_iter()
                    .map(|m| m.id)
                    .collect(),
            )
        } else {
            None
        };
        document["data"]
            .as_array()
            .ok_or("OpenRouter catalog without models")?
            .iter()
            .map(|model| {
                let id = model["id"].as_str().ok_or("model without an identifier")?;
                Ok(CatalogModel {
                    release_date: created_date(model),
                    id: id.into(),
                    name: model["name"].as_str().unwrap_or(id).into(),
                    context: model["context_length"].as_u64().filter(|size| *size > 0),
                    compatible: supported.as_ref().map(|ids| ids.contains(id)),
                })
            })
            .collect::<Result<Vec<_>, String>>()?
    } else {
        document[provider]["models"]
            .as_object()
            .ok_or_else(|| format!("no local catalog for {provider}"))?
            .iter()
            .map(|(id, model)| CatalogModel {
                release_date: model["release_date"].as_str().map(str::to_owned),
                id: id.clone(),
                name: model["name"].as_str().unwrap_or(id).into(),
                context: model["limit"]["context"].as_u64().filter(|size| *size > 0),
                compatible: None,
            })
            .collect()
    };
    models.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    Ok(ModelCatalogView {
        source: if source == Source::OpenRouter {
            "OpenRouter"
        } else {
            "models.dev"
        },
        fetched_at_ms,
        error,
        models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_previews_work_before_connecting_and_refuse_undeclared_providers() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_owned());
        let view = crate::rpc::dispatch(
            &host,
            "harness_model_catalog",
            serde_json::json!({"engine": "codex", "provider": "openai"}),
        )
        .unwrap();
        assert!(view["models"].as_array().unwrap().len() > 1);
        assert!(view["fetchedAtMs"].is_i64());
        assert!(view["models"][0]["compatible"].is_null());
        let refused = crate::rpc::dispatch(
            &host,
            "harness_model_catalog",
            serde_json::json!({"engine": "codex", "provider": "missing"}),
        )
        .unwrap_err();
        assert!(refused.contains("declares no"));
    }

    #[test]
    fn previews_are_local_without_a_key_and_do_not_claim_direct_api_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let engine = EngineChoice::parse("codex").unwrap();
        let view = preview(dir.path(), engine, "openai").unwrap();
        assert!(!view.models.is_empty());
        assert!(view
            .models
            .iter()
            .all(|m| m.context.is_none_or(|size| size > 0)));
        assert!(view.models.iter().all(|m| m.compatible.is_none()));
        assert_eq!(view.source, "models.dev");
        assert!(preview(dir.path(), engine, "missing").is_err());
        let router = preview(
            dir.path(),
            EngineChoice::parse("openrouter").unwrap(),
            "openrouter",
        )
        .unwrap();
        assert!(router.models.iter().any(|m| m.compatible == Some(true)));
        assert!(router.models.iter().any(|m| m.release_date.is_some()));
        assert_eq!(router.source, "OpenRouter");
    }
}
