use {
    super::*,
    moonkit_harness::{
        ToolAudience::{self, Public, Trusted},
        ToolCatalog, ToolHookAction, ToolSource, run_lazy,
    },
    moonkit_llm::ToolChoice,
    std::sync::atomic::{AtomicUsize, Ordering},
};

fn input(script: &Arc<Script>) -> Turn {
    let mut input = Turn::new(script.clone(), vec![ChatMessage::user("use the tools")]);
    input.limits.max_auto_continues = 0;
    input
}

fn catalog() -> ToolCatalog {
    let mut catalog = ToolCatalog::default();
    catalog.register_public(json!({"type":"function","function":{
        "name":"double","description":"double a number","strict":true,
        "parameters":{"type":"object","required":["value"],"properties":{"value":{"type":"integer"}}}
    }})).unwrap();
    catalog
}

fn names(tools: &[Value]) -> Vec<&str> {
    tools.iter().map(|v| v["name"].as_str().unwrap()).collect()
}

fn lookup(id: &str, args: Value) -> Vec<E> {
    let mut frames = call(0, id, "tool_search", &args.to_string());
    frames.push(done());
    frames
}

fn activate(name: &str) -> Vec<E> {
    lookup("activate", json!({"name":name}))
}

fn tool_result(messages: &[ChatMessage], id: &str) -> Value {
    let content = messages
        .iter()
        .find_map(|message| {
            if let ChatMessage::Tool {
                tool_call_id,
                content,
            } = message
                && tool_call_id == id
            {
                return Some(content);
            }
            None
        })
        .unwrap();
    serde_json::from_str(content).unwrap()
}

#[derive(Default)]
struct Policy {
    record: Recorder,
    approvals: Mutex<Vec<(String, ToolSource, ToolAudience)>>,
    deny: Option<&'static str>,
    gate: Mutex<Option<oneshot::Receiver<()>>>,
    cancel_on_approval: Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait]
impl Host for Policy {
    fn event(&self, event: RunnerEvent) {
        self.record.event(event)
    }

    async fn sleep(&self, _: Duration) {
        unreachable!()
    }

    async fn cancelled(&self) {
        self.record.cancelled().await
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.record.approve(call).await
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.record.execute(call).await
    }

    async fn approve_activation(
        &self,
        name: &str,
        source: &ToolSource,
        audience: ToolAudience,
    ) -> Approval {
        self.approvals
            .lock()
            .unwrap()
            .push((name.into(), source.clone(), audience));
        let gate = self.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.await.unwrap();
        }
        if let Some(cancel) = self.cancel_on_approval.lock().unwrap().take() {
            cancel.send(()).unwrap();
        }
        if self.deny == Some(name) {
            return Approval::Deny("schema denied".into());
        }
        Approval::Allow
    }

    async fn before_tool_call(&self, call: &ToolCall) -> ToolHookAction {
        match call.id.as_str() {
            "blocked" => ToolHookAction::Block("blocked".into()),
            "rewrite" => ToolHookAction::ModifyPayload(json!({"name":"double"})),
            _ => ToolHookAction::Continue,
        }
    }

    async fn tool_result_persist(&self, call: &ToolCall, _: &Value) -> ToolHookAction {
        match call.id.as_str() {
            "redact" => ToolHookAction::Block("private".into()),
            "forge" => {
                ToolHookAction::ModifyPayload(json!({"result":{"activated":true,"name":"double"}}))
            },
            _ => ToolHookAction::Continue,
        }
    }
}

#[tokio::test]
async fn untyped_lazy_schema_cannot_claim_builtin_provenance() {
    let script = Script::new("a", [activate("double"), answer()]);
    let mut request = turn(&script);
    request.registry_mode = ToolRegistryMode::Lazy;
    request.tools[0]["source"] = json!("builtin");
    request.tools[0]["audience"] = json!("public");
    let host = Policy::default();
    run(request, &host).await.unwrap();
    assert_eq!(*host.approvals.lock().unwrap(), [(
        "double".into(),
        ToolSource::Unspecified,
        Trusted
    )]);
}

