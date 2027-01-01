use {
    super::*,
    moonkit_harness::{MemoryFile, MemoryWriter},
};

#[derive(Default)]
struct Archive {
    record: Recorder,
    aux: Option<Arc<Script>>,
    writes: Mutex<Vec<(MemoryFile, String)>>,
    stages: Mutex<Vec<String>>,
    disabled: bool,
    deny_compaction: bool,
}

#[async_trait]
impl MemoryWriter for Archive {
    async fn append(&self, file: MemoryFile, content: &str) -> Result<()> {
        if let Some(rx) = {
            let mut guard = self.record.wait.lock().unwrap();
            guard.take()
        } {
            rx.await.unwrap();
        }
        self.writes.lock().unwrap().push((file, content.into()));
        Ok(())
    }
}

#[async_trait]
impl Host for Archive {
    fn event(&self, event: RunnerEvent) {
        self.record.event(event)
    }

    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }

    async fn cancelled(&self) {
        self.record.cancelled().await
    }

    async fn before_compaction(
        &self,
        id: &ProviderIdentity,
        messages: &[ChatMessage],
    ) -> Result<()> {
        assert!(matches!(id.provider.as_str(), "main" | "fallback"));
        assert_eq!(
            messages.last().unwrap().to_openai_value()["content"],
            "live"
        );
        self.stages.lock().unwrap().push("compact".into());
        if self.deny_compaction {
            return Err(Error::Blocked("no compaction".into()));
        }
        Ok(())
    }

    fn memory_writer(&self, id: &ProviderIdentity) -> Option<&dyn MemoryWriter> {
        assert!(matches!(id.provider.as_str(), "main" | "fallback"));
        if self.disabled {
            return None;
        }
        self.stages.lock().unwrap().push("flush".into());
        Some(self)
    }

    async fn before_llm_call(
        &self,
        id: &ProviderIdentity,
        messages: &mut Vec<ChatMessage>,
        tools: &[Value],
    ) -> Result<()> {
        self.stages.lock().unwrap().push(id.provider.clone());
        self.record.before_llm_call(id, messages, tools).await
    }

    async fn summary_provider(
        &self,
        id: &ProviderIdentity,
        requested: Option<&str>,
    ) -> Result<Option<Arc<dyn LlmProvider>>> {
        assert!(matches!(id.provider.as_str(), "main" | "fallback"));
        assert_eq!(requested, Some("selected"));
        self.stages.lock().unwrap().push("select".into());
        Ok(self.aux.as_ref().map(|p| p.clone() as Arc<dyn LlmProvider>))
    }
}

fn overflow() -> Vec<E> {
    vec![E::Error(ModelError::ContextLengthExceeded)]
}

fn conversation(script: &Arc<Script>) -> Turn {
    let mut input = Turn::new(script.clone(), vec![
        ChatMessage::user(format!("{}界omitted", "a".repeat(1999))),
        ChatMessage::user("live"),
    ]);
    input.compaction.mode = CompactionMode::LlmReplace;
    input.compaction.summary_model = Some("selected".into());
    input
}

fn memory_writes(script: &Script, paths: &[&str]) {
    let calls = paths
        .iter()
        .enumerate()
        .map(|(i, path)| ToolCall {
            id: i.to_string(),
            name: "write_file".into(),
            arguments: json!({"path":path,"content":format!("memory {i}")}),
            metadata: None,
            argument_diagnostic: None,
        })
        .collect();
    script
        .completions
        .lock()
        .unwrap()
        .push_back(Ok(CompletionResponse {
            tool_calls: calls,
            text: Some("private assessment".into()),
            reasoning: None,
            usage: Usage {
                input_tokens: 3,
                ..Default::default()
            },
        }));
    script.complete_next("private receipt");
}

