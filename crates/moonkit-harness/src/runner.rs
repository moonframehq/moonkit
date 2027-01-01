use std::{collections::HashSet, future::pending};

use {
    futures::future::{BoxFuture, Either, FutureExt, Shared, select},
    moonkit_llm::{ChatMessage, Error as ModelError, ToolRegistryMode},
};

use crate::{
    AgentRunResult, Error, Host, Result, RunnerEvent, ToolAudience, ToolCatalog, Turn,
    chain::{Chain, Reply},
    child::{Parent, Scope},
    context,
    helpers::*,
    registry::Registry,
    response_sanitizer::{clean_response, recover_tool_calls_from_content},
    tool_loop_detector::ToolLoopDetector,
    tool_parsing::{looks_like_failed_tool_call, parse_tool_calls_from_text},
    tools,
};

// Recheck the same cancellation future before dispatch. A host hook can
// cancel during an immediately-ready attempt without yielding to select.
pub(super) type Stop<'a> = Shared<BoxFuture<'a, Error>>;
pub(super) fn check_stop(stop: &Stop<'_>) -> Result<()> {
    match stop.clone().now_or_never() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Run one complete turn. Cancellation drops all in-flight work. Every
/// returned result has exactly one corresponding Finished event.
pub async fn run(turn: Turn, host: &dyn Host) -> Result<AgentRunResult> {
    let scope = host.delegation().map(|config| Scope::root(host, config));
    run_scoped(turn, host, scope.as_ref()).await
}

/// Run with a fresh lazy registry, filtered by audience and
/// `turn.controls.active_tools`. Leave [Turn::tools] empty. An empty
/// effective subset also disables discovery. Activated tools become
/// visible in later iterations only. Approval remains mandatory.
pub async fn run_lazy(
    mut turn: Turn,
    host: &dyn Host,
    catalog: &ToolCatalog,
    audience: ToolAudience,
) -> Result<AgentRunResult> {
    turn.registry_mode = ToolRegistryMode::Lazy;
    let scope = host.delegation().map(|config| Scope::root(host, config));
    launch(turn, host, scope.as_ref(), Some((catalog, audience))).await
}

pub(super) fn run_scoped<'a>(
    turn: Turn,
    host: &'a dyn Host,
    scope: Option<&'a Scope<'a>>,
) -> BoxFuture<'a, Result<AgentRunResult>> {
    launch(turn, host, scope, None)
}

fn launch<'a>(
    turn: Turn,
    host: &'a dyn Host,
    scope: Option<&'a Scope<'a>>,
    catalog: Option<(&'a ToolCatalog, ToolAudience)>,
) -> BoxFuture<'a, Result<AgentRunResult>> {
    Box::pin(async move {
        let timeout = turn.limits.timeout;
        let deadline = async {
            if let Some(timeout) = timeout {
                host.sleep(timeout).await;
            } else {
                pending::<()>().await;
            }
        };
        let stop = select(host.cancelled(), Box::pin(deadline))
            .map(|reason| match reason {
                Either::Left(_) => Error::Cancelled,
                Either::Right(_) => Error::Timeout,
            })
            .boxed()
            .shared();
        let result = match select(
            stop.clone(),
            Box::pin(run_loop(turn, host, scope, stop, catalog)),
        )
        .await
        {
            Either::Left((error, _)) => Err(error),
            Either::Right((result, _)) => result,
        };
        host.event(RunnerEvent::Finished(
            result.as_ref().map(|_| ()).map_err(Clone::clone),
        ));
        result
    })
}