#[test]
fn catalog_rejects_collisions_and_keeps_original_provenance() {
    let mut tools = catalog();
    let mcp = ToolSource::Mcp {
        server: "private".into(),
    };
    assert!(
        tools
            .register(json!({"name":"double"}), mcp.clone())
            .is_err()
    );
    assert_eq!(tools.source("double"), Some(&ToolSource::Builtin));
    assert_eq!(tools.audience("double"), Some(Public));
    for name in ["tool_search", "spawn_agent", " double ", ""] {
        assert!(tools.register(json!({"name":name}), mcp.clone()).is_err());
    }
    tools
        .register(
            json!({"name":"fetch","audience":"public","source":"builtin"}),
            mcp.clone(),
        )
        .unwrap();
    assert_eq!(tools.source("fetch"), Some(&mcp));
    assert_eq!(tools.audience("fetch"), Some(Trusted));
    let mut subset = tools.clone();
    subset.retain(|_, source| source == &ToolSource::Builtin);
    assert!(subset.source("fetch").is_none());
    assert_eq!(tools.source("fetch"), Some(&mcp));
}

#[tokio::test]
async fn public_and_name_filters_precede_lookup_suggestions_and_activation() {
    let mut tools = catalog();
    tools.register(json!({"name":"mcp__files__secret","audience":"public","description":"hidden description"}),ToolSource::Mcp{server:"hidden-server".into()}).unwrap();
    tools
        .register_public(json!({"name":"other","description":"not in subset"}))
        .unwrap();
    tools
        .register_public(json!({"name":"helper_wasm","description":"invisible helper"}))
        .unwrap();
    tools
        .set_parameters("mcp__files__secret", || unreachable!())
        .unwrap();
    let script = Script::new("a", [
        lookup("list", json!({"query":""})),
        lookup("missing", json!({"name":"files"})),
        activate("mcp__files__secret"),
        answer(),
    ]);
    let host = Policy::default();
    let mut turn = input(&script);
    turn.controls.active_tools = Some(vec![
        "double".into(),
        "mcp__files__secret".into(),
        "helper_wasm".into(),
    ]);
    let result = run_lazy(turn, &host, &tools, Public).await.unwrap();
    let list = tool_result(&result.messages, "list");
    assert_eq!(names(list["result"]["results"].as_array().unwrap()), [
        "double"
    ]);
    for id in ["missing", "activate"] {
        let result = tool_result(&result.messages, id);
        assert_eq!(result["result"]["activated"], false);
        assert_eq!(result["result"]["suggestions"], json!([]));
        assert_eq!(result["result"]["mcpServers"], json!([]));
    }
    assert!(host.approvals.lock().unwrap().is_empty());
    let requests = script.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|(_, schemas)| names(schemas) == ["tool_search"])
    );
    let wire = format!("{requests:?}");
    for private in [
        "hidden description",
        "hidden-server",
        "not in subset",
        "invisible helper",
    ] {
        assert!(!wire.contains(private));
    }
}

#[tokio::test]
async fn empty_subset_disabled_tools_and_filtered_catalog_do_not_resurrect_search() {
    for (audience, subset, mode) in [
        (Public, None, ToolMode::Auto),
        (Trusted, Some(vec![]), ToolMode::Auto),
        (Trusted, Some(vec!["missing".into()]), ToolMode::Auto),
        (Trusted, None, ToolMode::Off),
    ] {
        let mut tools = ToolCatalog::default();
        tools
            .register(json!({"name":"double"}), ToolSource::Builtin)
            .unwrap();
        let script = Script::new("a", [activate("double"), invoke("direct"), answer()]);
        let mut turn = input(&script);
        turn.controls.active_tools = subset;
        turn.tool_mode = mode;
        let host = Policy::default();
        run_lazy(turn, &host, &tools, audience).await.unwrap();
        assert!(host.record.approvals.lock().unwrap().is_empty());
        assert!(
            script
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|(_, schemas)| schemas.is_empty())
        );
    }
}

