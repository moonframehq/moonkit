//! Exercise the production writer against a real full socket. Fill the
//! kernel buffer first so the tests do not depend on sleeps or pipe size.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
use {
    moonkit_harness::{Host as _, RunnerEvent},
    serde_json::{Value, json},
    std::{
        io::{BufRead, BufReader, Read},
        os::unix::net::UnixStream,
        path::Path,
        pin::pin,
        task::{Context, Waker},
        time::Duration,
    },
};

use super::{super::Host, *};

const WAIT: Duration = Duration::from_secs(10);

struct Stalled {
    output: Outbox,
    writer: thread::JoinHandle<io::Result<()>>,
    reader: UnixStream,
    prefix: u64,
}

impl Stalled {
    fn new() -> Self {
        let (mut socket, reader) = UnixStream::pair().unwrap();
        reader.set_read_timeout(Some(WAIT)).unwrap();
        socket.set_write_timeout(Some(WAIT)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut prefix = 0;
        loop {
            match socket.write(&[0; 8192]) {
                Ok(0) => panic!("closed socket"),
                Ok(n) => prefix += n as u64,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("socket: {e}"),
            }
        }
        socket.set_nonblocking(false).unwrap();
        let (output, writer) = Outbox::spawn(socket).unwrap();
        Self {
            output,
            writer,
            reader,
            prefix,
        }
    }

    fn drain(
        self,
    ) -> (
        Outbox,
        thread::JoinHandle<io::Result<()>>,
        thread::JoinHandle<Vec<Value>>,
    ) {
        let Self {
            output,
            writer,
            mut reader,
            prefix,
        } = self;
        let drain = thread::spawn(move || {
            let n = io::copy(&mut (&mut reader).take(prefix), &mut io::sink()).unwrap();
            assert_eq!(n, prefix);
            BufReader::new(reader)
                .lines()
                .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
                .collect()
        });
        (output, writer, drain)
    }
}

fn event(index: usize) -> RunnerEvent {
    if index.is_multiple_of(2) {
        RunnerEvent::TextDelta(index.to_string())
    } else {
        RunnerEvent::ThinkingText(index.to_string())
    }
}

async fn fill(output: &Outbox) {
    let host = Host::new("id", Path::new("."), output);
    for i in 0..DELTAS {
        host.stream_delta(event(i)).await;
    }
    assert_eq!(output.slots.available_permits(), 0);
}

#[tokio::test]
async fn stalled_writer_resumes_in_order_without_repeating_final_text() {
    let stalled = Stalled::new();
    let output = stalled.output.clone();
    let host = Host::new("id", Path::new("."), &output);
    for i in 0..DELTAS {
        host.stream_delta(event(i)).await;
    }
    let mut blocked = host.stream_delta(event(DELTAS));
    assert!(
        blocked
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let (sender, writer, drain) = stalled.drain();
    tokio::time::timeout(WAIT, blocked).await.unwrap();
    let count = CONTROLS * 2 + 1;
    for i in DELTAS + 1..count {
        host.stream_delta(event(i)).await;
    }
    host.event(RunnerEvent::FinalText("already streamed".to_owned()));
    host.notice("complete");
    drop(host);
    drop(output);
    sender
        .respond(
            &wire::RequestId::Number(1),
            Ok(json!({"stopReason":"end_turn"})),
        )
        .unwrap();
    drop(sender);
    writer.join().unwrap().unwrap();
    let messages = drain.join().unwrap();
    assert_eq!(messages.len(), count + 2);
    for (i, line) in messages[..count].iter().enumerate() {
        let update = &line["params"]["update"];
        assert_eq!(
            update["sessionUpdate"],
            if i.is_multiple_of(2) {
                "agent_message_chunk"
            } else {
                "agent_thought_chunk"
            }
        );
        assert_eq!(update["content"]["text"], i.to_string());
    }
    assert_eq!(
        messages[count]["params"]["update"]["sessionUpdate"],
        "notice"
    );
    assert_eq!(messages[count + 1]["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn dropping_a_blocked_send_reserves_terminal_capacity_without_a_late_chunk() {
    let stalled = Stalled::new();
    fill(&stalled.output).await;
    {
        let mut blocked = pin!(stalled.output.stream("cancelled-fragment", &()));
        assert!(
            blocked
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    stalled.output.notify("cancelled-tool", &()).unwrap();
    stalled
        .output
        .respond(
            &wire::RequestId::Number(2),
            Ok(json!({"stopReason":"cancelled"})),
        )
        .unwrap();
    let (sender, writer, drain) = stalled.drain();
    sender.stream("next-turn", &()).await.unwrap();
    drop(sender);
    writer.join().unwrap().unwrap();
    let messages = drain.join().unwrap();
    assert_eq!(messages.len(), DELTAS + 3);
    assert_eq!(messages[DELTAS]["method"], "cancelled-tool");
    assert_eq!(messages[DELTAS + 1]["result"]["stopReason"], "cancelled");
    assert_eq!(messages[DELTAS + 2]["method"], "next-turn");
}

#[tokio::test]
async fn disconnect_wakes_a_sender_waiting_for_capacity() {
    let stalled = Stalled::new();
    fill(&stalled.output).await;
    let mut blocked = pin!(stalled.output.stream("fragment", &()));
    assert!(
        blocked
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    drop(stalled.reader);
    tokio::time::timeout(WAIT, stalled.output.disconnected())
        .await
        .unwrap();
    assert!(blocked.await.is_err());
    assert!(stalled.writer.join().unwrap().is_err());
}

#[tokio::test]
async fn long_replay_leaves_space_for_session_response_and_title() {
    let stalled = Stalled::new();
    let output = stalled.output.clone();
    let mut replay = Box::pin(async {
        for i in 0..CONTROLS * 2 {
            output.replay_room().await.unwrap();
            output.notify("replay", &i).unwrap();
        }
        output
            .respond(
                &wire::RequestId::Number(1),
                Ok(json!({"sessionId":"loaded"})),
            )
            .unwrap();
        output.notify("title", &()).unwrap();
    });
    assert!(
        replay
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let (sender, writer, drain) = stalled.drain();
    tokio::time::timeout(WAIT, replay).await.unwrap();
    drop(sender);
    drop(output);
    writer.join().unwrap().unwrap();
    let frames = drain.join().unwrap();
    assert_eq!(frames[CONTROLS * 2]["result"]["sessionId"], "loaded");
    assert_eq!(frames[CONTROLS * 2 + 1]["method"], "title");
}

#[test]
fn shutdown_reports_a_late_write_or_flush_failure() {
    enum Fail {
        Write,
        Flush,
    }
    impl Write for Fail {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            match self {
                Fail::Write => Err(io::ErrorKind::BrokenPipe.into()),
                Fail::Flush => Ok(data.len()),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
    for fail in [Fail::Write, Fail::Flush] {
        let (out, writer) = Outbox::spawn(fail).unwrap();
        out.notify("last", &()).unwrap();
        drop(out);
        let shutdown = crate::worker::Shutdown {
            outcome: Ok(()),
            writer,
        };
        assert!(
            matches!(shutdown.finish(), Err(Error::Io(e)) if e.kind()==io::ErrorKind::BrokenPipe)
        );
    }
}
