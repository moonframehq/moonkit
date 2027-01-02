use super::*;

#[test]
fn only_a_current_permission_cancellation_stops_the_turn() -> anyhow::Result<()> {
    let output = Outbox::closed();
    let host = Host::new("test", Path::new("."), &output);
    let cancelled = Ok(json!({"outcome":{"outcome":"cancelled"}}));
    let denied = Ok(json!({"outcome":{"outcome":"selected","optionId":"deny"}}));
    let (send, mut result) = oneshot::channel();
    host.pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(1, send);
    assert!(
        host.answer(wire::RequestId::Number(0), &cancelled)
            .is_continue()
    );
    assert!(
        host.answer(wire::RequestId::Number(1), &denied)
            .is_continue()
    );
    assert!(!result.try_recv()?);

    let (send, mut result) = oneshot::channel();
    host.pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(2, send);
    assert!(
        host.answer(wire::RequestId::Number(2), &cancelled)
            .is_break()
    );
    assert_eq!(result.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    Ok(())
}

#[test]
fn exposed_output_holds_the_queue_and_title_cancellation_keeps_the_committed_answer() {
    let output = Outbox::closed();
    let host = Host::new("test", Path::new("."), &output);
    assert!(
        host.interrupted(out::failure("setup"), false)
            .data
            .is_none()
    );
    host.text("partial".into());
    assert_eq!(
        host.interrupted(out::failure("save"), false).data,
        Some(json!({"sheprd_moltis_interrupted":true}))
    );
    let answer = json!({"stopReason":"end_turn","usage":{"totalTokens":42},"_meta":{"sheprd.model":"model"}});
    assert!(host.committed.set(answer.clone()).is_ok());
    assert_eq!(host.cancelled_response().ok(), Some(answer));
}
