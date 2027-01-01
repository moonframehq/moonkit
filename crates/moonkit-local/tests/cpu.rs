#![cfg(feature = "gguf")]
mod support;
use {
    futures_util::StreamExt,
    moonkit_llm::{ChatMessage, Error, LlmProvider, StreamEvent},
    moonkit_local::{Backend, LocalLlmConfig, LocalLlmProvider},
    serde_json::json,
};

fn settings(path: &std::path::Path) -> LocalLlmConfig {
    let mut config = LocalLlmConfig::new("synthetic", path, Backend::Gguf);
    config.temperature = 0.;
    config
}

#[tokio::test]
async fn cpu_decodes_multiple_batches_and_streams_before_done() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    support::model(&path, &["A", "B"], false).unwrap();
    let model = LocalLlmProvider::from_config(settings(&path))
        .await
        .unwrap();
    assert_eq!(model.context_window(), 2048);
    assert!(model.model_size_bytes() > 0);
    let prompt = vec![ChatMessage::user("z".repeat(650))];
    let mut stream = model.stream(prompt.clone());
    for expected in ["A", "B"] {
        let event = stream.next().await;
        assert!(
            matches!(&event,Some(StreamEvent::Delta(s)) if s==expected),
            "{event:?}"
        );
    }
    let Some(StreamEvent::Done(usage)) = stream.next().await else {
        panic!("missing usage")
    };
    assert_eq!(usage.output_tokens, 2);
    assert!(usage.input_tokens > 512);
    assert!(stream.next().await.is_none());
    let complete = model.complete(&prompt, &[]).await.unwrap();
    assert_eq!(complete.text.as_deref(), Some("AB"));
    assert_eq!(complete.usage, usage);
    assert!(model.unload().await);
    assert!(matches!(
        model.complete(&prompt, &[]).await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn grammar_produces_a_single_complete_call_and_hides_the_fence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    support::model(
        &path,
        &[
            "before",
            "```tool_call",
            "\n{\"tool\":\"double\",",
            "\"arguments\":{\"value\":21}}",
            "\n```",
            "after",
        ],
        false,
    )
    .unwrap();
    let model = LocalLlmProvider::from_config(settings(&path))
        .await
        .unwrap();
    let tools = [
        json!({"name":"double","parameters":{"type":"object","properties":{"value":{"type":"integer"}}}}),
    ];
    let result = model
        .complete(&[ChatMessage::user("run")], &tools)
        .await
        .unwrap();
    assert_eq!(result.text.as_deref(), Some("beforeafter"));
    let [call] = result.tool_calls.as_slice() else {
        panic!("expected one call")
    };
    assert_eq!(call.name, "double");
    assert_eq!(call.arguments, json!({"value":21}));
}

#[tokio::test]
async fn drop_releases_a_backpressured_worker_and_context_overflow_is_typed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repeat.gguf");
    support::model(&path, &["X"], true).unwrap();
    let model = LocalLlmProvider::from_config(settings(&path))
        .await
        .unwrap();
    let mut stream = model.stream(vec![ChatMessage::user("begin")]);
    assert!(matches!(stream.next().await, Some(StreamEvent::Delta(_))));
    assert!(!model.unload().await);
    drop(stream);
    // This second request can only run after the first worker has stopped.
    let result = model
        .complete(&[ChatMessage::user("z".repeat(2500))], &[])
        .await;
    assert!(matches!(result, Err(Error::ContextLengthExceeded)));
    assert!(model.unload().await);
}

#[tokio::test]
async fn invalid_weights_are_never_published() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.gguf");
    std::fs::write(&path, b"invalid").unwrap();
    assert!(
        LocalLlmProvider::from_config(settings(&path))
            .await
            .is_err()
    );
}

