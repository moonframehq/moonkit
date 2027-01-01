//! The unit of failover is an unanswered chat turn. Moonkit's internal
//! provider chain selects afresh for each tool iteration. Bind each run to
//! one endpoint so a tool result never changes destination mid-turn.

mod auxiliary;

use {crate::protocol::ModelStatus, std::sync::atomic::Ordering};

use {
    super::session::State,
    crate::protocol::{MAX_FALLBACKS, Model, Snapshot},
    acp::v1 as wire,
    moonkit_harness::{Error, Turn, run},
    moonkit_llm::{ChatMessage, Error as Provider, ToolMode},
    serde::{Deserialize, Serialize},
    serde_json::json,
};

use super::{Duration, Host, Response, Session, host, out, providers};

pub(super) const CHANGED: &str =
    "The provider settings changed. Check the selected model and try again.";
const SETUP: &str = "Connect or select an available model in Settings > Models, then retry.";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Destination {
    choice: String,
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant: Option<providers::Grant>,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    alias: String,
    endpoint: String,
    model: String,
}

impl Destination {
    fn transfer_question(&self, previous: Option<&Self>) -> &'static str {
        if previous.is_some_and(|old| {
            (old.choice != self.choice || old.grant != self.grant)
                && old.endpoint == self.endpoint
                && old.model == self.model
        }) {
            return "Share this chat’s history with the current connection?\nThe endpoint and model are unchanged, but the account may be different.";
        }
        "Share this chat’s history with a new model?"
    }

    fn label(&self) -> String {
        format!("{} · {} ({})", self.endpoint, self.model, self.alias)
    }
}

/// Only these host failures have messages safe to show on the ACP channel.
#[derive(Debug, thiserror::Error)]
pub(super) enum Block {
    #[error("{CHANGED}")]
    Changed,
    #[error("{}", super::effects::UNCERTAIN)]
    Uncertain,
    #[error("{}", super::continuity::STORAGE)]
    Storage,
    #[error("{}", auxiliary::BLOCKED)]
    Auxiliary,
}

impl From<Block> for Error {
    fn from(reason: Block) -> Self {
        Self::HostBlocked(std::sync::Arc::new(reason))
    }
}

pub(super) struct Revision {
    profile: &'static str,
    policy: providers::Policy,
    aux: auxiliary::Choices,
}

impl Revision {
    pub(super) async fn check(&self) -> moonkit_harness::Result<()> {
        let profile = self.profile;
        let current = tokio::task::spawn_blocking(move || providers::policy(profile))
            .await
            .ok()
            .and_then(Result::ok);
        if current == Some(self.policy) {
            return Ok(());
        }
        Err(Block::Changed.into())
    }
}

fn find<'a>(snapshot: &'a Snapshot, choice: &str) -> Option<(Destination, &'a Model)> {
    let mut matched = snapshot
        .providers
        .iter()
        .filter(|p| p.ready && p.enabled)
        .flat_map(|p| p.models.iter().map(move |m| (p, m)))
        .filter(|(_, m)| m.choice == choice && m.enabled && m.status != ModelStatus::Unsupported);
    let (p, m) = matched.next()?;
    if matched.next().is_some() || choice.is_empty() {
        return None;
    }
    Some((
        Destination {
            choice: choice.into(),
            provider: p.id.clone(),
            grant: None,
            kind: p.kind.clone(),
            alias: p.alias.clone(),
            endpoint: p.endpoint.clone(),
            model: m.id.clone(),
        },
        m,
    ))
}

fn route(snapshot: &Snapshot, primary: Option<&str>) -> Option<Vec<Destination>> {
    let choice = primary.or(snapshot.default_choice.as_deref())?;
    let (first, model) = find(snapshot, choice)?;
    let mut result = vec![first];
    let choices = &model.tuning.fallbacks;
    if choices.is_empty() {
        return Some(result);
    }
    let usable = |m: &Model| m.status.routable();
    if !snapshot.supports_routing
        || choices.len() > MAX_FALLBACKS
        || !usable(model)
        || result[0].kind == "local-llm"
    {
        return None;
    }
    for id in choices {
        let (next, model) = find(snapshot, id)?;
        if !usable(model) || next.kind == "local-llm" || result.contains(&next) {
            return None;
        }
        result.push(next);
    }
    Some(result)
}

