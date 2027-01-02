//! States that cannot continue, and grants that changed since the save.
use {super::*, moonkit_harness::ToolSource, moonkit_llm::ToolRegistryMode};

/// What is saved at one boundary, and the process that would take over.
async fn stopped(case: &Case, at: usize) -> (Saved, Process) {
    let first = Process::first(case, Some(at));
    first.run(case).await.unwrap_err();
    let saved = first.host.states.lock().unwrap().pop().unwrap();
    let process = first.successor(case);
    *process.host.saved.lock().unwrap() = saved.clone();
    (saved, process)
}

fn plain() -> Case {
    Case {
        replies: vec![invoke("call"), answer()],
        ..Case::default()
    }
}

/// Resume with an altered turn. A refusal must come before any dispatch.
async fn refused(saved: &Saved, process: &Process, turn: Turn) -> StateError {
    let state = saved.load().unwrap();
    let Err(Error::State(error)) = resume(turn, &process.host, state).await else {
        unreachable!("expected a state error")
    };
    assert!(process.primary.requests.lock().unwrap().is_empty());
    assert!(process.host.executions.lock().unwrap().is_empty());
    assert_eq!(process.host.finished(), 1);
    error
}

fn empty_turn(case: &Case, process: &Process) -> Turn {
    let mut turn = process.turn(case);
    turn.messages.clear();
    turn
}

#[tokio::test]
async fn state_names_its_next_step_without_showing_the_conversation() {
    let (saved, _) = stopped(&plain(), 0).await;
    let state = saved.load().unwrap();
    let NextStep::RunTools(pending) = state.next_step() else {
        unreachable!("a response was accepted")
    };
    assert_eq!(pending.calls()[0].id, "call");
    assert_eq!(pending.provider().provider, "a");
    assert_eq!((state.iterations(), state.tool_calls_made()), (1, 1));
    assert_eq!(state.usage().input_tokens, 5);
    let shown = format!("{state:?}");
    assert!(
        shown.contains("RunTools") && !shown.contains("21"),
        "{shown}"
    );

    let (saved, _) = stopped(&plain(), 1).await;
    let state = saved.load().unwrap();
    assert!(matches!(state.next_step(), NextStep::CallModel));
    assert_eq!(state.active_time(), Duration::from_secs(1));
}

#[tokio::test]
async fn unreadable_states_are_typed_errors() {
    let none: [&[u8]; 0] = [];
    let newer = br#"{"version":2,"anything":[]}"#;
    let error = StateError::UnsupportedVersion(2);
    assert_eq!(RunState::from_step(newer, none).unwrap_err(), error);
    assert_eq!(Transcript::from_slice(newer).unwrap_err(), error);
    let error = RunState::from_step(br#"{"version":"private text"}"#, none).unwrap_err();
    assert!(matches!(error, StateError::Malformed { line: 1, .. }));
    assert!(!format!("{error:?} {error}").contains("private"));

    let (saved, process) = stopped(&plain(), 0).await;
    let mut cut = saved.clone();
    cut.step.pop();
    assert!(cut.load().is_err());
    for (path, value) in [
        ("/progress/last_image", json!(99)),
        ("/progress/start", json!(99)),
        ("/trimmed", json!([[0, 0]])),
        ("/trimmed", json!([[99, 0]])),
        ("/transcript/slot", json!(7)),
        ("/destinations", json!([])),
        ("/next/RunTools/response/tool_calls", json!([])),
    ] {
        let mut state = saved.json();
        *state.pointer_mut(path).unwrap() = value;
        let error = saved.with(&state).load().unwrap_err();
        assert_eq!(error, StateError::Inconsistent, "{path}");
    }

    // Without its log there is nothing to send.
    let bare: RunState<'_> = serde_json::from_slice(&saved.step).unwrap();
    let error = resume(empty_turn(&plain(), &process), &process.host, bare)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::State(StateError::Inconsistent)));
}

