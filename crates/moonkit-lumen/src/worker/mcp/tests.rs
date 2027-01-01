use super::*;

#[tokio::test]
async fn reuse_requires_a_complete_unopened_builtin_listing() -> anyhow::Result<()> {
    use {crate::platform::tests::Fixture, anyhow::Context};
    crate::platform::tests::install_fixture()?;
    assert!(matches!(
        crate::install(&Fixture),
        Err(crate::Error::AlreadyInstalled)
    ));
    let server = McpServer::Stdio(McpServerStdio::new("fixture", "no-such-command"));
    let cwd = std::env::temp_dir();
    let tools = Tools::connect(&cwd, std::slice::from_ref(&server)).await;
    let schemas = tools.schemas().collect::<Vec<_>>();
    assert!(!schemas.is_empty());
    let cached = tools.into_builtins().context("deferred built-in")?;
    assert_eq!(cached.schemas().collect::<Vec<_>>(), schemas);

    let partial = Tools::connect(&cwd, &[server.clone(), server]).await;
    assert!(partial.unavailable);
    assert!(partial.into_builtins().is_none());
    Ok(())
}

#[test]
fn only_typed_image_blocks_are_promoted() {
    let image = json!({"type":"image","mimeType":"image/png","data":"eA=="});
    let text = json!([{"type":"text","text":image.to_string()}]);
    assert_eq!(outcome(json!({"content":text})), ToolOutcome::Success(text));
    assert_eq!(outcome(json!({"content":[image]})), ToolOutcome::Image {
        media_type: "image/png".into(),
        data: "eA==".into()
    });
    assert!(matches!(
        outcome(json!({"content":[image,image]})),
        ToolOutcome::Failure(_)
    ));
    assert!(matches!(
        outcome(json!({"content":[{"type":"image","mimeType":"image/png","data":"!"}]})),
        ToolOutcome::Failure(_)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn lost_reply_after_an_effect_is_distinct_from_a_returned_error() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    for reply in [
        "",
        "bad",
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[],"isError":true}}"#,
    ] {
        let mut child = Command::new("sh")
            .current_dir(root.path())
            .args([
                "-c",
                r#"read -r line && echo "$line" > effect && echo "$1""#,
                "test",
                reply,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let connection = Connection {
            input: child.stdin.take().ok_or_else(invalid)?,
            output: BufReader::new(child.stdout.take().ok_or_else(invalid)?),
            _child: child,
            next: 0,
        };
        let tools = Tools {
            servers: vec![Mutex::new(Server::Connected(connection))],
            items: BTreeMap::from([("act".into(), Item {
                index: 0,
                name: "act".into(),
                schema: Value::Null,
            })]),
            unavailable: false,
        };
        let result = tools
            .call(&ToolCall {
                id: "1".into(),
                name: "act".into(),
                arguments: json!({}),
                metadata: None,
                argument_diagnostic: None,
            })
            .await;
        let effect = root.path().join("effect");
        assert!(std::fs::read_to_string(&effect)?.contains("tools/call"));
        std::fs::remove_file(effect)?;
        if reply.starts_with('{') {
            assert!(matches!(
                result,
                Some(Dispatch::Returned(ToolOutcome::Failure(_)))
            ));
        } else {
            assert!(matches!(result, Some(Dispatch::Uncertain)));
        }
    }
    Ok(())
}
