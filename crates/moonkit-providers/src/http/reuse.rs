//! Reuse only the parts of an endpoint that do not authorize requests.
use {
    super::{Client, Endpoint, Result, Url},
    crate::openai_compat,
    serde_json::Value,
    std::sync::{Arc, Mutex, PoisonError},
};

/// A private, single-destination transport for a host that resolves a fresh
/// credential on every turn. Own one per account in the worker. Its clones
/// share the HTTP pool and last tool schema conversion. Drop them on logout
/// or a change of account or trust policy. Never store it globally.
///
/// No API key, OAuth grant, prompts, tool results, WebSockets or default
/// authorization headers are held here. Tool definitions may be private.
#[derive(Clone, Default)]
pub struct Transport {
    last: Arc<Mutex<Option<Pool>>>,
}

struct Pool {
    provider: String,
    base: Url,
    client: Client,
    schemas: Arc<ToolSchemas>,
}

impl Transport {
    /// Like [Endpoint::new], validating the URL and key even on a hit.
    /// A change of instance alias or full API root replaces the pool.
    pub fn endpoint(
        &self,
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
    ) -> Result<Endpoint> {
        Endpoint::connect(provider, base_url, api_key, |base| {
            if let Some(pool) = self
                .last
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                && pool.provider == provider
                && pool.base == *base
            {
                return Ok((pool.client.clone(), pool.schemas.clone()));
            }
            // Loading the platform trust store must not hold the lock.
            let client = Endpoint::default_client(base)?;
            let schemas = Arc::default();
            let pool = Pool {
                provider: provider.to_owned(),
                base: base.clone(),
                client: client.clone(),
                schemas: Arc::clone(&schemas),
            };
            self.last
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .replace(pool);
            Ok((client, schemas))
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Chat,
    Responses,
}

#[derive(Default)]
pub(super) struct ToolSchemas {
    last: Mutex<Option<Arc<Batch>>>,
}

struct Batch {
    format: Format,
    strict: bool,
    definitions: Vec<Value>,
    converted: Arc<Vec<Value>>,
}

impl ToolSchemas {
    pub(super) fn chat(&self, tools: &[Value], strict: bool) -> Vec<Value> {
        Arc::unwrap_or_clone(self.prepare(Format::Chat, tools, strict))
    }

    pub(super) fn responses(&self, tools: &[Value], strict: bool) -> Arc<Vec<Value>> {
        self.prepare(Format::Responses, tools, strict)
    }

    fn prepare(&self, format: Format, tools: &[Value], strict: bool) -> Arc<Vec<Value>> {
        // Compare the entire active, ordered definition set. Neither tool
        // names alone nor a session ID proves the schemas are unchanged.
        let last = self
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(batch) = last
            && batch.strict == strict
            && batch.format == format
            && batch.definitions == tools
        {
            return batch.converted.clone();
        }
        // Keep the expensive normalization and cloning outside the lock.
        let converted = Arc::new(match format {
            Format::Chat => openai_compat::to_openai_tools(tools, strict),
            Format::Responses => openai_compat::to_responses_api_tools(tools, strict),
        });
        let mut remaining = 1024 * 1024;
        if tools
            .iter()
            .chain(converted.iter())
            .all(|value| fits(value, &mut remaining))
        {
            let batch = Arc::new(Batch {
                format,
                strict,
                definitions: tools.to_vec(),
                converted: converted.clone(),
            });
            self.last
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .replace(batch);
        }
        converted
    }
}

// Bound retained nodes as well as string bytes. Larger catalogs use the
// normal conversion without retaining a second copy.
fn fits(value: &Value, remaining: &mut usize) -> bool {
    let cost = 64 + value.as_str().map_or(0, str::len);
    let Some(left) = remaining.checked_sub(cost) else {
        return false;
    };
    *remaining = left;
    match value {
        Value::Array(items) => items.iter().all(|v| fits(v, remaining)),
        Value::Object(map) => map.iter().all(|(key, v)| {
            let Some(left) = remaining.checked_sub(key.len()) else {
                return false;
            };
            *remaining = left;
            fits(v, remaining)
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
    }
}

#[cfg(test)]
mod tests;
