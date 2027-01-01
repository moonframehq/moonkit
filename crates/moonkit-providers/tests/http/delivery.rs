use super::*;

pub(super) async fn assert_lost_response(make: impl Fn(&Fixture) -> Box<dyn LlmProvider>) {
    for reply in [
        "",
        "HTTP/1.1 200 OK\r\nContent-Length: 200\r\nConnection: close\r\n\r\n{",
        "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n",
        "HTTP/1.1 503 Unavailable\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"rate_limit_exceeded\",\"type\":\"rate_limit_error\",\"message\":\"private\"}}",
    ] {
        for streaming in [false, true] {
            let f = fixture(reply.into(), String::new()).await;
            let model = make(&f);
            let messages = vec![ChatMessage::user("hello")];
            let error = if streaming {
                let events = model.stream(messages).collect::<Vec<_>>().await;
                let [StreamEvent::Error(error)] = events.as_slice() else {
                    panic!("{events:?}")
                };
                error.clone()
            } else {
                model.complete(&messages, &[]).await.unwrap_err()
            };
            assert!(f.request.await.unwrap().0.starts_with("post "));
            assert!(
                matches!(error, Error::DeliveryUnknown),
                "{reply:?} streaming={streaming} {error:?}"
            );
        }
    }
}

#[tokio::test]
async fn losing_a_post_before_headers_or_while_reading_a_body_prevents_replay() {
    assert_lost_response(|f| Box::new(f.endpoint.model("fixture"))).await;
}

#[tokio::test]
async fn accepted_responses_cannot_reclassify_themselves_as_safe_rejections() {
    for code in ["rate_limit_exceeded", "invalid_api_key"] {
        let body = json!({"error":{"code":code}});
        let f = fixture(format!("{JSON}{body}"), String::new()).await;
        let model = f.endpoint.model("fixture");
        assert!(matches!(
            model.complete(&[], &[]).await,
            Err(Error::DeliveryUnknown)
        ));
        f.request.await.unwrap();
        for first in [String::new(), buffered_tool()] {
            let f = fixture(
                format!("{SSE}{first}event: error\r\n{}", event(body.clone())),
                String::new(),
            )
            .await;
            check_interrupted(f).await;
        }
    }
}

fn buffered_tool() -> String {
    delta(
        json!({"tool_calls":[{"index":2,"id":"call","function":{"name":"double","arguments":"{}"}}]}),
    )
}

async fn check_interrupted(f: Fixture) {
    let events = f
        .endpoint
        .model("test")
        .stream_with_tools(vec![], tools())
        .collect::<Vec<_>>()
        .await;
    assert!(
        matches!(
            events.last(),
            Some(StreamEvent::Error(Error::DeliveryUnknown))
        ),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| matches!(
        e,
        StreamEvent::Done(_) | StreamEvent::ToolCallComplete { .. }
    )));
    f.request.await.unwrap();
}

#[tokio::test]
async fn no_output_or_only_buffered_calls_are_still_ambiguous() {
    for tail in [
        String::new(),
        "data: [DONE]\r\n\r\n".into(),
        buffered_tool(),
    ] {
        check_interrupted(fixture(format!("{SSE}{tail}"), String::new()).await).await;
    }
}

#[tokio::test]
async fn connection_refused_is_provably_pre_dispatch() {
    // Reserve a port without listening so a peer cannot race us to bind it.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = socket.local_addr().unwrap();
    let model = Endpoint::new("test", &format!("http://{address}/v1"), None)
        .unwrap()
        .model("test");
    let error = model.complete(&[], &[]).await.unwrap_err();
    assert!(matches!(error, Error::NotSent), "{error:?}");
}

#[tokio::test]
async fn context_exhaustion_after_acceptance_keeps_the_diagnosis_and_stops_replay() {
    use moonkit_providers::Protocol;
    let rejection = json!({"error":{"code":"context_length_exceeded"}});
    let f = fixture(format!("{JSON}{rejection}"), String::new()).await;
    assert!(matches!(
        f.endpoint.model("test").complete(&[], &[]).await,
        Err(Error::ContextLengthInterrupted)
    ));
    f.request.await.unwrap();
    for (wire, first, failure) in [
        (
            Protocol::ChatCompletions,
            String::new(),
            event(rejection.clone()),
        ),
        (
            Protocol::ChatCompletions,
            delta(json!({"content":"partial"})),
            event(rejection.clone()),
        ),
        (
            Protocol::ChatCompletions,
            buffered_tool(),
            format!("event: error\r\n{}", event(rejection)),
        ),
        (
            Protocol::Responses,
            event(json!({"type":"response.output_text.delta","delta":"partial"})),
            event(
                json!({"type":"response.failed","response":{"error":{"code":"context_length_exceeded"}}}),
            ),
        ),
        (
            Protocol::Anthropic,
            event(
                json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"partial"}}),
            ),
            event(
                json!({"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}),
            ),
        ),
    ] {
        let f = fixture(format!("{SSE}{first}{failure}"), String::new()).await;
        let events = f
            .endpoint
            .with_protocol(wire)
            .model("test")
            .stream_with_tools(vec![], tools())
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(
                events.last(),
                Some(StreamEvent::Error(Error::ContextLengthInterrupted))
            ),
            "{events:?}"
        );
        if first.contains("partial") {
            assert!(matches!(events.first(),Some(StreamEvent::Delta(text)) if text=="partial"));
        }
        assert!(!events.iter().any(|e| matches!(
            e,
            StreamEvent::Done(_) | StreamEvent::ToolCallComplete { .. }
        )));
        f.request.await.unwrap();
    }
}