#[cfg(feature = "lifecycle")]
#[tokio::test]
async fn host_rechecks_activity_and_revokes_stale_handles() {
    use {
        moonkit_provider_setup::{
            CancellationToken, Error as SetupError,
            local::{LocalModelEntry, LocalModelHost, ModelState, UnloadReason},
        },
        std::{
            num::NonZeroU64,
            sync::{
                Arc,
                atomic::{AtomicU64, Ordering},
            },
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    support::model(&path, &["X"], true).unwrap();
    let clock = Arc::new(AtomicU64::new(10));
    let time = clock.clone();
    let host = moonkit_local::LocalHost::with_clock(move || {
        NonZeroU64::new(time.load(Ordering::Relaxed)).unwrap()
    });
    assert!(host.hardware().await.unwrap().gguf_available);
    let entry = LocalModelEntry::custom_gguf("synthetic/tiny", "tiny.gguf").unwrap();
    let id = entry.id();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        host.load(&entry, &path, &cancelled).await,
        Err(SetupError::Cancelled)
    ));
    assert_eq!(host.state(id).await.unwrap(), ModelState::Unloaded);
    host.load(&entry, &path, &CancellationToken::new())
        .await
        .unwrap();
    let model = host.provider(id).unwrap();
    let ModelState::Idle { last_activity, .. } = host.state(id).await.unwrap() else {
        panic!("not idle")
    };
    let mut stream = model.stream(vec![ChatMessage::user("begin")]);
    assert!(matches!(stream.next().await, Some(StreamEvent::Delta(_))));
    assert!(matches!(
        host.state(id).await.unwrap(),
        ModelState::Active { .. }
    ));
    assert!(host.remove(id).await.is_err());
    clock.store(20, Ordering::Relaxed);
    drop(stream);
    assert!(matches!(
        model
            .complete(&[ChatMessage::user("z".repeat(2500))], &[])
            .await,
        Err(Error::ContextLengthExceeded)
    ));
    assert!(
        !host
            .unload(id, UnloadReason::Idle { last_activity })
            .await
            .unwrap()
    );
    let ModelState::Idle { last_activity, .. } = host.state(id).await.unwrap() else {
        panic!("still active")
    };
    assert_eq!(last_activity.get(), 20);
    assert!(
        host.unload(id, UnloadReason::Idle { last_activity })
            .await
            .unwrap()
    );
    assert!(!model.is_loaded());
    assert!(host.provider(id).is_none());
    host.remove(id).await.unwrap();
    assert!(path.is_file());
}

#[tokio::test]
async fn lazy_load_retries_missing_weights_and_shares_one_worker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    let lazy = moonkit_local::LazyLocalLlmProvider::new(settings(&path)).unwrap();
    assert!(lazy.ensure_loaded().await.is_err());
    support::model(&path, &["A"], false).unwrap();
    let (a, b) = tokio::join!(lazy.ensure_loaded(), lazy.ensure_loaded());
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(lazy.context_window(), 2048);
    assert!(a.unload().await);
    assert!(!b.is_loaded());
    let mut reload = Box::pin(lazy.ensure_loaded());
    let _ = futures_util::poll!(&mut reload);
    assert_eq!(lazy.context_window(), 2048);
    drop(reload);
    let reply = lazy
        .complete(&[ChatMessage::user("new")], &[])
        .await
        .unwrap();
    assert_eq!(reply.text.as_deref(), Some("A"));
    assert!(lazy.ensure_loaded().await.unwrap().unload().await);
}

#[tokio::test]
async fn generated_role_marker_stops_before_a_second_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    support::model(
        &path,
        &["hi", "<|im_", "end|>", "private second turn"],
        false,
    )
    .unwrap();
    let model = LocalLlmProvider::from_config(settings(&path))
        .await
        .unwrap();
    let result = model
        .complete(&[ChatMessage::user("begin")], &[])
        .await
        .unwrap();
    assert_eq!(result.text.as_deref(), Some("hi"));
    assert_eq!(result.usage.output_tokens, 3);
    assert!(model.unload().await);
}