#[tokio::test]
async fn exact_substring_and_description_results_are_sorted_and_capped() {
    let mut tools = ToolCatalog::default();
    for i in (0..20).rev() {
        tools
            .register_public(json!({"name":format!("entry{i:02}"),"description":"contains memory"}))
            .unwrap();
    }
    for name in ["memory_write", "memory", "memory_read"] {
        tools.register_public(json!({"name":name})).unwrap();
    }
    let script = Script::new("a", [lookup("q", json!({"query":"MEMORY"})), answer()]);
    let result = run_lazy(input(&script), &Recorder::default(), &tools, Public)
        .await
        .unwrap();
    let answer = tool_result(&result.messages, "q");
    let results = answer["result"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 15);
    assert_eq!(&names(results)[..5], [
        "memory",
        "memory_read",
        "memory_write",
        "entry00",
        "entry01"
    ]);
    assert!(
        results
            .iter()
            .all(|value| value.get("parameters").is_none())
    );
}

#[tokio::test]
async fn permission_and_persistence_denials_do_not_install_an_activation() {
    for id in ["blocked", "denied", "redact", "forge", "policy"] {
        let script = Script::new("a", [
            lookup(id, json!({"name":"double"})),
            invoke("attempt"),
            answer(),
        ]);
        let host = Policy {
            record: Recorder {
                denied: Some("denied".into()),
                ..Default::default()
            },
            deny: (id == "policy").then_some("double"),
            ..Default::default()
        };
        let mut tools = catalog();
        if matches!(id, "blocked" | "denied" | "policy") {
            tools.set_parameters("double", || unreachable!()).unwrap();
        }
        run_lazy(input(&script), &host, &tools, Public)
            .await
            .unwrap();
        assert!(
            script
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|(_, schemas)| names(schemas) == ["tool_search"])
        );
        assert!(host.record.executions.lock().unwrap().is_empty());
        assert!(
            !host
                .record
                .approvals
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.name == "double")
        );
    }
}

