use super::*;

#[tokio::test]
async fn only_an_explicit_copilot_route_rejection_switches_protocol_once() {
    for stream in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Endpoint::new(
            "alias",
            &format!("http://{}", listener.local_addr().unwrap()),
            Some("fixture"),
        )
        .unwrap()
        .with_preset("github-copilot")
        .model("gpt-4o");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (header, body) = read_request(&mut socket).await;
            assert!(header.starts_with("post /chat/completions "));
            assert_eq!(body["stream"], stream);
            assert_eq!(body["tool_choice"]["function"]["name"], "double");
            let rejection = json!({"error":{"code":"unsupported_api_for_model"}});
            socket
                .write_all(
                    format!("HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n{rejection}")
                        .as_bytes(),
                )
                .await
                .unwrap();
            drop(socket);
            let (mut socket, _) = listener.accept().await.unwrap();
            let (header, body) = read_request(&mut socket).await;
            assert!(header.starts_with("post /responses "));
            assert!(header.contains("editor-version: vscode/"));
            assert!(header.contains("authorization: bearer fixture"));
            assert_eq!(body["instructions"], "test");
            assert_eq!(body["model"], "gpt-4o");
            assert_eq!(body["stream"], stream);
            assert_eq!(body["tools"][0]["name"], "double");
            assert_eq!(
                body["tool_choice"],
                json!({"type":"function","name":"double"})
            );
            let response = json!({"status":"completed","output":[{"type":"function_call","name":"double","call_id":"a","arguments":"{}"}]});
            let body = if stream {
                format!(
                    "{SSE}{}",
                    event(json!({"type":"response.completed","response":response}))
                )
            } else {
                format!("{JSON}{response}")
            };
            socket.write_all(body.as_bytes()).await.unwrap();
        });
        let chat = vec![ChatMessage::system("test"), ChatMessage::user("hello")];
        let options = AgentToolControls {
            tool_choice: Some(ToolChoice::Tool {
                name: "double".into(),
            }),
            ..Default::default()
        };
        timeout(Duration::from_secs(5), async {
            if stream {
                let events = provider
                    .stream_with_tools_and_options(chat, tools(), options)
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
            } else {
                let reply = provider
                    .complete_with_options(&chat, &tools(), &options)
                    .await
                    .unwrap();
                assert_eq!(reply.tool_calls[0].id, "a");
            }
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn partial_output_or_unstructured_rejections_never_trigger_a_copilot_retry() {
    for body in [
        format!("{SSE}{}{}",delta(json!({"content":"partial"})),event(json!({"error":{"code":"unsupported_api_for_model"}}))),
        "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n{\"error\":{\"message\":\"unsupported_api_for_model\"}}".into(),
        "HTTP/1.1 421 Misdirected Request\r\nConnection: close\r\n\r\n".into(),
    ] {
        let f=fixture(body,String::new()).await;
        let model=f.endpoint.with_preset("github-copilot").model("gpt-4o");
        let events=model.stream(vec![]).collect::<Vec<_>>().await;
        assert!(matches!(events.last(),Some(StreamEvent::Error(Error::Protocol(_)|Error::Http{status:400|421}))),"{events:?}");
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn enterprise_collects_streams_for_both_catalog_routes() {
    for (model, path, body) in [
        (
            "gpt-4o",
            "chat/completions",
            delta(json!({"content":"yes"})) + "data: [DONE]\n\n",
        ),
        (
            "gpt-5.4",
            "responses",
            event(json!({"type":"response.output_text.delta","delta":"yes"}))
                + &event(json!({"type":"response.completed"})),
        ),
    ] {
        let f = fixture(format!("{SSE}{body}"), String::new()).await;
        let model = f.endpoint.with_copilot_enterprise().model(model);
        let result = model
            .complete(&[ChatMessage::user("hi")], &[])
            .await
            .unwrap();
        assert_eq!(result.text.as_deref(), Some("yes"));
        let (header, body) = f.request.await.unwrap();
        assert!(header.starts_with(&format!("post /v1/{path} ")));
        assert!(header.contains("user-agent: githubcopilotchat/"));
        assert_eq!(body["stream"], true);
    }
}
