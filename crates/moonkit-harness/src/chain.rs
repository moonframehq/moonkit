//! Only rotate among authorized destinations after proven non-delivery or
//! rejection. A missing response alone cannot establish either condition.
use std::{sync::Arc, time::Duration};

use moonkit_llm::{
    ChatMessage, CompletionResponse, Error as ModelError, LlmProvider, ProviderAttemptEvent,
    ProviderIdentity, Usage,
};

use crate::{
    AgentLoopLimits, Error, Host, Result, RunnerEvent, Turn, context,
    cooldown::{Availability, Destination},
    error::can_route,
    history::Origins,
    registry::{Registry, RequestTools},
    runner::{Stop, check_stop},
    streaming::Attempt,
};

struct Route<'a> {
    slot: usize,
    provider: &'a Arc<dyn LlmProvider>,
    destination: Destination,
}

fn routes<'a>(
    turn: &'a Turn,
    host: &dyn Host,
    registry: &Registry,
    strip: bool,
) -> Result<Vec<Route<'a>>> {
    let images = context::images(&turn.messages)?;
    let now = host.now();
    let mut ready = Vec::new();
    let mut probe = None;
    let mut incompatible = None;
    let mut delay: Option<Duration> = None;
    for (slot, provider) in turn.destinations().enumerate() {
        if images && !provider.supports_vision() {
            incompatible.get_or_insert(Error::VisionUnsupported);
            continue;
        }
        if let Err(error) = registry.compatible(turn, provider.as_ref(), strip) {
            incompatible.get_or_insert(error);
            continue;
        }
        let destination = Destination::new(provider.as_ref());
        let route = Route {
            slot,
            provider,
            destination,
        };
        match turn.circuits.availability(&route.destination, now) {
            Availability::Ready => ready.push(route),
            Availability::Tripped => {
                probe.get_or_insert(route);
            },
            Availability::Cooling(wait) => {
                delay = Some(delay.map_or(wait, |prior| prior.min(wait)))
            },
        }
    }
    // Moltis probes the first compatible circuit if all are tripped.
    // Never probe a destination still inside an explicit Retry-After.
    if ready.is_empty() {
        ready.extend(probe);
    }
    if !ready.is_empty() {
        return Ok(ready);
    }
    if let Some(delay) = delay {
        return Err(ModelError::RateLimited {
            retry_after: Some(delay),
        }
        .into());
    }
    Err(incompatible.unwrap_or(Error::Provider(ModelError::NotSent)))
}

pub(super) struct Chain<'a> {
    stop: Stop<'a>,
    pub state: ChainState,
}

/// What earlier requests of this run leave to later ones.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ChainState {
    /// Read back from the log of the conversation.
    #[serde(skip)]
    pub origins: Origins,
    server: u8,
    rate: u8,
    backoff: u64,
    pub usage: Usage,
    // Reuse one destination's compacted prefix across its tool iterations.
    // Never forward its private summary to a different fallback.
    #[serde(skip)]
    pub compacted: Option<Arc<Compacted>>,
    flushed: bool,
}

impl ChainState {
    pub fn new(limits: &AgentLoopLimits) -> Self {
        Self {
            origins: Origins::default(),
            server: limits.max_server_retries,
            rate: limits.max_rate_limit_retries,
            backoff: 1000,
            usage: Usage::default(),
            compacted: None,
            flushed: false,
        }
    }

    pub fn is_consistent(&self, messages: usize, slots: usize) -> bool {
        self.origins.owners().all(|slot| slot < slots)
            && self
                .compacted
                .as_ref()
                .is_none_or(|cache| cache.destination < slots && cache.source_len <= messages)
    }

