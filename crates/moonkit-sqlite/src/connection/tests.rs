use {
    crate::{
        Retry,
        WalRequest::{Direct, Probe, ProbeAndRetryOtherModes},
        WalStatus,
        connection::{attempt, retry_delay},
    },
    rusqlite::Connection,
    std::time::Duration,
};

#[test]
fn only_the_memory_store_policy_retries_a_successful_non_wal_assignment() {
    let db = Connection::open_in_memory().unwrap();
    let timeout = Duration::from_secs(5);
    let interval = Duration::from_millis(10);
    for (request, expected) in [
        (Direct, None),
        (Probe, None),
        (ProbeAndRetryOtherModes, Some(interval)),
    ] {
        let outcome = attempt(&db, request);
        assert_eq!(
            outcome.as_ref().unwrap(),
            &WalStatus::Other("memory".into())
        );
        let mut retry = Retry::fixed(timeout, interval).unwrap();
        assert_eq!(
            retry_delay(request, &outcome, &mut retry, Duration::ZERO),
            expected
        );
        assert_eq!(retry_delay(request, &outcome, &mut retry, timeout), None);
    }
}