#[tokio::test]
async fn truncated_answer_never_claims_success() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    support::model(&path, &["X"], true).unwrap();
    let mut config = settings(&path);
    config.max_tokens = 1;
    let model = LocalLlmProvider::from_config(config).await.unwrap();
    let mut events = model.stream(vec![ChatMessage::user("begin")]);
    assert!(matches!(events.next().await, Some(StreamEvent::Delta(_))));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Error(Error::Protocol(_)))
    ));
    assert!(events.next().await.is_none());
    assert!(model.unload().await);
}

#[tokio::test]
async fn exhausted_generation_is_not_a_rejected_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repeat.gguf");
    support::model(&path, &["X"], true).unwrap();
    let mut config = settings(&path);
    config.context_size = Some(128);
    let model = LocalLlmProvider::from_config(config).await.unwrap();
    assert_eq!(model.context_window(), 128);
    let mut events = model.stream(vec![ChatMessage::user("short")]);
    assert!(matches!(events.next().await, Some(StreamEvent::Delta(_))));
    loop {
        match events.next().await {
            Some(StreamEvent::Delta(_)) => continue,
            Some(StreamEvent::Error(Error::ContextLengthInterrupted)) => break,
            other => panic!("unexpected end: {other:?}"),
        }
    }
    assert!(events.next().await.is_none());
    assert!(matches!(
        model.complete(&[ChatMessage::user("short")], &[]).await,
        Err(Error::ContextLengthInterrupted)
    ));
    assert!(matches!(
        model
            .complete(&[ChatMessage::user("z".repeat(129))], &[])
            .await,
        Err(Error::ContextLengthExceeded)
    ));
    assert!(model.unload().await);
}

