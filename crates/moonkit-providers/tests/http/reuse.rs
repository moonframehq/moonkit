use {
    super::*,
    moonkit_providers::{Protocol, Transport},
};

/// Prove reuse on one socket including two different credentials, anonymous
/// access, and a changed tool definition without changing its name.
#[tokio::test]
async fn repeated_resolution_reuses_the_connection_and_refreshes_authorization_and_tools() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}/v1", listener.local_addr().unwrap());
    let keys = [Some("old"), Some("new"), None, Some("new")];
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        for (i, key) in keys.into_iter().enumerate() {
            let (header, body) = read_request(&mut socket).await;
            let auth = header
                .lines()
                .filter(|s| s.starts_with("authorization:"))
                .collect::<Vec<_>>();
            assert_eq!(
                auth,
                key.map(|k| format!("authorization: bearer {k}"))
                    .into_iter()
                    .collect::<Vec<_>>()
            );
            let response = if i == 3 {
                assert!(header.starts_with("post /v1/chat/completions "));
                assert_eq!(body["tools"][0]["function"]["name"], "double");
                json!({"choices":[{"message":{"content":"ok"}}]})
            } else {
                assert!(header.starts_with("post /v1/responses "));
                let tool=&body["tools"][0];
                assert_eq!(tool["name"], "double");
                assert_eq!(tool["parameters"]["properties"]["value"]["type"], if i == 2 {"string"} else {"integer"});
                assert_eq!(tool["strict"],i != 2);
                json!({"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]})
            }.to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
    };
    let client = async {
        let transport = Transport::default();
        for (i, key) in keys.into_iter().enumerate() {
            let mut definitions = tools();
            if i == 2 {
                definitions[0]["parameters"]["properties"]["value"]["type"] = json!("string");
            }
            let protocol = if i == 3 {
                Protocol::ChatCompletions
            } else {
                Protocol::Responses
            };
            let provider = transport
                .clone()
                .endpoint("same", &root, key)
                .unwrap()
                .with_protocol(protocol)
                .model("fixture")
                .with_strict_tools(i != 2);
            let reply = provider
                .complete(&[ChatMessage::user("hello")], &definitions)
                .await
                .unwrap();
            assert_eq!(reply.text.as_deref(), Some("ok"));
        }
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn loopback_redirects_cannot_move_a_request_or_credential() {
    let transport = Transport::default();
    let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!(
        "http://localhost:{}/v1",
        source.local_addr().unwrap().port()
    );
    for destination in [
        format!("{root}/another"),
        format!("http://{}/v1", other.local_addr().unwrap()),
    ] {
        let model = transport
            .endpoint("local", &root, Some("fake"))
            .unwrap()
            .model("fixture");
        let server = async {
            let (mut socket, _) = source.accept().await.unwrap();
            let (header, _) = read_request(&mut socket).await;
            assert!(header.contains("authorization: bearer fake"));
            assert!(header.starts_with("post /v1/chat/completions "));
            socket.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {destination}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
            drop(socket);
            tokio::select! {
                _ = source.accept()=> panic!("followed same-origin redirect"),
                _ = other.accept()=> panic!("followed cross-origin redirect"),
            }
        };
        let run = async {
            tokio::select! {
                ()=server => unreachable!(),
                result=model.complete(&[], &[])=> assert!(matches!(result, Err(Error::Http{status:307})), "{result:?}"),
            }
        };
        timeout(Duration::from_secs(5), run).await.unwrap();
    }
    assert!(
        transport
            .endpoint("local", &root, Some("invalid\nkey"))
            .is_err()
    );
    for url in [
        "http://localhost.example.invalid",
        "http://127.0.0.1@example.invalid",
        "http://[::2]",
        "http://127.0.0.1/?key=value",
    ] {
        assert!(transport.endpoint("local", url, Some("fake")).is_err());
    }
}
