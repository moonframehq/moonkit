use {
    super::{
        Endpoint, Protocol, Provider, anthropic, backend::Backend, copilot, nearai, ollama,
        transport,
    },
    crate::{
        DiscoveredModel, Error, ModelCapabilities, Result, catalogs::fallback_models,
        merge_discovered_with_fallback_catalog,
    },
    moonkit_llm::Error as Failure,
    reqwest::{Method, header::ACCEPT},
    std::{collections::HashSet, time::Duration},
};

impl Endpoint {
    /// List advertised chat models without generating tokens. Empty catalogs
    /// and HTTP failures are distinct from successful fallback catalog lookup.
    pub async fn discover(&self) -> Result<Vec<DiscoveredModel>> {
        if !self.policies.supports_model_discovery {
            // The host can offer the static catalog as untested suggestions.
            return Err(Error::NoModels);
        }
        if self.protocol == Protocol::Anthropic {
            return self.discover_anthropic().await;
        }
        let path = match self.backend {
            Backend::Codex(_) => "models?client_version=1.0.0",
            Backend::NearAi => "model/list",
            Backend::Ollama => "api/tags",
            Backend::Copilot(_)
            | Backend::Compatible
            | Backend::Mistral(_)
            | Backend::Kimi(_)
            | Backend::Zen => "models",
        };
        let req = self
            .request(Method::GET, path)?
            .header(ACCEPT, "application/json")
            .timeout(Duration::from_secs(15));
        let value = transport::json(transport::send(req).await?).await?;
        let mut models = match self.backend {
            Backend::NearAi => nearai::parse_models_payload(value)
                .map_err(|_| Failure::Protocol("invalid NEAR AI catalog".into()))?,
            Backend::Ollama => ollama::models(&value),
            Backend::Copilot(_) => copilot::parse_models_payload(&value),
            Backend::Codex(_) => crate::catalog::scoped_models(
                &value,
                crate::ContextWindowFallbackScope::OpenAiCodex,
            ),
            Backend::Compatible | Backend::Mistral(_) | Backend::Kimi(_) | Backend::Zen => {
                crate::parse_models_payload(&value)
            },
        };
        // Provider instance namespaces are assigned by the host, never by
        // remote catalogs (including native Ollama and NEAR AI responses).
        models.retain(|model| !model.id.contains(crate::model_id::MODEL_ID_NAMESPACE_SEP));
        if models.is_empty() {
            return Err(Error::NoModels);
        }
        let preset = match self.backend {
            Backend::Codex(_) => "openai-codex",
            Backend::Copilot(_) => "github-copilot",
            Backend::Compatible
            | Backend::Kimi(_)
            | Backend::Mistral(_)
            | Backend::NearAi
            | Backend::Ollama
            | Backend::Zen => return Ok(models),
        };
        Ok(merge_discovered_with_fallback_catalog(
            models,
            fallback_models(preset),
        ))
    }

    async fn discover_anthropic(&self) -> Result<Vec<DiscoveredModel>> {
        let mut models = vec![];
        let mut seen = HashSet::new();
        let mut cursors = HashSet::new();
        let mut after: Option<String> = None;
        loop {
            let mut req = self
                .request(Method::GET, "models")?
                .header(ACCEPT, "application/json")
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(transport::network)?;
            if let Some(id) = &after {
                req.url_mut().query_pairs_mut().append_pair("after_id", id);
            }
            let req = reqwest::RequestBuilder::from_parts(self.client.clone(), req);
            let page = transport::json(transport::send(req).await?).await?;
            models.extend(
                anthropic::parse_models_payload(&page)
                    .into_iter()
                    .filter(|m| {
                        !m.id.contains(crate::model_id::MODEL_ID_NAMESPACE_SEP)
                            && seen.insert(m.id.clone())
                    }),
            );
            if page["has_more"] != true {
                break;
            }
            let next = page["last_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| Failure::Protocol("missing catalog cursor".into()))?;
            if cursors.len() >= 128 || !cursors.insert(next.to_owned()) {
                return Err(Failure::Protocol("invalid catalog pagination".into()).into());
            }
            after = Some(next.to_owned());
        }
        if models.is_empty() {
            return Err(Error::NoModels);
        }
        anthropic::mark_recommended_models(&mut models);
        Ok(models)
    }
}

impl Provider {
    /// Fetch live metadata for this model. For Ollama use /api/show, which
    /// reports native tools and vision without loading the model.
    pub async fn discover_capabilities(&self) -> Result<ModelCapabilities> {
        if matches!(self.endpoint.backend, Backend::Ollama) {
            let req = self
                .endpoint
                .request(Method::POST, "api/show")?
                .json(&serde_json::json!({"name":self.model}))
                .timeout(Duration::from_secs(3));
            let value = transport::json(transport::send(req).await?).await?;
            return Ok(ollama::capabilities(&self.model, value)?);
        }
        let live = self
            .endpoint
            .discover()
            .await?
            .into_iter()
            .find(|model| model.id == self.model)
            .ok_or(Failure::ModelNotFound)?;
        Ok(live.capabilities.unwrap_or(self.model_capabilities))
    }
}
