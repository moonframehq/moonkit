//! Portable compaction. Keep the live turn, system messages and whole
//! assistant/tool groups. A summary request is never a tool-capable turn.

use {
    crate::{
        Error, Host, Result, RunnerEvent, Turn, context,
        cooldown::Destination,
        deterministic,
        response_sanitizer::clean_response,
        runner::{Stop, check_stop},
    },
    moonkit_llm::{
        ChatMessage, CompactionConfig, CompactionMode, Error as ModelError, LlmProvider, Usage,
        UserContent,
    },
};

const STRUCTURED_TEMPLATE: &str = "\
## Goal
[What the user is trying to accomplish]

## Constraints & Preferences
[User preferences, coding style, constraints, important decisions]

## Progress
### Done
[Completed work — include specific file paths, commands run, results obtained]
### In Progress
[Work currently underway]
### Blocked
[Any blockers or issues encountered]

## Key Decisions
[Important technical decisions and why they were made]

## Relevant Files
[Files read, modified, or created — with brief note on each]

## Next Steps
[What needs to happen next to continue the work]

## Critical Context
[Any specific values, error messages, configuration details, or data that would be lost without explicit preservation]";

/// System-message instructions that frame the structured summary call.
const STRUCTURED_SYSTEM_INSTRUCTIONS: &str = "\
You are a conversation summarizer. The messages that follow are an agentic \
coding session you must summarize. Your summary must capture: active tasks \
and their current status (in-progress, blocked, pending); batch operation \
progress; the last thing the user asked for and what was being done about \
it; decisions made and their rationale; TODOs, open questions, and \
constraints; any commitments or follow-ups promised. Prioritize recent \
context over older history. Preserve all opaque identifiers exactly as \
written unless sensitive. Omit credentials and secrets. After the conversation, \
you will receive a final instruction telling you which template to fill in.";

/// User-message instructions for the first compaction of a session.
fn first_compaction_instructions() -> String {
    format!(
        "Produce a structured handoff summary for a later assistant that will \
         continue this conversation after the earlier turns above are compacted. \
         Use this exact structure, filling every section (write \"(none)\" if a \
         section has nothing to report):\n\n{STRUCTURED_TEMPLATE}\n\n\
         Target roughly 800 tokens. Be specific — include file paths, command \
         outputs, error messages, and concrete values rather than vague \
         descriptions. Write only the summary body. Do not include any preamble \
         or prefix."
    )
}

/// User-message instructions for iterative re-compaction (a previous
/// summary exists in the first message of the history).
fn iterative_instructions(previous_summary: &str) -> String {
    format!(
        "You are updating a previous compaction summary. The first message in \
         the conversation above is a previous compaction's structured summary; \
         the remaining messages are new turns that need to be incorporated.\n\n\
         PREVIOUS SUMMARY:\n{previous_summary}\n\n\
         Update the summary using this exact structure. PRESERVE all existing \
         information that is still relevant. ADD new progress. Move items from \
         \"In Progress\" to \"Done\" when completed. Remove information only \
         if it is clearly obsolete.\n\n{STRUCTURED_TEMPLATE}\n\n\
         Target roughly 800 tokens. Be specific — include file paths, command \
         outputs, error messages, and concrete values. Write only the summary \
         body. Do not include any preamble or prefix."
    )
}

fn bounds(messages: &[ChatMessage], config: &CompactionConfig, window: u32) -> (usize, usize) {
    let mut head = messages
        .iter()
        .take_while(|m| matches!(m, ChatMessage::System { .. }))
        .count();
    let live = messages
        .iter()
        .rposition(|m| matches!(m, ChatMessage::User { .. }))
        .unwrap_or(0);
    if matches!(
        config.mode,
        CompactionMode::Deterministic | CompactionMode::LlmReplace
    ) {
        return (head, live);
    }
    head = head.max(config.protect_head as usize).min(messages.len());
    while matches!(messages.get(head), Some(ChatMessage::Tool { .. })) {
        head += 1;
    }
    let budget = f64::from(window)
        * f64::from(config.threshold_percent.clamp(0.1, 0.95))
        * f64::from(config.tail_budget_ratio.clamp(0.05, 0.8));
    let mut remaining = budget.round() as usize;
    let mut tail = messages.len();
    for (index, message) in messages.iter().enumerate().rev() {
        let cost = context::estimate_message_tokens(message);
        if index < live
            && messages.len() - index > config.protect_tail_min as usize
            && cost > remaining
        {
            break;
        }
        remaining = remaining.saturating_sub(cost);
        tail = index;
    }
    while tail > 0 && matches!(messages.get(tail), Some(ChatMessage::Tool { .. })) {
        tail -= 1;
    }
    (head, tail)
}

fn extracted(middle: &[ChatMessage]) -> Result<String> {
    let values: Vec<_> = middle.iter().map(ChatMessage::to_openai_value).collect();
    let raw = deterministic::compute_compaction_summary(&values)
        .ok_or(ModelError::ContextLengthExceeded)?;
    Ok(deterministic::get_compact_continuation_message(
        &deterministic::compress_summary(&raw),
        true,
    ))
}

// A separate summary destination receives the conversation content, never
// the original provider's hidden reasoning, signatures, IDs or image bytes.
fn portable(messages: &mut [ChatMessage]) {
    crate::portable_history(messages);
    for message in messages {
        if let ChatMessage::User {
            content: UserContent::Multimodal(parts),
            ..
        } = message
        {
            for part in parts {
                if matches!(part, moonkit_llm::ContentPart::Image { .. }) {
                    *part = moonkit_llm::ContentPart::Text("[image omitted]".into());
                }
            }
        }
    }
}

