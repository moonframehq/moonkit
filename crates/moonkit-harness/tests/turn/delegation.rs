use {
    super::*,
    moonkit_harness::{Delegation, SubAgentOutcome, spawn_agent_schema},
};

struct Family {
    policy: Delegation,
    record: Recorder,
    link: Mutex<Vec<(String, String)>>,
    stop: Mutex<Option<oneshot::Receiver<()>>>,
    provider: Option<Arc<Script>>,
    time_out: bool,
}

impl Default for Family {
    fn default() -> Self {
        Self {
            policy: Delegation {
                allowed_tools: vec!["double".into()],
                ..Default::default()
            },
            record: Recorder::default(),
            link: Mutex::default(),
            stop: Mutex::default(),
            provider: None,
            time_out: false,
        }
    }
}

#[async_trait]
impl Host for Family {
    fn event(&self, event: RunnerEvent) {
        self.record.event(event);
    }

    async fn sleep(&self, _: Duration) {
        if !self.time_out {
            std::future::pending().await
        }
    }

    async fn cancelled(&self) {
        self.record.cancelled().await
    }

    fn delegation(&self) -> Option<Delegation> {
        Some(self.policy.clone())
    }

    async fn child_provider(
        &self,
        _: &ToolCall,
        _: &ProviderIdentity,
    ) -> Result<Option<Arc<dyn LlmProvider>>> {
        Ok(self
            .provider
            .as_ref()
            .map(|p| p.clone() as Arc<dyn LlmProvider>))
    }

    async fn child_cancelled(&self, _: &str) {
        let stop = self.stop.lock().unwrap().take();
        if let Some(receive) = stop {
            receive.await.unwrap();
            return;
        }
        std::future::pending().await
    }

    fn child_tool(&self, id: &str, call: &ToolCall) {
        self.link.lock().unwrap().push((id.into(), call.id.clone()));
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        if call.id.starts_with("moonkit-child-") {
            assert!(
                self.link
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, id)| id == &call.id)
            );
        }
        self.record.approve(call).await
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        assert_eq!(call.name, "double");
        if call.id.ends_with(":wait") {
            let rx = self.record.wait.lock().unwrap().take().unwrap();
            rx.await.unwrap();
        }
        self.record.execute(call).await
    }

    async fn before_llm_call(
        &self,
        id: &ProviderIdentity,
        messages: &mut Vec<ChatMessage>,
        tools: &[Value],
    ) -> Result<()> {
        self.record.before_llm_call(id, messages, tools).await
    }
}

impl Family {
    fn outcomes(&self) -> Vec<(usize, SubAgentOutcome)> {
        self.record
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| {
                if let RunnerEvent::SubAgentEnd { depth, outcome, .. } = e {
                    Some((*depth, *outcome))
                } else {
                    None
                }
            })
            .collect()
    }
}

fn spawn(id: &str, args: Value) -> Vec<E> {
    let mut events = call(0, id, "spawn_agent", &args.to_string());
    events.push(done());
    events
}

fn parent(script: &Arc<Script>) -> Turn {
    let mut input = turn(script);
    input.messages = vec![ChatMessage::user("private history")];
    input
        .tools
        .push(json!({"name":"write","parameters":{"type":"object"}}));
    input.tools.push(spawn_agent_schema());
    input
}

