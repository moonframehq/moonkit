//! One FIFO for ordered ACP updates and responses. Stream frames hold a
//! permit through the actual write, so even a stalled stdout can never fill
//! the space for synchronous control events with text. Only the dedicated
//! writer thread waits on I/O. Dropping a send future drops its queued wait.

use std::{
    io::{self, Write},
    sync::Arc,
    thread,
};

use {
    acp::v1 as wire,
    serde::Serialize,
    tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc},
};

use {
    super::{Response, journal::Delta, rpc},
    crate::{Error, Result},
};

// Moonkit delivers at most 16 KiB per delta, before JSON escaping. Keep
// at most 256 KiB of these source fragments in flight, including the one
// being written. Synchronous callbacks retain the prior 1024-line limit.
const DELTAS: usize = 16;
const CONTROLS: usize = 1024;

struct Line {
    bytes: Vec<u8>,
    delta: Option<Delta>,
    _slot: Option<OwnedSemaphorePermit>,
}

#[derive(Clone)]
pub(super) struct Outbox {
    lines: mpsc::Sender<Line>,
    slots: Arc<Semaphore>,
}

impl Outbox {
    fn channel() -> (Self, mpsc::Receiver<Line>) {
        let (lines, reader) = mpsc::channel(DELTAS + CONTROLS);
        (
            Self {
                lines,
                slots: Arc::new(Semaphore::new(DELTAS)),
            },
            reader,
        )
    }

    pub(super) fn spawn(
        mut stdout: impl Write + Send + 'static,
    ) -> io::Result<(Self, thread::JoinHandle<()>)> {
        let (output, mut reader) = Self::channel();
        let writer = thread::Builder::new()
            .name("moltis-writer".into())
            .spawn(move || {
                let mut batch = Vec::with_capacity(DELTAS);
                while reader.blocking_recv_many(&mut batch, DELTAS) != 0 {
                    let deltas = batch.iter_mut().filter_map(|line| line.delta.take());
                    if Delta::append_batch(deltas).is_err() {
                        // Fail closed. A display-only suffix cannot be
                        // reconstructed after exposing unrecorded text.
                        return;
                    }
                    for line in batch.drain(..) {
                        if stdout
                            .write_all(&line.bytes)
                            .and_then(|()| stdout.flush())
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            })?;
        Ok((output, writer))
    }

    #[cfg(test)]
    pub(super) fn closed() -> Self {
        Self::channel().0
    }

    pub(super) async fn disconnected(&self) {
        self.lines.closed().await;
    }

    // Session load is an exclusive replay with no active turn or jobs.
    // Throttle it before synchronous UI updates, leaving room for the
    // final load response and title even on a long restored transcript.
    pub(super) async fn replay_room(&self) -> std::result::Result<(), wire::Error> {
        if self.lines.capacity() < CONTROLS {
            drop(
                self.lines
                    .reserve_many(CONTROLS)
                    .await
                    .map_err(|_| wire::Error::internal_error())?,
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn stream(&self, method: &str, params: &impl Serialize) -> Result<()> {
        self.stream_recorded(method, params, None).await
    }

    pub(super) async fn stream_recorded(
        &self,
        method: &str,
        params: &impl Serialize,
        delta: Option<Delta>,
    ) -> Result<()> {
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::AgentEnded)?;
        let line = Line {
            bytes: rpc::notify_line(method, params)?,
            delta,
            _slot: Some(permit),
        };
        self.lines.send(line).await.map_err(|_| Error::AgentEnded)
    }

    fn enqueue(&self, bytes: Vec<u8>, delta: Option<Delta>) -> Result<()> {
        self.lines
            .try_send(Line {
                bytes,
                delta,
                _slot: None,
            })
            .map_err(|_| Error::AgentStalled)
    }

    pub(super) fn request(&self, id: i64, method: &str, params: &impl Serialize) -> Result<()> {
        self.enqueue(rpc::request_line(id, method, params)?, None)
    }

    pub(super) fn notify(&self, method: &str, params: &impl Serialize) -> Result<()> {
        self.notify_recorded(method, params, None)
    }

    pub(super) fn notify_recorded(
        &self,
        method: &str,
        params: &impl Serialize,
        delta: Option<Delta>,
    ) -> Result<()> {
        self.enqueue(rpc::notify_line(method, params)?, delta)
    }

    pub(super) fn respond(&self, id: &wire::RequestId, result: Response) -> Result<()> {
        self.enqueue(rpc::response_line(id, result)?, None)
    }
}

#[cfg(all(unix, test))]
mod tests;