async fn summarize(
    host: &dyn Host,
    provider: &dyn LlmProvider,
    circuits: &crate::CircuitBreakers,
    stop: &Stop<'_>,
    middle: &[ChatMessage],
    config: &CompactionConfig,
    usage: &mut Usage,
) -> Result<String> {
    let destination = Destination::new(provider);
    let id = &destination.identity;
    let mut messages = vec![ChatMessage::system(STRUCTURED_SYSTEM_INSTRUCTIONS)];
    messages.extend_from_slice(middle);
    let instruction = if config.mode == CompactionMode::Structured {
        let previous = middle.iter().rev().find_map(|msg| {
            if let ChatMessage::User {
                content: UserContent::Text(text),
                ..
            } = msg
            {
                return text.strip_prefix("[Conversation Summary]\n\n");
            }
            None
        });
        previous.map_or_else(first_compaction_instructions, iterative_instructions)
    } else {
        "Summarize the conversation above. Output only the summary, no preamble.".into()
    };
    messages.push(ChatMessage::user(instruction));
    host.before_llm_call(id, &mut messages, &[]).await?;
    check_stop(stop)?;
    circuits.check_hint(&destination, host.now())?;
    if context::images(&messages)? && !provider.supports_vision() {
        return Err(Error::VisionUnsupported);
    }
    context::compact_tool_results_oldest_first_in_place(&mut messages, usize::MAX);
    let mut attempt = crate::streaming::Attempt::new(host, provider, id.clone());
    let response = attempt
        .complete(&messages, &[], &Default::default())
        .await
        .map_err(|error| {
            if crate::error::can_route(&error) {
                circuits.failure(&destination, host.now(), &error);
            }
            Error::request(error)
        })?;
    circuits.success(&destination, host.now());
    usage.saturating_add_assign(&response.usage);
    host.event(RunnerEvent::Usage {
        provider: id.clone(),
        usage: response.usage.clone(),
    });
    host.after_llm_call(id, &response).await?;
    let mut text = clean_response(response.text.as_deref().unwrap_or_default());
    if text.is_empty() || !response.tool_calls.is_empty() {
        return Err(Error::Interrupted(ModelError::EmptyStream));
    }
    if config.max_summary_tokens > 0 {
        let cap = (config.max_summary_tokens as usize)
            .saturating_mul(4)
            .min(text.len());
        text.truncate(text.floor_char_boundary(cap));
    }
    Ok(text)
}

pub(super) async fn compact(
    host: &dyn Host,
    turn: &Turn,
    provider: &std::sync::Arc<dyn LlmProvider>,
    original: &[ChatMessage],
    stop: &Stop<'_>,
    usage: &mut Usage,
    flushed: &mut bool,
) -> Result<Vec<ChatMessage>> {
    let window = provider.context_window();
    let id = &crate::chain::identity(provider.as_ref());
    host.before_compaction(id, original).await?;
    check_stop(stop)?;
    if !*flushed && let Some(writer) = host.memory_writer(id) {
        *flushed = true;
        crate::memory::flush(host, writer, provider.clone(), turn, original, usage).await?;
    }
    check_stop(stop)?;
    if let Some(messages) = host.compact(original, window).await? {
        if messages.is_empty() {
            return Err(ModelError::ContextLengthExceeded.into());
        }
        return Ok(messages);
    }
    let config = &turn.compaction;
    let (head, tail) = bounds(original, config, window);
    if head >= tail {
        let mut kept = original.to_vec();
        if context::compact_tool_results_oldest_first_in_place(&mut kept, usize::MAX) > 0 {
            return Ok(kept);
        }
        return Err(ModelError::ContextLengthExceeded.into());
    }
    let mut kept = original[..head].to_vec();
    let mut middle = Vec::new();
    for message in &original[head..tail] {
        if matches!(message, ChatMessage::System { .. }) {
            kept.push(message.clone());
            continue;
        }
        middle.push(message.clone());
    }
    let omitted = middle.len();
    let marker = || format!("[{omitted} earlier messages omitted to fit context]");
    let summary = match config.mode {
        CompactionMode::Deterministic => extracted(&middle)?,
        CompactionMode::RecencyPreserving => marker(),
        CompactionMode::Structured | CompactionMode::LlmReplace => {
            let selected = host
                .summary_provider(id, config.summary_model.as_deref())
                .await?;
            if selected.is_some() {
                portable(&mut middle);
                host.strip_notes(&mut middle);
            }
            let provider = selected.as_ref().unwrap_or(provider);
            check_stop(stop)?;
            match summarize(
                host,
                provider.as_ref(),
                &turn.circuits,
                stop,
                &middle,
                config,
                usage,
            )
            .await
            {
                Ok(summary) => summary,
                Err(Error::Provider(ModelError::Cancelled)) => return Err(Error::Cancelled),
                Err(Error::Provider(error)) if crate::error::ambiguous(&error) => {
                    return Err(Error::Interrupted(error));
                },
                Err(Error::Provider(_)) if config.mode == CompactionMode::Structured => marker(),
                Err(error) => return Err(error),
            }
        },
    };
    kept.push(ChatMessage::user(format!(
        "[Conversation Summary]\n\n{summary}"
    )));
    kept.extend_from_slice(&original[tail..]);
    let frontier = kept
        .len()
        .saturating_sub((config.protect_tail_min as usize).saturating_mul(3));
    for message in &mut kept[..frontier] {
        if let ChatMessage::Tool { content, .. } = message
            && content.len() > config.tool_prune_char_threshold as usize
        {
            *content = context::TOOL_RESULT_COMPACTION_PLACEHOLDER.into();
        }
    }
    Ok(kept)
}
