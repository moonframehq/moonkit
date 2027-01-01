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
