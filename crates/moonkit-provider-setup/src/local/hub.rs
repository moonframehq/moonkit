//! Hugging Face search and repository discovery from Moltis local_llm_setup.

use std::{collections::HashSet, time::Duration};

use {
    async_trait::async_trait,
    futures_util::{StreamExt, stream::BoxStream},
    reqwest::{Client, ClientBuilder, redirect::Policy},
    serde::{Deserialize, de::DeserializeOwned},
    url::Url,
};

use {
    super::{Backend, HfModelInfo, search_url, valid_component, valid_repo},
    crate::{CancellationToken, Error, Result},
};

/// The stream must stop reading on drop. A host can substitute an approved
/// proxy or an offline transport without exposing credentials to setup.
pub struct HubResponse {
    pub content_length: Option<u64>,
    pub chunks: BoxStream<'static, Result<Vec<u8>>>,
}

#[async_trait]
pub trait HubTransport: Send + Sync {
    /// Fetch a public Hugging Face URL. Enforce the host's network policy on
    /// every hop. Never forward credentials to a redirect destination.
    async fn get(&self, url: Url) -> Result<HubResponse>;
}

/// Public model transport. Use a dedicated builder without credentials.
pub struct HuggingFace(Client);

impl HuggingFace {
    /// Use a dedicated client without credentials or proxy discovery.
    pub fn public() -> Result<Self> {
        Self::new(Client::builder().no_proxy())
    }

    pub fn new(builder: ClientBuilder) -> Result<Self> {
        let client = builder
            .user_agent("moonkit/0.1")
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() >= 8 || !approved(attempt.url()) {
                    return attempt.stop();
                }
                attempt.follow()
            }))
            .referer(false)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(90))
            .build()
            .map_err(network)?;
        Ok(Self(client))
    }
}

fn approved(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| {
            host == "huggingface.co"
                || host.ends_with(".huggingface.co")
                || host.ends_with(".hf.co")
        })
}

fn network(e: reqwest::Error) -> Error {
    Error::Hub(Box::new(e.without_url()))
}

#[async_trait]
impl HubTransport for HuggingFace {
    async fn get(&self, url: Url) -> Result<HubResponse> {
        if !approved(&url) || url.host_str() != Some("huggingface.co") {
            return Err(Error::WrongDestination);
        }
        let response = self.0.get(url).send().await.map_err(network)?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(Error::HubStatus(response.status().as_u16()));
        }
        Ok(HubResponse {
            content_length: response.content_length(),
            chunks: response
                .bytes_stream()
                .map(|chunk| chunk.map(|bytes| bytes.to_vec()).map_err(network))
                .boxed(),
        })
    }
}

pub(super) async fn cancellable<T>(
    cancel: &CancellationToken,
    task: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = task => result,
    }
}

async fn metadata<T: DeserializeOwned>(hub: &impl HubTransport, url: Url) -> Result<T> {
    let mut reply = hub.get(url).await?;
    const MAX_METADATA: usize = 4 * 1024 * 1024;
    if reply
        .content_length
        .is_some_and(|length| length > MAX_METADATA as u64)
    {
        return Err(Error::InvalidCatalog);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunks.next().await {
        let chunk = chunk?;
        if chunk.len() > MAX_METADATA - bytes.len() {
            return Err(Error::InvalidCatalog);
        }
        bytes.extend_from_slice(&chunk);
    }
    if reply
        .content_length
        .is_some_and(|length| length != bytes.len() as u64)
    {
        return Err(Error::InvalidCatalog);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidCatalog)
}

/// Search the public model catalog. No model files are transferred.
pub async fn search_hf(
    hub: &impl HubTransport,
    backend: Backend,
    query: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<HfModelInfo>> {
    let url = search_url(backend, query, limit)?;
    let models: Vec<HfModelInfo> = cancellable(cancel, metadata(hub, url)).await?;
    Ok(models
        .into_iter()
        .filter(|m| valid_repo(&m.id))
        .take(limit.clamp(1, 100))
        .collect())
}

pub(super) fn file_url(repo: &str, name: &str) -> Result<Url> {
    let mut url = Url::parse("https://huggingface.co").map_err(|_| Error::InvalidLocalModel)?;
    url.path_segments_mut()
        .map_err(|_| Error::InvalidLocalModel)?
        .extend(repo.split('/'))
        .extend(["resolve", "main"])
        .extend(name.split('/'));
    Ok(url)
}

#[derive(Deserialize)]
pub(super) struct RemoteFile {
    pub path: String,
    pub size: Option<u64>,
}

/// Only data and weights are selected. Never install executable code from a
/// custom repository. As in Moltis, query the root tree, not an archive.
pub(super) async fn mlx_files(hub: &impl HubTransport, repo: &str) -> Result<Vec<RemoteFile>> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        #[serde(flatten)]
        file: RemoteFile,
    }
    let mut url =
        Url::parse("https://huggingface.co/api/models").map_err(|_| Error::InvalidLocalModel)?;
    url.path_segments_mut()
        .map_err(|_| Error::InvalidLocalModel)?
        .extend(repo.split('/'))
        .extend(["tree", "main"]);
    let entries: Vec<Entry> = metadata(hub, url).await?;
    let mut files = Vec::new();
    let mut names = HashSet::new();
    for entry in entries {
        if entry.kind != "file" {
            continue;
        }
        let path = entry.file.path.as_str();
        if !valid_component(path) || path.contains('/') || !names.insert(path.to_ascii_lowercase())
        {
            return Err(Error::InvalidCatalog);
        }
        if path.ends_with(".safetensors")
            || matches!(
                path,
                "config.json"
                    | "model.safetensors.index.json"
                    | "tokenizer.json"
                    | "tokenizer_config.json"
                    | "special_tokens_map.json"
                    | "generation_config.json"
            )
        {
            files.push(entry.file);
        }
    }
    if !files.iter().any(|f| f.path == "config.json")
        || !files.iter().any(|f| f.path.ends_with(".safetensors"))
    {
        return Err(Error::InvalidWeights);
    }
    Ok(files)
}
