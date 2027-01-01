//! Drain ready fragments in bounded batches. Returning Pending upstream is
//! not EOF, so keep partial tag prefixes for the next provider frame.
use {
    moonkit_llm::{Error, Result, TrackedEventStream, TrackedStreamEvent},
    std::{future::poll_fn, task::Poll},
};

use crate::{
    Host, RunnerEvent,
    deltas::{Channel, Deltas},
    runner::{Stop, check_stop},
};

const BATCH_BYTES: usize = 16 * 1024;
const POLL_BUDGET: usize = 64;

pub(super) struct Output<'a, 'b> {
    host: &'a dyn Host,
    stop: &'a Stop<'b>,
    deltas: Deltas<true>,
    remaining: usize,
    frames: usize,
    sends: usize,
    first: bool,
}

impl<'a, 'b> Output<'a, 'b> {
    pub fn new(host: &'a dyn Host, stop: &'a Stop<'b>) -> Self {
        Self {
            host,
            stop,
            deltas: Deltas::default(),
            remaining: BATCH_BYTES,
            frames: 0,
            sends: 0,
            first: true,
        }
    }

    pub async fn next(
        &mut self,
        source: &mut TrackedEventStream<'_>,
    ) -> Result<Option<TrackedStreamEvent>> {
        if self.frames >= POLL_BUDGET {
            self.drain().await?;
            cooperate().await;
            self.frames = 0;
        }
        self.frames += 1;
        loop {
            let next = poll_fn(|cx| {
                let item = source.as_mut().poll_next(cx);
                if item.is_pending() && self.deltas.spans.is_empty() {
                    return Poll::Pending;
                }
                Poll::Ready(item)
            })
            .await;
            match next {
                Poll::Pending => self.drain().await?,
                Poll::Ready(item) => return Ok(item),
            }
        }
    }

    pub async fn push(&mut self, channel: Channel, mut text: &str) -> Result<()> {
        while !text.is_empty() {
            let end = text.floor_char_boundary(self.remaining.min(text.len()));
            if end == 0 {
                self.drain().await?;
                continue;
            }
            let (chunk, rest) = text.split_at(end);
            match channel {
                Channel::Text => self.deltas.push(chunk),
                Channel::Reasoning => self.deltas.thought(chunk),
            }
            text = rest;
            self.remaining -= end;
            if self.first || self.remaining == 0 {
                self.drain().await?;
            }
        }
        Ok(())
    }

    pub async fn drain(&mut self) -> Result<()> {
        self.remaining = BATCH_BYTES;
        for span in self.deltas.spans.drain(..) {
            let mut text = match span.channel {
                Channel::Text => &self.deltas.text[span.range],
                Channel::Reasoning => &self.deltas.reasoning[span.range],
            };
            // A literal tag prefix carried across frames can put a span
            // slightly over the input batch size.
            while !text.is_empty() {
                let (chunk, rest) =
                    text.split_at(text.floor_char_boundary(BATCH_BYTES.min(text.len())));
                let event = match span.channel {
                    Channel::Text => RunnerEvent::TextDelta(chunk.to_owned()),
                    Channel::Reasoning => RunnerEvent::ThinkingText(chunk.to_owned()),
                };
                self.host.stream_delta(event).await;
                self.first = false;
                if check_stop(self.stop).is_err() {
                    return Err(Error::Cancelled);
                }
                self.sends += 1;
                if self.sends >= POLL_BUDGET {
                    cooperate().await;
                    self.sends = 0;
                }
                text = rest;
            }
        }
        Ok(())
    }

    pub async fn finish(&mut self) -> Result<()> {
        self.deltas.finish();
        self.drain().await
    }

    pub fn into_deltas(self) -> Deltas<true> {
        self.deltas
    }
}

// Even an always-ready stream of empty events must return control to the
// executor so cancellation and other turns can run.
async fn cooperate() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}
