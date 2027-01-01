//! The server never ends the HTTP body. A terminal event or cancellation
//! must release it even if the caller never polls the stream again.
use {super::*, std::io::ErrorKind, tokio::io::AsyncReadExt};

fn models(base: &str) -> Vec<Box<dyn LlmProvider>> {
    let native = Endpoint::new("native", base, Some("fixture"))
        .unwrap()
        .model("model");
    let models: Vec<Box<dyn LlmProvider>> = vec![Box::new(native)];
    #[cfg(any(feature = "provider-async-openai", feature = "provider-genai"))]
    let models = models
        .into_iter()
        .chain(sdk::SDKS.iter().map(|sdk| sdk.provider(base)))
        .collect();
    models
}

fn text(s: &str) -> String {
    let body = json!({"id":"sample","object":"chat.completion.chunk","created":42,"model":"model","choices":[{"index":0,"delta":{"content":s}}]});
    format!("data: {body}\n\n")
}

async fn disconnected(socket: &mut TcpStream) {
    let mut byte = [0];
    match socket.read(&mut byte).await {
        Ok(0) => {},
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ) => {},
        other => panic!("unexpected socket state {other:?}"),
    }
}

async fn terminal(end: &str, success: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for model in models(&format!("http://{}/v1", listener.local_addr().unwrap())) {
        let (gate, release) = oneshot::channel();
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket
                .write_all(format!("{SSE}{}", text("ready")).as_bytes())
                .await
                .unwrap();
            release.await.unwrap();
            socket.write_all(end.as_bytes()).await.unwrap();
            disconnected(&mut socket).await;
        };
        let mut stream = model.stream(vec![ChatMessage::user("hi")]);
        let read = async {
            assert!(matches!(stream.next().await,Some(StreamEvent::Delta(s)) if s=="ready"));
            gate.send(()).unwrap();
            let event = stream.next().await;
            if success {
                assert!(matches!(event, Some(StreamEvent::Done(_))), "{event:?}");
            } else {
                assert!(
                    matches!(
                        event,
                        Some(StreamEvent::Error(
                            Error::Protocol(_) | Error::DeliveryUnknown
                        ))
                    ),
                    "{event:?}"
                );
            }
        };
        timeout(Duration::from_secs(4), async { tokio::join!(serve, read) })
            .await
            .expect("terminal event retained connection");
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn done_releases_stalled_body_before_the_next_poll() {
    terminal("data: [DONE]\n\n", true).await;
}

#[tokio::test]
async fn malformed_event_releases_stalled_body_before_the_next_poll() {
    terminal("data: {\n\n", false).await;
}

#[tokio::test]
async fn partial_utf8_and_crlf_are_not_message_boundaries() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for model in models(&format!("http://{}/v1", listener.local_addr().unwrap())) {
        let (gate, release) = oneshot::channel();
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await.unwrap();
            let first = text("🦀").replace('\n', "\r\n");
            let offset = first.find('🦀').unwrap() + 2;
            let bytes = first.as_bytes();
            for chunk in [&bytes[..offset], &bytes[offset..bytes.len() - 1], b"\n"] {
                socket
                    .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await
                    .unwrap();
                socket.write_all(chunk).await.unwrap();
                socket.write_all(b"\r\n").await.unwrap();
            }
            release.await.unwrap();
            let tail = text(&"x".repeat(256 * 1024)) + "data: [DONE]\n\n";
            socket
                .write_all(format!("{:x}\r\n{tail}\r\n0\r\n\r\n", tail.len()).as_bytes())
                .await
                .unwrap();
        };
        let read = async {
            let mut stream = model.stream(vec![ChatMessage::user("hi")]);
            let first = stream.next().await;
            assert!(
                matches!(&first,Some(StreamEvent::Delta(s)) if s=="🦀"),
                "{first:?}"
            );
            gate.send(()).unwrap();
            assert!(
                matches!(stream.next().await,Some(StreamEvent::Delta(s)) if s=="x".repeat(256*1024))
            );
            assert!(matches!(stream.next().await, Some(StreamEvent::Done(_))));
        };
        timeout(Duration::from_secs(8), async { tokio::join!(serve, read) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn cancelling_a_pending_read_releases_a_partial_record() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for model in models(&format!("http://{}/v1", listener.local_addr().unwrap())) {
        let (sent, gate) = oneshot::channel();
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket
                .write_all(format!("{SSE}data: {{\"body\":\"{}", "x".repeat(512 * 1024)).as_bytes())
                .await
                .unwrap();
            sent.send(()).unwrap();
            disconnected(&mut socket).await;
        };
        let read = async {
            let mut stream = model.stream(vec![ChatMessage::user("hi")]);
            tokio::select! {
                biased;
                event=stream.next()=>panic!("partial event published: {event:?}"),
                _=gate=>drop(stream),
            }
        };
        timeout(Duration::from_secs(8), async { tokio::join!(serve, read) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn unterminated_oversize_line_stops_without_waiting_for_a_delimiter() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for model in models(&format!("http://{}/v1", listener.local_addr().unwrap())) {
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket.write_all(SSE.as_bytes()).await.unwrap();
            let chunk = vec![b'a'; 64 * 1024];
            for _ in 0..128 {
                socket.write_all(&chunk).await.unwrap();
            }
            socket.write_all(b"x").await.unwrap();
            disconnected(&mut socket).await;
        };
        let mut events = model.stream(vec![ChatMessage::user("hi")]);
        let read = async {
            assert!(matches!(
                events.next().await,
                Some(StreamEvent::Error(Error::Protocol(_)))
            ));
        };
        timeout(Duration::from_secs(15), async { tokio::join!(serve, read) })
            .await
            .unwrap();
        assert!(events.next().await.is_none());
    }
}

#[tokio::test]
async fn split_thinking_tags_and_many_alternating_fragments_keep_order() {
    let batch = "a<think>🦀</think>".repeat(4096);
    let first = delta(json!({"content":"start<th"}));
    let tail =
        delta(json!({"content":format!("ought>plan</thought>{batch}end")})) + "data: [DONE]\n\n";
    let f = fixture(format!("{SSE}{first}"), tail).await;
    let model = f.endpoint.model("test");
    let mut events = model.stream(vec![]);
    assert!(matches!(events.next().await,Some(StreamEvent::Delta(text)) if text=="start"));
    f.gate.send(()).unwrap();
    assert!(matches!(events.next().await,Some(StreamEvent::ReasoningDelta(text)) if text=="plan"));
    for _ in 0..4096 {
        assert!(matches!(events.next().await,Some(StreamEvent::Delta(text)) if text=="a"));
        assert!(
            matches!(events.next().await,Some(StreamEvent::ReasoningDelta(text)) if text=="🦀")
        );
    }
    assert!(matches!(events.next().await,Some(StreamEvent::Delta(text)) if text=="end"));
    assert!(matches!(events.next().await, Some(StreamEvent::Done(_))));
    f.request.await.unwrap();
}

#[tokio::test]
async fn a_broken_tool_fragment_is_never_repaired_at_end_of_stream() {
    let first = delta(
        json!({"tool_calls":[{"index":7,"id":"id","function":{"name":"double","arguments":"{\"value\":"}}]}),
    );
    let tail = delta(json!({"tool_calls":[{"index":7,"function":{"arguments":"2"}}]}))
        + "data: [DONE]\n\n";
    let f = fixture(format!("{SSE}{first}"), tail).await;
    let model = f.endpoint.model("model");
    let mut events = model.stream_with_tools(vec![], tools());
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::ToolCallStart { index: 7, .. })
    ));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::ToolCallArgumentsDelta { index: 7, .. })
    ));
    f.gate.send(()).unwrap();
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::ToolCallArgumentsDelta { index: 7, .. })
    ));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Error(Error::DeliveryUnknown))
    ));
    assert!(events.next().await.is_none());
    f.request.await.unwrap();
}
