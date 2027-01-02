use {
    super::{Error, Failure, Operation, manage, resolve, wire},
    moonkit_provider_setup::{CancellationToken, local::LocalModelEntry},
    tokio::{io::AsyncWriteExt, net::UnixStream},
};

#[test]
fn prepared_model_uses_native_window_preserves_identity_and_rejects_path_overrides()
-> anyhow::Result<()> {
    let gguf = LocalModelEntry::custom_gguf("owner/repo", "test.gguf")?;
    let model = resolve("simple", "local-account", &gguf)?;
    assert_eq!(model.name(), "local-account");
    assert_eq!(model.id(), gguf.id());
    assert!(model.supports_tools());
    assert_eq!(model.context_window(), 2048);
    assert!(resolve("../simple", "account", &gguf).is_err());
    let local: LocalModelEntry =
        serde_json::from_str(r#"{"model_id":"custom-x","model_path":"/tmp/untrusted.gguf"}"#)?;
    assert!(resolve("simple", "account", &local).is_err());
    let spoofed: LocalModelEntry = serde_json::from_str(
        r#"{"model_id":"wrong-id","hf_repo":"owner/repo","hf_filename":"test.gguf"}"#,
    )?;
    assert!(resolve("sheprd", "account", &spoofed).is_err());
    let mlx = LocalModelEntry::custom_mlx("owner/model")?;
    assert!(!resolve("simple", "account", &mlx)?.supports_tools());
    Ok(())
}

#[tokio::test]
async fn pre_cancelled_management_never_starts_a_service() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        manage("simple", Operation::Hardware, &cancel, |_| {}).await,
        Err(Error::Rejected(Failure::Cancelled))
    ));
}

#[tokio::test]
async fn rejects_invalid_frames_before_reading_a_body() -> anyhow::Result<()> {
    for size in [0, wire::LIMIT as u32 + 1] {
        let (mut client, mut server) = UnixStream::pair()?;
        client.write_u32(size).await?;
        assert!(matches!(
            wire::receive::<wire::Request>(&mut server).await,
            Err(Error::Protocol)
        ));
    }
    let (mut client, mut server) = UnixStream::pair()?;
    client.write_u32(100).await?;
    client.write_all(b"{}").await?;
    drop(client);
    assert!(matches!(wire::receive::<wire::Request>(&mut server).await,
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof));
    Ok(())
}
