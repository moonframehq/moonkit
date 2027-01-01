use {
    super::{INTERVAL, Pacing},
    tokio::time::{Instant, timeout},
};

#[tokio::test(start_paused = true)]
async fn cancelling_a_waiter_does_not_consume_a_slot() {
    let pace = Pacing::default();
    let start = Instant::now();
    pace.acquire().await;
    assert!(timeout(INTERVAL / 2, pace.acquire()).await.is_err());
    pace.acquire().await;
    assert!(start.elapsed() >= INTERVAL);
    assert!(start.elapsed() < INTERVAL * 2);
}