#[cfg(feature = "lifecycle")]
#[tokio::test]
async fn concurrent_checkouts_pin_one_worker_and_only_final_release_arms_idle() {
    use {
        moonkit_provider_setup::{
            CancellationToken,
            local::{LocalModelEntry, LocalModelHost, ModelState, UnloadReason},
        },
        std::{
            num::NonZeroU64,
            sync::atomic::{AtomicU64, Ordering},
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    support::model(&path, &["A"], false).unwrap();
    let entry = LocalModelEntry::custom_gguf("synthetic/tiny", "tiny.gguf").unwrap();
    let id = entry.id();
    let ticks = std::sync::Arc::new(AtomicU64::new(1));
    let read = ticks.clone();
    let host = moonkit_local::LocalHost::with_clock(move || {
        NonZeroU64::new(read.load(Ordering::Relaxed)).unwrap()
    });
    let cancel = CancellationToken::new();
    let (a, b) = tokio::join!(
        host.load(&entry, &path, &cancel),
        host.load(&entry, &path, &cancel)
    );
    a.unwrap();
    b.unwrap();
    let first = host.checkout(&entry).unwrap().unwrap();
    let mut manager = moonkit_provider_setup::local::ModelLifecycleManager::new(
        host.clone(),
        moonkit_provider_setup::local::LocalLlmConfig {
            models: vec![entry.clone()],
        },
        None,
    )
    .unwrap();
    manager.set_timeout(id, Some(30)).unwrap();
    let updated = &manager.config().models[0];
    host.load(updated, &path, &cancel).await.unwrap();
    let second = host.checkout(updated).unwrap().unwrap();
    let stale = host.provider(id).unwrap();
    assert!(matches!(
        host.state(id).await.unwrap(),
        ModelState::Active { .. }
    ));
    let mut changed = entry.clone();
    changed.gpu_layers = 1;
    assert!(host.checkout(&changed).is_err());
    assert!(
        host.load(&entry, &dir.path().join("different.gguf"), &cancel)
            .await
            .is_err()
    );
    assert!(!host.unload(id, UnloadReason::Manual).await.unwrap());
    assert!(host.remove(id).await.is_err());
    drop(first);
    assert!(
        !host
            .unload(id, UnloadReason::Idle {
                last_activity: NonZeroU64::MIN
            })
            .await
            .unwrap()
    );
    let mut notification = std::pin::pin!(host.idle_changed());
    assert!(futures_util::poll!(&mut notification).is_pending());
    ticks.store(17, Ordering::Relaxed);
    drop(second);
    assert!(futures_util::poll!(&mut notification).is_ready());
    let ModelState::Idle { last_activity, .. } = host.state(id).await.unwrap() else {
        panic!("expected an idle model after the final lease");
    };
    assert_eq!(last_activity.get(), 17);
    assert!(
        !host
            .unload(id, UnloadReason::Idle {
                last_activity: NonZeroU64::MIN
            })
            .await
            .unwrap()
    );
    assert!(
        host.unload(id, UnloadReason::Idle { last_activity })
            .await
            .unwrap()
    );
    assert!(!stale.is_loaded());
    assert!(host.checkout(&entry).unwrap().is_none());
}

#[tokio::test]
async fn dropping_queued_generation_preserves_the_request_ahead_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repeat.gguf");
    support::model(&path, &["X"], true).unwrap();
    let mut config = settings(&path);
    config.max_tokens = 32;
    let model = LocalLlmProvider::from_config(config).await.unwrap();
    let mut first = model.stream(vec![ChatMessage::user("first")]);
    assert!(matches!(first.next().await, Some(StreamEvent::Delta(_))));
    let mut queued = model.stream(vec![ChatMessage::user("queued")]);
    assert!(futures_util::poll!(queued.next()).is_pending());
    drop(queued);
    assert!(!model.unload().await);
    for _ in 1..32 {
        assert!(matches!(first.next().await, Some(StreamEvent::Delta(_))));
    }
    assert!(matches!(
        first.next().await,
        Some(StreamEvent::Error(Error::Protocol(_)))
    ));
    // A new request runs behind both and proves the queue is usable.
    assert!(matches!(
        model
            .complete(&[ChatMessage::user("z".repeat(2500))], &[])
            .await,
        Err(Error::ContextLengthExceeded)
    ));
    assert!(model.unload().await);
}

#[tokio::test]
async fn cpu_counts_tool_history_and_rejects_oversized_results_in_every_template() {
    use moonkit_local::ChatTemplateHint;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tool.gguf");
    let pieces = [
        "waiting",
        "```tool_call",
        "\n{\"tool\":\"lookup\",",
        "\"arguments\":{\"id\":3}}",
        "\n```",
    ];
    support::model(&path, &pieces, false).unwrap();
    let tool =
        json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}});
    let tools = std::slice::from_ref(&tool);
    for template in [
        ChatTemplateHint::Auto,
        ChatTemplateHint::ChatML,
        ChatTemplateHint::Llama3,
        ChatTemplateHint::Mistral,
        ChatTemplateHint::DeepSeek,
    ] {
        let mut config = settings(&path);
        config.chat_template = Some(template);
        let model = LocalLlmProvider::from_config(config).await.unwrap();
        let mut history = vec![
            ChatMessage::system("First instruction"),
            ChatMessage::system("Second instruction"),
            ChatMessage::user("find"),
        ];
        let first = model.complete(&history, tools).await.unwrap();
        assert_eq!(first.usage.output_tokens as usize, pieces.len());
        assert_eq!(first.text.as_deref(), Some("waiting"));
        let [call] = first.tool_calls.as_slice() else {
            panic!("expected a single native call")
        };
        assert_eq!(call.arguments, json!({"id":3}));
        history.push(ChatMessage::from(&first));
        history.push(ChatMessage::tool(&call.id, "z"));
        let short = model.complete(&history, tools).await.unwrap();
        assert_ne!(call.id, short.tool_calls[0].id);
        assert!(short.usage.input_tokens > first.usage.input_tokens);

        // The fixture tokenizes each z as one byte. Count every result byte
        // and each generated piece, including those hidden by the tool parser.
        let mut stream = |size| {
            history.pop();
            history.push(ChatMessage::tool(&call.id, "z".repeat(size)));
            model.stream_with_tools(history.clone(), tools.to_vec())
        };
        let mut events = stream(513);
        assert!(matches!(events.next().await, Some(StreamEvent::Delta(text)) if text == "waiting"));
        assert!(
            matches!(events.next().await, Some(StreamEvent::ToolCallStart { name,index:0,.. }) if name == "lookup")
        );
        assert!(
            matches!(events.next().await, Some(StreamEvent::ToolCallArgumentsDelta { index:0,delta }) if delta == r#"{"id":3}"#)
        );
        assert!(matches!(
            events.next().await,
            Some(StreamEvent::ToolCallComplete { index: 0 })
        ));
        let Some(StreamEvent::Done(usage)) = events.next().await else {
            panic!("missing tool usage")
        };
        assert_eq!(
            usage.input_tokens,
            short.usage.input_tokens + 512,
            "{template:?}"
        );
        assert_eq!(usage.output_tokens, first.usage.output_tokens);
        assert!(events.next().await.is_none());

        let mut oversized = stream(2048);
        assert!(matches!(
            oversized.next().await,
            Some(StreamEvent::Error(Error::ContextLengthExceeded))
        ));
        assert!(oversized.next().await.is_none());
        assert!(model.unload().await);
    }
}