// Legacy records carry the opaque choice and last approved route. Never
// infer the owner of old history from the current default or display label.
pub(super) fn restore_origin(state: &mut State) {
    if state.history_origin.is_none() && state.has_history() {
        state.history_origin = state
            .route
            .iter()
            .find(|d| Some(&d.choice) == state.history_choice.as_ref())
            .cloned();
        if state.history_origin.is_none() {
            state.route.clear();
        }
    }
}

async fn authorize(
    session: &mut Session,
    host: &Host<'_>,
) -> Result<Vec<Destination>, wire::Error> {
    let profile = session.profile;
    let approval = tokio::task::spawn_blocking(move || providers::approval(profile))
        .await
        .map_err(|_| out::failure(SETUP))?
        .map_err(|_| out::failure(SETUP))?;
    let snapshot = &approval.snapshot;
    let Some(mut destinations) = route(snapshot, session.state.choice.as_deref()) else {
        host.options(&session.options(snapshot));
        return Err(out::failure(SETUP));
    };
    for destination in &mut destinations {
        destination.grant = approval.grant(&destination.provider);
    }
    let revision = Revision {
        profile: session.profile,
        policy: approval.policy(),
        aux: auxiliary::Choices::from_snapshot(snapshot, &destinations[0]),
    };
    let route_changed = destinations != session.state.route;
    if route_changed {
        let transfer = session.state.has_history()
            && session.state.history_origin.as_ref() != destinations.first();
        if transfer || destinations.len() > 1 {
            let mut question = if transfer {
                destinations[0]
                    .transfer_question(session.state.history_origin.as_ref())
                    .to_owned()
            } else {
                "Allow fallbacks for this chat?".to_owned()
            };
            if transfer && let Some(previous) = &session.state.history_origin {
                question.push_str(&format!("\nPrevious · {}", previous.label()));
            }
            question.push_str(&format!("\nConversation history, attachments and tool data may be sent to the listed destinations.\nPrimary · {}",destinations[0].label()));
            for (index, destination) in destinations.iter().enumerate().skip(1) {
                question.push_str(&format!("\nFallback {index} · {}", destination.label()));
            }
            if !host.confirm_scope(question, host::ConsentScope::Chat).await {
                return Err(out::failure(
                    "The destinations were not approved. No prompt was sent.",
                ));
            }
        }
        revision.check().await.map_err(failure)?;
        let mut candidate = session.state.clone();
        candidate.choice = Some(destinations[0].choice.clone());
        candidate.route = destinations.clone();
        session.save(candidate).await?;
    }
    // A picker action already returns the updated options. Ordinary turns
    // still read the current snapshot and revalidate credentials, but need
    // no second inventory read or duplicate config notification.
    let settings_changed = session.circuit_revision != Some(revision.policy);
    if settings_changed || route_changed {
        host.options(&session.options(snapshot));
    }
    if settings_changed {
        session.circuits = Default::default();
        session.circuit_revision = Some(revision.policy);
    }
    host.revision
        .set(std::sync::Arc::new(revision))
        .map_err(|_| wire::Error::internal_error())?;
    Ok(destinations)
}

// Vision consent only covers the current prompt. Never re-submit historical
// images to a second model, including when switching to a text-only fallback.
fn text_history(message: &ChatMessage) -> ChatMessage {
    use moonkit_llm::{ContentPart, UserContent};
    let ChatMessage::User {
        content: UserContent::Multimodal(parts),
        name,
    } = message
    else {
        return message.clone();
    };
    let mut text = String::new();
    for part in parts {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(match part {
            ContentPart::Text(value) => value,
            ContentPart::Image { .. } => "[Earlier image omitted for this text-only model]",
        });
    }
    ChatMessage::User {
        content: UserContent::Text(text),
        name: name.clone(),
    }
}

// The shared runner strips reasoning, tool metadata and provider wire IDs.
// Sheprd also has private notes embedded in earlier user messages.
fn portable(messages: &mut [ChatMessage]) {
    moonkit_harness::portable_history(messages);
    super::continuity::strip_notes(messages);
}