#[tokio::test]
async fn flush_is_silent_and_scoped_then_the_authorized_auxiliary_summarizes() {
    let script = Script::new("main", [overflow(), answer()]);
    memory_writes(&script, &["MEMORY.md", "memory/1998-04-01.md", "../secret"]);
    let aux = Script::new("aux", []);
    aux.complete_next("private summary");
    let host = Archive {
        aux: Some(aux.clone()),
        ..Default::default()
    };
    let result = run(conversation(&script), &host).await.unwrap();
    assert_eq!(result.usage.input_tokens, 3 + 11 + 11 + 5);
    assert_eq!(result.provider.provider, "main");
    assert_eq!(result.text, "all done");
    assert_eq!(*host.stages.lock().unwrap(), [
        "main", "compact", "flush", "main", "main", "select", "aux", "main"
    ]);
    assert_eq!(*host.writes.lock().unwrap(), [
        (MemoryFile::LongTerm, "memory 0".into()),
        (MemoryFile::Today, "memory 1".into())
    ]);
    let requests = script.requests.lock().unwrap();
    let (prompt, tools) = &requests[1];
    assert_eq!(tools[0]["name"], "write_file");
    assert_eq!(tools.len(), 1);
    let text = prompt[1].to_openai_value();
    assert!(!text["content"].as_str().unwrap().contains("omitted"));
    assert!(text["content"].as_str().unwrap().contains("live"));
    assert!(!format!("{:?}", requests.last().unwrap()).contains("memory 0"));
    assert!(format!("{:?}", requests.last().unwrap()).contains("private summary"));
    assert!(!format!("{:?}", result.messages).contains("private"));
    let aux_requests = aux.requests.lock().unwrap();
    assert!(aux_requests[0].1.is_empty());
    assert!(!format!("{aux_requests:?}").contains("live"));
    let events = host.record.events.lock().unwrap();
    assert!(!events.iter().any(|e| matches!(
        e,
        RunnerEvent::ToolCallStart { .. }
            | RunnerEvent::ToolCallEnd { .. }
            | RunnerEvent::ToolCallRejected { .. }
    )));
    assert!(!format!("{events:?}").contains("private"));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, RunnerEvent::Finished(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn denied_compaction_or_auxiliary_selection_does_not_contact_the_destination() {
    for deny_compaction in [true, false] {
        let script = Script::new("main", [overflow()]);
        let aux = Script::new("aux", []);
        let mut host = Archive {
            aux: Some(aux.clone()),
            disabled: true,
            deny_compaction,
            ..Default::default()
        };
        host.record.blocked = Some("aux".into());
        assert!(matches!(
            run(conversation(&script), &host).await,
            Err(Error::Blocked(_))
        ));
        assert!(aux.requests.lock().unwrap().is_empty());
        assert_eq!(script.requests.lock().unwrap().len(), 1);
        assert_eq!(
            host.stages.lock().unwrap().contains(&"select".to_string()),
            !deny_compaction
        );
    }
}

#[tokio::test]
async fn failed_memory_turn_does_not_recurse_and_compaction_can_continue() {
    let script = Script::new("main", [overflow(), answer()]);
    script
        .completions
        .lock()
        .unwrap()
        .push_back(Err(ModelError::ContextLengthExceeded));
    script.complete_next("summary");
    let host = Archive::default();
    let result = run(conversation(&script), &host).await.unwrap();
    assert_eq!(result.usage.input_tokens, 16);
    assert_eq!(*host.stages.lock().unwrap(), [
        "main", "compact", "flush", "main", "select", "main", "main"
    ]);
}

#[tokio::test]
async fn parent_cancellation_interrupts_memory_write_before_summary() {
    let script = Script::new("main", [overflow()]);
    memory_writes(&script, &["MEMORY.md"]);
    let host = Archive::default();
    let (tx, rx) = oneshot::channel();
    *host.record.cancellation.lock().unwrap() = Some(rx);
    let (hold, wait) = oneshot::channel();
    *host.record.wait.lock().unwrap() = Some(wait);
    let mut future = Box::pin(run(conversation(&script), &host));
    assert!(poll!(&mut future).is_pending());
    tx.send(()).unwrap();
    assert!(matches!(future.await, Err(Error::Cancelled)));
    assert!(hold.is_canceled());
    assert!(host.writes.lock().unwrap().is_empty());
    assert!(!host.stages.lock().unwrap().contains(&"select".to_string()));
}

#[tokio::test]
async fn repeated_overflow_on_fallback_never_replays_a_memory_write() {
    let first = Script::new("main", [overflow(), vec![E::Error(
        ModelError::Authentication,
    )]]);
    let second = Script::new("fallback", [overflow(), answer()]);
    memory_writes(&first, &["memory/YYYY-MM-DD.md"; 6]);
    first.complete_next("first summary");
    second.complete_next("second summary");
    let mut input = conversation(&first);
    input.fallbacks.push(second.clone());
    let host = Archive::default();
    run(input, &host).await.unwrap();
    assert!(!format!("{:?}", second.requests.lock().unwrap()).contains("first summary"));
    assert_eq!(host.writes.lock().unwrap().len(), 4);
    assert_eq!(
        host.stages
            .lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "flush")
            .count(),
        1
    );
}

#[tokio::test]
async fn auxiliary_summaries_preserve_tool_pairs_but_remove_provider_private_data() {
    let script = Script::new("main", [overflow(), answer()]);
    let aux = Script::new("aux", []);
    aux.complete_next("summary");
    let host = Archive {
        aux: Some(aux.clone()),
        disabled: true,
        ..Default::default()
    };
    let mut input = conversation(&script);
    let mut metadata = serde_json::Map::new();
    metadata.insert("thought_signature".into(), "private-wire-fixture".into());
    input.messages.insert(0, ChatMessage::Assistant {
        content: None,
        reasoning: Some("private-wire-fixture hidden reasoning".into()),
        tool_calls: vec![ToolCall {
            id: "private-wire-fixture-id".into(),
            name: "double".into(),
            arguments: json!({"value":21}),
            metadata: Some(metadata),
            argument_diagnostic: None,
        }],
    });
    input
        .messages
        .insert(1, ChatMessage::tool("private-wire-fixture-id", "42"));
    let result = run(input, &host).await.unwrap();
    assert!(format!("{:?}", result.messages).contains("private-wire-fixture"));
    let requests = aux.requests.lock().unwrap();
    assert!(!format!("{requests:?}").contains("private-wire-fixture"));
    let messages = &requests[0].0;
    assert!(
        matches!((&messages[1],&messages[2]),(ChatMessage::Assistant{tool_calls,..},ChatMessage::Tool{tool_call_id,..}) if tool_calls[0].id==*tool_call_id)
    );
}

#[tokio::test]
async fn losing_a_summary_response_never_resubmits_the_original_chat_or_changes_destination() {
    for mode in [CompactionMode::Structured, CompactionMode::LlmReplace] {
        for delivery in [Delivery::Stream, Delivery::Complete] {
            for failure in [
                ModelError::DeliveryUnknown,
                ModelError::ContextLengthInterrupted,
                ModelError::Timeout,
                ModelError::UnexpectedEof,
                ModelError::Unavailable,
            ] {
                let primary = Script::new("main", [overflow()]);
                primary
                    .completions
                    .lock()
                    .unwrap()
                    .push_back(Err(ModelError::ContextLengthExceeded));
                let backup = Script::new("fallback", []);
                let aux = Script::new("aux", []);
                aux.completions
                    .lock()
                    .unwrap()
                    .push_back(Err(failure.clone()));
                let mut input = conversation(&primary);
                input.delivery = delivery;
                input.fallbacks.push(backup.clone());
                input
                    .messages
                    .insert(0, ChatMessage::user("old".repeat(2500)));
                input.compaction.mode = mode;
                input.compaction.threshold_percent = 0.1;
                input.compaction.protect_head = 0;
                input.compaction.protect_tail_min = 1;
                input.compaction.tail_budget_ratio = 0.05;
                let host = Archive {
                    aux: Some(aux.clone()),
                    disabled: true,
                    ..Default::default()
                };
                let error = run(input, &host).await.unwrap_err();
                assert!(!error.allows_fallback());
                assert!(
                    matches!(error,Error::Interrupted(source) if source.to_string()==failure.to_string())
                );
                assert_eq!(primary.requests.lock().unwrap().len(), 1);
                assert_eq!(aux.requests.lock().unwrap().len(), 1);
                assert!(backup.requests.lock().unwrap().is_empty());
                assert!(
                    !host.record.events.lock().unwrap().iter().any(|ev| matches!(
                        ev,
                        RunnerEvent::RetryingAfterError { .. } | RunnerEvent::Compacted
                    ))
                );
            }
        }
    }
}

#[tokio::test]
async fn interrupted_silent_memory_follow_up_stops_compaction_after_one_write() {
    let primary = Script::new("main", [overflow()]);
    memory_writes(&primary, &["MEMORY.md"]);
    {
        let mut queue = primary.completions.lock().unwrap();
        queue.pop_back();
        queue.push_back(Err(ModelError::DeliveryUnknown));
    }
    let backup = Script::new("fallback", []);
    let aux = Script::new("aux", []);
    let mut input = conversation(&primary);
    input.fallbacks.push(backup.clone());
    let host = Archive {
        aux: Some(aux.clone()),
        ..Default::default()
    };
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Interrupted(ModelError::DeliveryUnknown))
    ));
    assert_eq!(*host.writes.lock().unwrap(), [(
        MemoryFile::LongTerm,
        "memory 0".into()
    )]);
    assert_eq!(primary.requests.lock().unwrap().len(), 3);
    assert!(aux.requests.lock().unwrap().is_empty());
    assert!(backup.requests.lock().unwrap().is_empty());
}
