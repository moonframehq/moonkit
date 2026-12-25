//! A job's life: armed, claimed, finished, paused, expired.

#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

use moonkit_schedule::{Claim, Missed, Phase, State, Timing, Trigger, UnixMillis};

const MINUTE: i64 = 60_000;

fn minutes(n: i64) -> UnixMillis {
    UnixMillis(n * MINUTE)
}

fn every_minute() -> (Trigger, Timing) {
    let trigger = Trigger::every_secs(60).unwrap();
    let timing = Timing::armed(&trigger, minutes(0));
    (trigger, timing)
}

#[test]
fn a_run_is_claimed_once() {
    let (trigger, mut timing) = every_minute();
    let mut claim = |now| timing.claim(&trigger, Missed::Latest, now);
    assert_eq!(claim(UnixMillis(MINUTE - 1)), Claim::Idle);
    assert_eq!(claim(minutes(1)), Claim::Run {
        scheduled_at: minutes(1)
    });
    assert_eq!(claim(minutes(5)), Claim::Idle);
    assert_eq!(timing.wake_at(), None);
    assert!(!timing.start(minutes(5)));
}

#[test]
fn the_phase_decides_where_an_interval_counts_from() {
    for (phase, expected) in [
        (Phase::Scheduled, 3 * MINUTE),
        (Phase::Finished, 3 * MINUTE + 30_000),
    ] {
        let (trigger, mut timing) = every_minute();
        let _ = timing.claim(&trigger, Missed::Latest, minutes(1));
        timing.finish(&trigger, phase, UnixMillis(2 * MINUTE + 30_000));
        assert_eq!(timing.next_at, Some(UnixMillis(expected)));
    }
}

#[test]
fn missed_runs_become_one_or_none() {
    let (trigger, mut timing) = every_minute();
    let mut skipped = timing;
    let late = UnixMillis(10 * MINUTE + 1);
    assert_eq!(timing.claim(&trigger, Missed::Latest, late), Claim::Run {
        scheduled_at: minutes(1)
    });
    timing.finish(&trigger, Phase::Scheduled, late);
    assert_eq!(timing.next_at, Some(minutes(11)));

    let skip = Missed::Skip { after_ms: 60_000 };
    assert_eq!(skipped.claim(&trigger, skip, late), Claim::Skipped {
        scheduled_at: minutes(1)
    });
    assert_eq!(skipped.next_at, Some(minutes(11)));
    assert_eq!(skipped.claim(&trigger, skip, minutes(11)), Claim::Run {
        scheduled_at: minutes(11)
    });
}

#[test]
fn a_one_shot_is_done_after_its_run_or_when_already_past() {
    let trigger = Trigger::At { at: minutes(1) };
    let mut timing = Timing::armed(&trigger, minutes(0));
    let _ = timing.claim(&trigger, Missed::Latest, minutes(1));
    timing.finish(&trigger, Phase::Scheduled, minutes(1));
    assert_eq!((timing.state, timing.wake_at()), (State::Done, None));
    assert_eq!(Timing::armed(&trigger, minutes(1)).state, State::Done);
}

#[test]
fn the_last_instant_still_runs_and_then_it_expires() {
    let (trigger, mut timing) = every_minute();
    timing.expires_at = Some(minutes(1));
    let mut late = timing;
    assert_eq!(
        late.claim(&trigger, Missed::Latest, UnixMillis(MINUTE + 1)),
        Claim::Expired
    );
    assert!(matches!(
        timing.claim(&trigger, Missed::Latest, minutes(1)),
        Claim::Run { .. }
    ));
    timing.finish(&trigger, Phase::Scheduled, minutes(1));
    assert_eq!(timing.wake_at(), Some(minutes(1)));
    assert_eq!(
        timing.claim(&trigger, Missed::Latest, minutes(1)),
        Claim::Expired
    );
    assert_eq!((timing.state, timing.wake_at()), (State::Expired, None));
}

#[test]
fn a_run_by_hand_keeps_the_beat() {
    let (trigger, mut timing) = every_minute();
    assert!(timing.start(UnixMillis(10_000)));
    timing.finish(&trigger, Phase::Scheduled, UnixMillis(20_000));
    assert_eq!(timing.next_at, Some(minutes(1)));
    assert!(timing.start(UnixMillis(30_000)));
    timing.finish(&trigger, Phase::Finished, UnixMillis(40_000));
    assert_eq!(timing.next_at, Some(UnixMillis(100_000)));
}

#[test]
fn a_manual_job_stays_active_with_nothing_to_wait_for() {
    let mut timing = Timing::armed(&Trigger::Manual, minutes(0));
    for phase in [Phase::Scheduled, Phase::Finished] {
        assert!(timing.start(minutes(1)));
        timing.finish(&Trigger::Manual, phase, minutes(2));
        assert_eq!((timing.state, timing.wake_at()), (State::Active, None));
    }
}

#[test]
fn pausing_during_a_run_holds_after_it() {
    let (trigger, mut timing) = every_minute();
    let _ = timing.claim(&trigger, Missed::Latest, minutes(1));
    timing.pause();
    timing.finish(&trigger, Phase::Scheduled, minutes(2));
    assert_eq!((timing.state, timing.wake_at()), (State::Paused, None));
    timing.arm(&trigger, minutes(5));
    assert_eq!(timing.wake_at(), Some(minutes(6)));
}

#[test]
fn a_stuck_run_is_released_and_its_occurrence_runs_again() {
    let (trigger, mut timing) = every_minute();
    let run = Claim::Run {
        scheduled_at: minutes(1),
    };
    assert_eq!(timing.claim(&trigger, Missed::Latest, minutes(1)), run);
    // A clock set back is not a stuck run.
    assert!(!timing.release_stuck(1000, minutes(0)));
    assert!(!timing.release_stuck(60_000, minutes(2)));
    assert!(timing.release_stuck(60_000, minutes(3)));
    assert_eq!(timing.claim(&trigger, Missed::Latest, minutes(3)), run);
}

#[test]
fn it_survives_json() {
    let (trigger, mut timing) = every_minute();
    let _ = timing.claim(&trigger, Missed::Latest, minutes(1));
    let json = serde_json::to_string(&timing).unwrap();
    assert_eq!(serde_json::from_str::<Timing>(&json).unwrap(), timing);
}