#[tokio::test]
async fn a_prompt_or_another_registry_mode_is_refused() {
    let case = plain();
    for at in [0, 1] {
        let (saved, process) = stopped(&case, at).await;
        let error = refused(&saved, &process, process.turn(&case)).await;
        assert_eq!(error, StateError::MessagesSupplied);

        let (saved, process) = stopped(&case, at).await;
        let mut turn = empty_turn(&case, &process);
        turn.registry_mode = ToolRegistryMode::Lazy;
        let error = refused(&saved, &process, turn).await;
        assert_eq!(error, StateError::RegistryMode {
            saved: ToolRegistryMode::Full
        });
    }
}

struct Scoped(Arc<Script>);

#[async_trait]
impl LlmProvider for Scoped {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn id(&self) -> &str {
        self.0.id()
    }

    fn history_scope(&self) -> Option<String> {
        Some("another account".into())
    }

    fn supports_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        self.0.complete(messages, tools).await
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.0.stream(messages)
    }
}

#[tokio::test]
async fn private_history_never_reaches_another_destination() {
    let case = plain();
    let (saved, process) = stopped(&case, 0).await;
    let mut turn = empty_turn(&case, &process);
    turn.provider = Script::new("other", []);
    assert_eq!(
        refused(&saved, &process, turn).await,
        StateError::Destination {
            slot: 0,
            saved: ProviderIdentity::new("a", "model"),
            supplied: Some(ProviderIdentity::new("other", "model")),
        }
    );

    let (saved, process) = stopped(&case, 0).await;
    let mut turn = empty_turn(&case, &process);
    turn.provider = Arc::new(Scoped(process.primary.clone()));
    let error = refused(&saved, &process, turn).await;
    assert!(matches!(error, StateError::Destination { slot: 0, .. }));

    // A fallback that answered owns part of the history. An unused one
    // does not, and the host may have revoked it.
    let case = cooling();
    let (saved, process) = stopped(&case, 3).await;
    let mut turn = empty_turn(&case, &process);
    turn.fallbacks.clear();
    let error = refused(&saved, &process, turn).await;
    assert!(matches!(error, StateError::Destination {
        slot: 1,
        supplied: None,
        ..
    }));

    let case = plain();
    let (saved, process) = stopped(&case, 0).await;
    let mut turn = empty_turn(&case, &process);
    turn.fallbacks.clear();
    let state = saved.load().unwrap();
    resume(turn, &process.host, state).await.unwrap();
}

#[tokio::test]
async fn a_saved_batch_needs_a_new_approval_and_a_current_tool() {
    let case = plain();
    let (saved, mut process) = stopped(&case, 0).await;
    process.host.deny = true;
    process.resume(&case, &saved).await.unwrap();
    assert_eq!(*process.host.approvals.lock().unwrap(), 1);
    assert!(process.host.executions.lock().unwrap().is_empty());

    let (saved, process) = stopped(&case, 0).await;
    let mut turn = empty_turn(&case, &process);
    turn.tools.clear();
    let state = saved.load().unwrap();
    resume(turn, &process.host, state).await.unwrap();
    assert_eq!(*process.host.approvals.lock().unwrap(), 0);
    assert!(process.host.executions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_activated_name_from_another_source_is_hidden_again() {
    let catalog = |server: &str| {
        let mut catalog = ToolCatalog::default();
        let source = ToolSource::Mcp {
            server: server.into(),
        };
        catalog.register(json!({"name":"double"}), source).unwrap();
        catalog
    };
    let mut case = Case {
        replies: vec![one("show", "tool_search", r#"{"name":"double"}"#), answer()],
        catalog: Some(catalog("first")),
        ..Case::default()
    };
    for (server, tools) in [("first", 2), ("second", 1)] {
        let (saved, process) = stopped(&case, 1).await;
        let original = case.catalog.replace(catalog(server));
        process.resume(&case, &saved).await.unwrap();
        assert_eq!(process.primary.requests.lock().unwrap()[0].1.len(), tools);
        case.catalog = original;
    }
}
