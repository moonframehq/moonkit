use {
    moonkit_sqlite::{Error, Retry, WalCheckpoint},
    std::time::Duration,
};

#[test]
fn fixed_delays_respect_the_remaining_outer_budget() {
    for delay in [5, 10].map(Duration::from_millis) {
        for timeout in [5, 10].map(Duration::from_secs) {
            let mut retry = Retry::fixed(timeout, delay).unwrap();
            for ms in 0..=timeout.as_millis() as u64 {
                let elapsed = Duration::from_millis(ms);
                let expected = (elapsed < timeout).then(|| delay.min(timeout - elapsed));
                assert_eq!(retry.next_delay(elapsed), expected);
            }
        }
    }
}

#[test]
fn automate_doubles_until_twenty_milliseconds_across_attempts() {
    let ms = Duration::from_millis;
    let mut retry = Retry::exponential(ms(10_000), ms(2), ms(20)).unwrap();
    let mut elapsed = Duration::ZERO;
    for delay in [2, 4, 8, 16, 20, 20, 20].map(ms) {
        assert_eq!(retry.next_delay(elapsed), Some(delay));
        elapsed += delay;
    }
    assert_eq!(retry.next_delay(ms(10_000)), None);
}

#[test]
fn invalid_delays_are_rejected_and_large_values_do_not_overflow() {
    let short = Duration::from_millis(1);
    assert!(matches!(
        Retry::fixed(short, Duration::ZERO),
        Err(Error::ZeroDelay)
    ));
    assert!(matches!(
        Retry::exponential(short, Duration::MAX, short),
        Err(Error::InvalidCap { .. })
    ));
    let mut retry = Retry::fixed(Duration::MAX, Duration::MAX).unwrap();
    assert_eq!(retry.next_delay(Duration::ZERO), Some(Duration::MAX));
    assert_eq!(retry.next_delay(Duration::MAX), None);
}

#[test]
fn remaining_frames_are_independent_of_busy_and_preserve_unknown_counts() {
    for busy in [0, 1] {
        for (log_frames, checkpointed_frames, expected) in [
            (-1, -1, None),
            (5, -1, None),
            (3, 4, None),
            (9, 4, Some(5)),
            (0, 0, Some(0)),
        ] {
            assert_eq!(
                WalCheckpoint {
                    busy,
                    log_frames,
                    checkpointed_frames
                }
                .remaining(),
                expected
            );
        }
    }
}
