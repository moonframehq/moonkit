use {
    super::*,
    futures_util::SinkExt,
    moonkit_llm::ProviderStreamTransport,
    moonkit_providers::{Protocol, Provider},
    tokio_tungstenite::{accept_async, tungstenite::Message},
};

fn provider(listener: &TcpListener) -> Provider {
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    Endpoint::new("local", &url, Some("fixture"))
        .unwrap()
        .with_protocol(Protocol::Responses)
        .model("fixture")
        .with_stream_transport(ProviderStreamTransport::Auto)
}

#[tokio::test]
async fn reuses_one_connection_and_gates_both_responses() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let (release, mut released) = tokio::sync::mpsc::channel(1);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        for index in 0..2 {
            let frame = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let sent: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(sent["type"], "response.create");
            assert_eq!(sent["model"], "fixture");
            assert!(sent["input"].is_array());
            assert_eq!(sent["store"], false);
            for field in ["response", "stream", "background"] {
                assert!(sent.get(field).is_none(), "{sent}");
            }
            if index == 1 {
                assert_eq!(sent["tools"][0]["name"], "double")
            }
            let first = json!({"type":"response.output_text.delta","delta":"Checking "});
            socket
                .send(Message::Text(first.to_string().into()))
                .await
                .unwrap();
            assert_eq!(released.recv().await, Some(index));
            let done = json!({"type":"response.completed","response":{"usage":{"input_tokens":9,"output_tokens":4}}});
            socket
                .send(Message::Text(done.to_string().into()))
                .await
                .unwrap();
        }
    });
    timeout(Duration::from_secs(5), async {
        for index in 0..2 {
            let mut stream = if index == 0 {
                model.stream(vec![])
            } else {
                model.stream_with_tools(vec![], tools())
            };
            let first = stream.next().await;
            assert!(
                matches!(first,Some(StreamEvent::Delta(ref s)) if s=="Checking "),
                "{first:?}"
            );
            release.send(index).await.unwrap();
            assert!(matches!(
                stream.next().await,
                Some(StreamEvent::Done(Usage {
                    input_tokens: 9,
                    output_tokens: 4,
                    ..
                }))
            ));
            assert!(stream.next().await.is_none());
        }
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn auto_falls_back_to_sse_on_rejected_upgrade_before_sending_model_input() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (header, body) = read_request(&mut socket).await;
        assert!(header.starts_with("get /v1/responses "));
        assert!(header.contains("authorization: bearer fixture"));
        assert_eq!(body, Value::Null);
        socket
            .write_all(
                b"HTTP/1.1 426 Upgrade Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().await.unwrap();
        let (header, body) = read_request(&mut socket).await;
        assert!(header.starts_with("post /v1/responses "));
        assert_eq!(body["stream"], true);
        let text = event(json!({"type":"response.output_text.delta","delta":"fallback"}));
        let done = event(json!({"type":"response.completed"}));
        socket
            .write_all(format!("{SSE}{text}{done}").as_bytes())
            .await
            .unwrap();
    });
    let all = timeout(
        Duration::from_secs(5),
        model
            .stream(vec![ChatMessage::user("test")])
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    assert!(
        matches!(all.as_slice(),[StreamEvent::Delta(s),StreamEvent::Done(_)] if s=="fallback"),
        "{all:?}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn socket_loss_after_first_delta_cannot_replay_the_turn() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(socket).await.unwrap();
        socket.next().await.unwrap().unwrap();
        let text = json!({"type":"response.output_text.delta","delta":"only once"});
        socket
            .send(Message::Text(text.to_string().into()))
            .await
            .unwrap();
        socket.close(None).await.unwrap();
        listener
    });
    let all = timeout(
        Duration::from_secs(5),
        model.stream(vec![]).collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    assert!(
        matches!(all.as_slice(), [
            StreamEvent::Delta(_),
            StreamEvent::Error(Error::DeliveryUnknown)
        ]),
        "{all:?}"
    );
    drop(server.await.unwrap());
}

#[tokio::test]
async fn rate_limited_upgrade_keeps_retry_delay_and_never_falls_back() {
    let f = fixture(
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"rate_limit_exceeded\"}}".into(),
        String::new()
    ).await;
    let provider = f
        .endpoint
        .with_protocol(Protocol::Responses)
        .model("fixture")
        .with_stream_transport(ProviderStreamTransport::Auto);
    let result = provider.stream(vec![]).collect::<Vec<_>>().await;
    assert!(
        matches!(result.as_slice(), [StreamEvent::Error(Error::RateLimited { retry_after: Some(delay) })] if *delay == Duration::from_secs(7))
    );
    assert!(f.request.await.unwrap().0.starts_with("get /v1/responses "));
}

#[tokio::test]
async fn socket_closing_before_output_does_not_replay_a_sent_create() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(socket).await.unwrap();
        let create = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&create).unwrap()["type"],
            "response.create"
        );
        socket.close(None).await.unwrap();
        listener
    });
    let events = timeout(
        Duration::from_secs(5),
        model.stream(vec![]).collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    assert!(
        matches!(events.as_slice(), [StreamEvent::Error(
            Error::DeliveryUnknown
        )]),
        "{events:?}"
    );
    drop(server.await.unwrap());
}