#[tokio::test]
async fn child_scope_events_and_usage_are_isolated_from_parent_history() {
    let script = Script::new("active", [
        spawn(
            "shared",
            json!({"task":"compute","context":"explicit","allow_tools":["double","write","spawn_agent"]}),
        ),
        invoke("shared"),
        vec![E::Delta("child private intermediate".into()), done()],
        answer(),
    ]);
    let host = Family::default();
    let result = run(parent(&script), &host).await.unwrap();
    assert_eq!(result.text, "all done");
    assert_eq!(result.usage.input_tokens, 20);
    assert_eq!(result.request_usage.input_tokens, 5);
    assert_eq!(result.iterations, 2);
    assert_eq!(*host.record.executions.lock().unwrap(), [
        "moonkit-child-1:shared"
    ]);
    assert_eq!(*host.link.lock().unwrap(), [(
        "shared".into(),
        "moonkit-child-1:shared".into()
    )]);
    let requests = script.requests.lock().unwrap();
    let child = &requests[1];
    assert_eq!(child.1.iter().map(|v| &v["name"]).collect::<Vec<_>>(), [
        "double"
    ]);
    let text = format!("{:?}", child.0);
    assert!(
        text.contains("explicit") && text.contains("compute") && !text.contains("private history")
    );
    assert!(
        matches!(requests[2].0.last(),Some(ChatMessage::Tool{tool_call_id,..}) if tool_call_id=="shared")
    );
    assert!(
        matches!(requests[3].0.last(),Some(ChatMessage::Tool{content,..}) if content.contains("child private intermediate"))
    );
    assert_eq!(host.outcomes(), [(1, SubAgentOutcome::Completed)]);
    let events = host.record.events.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e,RunnerEvent::SubAgentStart{id,depth:1,..} if id=="shared"))
    );
    assert!(events.iter().any(|e|matches!(e,RunnerEvent::SubAgentEnd{id,iterations:2,tool_calls_made:1,..} if id=="shared")));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, RunnerEvent::Finished(_)))
            .count(),
        1
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e,RunnerEvent::TextDelta(t) if t.contains("private")))
    );
}

