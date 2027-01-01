use super::*;

#[tokio::test]
async fn only_a_rejected_prompt_can_be_compacted_and_retried() -> anyhow::Result<()> {
    for reason in [Failure::Context, Failure::ContextInterrupted] {
        let (mut client, mut server) = UnixStream::pair()?;
        wire::send(&mut server, &Reply::Failed(reason)).await?;
        let received = next(&mut client, Instant::now() + wire::DEADLINE).await;
        assert!(matches!(
            (reason, received),
            (Failure::Context, Err(LlmError::ContextLengthExceeded))
                | (
                    Failure::ContextInterrupted,
                    Err(LlmError::ContextLengthInterrupted)
                )
        ));
    }
    Ok(())
}