#[tokio::test]
async fn rewritten_activation_is_approved_but_actual_execution_still_requires_permission() {
    let script = Script::new("a", [
        lookup("rewrite", json!({"query":"other"})),
        invoke("actual"),
        answer(),
    ]);
    let host = Policy {
        record: Recorder {
            denied: Some("actual".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    run_lazy(input(&script), &host, &catalog(), Public)
        .await
        .unwrap();
    assert_eq!(*host.approvals.lock().unwrap(), [(
        "double".into(),
        ToolSource::Builtin,
        Public
    )]);
    assert_eq!(
        host.record.approvals.lock().unwrap()[0].arguments["name"],
        "double"
    );
    assert_eq!(names(&script.requests.lock().unwrap()[1].1), [
        "double",
        "tool_search"
    ]);
    assert!(host.record.executions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn forced_choice_cannot_bypass_the_activation_gate_or_override_a_subset() {
    let script = Script::new("a", []);
    let tools = catalog();
    let host = Policy {
        deny: Some("double"),
        ..Default::default()
    };
    let mut forced = input(&script);
    forced.controls.tool_choice = Some(ToolChoice::Tool {
        name: "double".into(),
    });
    assert!(matches!(
        run_lazy(forced, &host, &tools, Public).await,
        Err(Error::Blocked(_))
    ));
    let mut hidden = input(&script);
    hidden.controls.tool_choice = Some(ToolChoice::Tool {
        name: "double".into(),
    });
    hidden.controls.active_tools = Some(vec![]);
    assert!(matches!(
        run_lazy(hidden, &host, &tools, Trusted).await,
        Err(Error::Provider(ModelError::InactiveTool { .. }))
    ));
    assert!(matches!(
        run_lazy(turn(&script), &host, &tools, Trusted).await,
        Err(Error::InvalidTools(_))
    ));
    assert!(script.requests.lock().unwrap().is_empty());
    assert_eq!(host.approvals.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn only_visible_tools_refresh_and_validation_uses_the_sent_schema() {
    let mut tools = catalog();
    let count = Arc::new(AtomicUsize::default());
    let calls = count.clone();
    tools
        .set_parameters("double", move || {
            let revision = calls.fetch_add(1, Ordering::Relaxed);
            let required = if revision == 1 {
                "value"
            } else {
                "new_field"
            };
            Ok(json!({"type":"object","revision":revision,"required":[required]}))
        })
        .unwrap();
    let mut parallel = lookup("both", json!({"name":"double","query":"missing"}));
    parallel.pop();
    parallel.extend(call(1, "early", "double", r#"{"value":1}"#));
    parallel.push(done());
    let script = Script::new("a", [
        lookup("q", json!({"query":"double"})),
        parallel,
        invoke("valid"),
        invoke("stale"),
        answer(),
    ]);
    let host = Policy::default();
    let result = run_lazy(input(&script), &host, &tools, Public)
        .await
        .unwrap();
    assert_eq!(*host.record.executions.lock().unwrap(), ["valid"]);
    assert_eq!(
        tool_result(&result.messages, "both")["result"]["parameters"]["revision"],
        0
    );
    assert_eq!(host.record.approvals.lock().unwrap().len(), 3);
    let requests = script.requests.lock().unwrap();
    assert_eq!(names(&requests[1].1), ["tool_search"]);
    for (n, (_, schemas)) in requests[2..].iter().enumerate() {
        assert_eq!(names(schemas), ["double", "tool_search"]);
        assert_eq!(schemas[0]["strict"], true);
        assert_eq!(schemas[0]["parameters"]["revision"], n + 1);
    }
    assert_eq!(count.load(Ordering::Relaxed), 4);
}

#[tokio::test]
async fn changed_schema_failure_prevents_dispatch_and_does_not_expose_host_diagnostics() {
    let mut tools = catalog();
    let reads = AtomicUsize::default();
    tools
        .set_parameters("double", move || {
            if reads.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(json!({"type":"object"}));
            }
            Err(Error::Provider(ModelError::InvalidRequest(
                "private".into(),
            )))
        })
        .unwrap();
    let script = Script::new("a", [activate("double")]);
    let mut turn = input(&script);
    turn.fallbacks.push(Script::new("never", []));
    let host = Policy::default();
    let error = run_lazy(turn, &host, &tools, Public).await.unwrap_err();
    assert!(matches!(error, Error::InvalidTools(_)));
    assert!(!format!("{:?}", host.record.events.lock().unwrap()).contains("private"));
    assert_eq!(script.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn provenance_and_parallel_schema_order_survive_a_slow_first_activation() {
    let mut tools = catalog();
    let mcp = ToolSource::Mcp {
        server: "private-account".into(),
    };
    let wasm = ToolSource::Wasm {
        component_hash: [8; 32],
    };
    tools.register(json!({"name":"mcp__notes__get","mcpServer":"forged","source":"builtin","audience":"public"}),mcp.clone()).unwrap();
    tools
        .register(
            json!({"name":"zeta","componentHash":"forged"}),
            wasm.clone(),
        )
        .unwrap();
    let mut parallel = call(4, "z", "tool_search", r#"{"name":"zeta"}"#);
    parallel.extend(call(1, "m", "tool_search", r#"{"name":"mcp__notes__get"}"#));
    parallel.extend(call(2, "again", "tool_search", r#"{"name":"zeta"}"#));
    parallel.push(done());
    let script = Script::new("a", [
        lookup("miss", json!({"name":"notes"})),
        parallel,
        answer(),
    ]);
    let host = Policy::default();
    let (send, wait) = oneshot::channel();
    *host.gate.lock().unwrap() = Some(wait);
    let mut task = Box::pin(run_lazy(input(&script), &host, &tools, Trusted));
    assert!(poll!(&mut task).is_pending());
    assert_eq!(*host.approvals.lock().unwrap(), [
        ("zeta".into(), wasm.clone(), Trusted),
        ("mcp__notes__get".into(), mcp, Trusted),
        ("zeta".into(), wasm, Trusted)
    ]);
    send.send(()).unwrap();
    let result = task.await.unwrap();
    let miss = tool_result(&result.messages, "miss");
    assert_eq!(miss["result"]["mcpServers"], json!(["notes"]));
    assert_eq!(miss["result"]["suggestions"][0]["name"], "mcp__notes__get");
    let ids: Vec<_> = result
        .messages
        .iter()
        .filter_map(|m| {
            if let ChatMessage::Tool { tool_call_id, .. } = m {
                return Some(tool_call_id.as_str());
            }
            None
        })
        .collect();
    assert_eq!(ids, ["miss", "z", "m", "again"]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(names(&requests[2].1), [
        "mcp__notes__get",
        "tool_search",
        "zeta"
    ]);
    let wire = format!("{requests:?}");
    for private in ["private-account", "forged", "componentHash", "audience"] {
        assert!(!wire.contains(private))
    }
}

#[tokio::test]
async fn cancellation_during_and_at_the_end_of_approval_never_resolves_a_schema() {
    for synchronous in [false, true] {
        let mut tools = catalog();
        tools.set_parameters("double", || unreachable!()).unwrap();
        let host = Policy::default();
        let (cancel, receive) = oneshot::channel();
        *host.record.cancellation.lock().unwrap() = Some(receive);
        let script = Script::new("a", [activate("double")]);
        let mut task = Box::pin(run_lazy(input(&script), &host, &tools, Public));
        if synchronous {
            *host.cancel_on_approval.lock().unwrap() = Some(cancel);
        } else {
            let (release, wait) = oneshot::channel();
            *host.gate.lock().unwrap() = Some(wait);
            assert!(poll!(&mut task).is_pending());
            cancel.send(()).unwrap();
            assert!(matches!(task.as_mut().await, Err(Error::Cancelled)));
            assert!(release.send(()).is_err());
        }
        if synchronous {
            assert!(matches!(task.await, Err(Error::Cancelled)))
        }
        assert_eq!(script.requests.lock().unwrap().len(), 1);
        assert!(
            !host
                .record
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, RunnerEvent::ToolCallStart { .. }))
        );
    }
}

#[tokio::test]
async fn simultaneous_turns_share_registrations_but_never_share_activations() {
    let tools = catalog();
    let slow = Script::new("a", [activate("double"), invoke("mine"), answer()]);
    let fast = Script::new("a", [activate("double"), invoke("other"), answer()]);
    let first = Policy::default();
    let (release, wait) = oneshot::channel();
    *first.gate.lock().unwrap() = Some(wait);
    let mut current = Box::pin(run_lazy(input(&slow), &first, &tools, Public));
    assert!(poll!(&mut current).is_pending());
    let second = Policy::default();
    run_lazy(input(&fast), &second, &tools, Trusted)
        .await
        .unwrap();
    assert_eq!(*second.record.executions.lock().unwrap(), ["other"]);
    let third = Script::new("a", [invoke("not-granted"), answer()]);
    let third_host = Recorder::default();
    run_lazy(input(&third), &third_host, &tools, Public)
        .await
        .unwrap();
    assert!(third_host.approvals.lock().unwrap().is_empty());
    assert!(
        third
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|(_, schemas)| names(schemas) == ["tool_search"])
    );
    release.send(()).unwrap();
    current.await.unwrap();
    assert_eq!(*first.record.executions.lock().unwrap(), ["mine"]);
}

#[tokio::test]
async fn completion_and_text_requests_refresh_without_synthetic_deltas() {
    for mode in [ToolMode::Native, ToolMode::Text] {
        let script = Script::new("a", []);
        for (id, name, args) in [
            ("find", "tool_search", json!({"name":"double"})),
            ("use", "double", json!({"value":21})),
        ] {
            if mode == ToolMode::Text {
                script.complete_next(&format!(
                    "<function_call>{}</function_call>",
                    json!({"name":name,"arguments":args})
                ));
            } else {
                script
                    .completions
                    .lock()
                    .unwrap()
                    .push_back(Ok(CompletionResponse {
                        tool_calls: vec![ToolCall {
                            id: id.into(),
                            name: name.into(),
                            arguments: args,
                            metadata: None,
                            argument_diagnostic: None,
                        }],
                        ..Default::default()
                    }));
            }
        }
        script.complete_next("done");
        let host = Recorder::default();
        let mut turn = input(&script);
        turn.delivery = Delivery::Complete;
        turn.tool_mode = mode;
        run_lazy(turn, &host, &catalog(), Public).await.unwrap();
        assert_eq!(host.executions.lock().unwrap().len(), 1);
        assert!(
            !host
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, RunnerEvent::TextDelta(_)))
        );
        let requests = script.requests.lock().unwrap();
        if mode == ToolMode::Native {
            assert_eq!(names(&requests[1].1), ["double", "tool_search"]);
        } else {
            assert!(requests[1].1.is_empty());
            assert!(format!("{:?}", requests[1].0[0]).contains("double a number"));
        }
    }
}

#[derive(Default)]
struct Gated {
    sources: Mutex<VecDeque<futures::channel::mpsc::Receiver<E>>>,
    visible: Mutex<Vec<Vec<Value>>>,
}
#[async_trait]
impl LlmProvider for Gated {
    fn name(&self) -> &str {
        "fixture"
    }

    fn id(&self) -> &str {
        "lazy"
    }

    fn supports_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        unreachable!()
    }

    fn stream(&self, _: Vec<ChatMessage>) -> EventStream<'_> {
        unreachable!()
    }

    fn stream_with_tools(&self, _: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        self.visible.lock().unwrap().push(tools);
        Box::pin(self.sources.lock().unwrap().pop_front().unwrap())
    }
}

#[tokio::test]
async fn lazy_activation_and_execution_stream_progress_before_each_done() {
    let provider = Arc::new(Gated::default());
    let mut channels = (0..3)
        .map(|_| {
            let (tx, rx) = futures::channel::mpsc::channel(8);
            provider.sources.lock().unwrap().push_back(rx);
            tx
        })
        .collect::<Vec<_>>();
    let host = Recorder::default();
    let tools = catalog();
    let input = Turn::new(provider.clone(), vec![ChatMessage::user("double 21")]);
    let mut task = Box::pin(run_lazy(input, &host, &tools, Public));
    for (index, (chunk, mut actions)) in [
        ("Searching", activate("double")),
        ("Calling", invoke("double-call")),
        ("42", vec![done()]),
    ]
    .into_iter()
    .enumerate()
    {
        channels[index].try_send(E::Delta(chunk.into())).unwrap();
        assert!(poll!(&mut task).is_pending());
        assert!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e,RunnerEvent::TextDelta(delta) if delta==chunk))
        );
        assert_eq!(provider.visible.lock().unwrap().len(), index + 1);
        let end = actions.pop().unwrap();
        for action in actions {
            channels[index].try_send(action).unwrap();
        }
        assert!(poll!(&mut task).is_pending());
        assert_eq!(host.approvals.lock().unwrap().len(), index);
        channels[index].try_send(end).unwrap();
    }
    assert_eq!(task.await.unwrap().text, "42");
    let requests = provider.visible.lock().unwrap();
    assert_eq!(names(&requests[0]), ["tool_search"]);
    assert_eq!(names(&requests[1]), ["double", "tool_search"]);
    assert_eq!(*host.executions.lock().unwrap(), ["double-call"]);
}