#[allow(
    clippy::wildcard_enum_match_arm,
    reason = "Never expose unclassified provider errors to clients"
)]
fn failure(error: Error) -> wire::Error {
    let interrupted = matches!(
        error,
        Error::Timeout
            | Error::Interrupted(_)
            | Error::Provider(Provider::DeliveryUnknown | Provider::ContextLengthInterrupted)
    );
    let failure = out::failure(match error {
        Error::HostBlocked(reason) => {
            if let Some(block) = reason.downcast_ref::<Block>() {
                return out::failure(block.to_string());
            }
            CHANGED
        },
        Error::Blocked(_) => CHANGED,
        Error::Provider(Provider::Authentication | Provider::PermissionDenied) => {
            "Sign in again in Settings > Models."
        },
        Error::Provider(Provider::QuotaExceeded | Provider::RateLimited { .. }) => {
            "The provider has reached its usage limit."
        },
        Error::Interrupted(
            Provider::ContextLengthExceeded | Provider::ContextLengthInterrupted,
        )
        | Error::Provider(Provider::ContextLengthInterrupted) => {
            "The model reached its context limit. The reply is incomplete. Shorten the conversation, ask for a shorter answer or choose a model with a larger context window."
        },
        Error::Provider(Provider::ContextLengthExceeded) => {
            "The prompt and chat history exceed the model’s context window. Shorten the prompt, start a new chat, or choose a model with a larger context window."
        },
        Error::Provider(Provider::NotSent) => {
            "Could not reach the model. Check your connection and the endpoint in Settings."
        },
        Error::Interrupted(_) | Error::Provider(Provider::DeliveryUnknown) => {
            "The model response was interrupted. The provider may have processed this request. Sending it again could incur another charge."
        },
        Error::IterationLimit(_) => "The tool iteration limit was reached.",
        Error::Timeout => "The turn timed out.",
        Error::VisionUnsupported => "The selected model does not support images.",
        _ => "Lumen could not complete the turn. Check the model and connection in Settings.",
    });
    if interrupted {
        return failure.data(json!({"sheprd_moltis_interrupted": true}));
    }
    failure
}

