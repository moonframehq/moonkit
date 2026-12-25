//! What a store promises, checked through the blocking trait.

#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    moonkit_schedule::{Claim, Job, MemoryStore, Phase, Run, Store, Trigger, UnixMillis},
    std::convert::Infallible,
};

type Memory = MemoryStore<String, u32>;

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
