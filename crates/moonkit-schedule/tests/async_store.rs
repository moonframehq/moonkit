//! What a store promises, checked through the async trait.

#![cfg(feature = "async")]
#![allow(clippy::panic, clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    moonkit_schedule::{AsyncStore, Job, MemoryStore, Run, Trigger, UnixMillis},
    std::{
        convert::Infallible,
        pin::pin,
        sync::Arc,
        task::{Context, Poll, Waker},
    },
};

type Memory = MemoryStore<String, u32>;

/// The memory store never waits, so one poll ends any of its futures.
fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("a memory store waited"),
    }
}

fn job(id: &str) -> Job<String> {
    let trigger = Trigger::every_secs(60).unwrap();
    Job::new(id, trigger, "say hello".to_owned(), UnixMillis(0))
}

fn run(job_id: &str, started_at: i64, detail: u32) -> Run<u32> {
    Run {
        job_id: job_id.to_owned(),
        started_at: UnixMillis(started_at),
        finished_at: UnixMillis(started_at + 5),
        detail,
    }
}

fn details(runs: Vec<Run<u32>>) -> Vec<u32> {
    runs.into_iter().map(|run| run.detail).collect()
}

#[test]
fn an_async_store_can_be_chosen_at_launch() {
    let store: Arc<dyn AsyncStore<String, u32, Error = Infallible>> = Arc::new(Memory::default());
    ready(async {
        store.save_job(&job("a")).await.unwrap();
        store.finish_run(&job("b"), &run("b", 10, 1)).await.unwrap();
        assert_eq!(store.jobs().await.unwrap(), [job("a"), job("b")]);
        assert_eq!(details(store.runs("b", 1).await.unwrap()), [1]);
        assert_eq!(store.prune_runs(UnixMillis(11)).await.unwrap(), 1);
        assert!(store.remove_job("a").await.unwrap());
        assert!(!store.remove_job("a").await.unwrap());
    });
}