pub(super) async fn complete(
    session: &mut Session,
    mut message: ChatMessage,
    host: &Host<'_>,
) -> Response {
    // Recovery is independent of destination consent and must precede
    // provider resolution, auxiliary requests and any new tool use.
    session.effects.review(host).await?;
    if session.resumed && !session.state.has_history() {
        super::continuity::omit_start_memory(&mut message);
    }
    // An older helper drops unknown fields when rewriting the record.
    // Give legacy sessions a generation too so any stale journal becomes
    // inert after such a downgrade.
    if session.state.checkpoint.is_none() {
        let mut candidate = session.state.clone();
        candidate.checkpoint = Some(uuid::Uuid::new_v4().to_string());
        session.save(candidate).await?;
    }
    host.journal
        .start(
            &session.path,
            &session.id,
            session.state.checkpoint.clone(),
            Some(message.clone()),
        )
        .await?;
    let destinations = match authorize(session, host).await {
        Ok(destinations) => destinations,
        Err(error) => {
            if host.journal.discard(&session.path).is_err() {
                host.warning("Could not clear the unsent prompt from private storage.");
            }
            return Err(error);
        },
    };
    let mut mode = session.state.mode;
    let mut extra_usage = moonkit_llm::Usage::default();
    let routed = destinations.len() > 1;
    for (index, destination) in destinations.iter().enumerate() {
        let revision = host
            .revision
            .get()
            .ok_or_else(wire::Error::internal_error)?;
        let resolved = providers::resolve(session.profile, &destination.choice, revision.policy)
            .await
            .map_err(|error| {
                if matches!(error, providers::Error::Stale) {
                    failure(Block::Changed.into())
                } else {
                    out::failure(SETUP)
                }
            })?;
        if resolved.provider.name() != destination.provider
            || resolved.model != destination.model
            || resolved.provider.id() != destination.model
            || resolved.choice != destination.choice
        {
            return Err(out::failure(CHANGED));
        }
        *host
            .destination
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = destination.label();
        let mut provider = resolved.provider;
        let effort = session.state.effort.filter(|_| index == 0);
        if let Some(effort) = effort {
            provider = provider.with_reasoning_effort(effort).ok_or_else(|| {
                out::failure("This model cannot change reasoning level. Choose Default.")
            })?;
        }
        if index == 0 && provider.tool_mode() == Some(ToolMode::Off) {
            mode = ToolMode::Off;
        }
        if index != 0 {
            host.notice(format!("Trying fallback {index} · {}", destination.label()));
        }
        let vision = provider.supports_vision();
        let mut messages = if vision {
            session.state.history.as_ref().clone()
        } else {
            session.state.history.iter().map(text_history).collect()
        };
        let scope = provider.history_scope();
        if session.state.history_origin.as_ref() != Some(destination)
            || session.state.history_scope != scope
        {
            portable(&mut messages);
        }
        host.continuation
            .begin(session, destination.clone(), &destination.choice, scope);
        let mut current = message.clone();
        if !vision {
            auxiliary::vision(host, &mut current, &mut extra_usage).await?;
        }
        messages.push(current);
        let mut turn = Turn::new(provider, messages);
        turn.circuits = session.circuits.clone();
        if let Some(summary) = host.revision.get().and_then(|r| r.aux.summary.as_ref()) {
            turn.compaction.mode = moonkit_llm::CompactionMode::LlmReplace;
            turn.compaction.summary_model = Some(summary.choice.clone());
        }
        turn.tool_mode = mode;
        if mode != ToolMode::Off && turn.provider.tool_mode() != Some(ToolMode::Off) {
            if index == 0 {
                host.connect(session).await;
            }
            host.bind_jobs(&destination.choice, turn.provider.clone());
            turn.tools = host.schemas();
        }
        if routed {
            // Don't retry a routed request after a tool may have run.
            turn.limits.max_rate_limit_retries = 0;
            turn.limits.max_server_retries = 0;
        }
        turn.limits.timeout = Some(Duration::from_secs(900));
        turn.limits.tool_timeout = Some(Duration::from_secs(180));
        host.context_window(turn.provider.context_window());
        let result = match run(turn, host).await {
            Ok(result) => result,
            Err(error)
                if index + 1 < destinations.len()
                    && !session.effects.pending()
                    && !host.answered.load(Ordering::Relaxed)
                    && error.allows_fallback() =>
            {
                host.notice(format!("Could not use {}", destination.label()));
                continue;
            },
            Err(error) => {
                if routed {
                    host.notice(format!("Stopped at {}", destination.label()));
                }
                return Err(failure(error));
            },
        };
        if result.provider.provider != destination.provider
            || result.provider.model != destination.model
        {
            return Err(out::failure(CHANGED));
        }
        if routed {
            host.notice(format!(
                "Answered by {}{}",
                if index == 0 {
                    ""
                } else {
                    "fallback · "
                },
                destination.label()
            ));
        }
        let first = !session.state.has_history();
        if session.effects.pending() {
            return Err(out::failure(super::effects::UNCERTAIN));
        }
        if !first {
            host.prepare_end();
        }
        host.continuation.commit(session, result.messages).await?;
        if host.journal.after_commit(&session.path).is_err() {
            host.warning("Could not remove an obsolete interrupted reply from private storage.");
        }
        extra_usage.saturating_add_assign(&result.usage);
        let mut answer = json!({"stopReason":"end_turn","usage":host::usage(&extra_usage),
            "_meta":{"sheprd.provider":result.provider.provider,"sheprd.model":result.provider.model,
            "sheprd.choice":destination.choice,"sheprd.fallback":index!=0,
            "sheprd.reasoning":effort.or(resolved.reasoning)}});
        if first {
            // Only the optional title can still be cancelled after publication.
            let _ = host.committed.set(answer.clone());
            if let Some(title) = auxiliary::title(host, &result.text, &mut extra_usage).await {
                let mut candidate = session.state.clone();
                candidate.title = Some(title.clone());
                if session.save(candidate).await.is_ok() {
                    host.title(title);
                } else {
                    host.notice("Could not save the suggested title.");
                }
            }
            answer["usage"] = json!(host::usage(&extra_usage));
        }
        return Ok(answer);
    }
    Err(out::failure(SETUP))
}

#[cfg(test)]
mod tests;