#[tokio::test]
async fn neither_model_overrides_nor_hidden_tools_can_expand_the_scope() {
    for args in [
        json!({"task":"x","model":"other"}),
        json!({"task":"x","_spawn_depth":0}),
        json!({"task":"x","nonblocking":true}),
        json!({"task":"x","allow_tools":[7]}),
    ] {
        let script = Script::new("active", [spawn("call", args), answer()]);
        let host = Family::default();
        run(parent(&script), &host).await.unwrap();
        assert!(host.outcomes().is_empty());
    }
    for args in [
        json!({"task":"x","allow_tools":[]}),
        json!({"task":"x","active_tools":[]}),
        json!({"task":"x","active_tools":["write"]}),
        json!({"task":"x","deny_tools":["double"]}),
        json!({"task":"x","allow_tools":["write"]}),
        json!({"task":"x","tool_choice":{"type":"none"}}),
    ] {
        let script = Script::new("active", [
            spawn("call", args),
            invoke("forged"),
            answer(),
            answer(),
        ]);
        let host = Family::default();
        run(parent(&script), &host).await.unwrap();
        assert!(script.requests.lock().unwrap()[1].1.is_empty());
        assert!(host.record.executions.lock().unwrap().is_empty());
        assert_eq!(host.record.approvals.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn parent_and_child_permissions_are_independent_and_ids_cannot_be_forged() {
    let script = Script::new("active", [spawn("spawn", json!({"task":"x"})), answer()]);
    let mut host = Family::default();
    host.record.denied = Some("spawn".into());
    run(parent(&script), &host).await.unwrap();
    assert!(host.outcomes().is_empty());
    let script = Script::new("active", [
        spawn("spawn", json!({"task":"x"})),
        invoke("call"),
        answer(),
        answer(),
    ]);
    host.record.denied = Some("moonkit-child-1:call".into());
    run(parent(&script), &host).await.unwrap();
    assert!(host.record.executions.lock().unwrap().is_empty());
    let script = Script::new("active", [invoke("moonkit-child-1:call")]);
    assert!(matches!(
        run(parent(&script), &host).await,
        Err(Error::Provider(ModelError::Protocol(_)))
    ));
}

#[tokio::test]
async fn parent_cancellation_drop_and_individual_stop_end_the_child_once() {
    for action in ["drop", "parent", "child"] {
        let script = Script::new("active", [
            spawn("spawn", json!({"task":"x"})),
            invoke("wait"),
            answer(),
        ]);
        let host = Family::default();
        let (tx, rx) = oneshot::channel();
        if action == "child" {
            *host.stop.lock().unwrap() = Some(rx);
        } else {
            *host.record.cancellation.lock().unwrap() = Some(rx);
        }
        let (hold, wait) = oneshot::channel();
        *host.record.wait.lock().unwrap() = Some(wait);
        let mut future = Box::pin(run(parent(&script), &host));
        assert!(poll!(&mut future).is_pending());
        if action == "drop" {
            drop(future);
        } else {
            tx.send(()).unwrap();
            if action == "child" {
                assert_eq!(future.await.unwrap().text, "all done");
            } else {
                assert!(matches!(future.await, Err(Error::Cancelled)));
            }
        }
        assert!(hold.is_canceled());
        assert_eq!(host.outcomes(), [(1, SubAgentOutcome::Cancelled)]);
        let events = host.record.events.lock().unwrap();
        let end = events
            .iter()
            .position(|e| matches!(e, RunnerEvent::SubAgentEnd { .. }))
            .unwrap();
        assert_eq!(
            events
                .iter()
                .position(|e| matches!(e, RunnerEvent::Finished(_)))
                .map(|i| i > end),
            (action != "drop").then_some(true)
        );
    }
}

#[tokio::test]
async fn parallel_and_total_limits_share_one_budget_across_batches() {
    let mut calls = call(0, "a", "spawn_agent", r#"{"task":"a"}"#);
    calls.extend(call(1, "b", "spawn_agent", r#"{"task":"b"}"#));
    calls.push(done());
    let script = Script::new("active", [
        calls,
        invoke("wait"),
        answer(),
        spawn("c", json!({"task":"c"})),
        answer(),
        spawn("d", json!({"task":"d"})),
        answer(),
    ]);
    let mut host = Family::default();
    host.policy.max_parallel = 1;
    host.policy.max_children = 2;
    let mut input = parent(&script);
    input.limits.max_auto_continues = 0;
    let (tx, rx) = oneshot::channel();
    *host.record.wait.lock().unwrap() = Some(rx);
    let mut future = Box::pin(run(input, &host));
    assert!(poll!(&mut future).is_pending());
    assert_eq!(host.record.approvals.lock().unwrap().len(), 3);
    tx.send(()).unwrap();
    future.await.unwrap();
    let events = host.record.events.lock().unwrap();
    let started: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let RunnerEvent::SubAgentStart { id, .. } = e {
                Some(id.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(started, ["a", "c"]);
}

#[tokio::test]
async fn nested_delegation_requires_explicit_permission_and_stops_at_depth() {
    let nested = json!({"task":"x","delegate_only":true});
    let script = Script::new("active", [
        spawn("a", nested.clone()),
        spawn("b", nested.clone()),
        spawn("c", nested),
        answer(),
        answer(),
        answer(),
    ]);
    let mut host = Family::default();
    host.policy.max_depth = 2;
    host.policy.allowed_tools.push("spawn_agent".into());
    run(parent(&script), &host).await.unwrap();
    assert_eq!(host.outcomes(), [
        (2, SubAgentOutcome::Completed),
        (1, SubAgentOutcome::Completed)
    ]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests[1].1[0]["name"], "spawn_agent");
    assert!(requests[2].1.is_empty());
    assert!(host.record.executions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn resource_limits_and_destination_policy_fail_closed() {
    for case in ["time", "tools", "iterations", "policy"] {
        let script = Script::new("active", [spawn("a", json!({"task":"x"})), answer()]);
        let mut response = invoke("double");
        if case == "tools" {
            response = (0..33)
                .flat_map(|n| call(n, &n.to_string(), "double", r#"{"value":2}"#))
                .collect();
            response.push(done());
        }
        let aux = Script::new("aux", [response]);
        let mut host = Family {
            provider: Some(aux.clone()),
            ..Default::default()
        };
        match case {
            "time" => host.time_out = true,
            "tools" => {},
            "iterations" => host.policy.max_iterations = 1,
            _ => host.record.blocked = Some("aux".into()),
        }
        let result = run(parent(&script), &host).await.unwrap();
        let issued = matches!(case, "tools" | "iterations");
        assert_eq!(
            result.usage.input_tokens,
            if issued {
                15
            } else {
                10
            }
        );
        assert_eq!(aux.requests.lock().unwrap().len(), usize::from(issued));
        assert_eq!(
            host.record.executions.lock().unwrap().len(),
            usize::from(case == "iterations")
        );
        assert_eq!(host.outcomes(), [(
            1,
            if case == "time" {
                SubAgentOutcome::TimedOut
            } else {
                SubAgentOutcome::Failed
            }
        )]);
    }
}

#[tokio::test]
async fn child_inherits_the_answering_fallback_without_access_to_other_routes() {
    let first = Script::new("first", [
        vec![E::Error(ModelError::Authentication)],
        answer(),
    ]);
    let second = Script::new("second", [spawn("child", json!({"task":"x"})), vec![
        E::Error(ModelError::Authentication),
    ]]);
    let third = Script::new("third", []);
    let mut turn = parent(&first);
    turn.fallbacks = vec![second.clone(), third.clone()];
    let host = Family::default();
    run(turn, &host).await.unwrap();
    assert_eq!(host.outcomes(), [(1, SubAgentOutcome::Failed)]);
    assert_eq!(second.requests.lock().unwrap().len(), 2);
    assert!(third.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nonstreaming_child_uses_the_same_permissions_and_never_invents_deltas() {
    let script = Script::new("main", []);
    for (name, arguments) in [
        ("spawn_agent", json!({"task":"x"})),
        ("double", json!({"value":21})),
    ] {
        script
            .completions
            .lock()
            .unwrap()
            .push_back(Ok(CompletionResponse {
                text: None,
                reasoning: None,
                tool_calls: vec![ToolCall {
                    id: "same-id".into(),
                    name: name.into(),
                    arguments,
                    metadata: None,
                    argument_diagnostic: None,
                }],
                usage: Usage::default(),
            }));
    }
    script.complete_next("child answer");
    script.complete_next("parent answer");
    let mut input = parent(&script);
    input.delivery = Delivery::Complete;
    let host = Family::default();
    let result = run(input, &host).await.unwrap();
    assert_eq!(result.text, "parent answer");
    assert_eq!(result.usage.input_tokens, 22);
    assert_eq!(host.outcomes(), [(1, SubAgentOutcome::Completed)]);
    assert_eq!(*host.record.executions.lock().unwrap(), [
        "moonkit-child-1:same-id"
    ]);
    assert!(
        !host
            .record
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, RunnerEvent::TextDelta(_)))
    );
}

#[tokio::test]
async fn child_inherits_only_activated_tools_and_cannot_search_the_parent_catalog() {
    use moonkit_harness::{ToolAudience, ToolCatalog, run_lazy};
    let mut activate = call(
        0,
        "enable-child",
        "tool_search",
        r#"{"name":"spawn_agent"}"#,
    );
    activate.extend(call(
        3,
        "enable-double",
        "tool_search",
        r#"{"name":"double"}"#,
    ));
    activate.push(done());
    let mut escaped = call(0, "escape", "tool_search", r#"{"name":"write"}"#);
    escaped.extend(call(1, "denied", "write", "{}"));
    escaped.push(done());
    let script = Script::new("p", [
        activate,
        spawn(
            "child",
            json!({"task":"compute","allow_tools":["double","tool_search","write"]}),
        ),
        escaped,
        invoke("allowed"),
        answer(),
        answer(),
    ]);
    let mut input = parent(&script);
    input.limits.max_auto_continues = 0;
    let mut tools = ToolCatalog::default();
    for schema in input.tools.drain(..) {
        tools.register_public(schema).unwrap();
    }
    let mut host = Family::default();
    host.policy.allowed_tools = vec!["double".into(), "tool_search".into(), "write".into()];
    run_lazy(input, &host, &tools, ToolAudience::Public)
        .await
        .unwrap();
    assert_eq!(host.outcomes(), [(1, SubAgentOutcome::Completed)]);
    assert_eq!(*host.record.executions.lock().unwrap(), [
        "moonkit-child-1:allowed"
    ]);
    let requests = script.requests.lock().unwrap();
    for (_, schemas) in &requests[2..5] {
        assert_eq!(schemas.iter().map(|s| &s["name"]).collect::<Vec<_>>(), [
            "double"
        ]);
    }
}

#[tokio::test]
async fn strict_null_child_options_have_the_same_scope_as_omitted_options() {
    for args in [
        json!({"task":"x"}),
        json!({"task":"x","context":null,"active_tools":null,"allow_tools":null,"deny_tools":null,"tool_choice":null,"delegate_only":null}),
    ] {
        let script = Script::new("active", [spawn("call", args), answer(), answer()]);
        let host = Family::default();
        run(parent(&script), &host).await.unwrap();
        assert_eq!(host.outcomes(), [(1, SubAgentOutcome::Completed)]);
        let requests = script.requests.lock().unwrap();
        assert_eq!(requests[1].1.len(), 1);
        assert_eq!(requests[1].1[0]["name"], "double");
    }
}