#[tokio::test]
async fn context_cut_inside_a_fenced_call_never_emits_a_dispatchable_call() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cut.gguf");
    support::model(
        &path,
        &[
            "prefix",
            "```tool_call",
            "\n{\"tool\":\"lookup\",",
            "\"arguments\":{}}",
            "\n```",
        ],
        false,
    )
    .unwrap();
    let tools = vec![json!({"name":"lookup","parameters":{"type":"object"}})];
    let messages = vec![ChatMessage::user("find")];
    let mut config = settings(&path);
    let model = LocalLlmProvider::from_config(config.clone()).await.unwrap();
    let result = model.complete(&messages, &tools).await.unwrap();
    assert_eq!(result.tool_calls[0].name, "lookup");
    assert!(model.unload().await);

    // Leave room for valid JSON but truncate before its closing fence.
    config.context_size = Some(result.usage.input_tokens + result.usage.output_tokens - 1);
    let model = LocalLlmProvider::from_config(config).await.unwrap();
    let mut events = model.stream_with_tools(messages.clone(), tools.clone());
    assert!(matches!(events.next().await, Some(StreamEvent::Delta(text)) if text == "prefix"));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Error(Error::ContextLengthInterrupted))
    ));
    assert!(events.next().await.is_none());
    assert!(matches!(
        model.complete(&messages, &tools).await,
        Err(Error::ContextLengthInterrupted)
    ));
    assert!(model.unload().await);
}

#[tokio::test]
async fn invalid_or_ambiguous_schemas_do_not_generate_any_output() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema.gguf");
    support::model(&path, &["answer"], false).unwrap();
    let model = LocalLlmProvider::from_config(settings(&path))
        .await
        .unwrap();
    let messages = vec![ChatMessage::user("find")];
    let tool = json!({"name":"lookup","parameters":{"type":"object"}});
    for definitions in [
        vec![json!({"name":"lookup"})],
        vec![json!({"function":{"name":"lookup","parameters":[]}})],
        vec![tool.clone(), json!({"type":"function","function":tool})],
    ] {
        let mut stream = model.stream_with_tools(messages.clone(), definitions);
        assert!(matches!(
            stream.next().await,
            Some(StreamEvent::Error(Error::InvalidRequest(_)))
        ));
        assert!(stream.next().await.is_none());
    }
    assert!(matches!(
        model
            .complete(&messages, &[json!({"name":" ","parameters":{}})])
            .await,
        Err(Error::EmptyToolName)
    ));
    // A rejected request must not poison the resident worker.
    assert_eq!(
        model
            .complete(&messages, &[])
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("answer")
    );
    assert!(model.unload().await);
}
