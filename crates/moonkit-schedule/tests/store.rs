//! What a store promises, checked through both traits.

#![allow(clippy::panic, clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    moonkit_schedule::{
        AsyncStore, Claim, Job, MemoryStore, Phase, Run, Store, Trigger, UnixMillis,
    },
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
fn a_blocking_store_keeps_a_job_through_its_run() {
    let store = Memory::default();
    let store: &dyn Store<String, u32, Error = Infallible> = &store;
    let mut job = job("a");
    store.save_job(&job).unwrap();

    let now = UnixMillis(60_000);
    assert!(matches!(job.claim(now), Claim::Run { .. }));
    store.save_job(&job).unwrap();
    assert!(store.jobs().unwrap()[0].timing.running.is_some());

    job.finish(Phase::Scheduled, now);
    store.finish_run(&job, &run("a", 60_000, 1)).unwrap();
    assert_eq!(store.jobs().unwrap(), [job]);
    assert_eq!(details(store.runs("a", 10).unwrap()), [1]);

    assert!(store.remove_job("a").unwrap());
    assert!(!store.remove_job("a").unwrap());
    assert_eq!(details(store.runs("a", 10).unwrap()), [1]);
}

#[test]
fn runs_are_the_latest_oldest_first_and_pruned_by_start() {
    let store = Memory::default();
    let store: &dyn Store<String, u32, Error = Infallible> = &store;
    // Long runs can end, and so be saved, out of order.
    for (id, started_at, detail) in [("a", 30, 3), ("a", 10, 1), ("b", 15, 9), ("a", 20, 2)] {
        store
            .finish_run(&job(id), &run(id, started_at, detail))
            .unwrap();
    }
    assert_eq!(details(store.runs("a", 2).unwrap()), [2, 3]);
    assert_eq!(store.prune_runs(UnixMillis(20)).unwrap(), 2);
    assert_eq!(details(store.runs("a", 10).unwrap()), [2, 3]);
    assert!(store.runs("b", 10).unwrap().is_empty());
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