#[tokio::test]
async fn auto_can_use_sse_when_a_gateway_ignores_the_upgrade() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (headers, body) = read_request(&mut socket).await;
        assert!(headers.starts_with("get /v1/responses "));
        assert!(body.is_null());
        socket
            .write_all(format!("{JSON}{{}}").as_bytes())
            .await
            .unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().await.unwrap();
        let (headers, body) = read_request(&mut socket).await;
        assert!(headers.starts_with("post /v1/responses "));
        assert_eq!(body["tools"][0]["name"], "double");
        let terminal = event(
            json!({"type":"response.completed","response":{"output":[{"type":"function_call","name":"double","call_id":"tc","arguments":"{}"}]}}),
        );
        socket
            .write_all(format!("{SSE}{terminal}").as_bytes())
            .await
            .unwrap();
    });
    timeout(Duration::from_secs(5), async {
        let events = model
            .stream_with_tools(vec![], tools())
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.as_slice(), [
                StreamEvent::ToolCallStart { .. },
                StreamEvent::ToolCallArgumentsDelta { .. },
                StreamEvent::ToolCallComplete { .. },
                StreamEvent::Done(_)
            ]),
            "{events:?}"
        );
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelled_socket_is_closed_and_never_reused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(socket).await.unwrap();
        socket.next().await.unwrap().unwrap();
        let delta = json!({"type":"response.output_text.delta","delta":"first"});
        socket
            .send(Message::Text(delta.to_string().into()))
            .await
            .unwrap();
        assert!(matches!(
            socket.next().await,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(socket).await.unwrap();
        socket.next().await.unwrap().unwrap();
        let done = json!({"type":"response.completed","response":{"output":[{"type":"function_call","name":"double","call_id":"tc","arguments":"{}"}]}});
        socket
            .send(Message::Text(done.to_string().into()))
            .await
            .unwrap();
    });
    timeout(Duration::from_secs(5), async {
        let mut events = model.stream(vec![]);
        assert!(matches!(events.next().await, Some(StreamEvent::Delta(_))));
        drop(events);
        let next = model
            .stream_with_tools(vec![], tools())
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(next.as_slice(), [
                StreamEvent::ToolCallStart { .. },
                StreamEvent::ToolCallArgumentsDelta { .. },
                StreamEvent::ToolCallComplete { .. },
                StreamEvent::Done(_)
            ]),
            "{next:?}"
        );
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_socket_expires_even_when_no_next_turn_checks_it_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        ws.next().await.unwrap().unwrap();
        let done = json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}});
        ws.send(Message::Text(done.to_string().into()))
            .await
            .unwrap();
        ws
    });
    let mut stream = model.stream(vec![]);
    assert!(matches!(stream.next().await, Some(StreamEvent::Delta(_))));
    assert!(matches!(stream.next().await, Some(StreamEvent::Done(_))));
    let mut ws = server.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(56)).await;
    tokio::time::resume();
    assert!(matches!(
        timeout(Duration::from_secs(3), ws.next()).await.unwrap(),
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn fragmented_text_ping_and_fragmented_tool_share_one_response() {
    use tokio_tungstenite::tungstenite::protocol::frame::{
        Frame,
        coding::{Data, OpCode},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener).with_stream_transport(ProviderStreamTransport::Websocket);
    let (gate, release) = oneshot::channel();
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        ws.next().await.unwrap().unwrap();
        let text = json!({"type":"response.output_text.delta","delta":"hi 🦀"}).to_string();
        let at = text.find('🦀').unwrap() + 1;
        for frame in [
            Message::Frame(Frame::message(
                text.as_bytes()[..at].to_vec(),
                OpCode::Data(Data::Text),
                false,
            )),
            Message::Ping(vec![1, 2].into()),
            Message::Frame(Frame::message(
                text.as_bytes()[at..].to_vec(),
                OpCode::Data(Data::Continue),
                true,
            )),
        ] {
            ws.send(frame).await.unwrap();
        }
        release.await.unwrap();
        assert!(matches!(ws.next().await, Some(Ok(Message::Pong(_)))));
        for item in [
            json!({"type":"response.output_item.added","output_index":7,"item":{"type":"function_call","call_id":"id","name":"double"}}),
            json!({"type":"response.function_call_arguments.delta","output_index":7,"delta":"{\"value\":"}),
            json!({"type":"response.function_call_arguments.delta","output_index":7,"delta":"21}"}),
            json!({"type":"response.completed"}),
        ] {
            ws.send(Message::Text(item.to_string().into()))
                .await
                .unwrap();
        }
    };
    let client = async {
        let mut stream = model.stream_with_tools(vec![], tools());
        assert!(matches!(stream.next().await,Some(StreamEvent::Delta(s)) if s=="hi 🦀"));
        gate.send(()).unwrap();
        let tail = stream.collect::<Vec<_>>().await;
        assert!(
            matches!(tail.as_slice(),[StreamEvent::ToolCallStart{index:7,..},StreamEvent::ToolCallArgumentsDelta{index:7,delta:a},StreamEvent::ToolCallArgumentsDelta{index:7,delta:b},StreamEvent::ToolCallComplete{index:7},StreamEvent::Done(_)] if format!("{a}{b}")==r#"{"value":21}"#),
            "{tail:?}"
        );
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(server, client)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unfinished_socket_tool_never_commits_or_falls_back() {
    rejected_socket_tool(r#"{"value":"#, json!({"type":"response.completed"})).await;
    rejected_socket_tool(
        r#"{"value":21}"#,
        json!({"type":"response.completed","response":{"output":[]}}),
    )
    .await;
}

async fn rejected_socket_tool(arguments: &str, terminal: Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        ws.next().await.unwrap().unwrap();
        for item in [
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"c","name":"double"}}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":arguments}),
            terminal.clone(),
        ] {
            ws.send(Message::Text(item.to_string().into()))
                .await
                .unwrap();
        }
        tokio::select! {
            _=listener.accept()=>panic!("unexpected retry"),
            result=ws.next()=>assert!(matches!(result,None|Some(Err(_))|Some(Ok(Message::Close(_))))),
        }
    };
    let mut stream = model.stream_with_tools(vec![], tools());
    let client = async {
        assert!(matches!(
            stream.next().await,
            Some(StreamEvent::ToolCallStart { .. })
        ));
        assert!(matches!(
            stream.next().await,
            Some(StreamEvent::ToolCallArgumentsDelta { .. })
        ));
        let error = stream.next().await;
        if terminal.get("response").is_some() {
            assert!(matches!(
                error,
                Some(StreamEvent::Error(Error::Protocol(_)))
            ));
        } else {
            assert!(matches!(
                error,
                Some(StreamEvent::Error(Error::DeliveryUnknown))
            ));
        }
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(server, client)
    })
    .await
    .unwrap();
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn oversized_frame_is_rejected_from_the_header_without_reading_the_body() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let serve = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        ws.next().await.unwrap().unwrap();
        let mut header = vec![0x81, 127];
        header.extend((8 * 1024 * 1024 + 1_u64).to_be_bytes());
        ws.get_mut().write_all(&header).await.unwrap();
        tokio::select! {
            _=listener.accept()=>panic!("unexpected retry"),
            result=ws.next()=>assert!(matches!(result,None|Some(Err(_))|Some(Ok(Message::Close(_))))),
        }
    };
    let mut events = model.stream(vec![]);
    let read = async {
        assert!(matches!(
            events.next().await,
            Some(StreamEvent::Error(Error::DeliveryUnknown))
        ));
    };
    timeout(Duration::from_secs(5), async { tokio::join!(serve, read) })
        .await
        .unwrap();
    assert!(events.next().await.is_none());
}

#[tokio::test]
async fn stale_queued_output_cannot_become_the_next_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = provider(&listener);
    let answer = |text: &str| {
        let data=json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":text}]}]}}).to_string();
        Message::Text(data.into())
    };
    let serve = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut old = accept_async(socket).await.unwrap();
        old.next().await.unwrap().unwrap();
        // Queue both frames in the same write, with no second request.
        old.feed(answer("first")).await.unwrap();
        old.send(answer("stale")).await.unwrap();
        assert!(matches!(
            old.next().await,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let mut fresh = accept_async(socket).await.unwrap();
        fresh.next().await.unwrap().unwrap();
        fresh.send(answer("second")).await.unwrap();
    };
    let read = async {
        for expected in ["first", "second"] {
            let mut events = model.stream(vec![ChatMessage::user(expected)]);
            let first = events.next().await;
            assert!(
                matches!(&first,Some(StreamEvent::Delta(text)) if text==expected),
                "{first:?}"
            );
            assert!(matches!(events.next().await, Some(StreamEvent::Done(_))));
        }
    };
    timeout(Duration::from_secs(5), async { tokio::join!(serve, read) })
        .await
        .unwrap();
}
