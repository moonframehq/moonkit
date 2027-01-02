use super::{MAX_EVENT_BYTES, Records};

#[test]
fn every_chunk_split_preserves_names_and_record_boundaries() -> moonkit_llm::Result<()> {
    let input = "\u{feff}event: ping\r\ndata: 🦀\rdata: two\r\n\r\ndata: end\n\n".as_bytes();
    for i in 0..=input.len() {
        let mut records = Records::<128>::default();
        let mut output = Vec::new();
        for mut chunk in [&input[..i], &input[i..]] {
            while let Some(record) = records.next(&mut chunk)? {
                output.push(record);
            }
            assert!(chunk.is_empty());
        }
        assert_eq!(
            output,
            [(Some("ping"), "🦀\ntwo".into()), (None, "end".into())],
            "split at {i}"
        );
    }
    Ok(())
}

#[test]
fn consume_only_one_record_and_enforce_limit_on_the_next() -> moonkit_llm::Result<()> {
    let mut records = Records::<8>::default();
    let mut chunk = &b"data: ok\n\ndata: too long\n\n"[..];
    assert_eq!(records.next(&mut chunk)?, Some((None, "ok".into())));
    assert_eq!(chunk, b"data: too long\n\n");
    assert!(matches!(
        records.next(&mut chunk),
        Err(moonkit_llm::Error::Protocol(_))
    ));
    Ok(())
}

#[test]
fn utf8_crlf_and_multiline_data_survive_one_byte_chunks() -> moonkit_llm::Result<()> {
    let mut records = Records::<MAX_EVENT_BYTES>::default();
    let mut output = vec![];
    for byte in
        ": comment\r\nevent: message\r\ndata: {\"text\":\r\ndata: \"🦀\"}\r\n\r\ndata: [DONE]\n\n"
            .bytes()
    {
        if let Some((_, record)) = records.next(&mut &[byte][..])? {
            output.push(record)
        }
    }
    assert_eq!(output, ["{\"text\":\n\"🦀\"}", "[DONE]"]);
    Ok(())
}

#[test]
fn only_the_stream_prefix_can_have_a_byte_order_mark() -> moonkit_llm::Result<()> {
    let mut records = Records::<128>::default();
    let mut output = Vec::new();
    for byte in "\u{feff}data: one\r\rdata: two\ndata\ndata: three\n\n".bytes() {
        if let Some((_, record)) = records.next(&mut &[byte][..])? {
            output.push(record);
        }
    }
    assert_eq!(output, ["one", "two\n\nthree"]);
    Ok(())
}

#[test]
fn error_header_cannot_be_hidden_by_a_second_field() {
    let mut records = Records::<128>::default();
    let result = "event: error\nevent: message\ndata: [DONE]\n\n"
        .bytes()
        .try_for_each(|b| records.next(&mut &[b][..]).map(drop));
    assert!(matches!(result, Err(moonkit_llm::Error::Protocol(_))));
}

#[test]
fn limits_apply_to_both_an_open_line_and_joined_multiline_data() {
    for input in ["data: 12345678901", "data: 12345\ndata: 6789012"] {
        let mut records = Records::<16>::default();
        let result = input
            .bytes()
            .try_for_each(|b| records.next(&mut &[b][..]).map(drop));
        assert!(matches!(result, Err(moonkit_llm::Error::Protocol(_))));
    }
}

#[test]
fn completed_anthropic_calls_still_consume_the_turn_argument_budget() -> moonkit_llm::Result<()> {
    use super::{Protocol, StreamState};
    let mut state = StreamState::new(Protocol::Anthropic);
    state.argument_bytes = MAX_EVENT_BYTES - 3;
    for (index, id) in [(0, "a"), (1, "b")] {
        let open = serde_json::json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":"next","input":{}}});
        state.decode(&open.to_string(), None)?;
        let close = serde_json::json!({"type":"content_block_stop","index":index});
        let result = state.decode(&close.to_string(), None);
        if index == 0 {
            result?;
        } else {
            assert!(matches!(result, Err(moonkit_llm::Error::Protocol(_))));
        }
    }
    Ok(())
}

#[test]
fn call_names_and_handles_are_bounded_across_records() {
    use super::{Protocol, StreamState};
    let mut state = StreamState::new(Protocol::ChatCompletions);
    state.identity_bytes = MAX_EVENT_BYTES - 3;
    let open = serde_json::json!({"choices":[{"delta":{"tool_calls":[{"id":"abc","function":{"name":"run"}}]}}]});
    assert!(matches!(
        state.decode(&open.to_string(), None),
        Err(moonkit_llm::Error::Protocol(_))
    ));
}

#[tokio::test]
async fn ready_source_advances_only_when_the_consumer_requests_an_event() {
    use {
        futures_util::{StreamExt, stream},
        moonkit_llm::{StreamEvent, Usage},
        std::{
            sync::atomic::{AtomicUsize, Ordering},
            task::Poll,
        },
    };
    let polls = AtomicUsize::new(0);
    let source = stream::poll_fn(|_| {
        let next = polls.fetch_add(1, Ordering::Relaxed);
        Poll::Ready(Some(Ok(if next == 4096 {
            StreamEvent::Done(Usage::default())
        } else {
            StreamEvent::Delta(next.to_string())
        })))
    });
    let mut events = super::transport::events(source);
    assert_eq!(polls.load(Ordering::Relaxed), 0);
    for i in 0..4096 {
        assert!(
            matches!(events.next().await,Some(StreamEvent::Delta(text)) if text==i.to_string())
        );
        if i % 128 == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(polls.load(Ordering::Relaxed), i + 1);
    }
    assert!(matches!(events.next().await, Some(StreamEvent::Done(_))));
    assert!(events.next().await.is_none());
    assert_eq!(polls.load(Ordering::Relaxed), 4097);
}

#[tokio::test]
async fn collected_stream_only_requests_share_a_text_and_reasoning_budget() {
    use moonkit_llm::{Error, StreamEvent, Usage};
    let events = futures_util::stream::iter(
        (0..17)
            .map(|i| {
                let chunk = "x".repeat(1024 * 1024);
                if i % 2 == 0 {
                    StreamEvent::Delta(chunk)
                } else {
                    StreamEvent::ReasoningDelta(chunk)
                }
            })
            .chain([StreamEvent::Done(Usage::default())]),
    );
    assert!(matches!(
        super::super::collect::completion(Box::pin(events), &[]).await,
        Err(Error::Protocol(_))
    ));
}