async fn run_loop(
    mut turn: Turn,
    host: &dyn Host,
    scope: Option<&Scope<'_>>,
    stop: Stop<'_>,
    catalog: Option<(&ToolCatalog, ToolAudience)>,
) -> Result<AgentRunResult> {
    let mut registry = Registry::new(&mut turn, catalog)?;
    let mut chain = Chain::new(&turn, stop.clone());
    let mut detector = ToolLoopDetector::new(turn.limits.loop_detector_window, true);
    let max_iterations = match turn.registry_mode {
        ToolRegistryMode::Full => turn.limits.max_iterations,
        ToolRegistryMode::Lazy => turn.limits.max_iterations.saturating_mul(3),
    };
    let mut total = 0;
    let mut nudges = 0;
    let mut malformed = false;
    let mut empty_name = false;
    let mut strip = false;
    let mut last_answer = String::new();
    let mut seen = HashSet::new();
    let mut last_image = None;
    host.before_agent_start(&mut turn.messages).await?;
    chain.check_stop()?;
    registry.prepare(&turn, host).await?;
    let history = turn.messages.len().saturating_sub(1);
    let omitted = context::trim_images(&mut turn.messages, history)?;
    for iterations in 1..=max_iterations {
        host.event(RunnerEvent::Iteration(iterations));
        host.event(RunnerEvent::Thinking);
        let can_continue = total > 0
            && total >= turn.limits.auto_continue_min_tool_calls
            && nudges < turn.limits.max_auto_continues
            && iterations < max_iterations;
        let reply = chain
            .request(
                &turn,
                host,
                &registry,
                strip,
                can_continue || !last_answer.is_empty(),
            )
            .await;
        host.event(RunnerEvent::ThinkingDone);
        let Reply {
            provider,
            mut response,
            identity,
            tools,
        } = reply?;
        chain.check_stop()?;
        if strip {
            detector.clear_strip_tools();
        }
        strip = false;
        if tools.text
            && response.tool_calls.is_empty()
            && let Some(text) = &response.text
        {
            let (mut calls, mut remaining) = parse_tool_calls_from_text(text);
            if calls.is_empty() {
                let (cleaned, recovered) = recover_tool_calls_from_content(text);
                if !recovered.is_empty() {
                    calls = recovered;
                    remaining = Some(cleaned);
                }
            }
            // Text-mode calls arrive as ordinary text on the wire. Apply
            // the same batch bound before approval or tool side effects.
            if calls.len() > crate::streaming::MAX_TOOL_CALLS {
                return Err(Error::Interrupted(ModelError::Protocol(
                    "too many text tool calls".into(),
                )));
            }
            // Text-mode IDs are generated locally. Avoid collisions with a
            // persisted call after a worker restart.
            for call in &mut calls {
                while turn.messages.iter().any(
                    |m| matches!(m,ChatMessage::Tool{tool_call_id,..} if tool_call_id==&call.id),
                ) {
                    call.id = crate::tool_parsing::new_synthetic_tool_call_id("text");
                }
            }
            response.text = remaining;
            response.tool_calls = calls;
        }
        moonkit_llm::normalize_tool_call_arguments_from_schemas(
            &mut response.tool_calls,
            &tools.schemas,
        );
        if iterations == 1
            && response.tool_calls.is_empty()
            && tools.find("exec").is_some()
            && let Some(ChatMessage::User {
                content: moonkit_llm::UserContent::Text(text),
                ..
            }) = turn.messages.last()
            && let Some(command) = explicit_shell_command(text)
        {
            response.tool_calls.push(moonkit_llm::ToolCall {
                id: crate::tool_parsing::new_synthetic_tool_call_id("forced"),
                name: "exec".into(),
                arguments: serde_json::json!({"command":command}),
                argument_diagnostic: None,
                metadata: None,
            });
        }
        host.after_llm_call(&identity, &response).await?;
        chain.check_stop()?;
        if tools.text
            && response.tool_calls.is_empty()
            && !malformed
            && looks_like_failed_tool_call(&response.text)
        {
            malformed = true;
            turn.messages.push(ChatMessage::from(&response));
            turn.messages
                .push(ChatMessage::user(MALFORMED_TOOL_RETRY_PROMPT));
            continue;
        }
        if !empty_name
            && let Some(call) = find_empty_tool_name_call(&response.tool_calls)
            && !has_named_tool_call(&response.tool_calls)
        {
            empty_name = true;
            turn.messages
                .push(ChatMessage::user(empty_tool_name_retry_prompt(call)));
            continue;
        }
        let mut text = clean_response(response.text.as_deref().unwrap_or_default());
        if response.tool_calls.is_empty() {
            if can_continue && !is_substantive_answer_text(&text) {
                nudges += 1;
                host.event(RunnerEvent::AutoContinue {
                    iteration: iterations,
                    max_iterations,
                });
                if !text.is_empty() {
                    turn.messages.push(ChatMessage::from(&response));
                }
                turn.messages.push(ChatMessage::user(AUTO_CONTINUE_NUDGE));
                continue;
            }
            if text.is_empty() {
                text = last_answer;
            }
            if text.is_empty() {
                return Err(Error::Interrupted(ModelError::EmptyStream));
            }
            response.text = Some(text.clone());
            turn.messages.push(ChatMessage::from(&response));
            host.event(RunnerEvent::FinalText(text.clone()));
            omitted.restore(&mut turn.messages);
            chain
                .origins
                .prepare(&mut turn.messages, chain.origins.current());
            if let Some(scope) = scope {
                scope.include_usage(&mut chain.usage);
            }
            let result = AgentRunResult {
                text,
                messages: turn.messages,
                provider: identity,
                iterations,
                tool_calls_made: total,
                usage: chain.usage,
                request_usage: response.usage,
            };
            host.agent_end(&result).await;
            return Ok(result);
        }
        if response.tool_calls.iter().any(|c| {
            c.id.trim().is_empty()
                || scope.is_some_and(|s| s.reserved(&c.id))
                || !seen.insert(c.id.clone())
        }) {
            return Err(ModelError::Protocol("missing or duplicate tool call id".into()).into());
        }
        if !text.is_empty() {
            last_answer.clone_from(&text);
            host.event(RunnerEvent::ProgressText(
                response.text.clone().unwrap_or_default(),
            ));
        }
        total += response.tool_calls.len();
        if scope.is_some_and(|s| s.over_budget(total)) {
            return Err(Error::Blocked("Child tool limit reached".into()));
        }
        let replies = tools::batch(
            host,
            &mut registry,
            &tools,
            &Parent {
                scope,
                turn: &turn,
                active: &provider,
                identity: &identity,
            },
            &mut response.tool_calls,
            &mut detector,
            &stop,
        )
        .await?;
        chain.check_stop()?;
        turn.messages.push(ChatMessage::from(&response));
        if replies.len() > response.tool_calls.len() {
            if let Some(previous) = last_image {
                chain.invalidate_prefix();
                turn.messages.remove(previous);
                chain.origins.remove(previous);
            }
            last_image = Some(turn.messages.len() + response.tool_calls.len());
        }
        turn.messages.extend(replies);
        strip = tools::intervene(&mut detector, host, &mut turn.messages);
        for guidance in host.steer().await {
            turn.messages.push(ChatMessage::user(guidance));
        }
        let mut snapshot = chain.origins.view(&turn.messages, chain.origins.current());
        omitted.restore_snapshot(&mut snapshot);
        host.checkpoint(&snapshot).await?;
    }
    Err(Error::IterationLimit(max_iterations))
}