    /// Drop a private summary whose destination is no longer the same.
    pub fn retain_prefix(&mut self, same: impl Fn(usize) -> bool) {
        self.compacted = self
            .compacted
            .take()
            .filter(|cache| same(cache.destination));
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Compacted {
    destination: usize,
    source_len: usize,
    messages: Vec<ChatMessage>,
}

pub(super) struct Reply {
    pub provider: Arc<dyn LlmProvider>,
    pub response: CompletionResponse,
    pub identity: ProviderIdentity,
    pub tools: RequestTools,
}

impl<'a> Chain<'a> {
    pub fn check_stop(&self) -> Result<()> {
        check_stop(&self.stop)
    }

    pub fn new(stop: Stop<'a>, state: ChainState) -> Self {
        Self { stop, state }
    }

    pub fn invalidate_prefix(&mut self) {
        self.state.compacted = None;
    }

    fn history(&self, host: &dyn Host, turn: &Turn, slot: usize) -> Vec<ChatMessage> {
        let Some(compacted) = self
            .state
            .compacted
            .as_ref()
            .filter(|cache| cache.destination == slot)
        else {
            return self
                .state
                .origins
                .request(host, &turn.messages, slot)
                .into_owned();
        };
        let mut messages = compacted.messages.clone();
        if compacted.source_len == turn.messages.len() {
            return messages;
        }
        if self.state.origins.owns_suffix(compacted.source_len, slot) {
            messages.extend_from_slice(&turn.messages[compacted.source_len..]);
        } else {
            // Foreign tool IDs must be reassigned against all existing IDs.
            let history = self.state.origins.request(host, &turn.messages, slot);
            messages.extend_from_slice(&history[compacted.source_len..]);
        }
        messages
    }

    fn delay(&mut self, error: &ModelError) -> Option<u64> {
        if self.state.rate > 0
            && matches!(
                error,
                ModelError::RateLimited { .. } | ModelError::Http { status: 429 }
            )
        {
            self.state.rate -= 1;
            self.state.backoff = (self.state.backoff * 2).min(60_000);
            if let ModelError::RateLimited {
                retry_after: Some(delay),
            } = error
            {
                // Round up. A longer hint outlives this retry budget.
                if *delay > Duration::from_secs(60) {
                    return None;
                }
                return Some(delay.as_nanos().div_ceil(1_000_000).max(1) as u64);
            }
            return Some(self.state.backoff);
        }
        if self.state.server > 0 && matches!(error, ModelError::NotSent) {
            self.state.server -= 1;
            return Some(2000);
        }
        None
    }

    pub async fn request(
        &mut self,
        turn: &Turn,
        host: &dyn Host,
        registry: &Registry,
        strip: bool,
        allow_empty: bool,
    ) -> Result<Reply> {
        self.check_stop()?;
        let mut routes = routes(turn, host, registry, strip)?.into_iter();
        let mut last = None;
        while let Some(Route {
            slot,
            provider: p,
            destination,
        }) = routes.next()
        {
            let provider = p.as_ref();
            let id = &destination.identity;
            let mut tools = registry.request(turn, provider, strip)?;
            if slot != 0 {
                tools.controls.session_key = None;
            }
            let window = provider.context_window();
            let mut recovered = false;
            loop {
                self.check_stop()?;
                let mut messages = self.history(host, turn, slot);
                if tools.text {
                    let prompt = format!(
                        "To call a tool output a fenced ```tool_call block containing {{\"tool\":\"name\",\"arguments\":{{...}}}}. Available tools: {}",
                        serde_json::to_string(tools.schemas.as_ref())
                            .map_err(|_| Error::InvalidTools("invalid tool schema".into()))?
                    );
                    messages.insert(0, ChatMessage::system(prompt));
                }
                host.before_llm_call(id, &mut messages, &tools.schemas)
                    .await?;
                self.check_stop()?;
                // Other turns or a summary call can extend the cooldown
                // while a host hook or retry timer is pending.
                if let Err(error) = turn.circuits.check_hint(&destination, host.now()) {
                    last = Some(Error::Provider(error));
                    break;
                }
                if context::images(&messages)? && !provider.supports_vision() {
                    return Err(Error::VisionUnsupported);
                }
                let mut attempt = Attempt::new(host, provider, id.clone());
                let fits = context::budget(
                    &mut messages,
                    if tools.text {
                        &[]
                    } else {
                        &tools.schemas
                    },
                    window,
                    turn.compaction.threshold_percent,
                );
                let result = if fits {
                    let start = host.now();
                    let result = attempt
                        .request(
                            turn.delivery,
                            messages,
                            tools.wire(),
                            tools.controls.clone(),
                            &self.stop,
                        )
                        .await;
                    host.event(RunnerEvent::RequestTiming {
                        provider: attempt.identity.clone(),
                        elapsed: host.now().saturating_duration_since(start),
                        first_delta: attempt
                            .first_delta
                            .map(|at| at.saturating_duration_since(start)),
                        raw_events: attempt.raw_events,
                    });
                    result
                } else {
                    Err(ModelError::ContextLengthExceeded)
                };
                let error = match result {
                    Ok(response) => {
                        self.state.usage.saturating_add_assign(&response.usage);
                        if allow_empty
                            || !response.tool_calls.is_empty()
                            || response.text.as_ref().is_some_and(|s| !s.trim().is_empty())
                        {
                            turn.circuits.success(&destination, host.now());
                            self.state.origins.answered(turn.messages.len(), slot);
                            return Ok(Reply {
                                provider: p.clone(),
                                response,
                                identity: attempt.identity,
                                tools,
                            });
                        }
                        ModelError::EmptyStream
                    },
                    Err(error) => error,
                };
                if fits && !attempt.reported_failure() {
                    host.event(RunnerEvent::Attempt(ProviderAttemptEvent::Failed {
                        identity: attempt.identity,
                        error: error.clone(),
                    }));
                }
                if matches!(error, ModelError::Cancelled) {
                    self.check_stop()?;
                    return Err(Error::Cancelled);
                }
                if attempt.progress {
                    // A late hint can postpone future work. It cannot make
                    // an accepted request safe to replay.
                    if matches!(error, ModelError::RateLimited {
                        retry_after: Some(_)
                    }) {
                        turn.circuits.failure(&destination, host.now(), &error);
                    }
                    return Err(Error::Interrupted(error));
                }
                if matches!(error, ModelError::ContextLengthExceeded) && !recovered {
                    self.check_stop()?;
                    let original = self.state.origins.request(host, &turn.messages, slot);
                    let history = crate::compact::compact(
                        host,
                        turn,
                        p,
                        &original,
                        &self.stop,
                        &mut self.state.usage,
                        &mut self.state.flushed,
                    )
                    .await?;
                    host.event(RunnerEvent::Compacted);
                    self.state.compacted = Some(Arc::new(Compacted {
                        destination: slot,
                        source_len: turn.messages.len(),
                        messages: history,
                    }));
                    recovered = true;
                    continue;
                }
                if !can_route(&error) {
                    return Err(Error::request(error));
                }
                let hint = turn.circuits.failure(&destination, host.now(), &error);
                self.check_stop()?;
                if routes.as_slice().iter().any(|route| {
                    turn.circuits
                        .check_hint(&route.destination, host.now())
                        .is_ok()
                }) {
                    last = Some(Error::Provider(error));
                    break;
                }
                let Some(delay_ms) = self.delay(&error) else {
                    return Err(Error::Provider(error));
                };
                host.event(RunnerEvent::RetryingAfterError { error, delay_ms });
                self.check_stop()?;
                host.sleep(Duration::from_millis(delay_ms)).await;
                self.check_stop()?;
                if let Some(hint) = hint {
                    turn.circuits.waited(&destination, host.now(), hint);
                }
            }
        }
        Err(last.unwrap_or(Error::Provider(ModelError::NotSent)))
    }
}

pub(super) fn identity(provider: &dyn LlmProvider) -> ProviderIdentity {
    ProviderIdentity::new(provider.name(), provider.id())
}
