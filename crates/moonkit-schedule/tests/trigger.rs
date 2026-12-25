//! Next-run times, including the ones both apps' own tests checked before
//! they shared this crate.

#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    chrono::DateTime,
    moonkit_schedule::{CronExpr, Day, Days, Error, TimeOfDay, Trigger, UnixMillis, Zone},
};

fn at(text: &str) -> UnixMillis {
    UnixMillis(
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .timestamp_millis(),
    )
}

fn calendar(time: &str, days: Days, zone: &str) -> Trigger {
    Trigger::Calendar {
        time: time.parse().unwrap(),
        days,
        zone: zone.parse().unwrap(),
    }
}

fn cron(expr: &str, zone: &str) -> Trigger {
    Trigger::Cron {
        expr: expr.parse().unwrap(),
        zone: zone.parse().unwrap(),
    }
}

#[track_caller]
fn check(trigger: &Trigger, after: &str, expected: &str) {
    assert_eq!(trigger.next_after(at(after), None), Some(at(expected)));
}

#[test]
fn manual_never_comes_and_at_comes_once() {
    let once = Trigger::At {
        at: UnixMillis(2000),
    };
    assert_eq!(Trigger::Manual.next_after(UnixMillis(0), None), None);
    assert_eq!(
        once.next_after(UnixMillis(1000), None),
        Some(UnixMillis(2000))
    );
    assert_eq!(once.next_after(UnixMillis(2000), None), None);
}

#[test]
fn an_interval_counts_from_its_anchor_then_the_phase_then_after() {
    let free = Trigger::every_secs(60).unwrap();
    let anchored = |anchor| Trigger::Every {
        every_ms: 60_000.try_into().unwrap(),
        anchor: Some(UnixMillis(anchor)),
    };
    let next = |trigger: &Trigger, after, phase: Option<i64>| {
        trigger
            .next_after(UnixMillis(after), phase.map(UnixMillis))
            .map(|at| at.0)
    };
    assert_eq!(next(&free, 100_000, None), Some(160_000));
    assert_eq!(next(&free, 199_000, Some(20_000)), Some(200_000));
    assert_eq!(next(&free, 200_000, Some(20_000)), Some(260_000));
    assert_eq!(next(&anchored(10_000), 130_000, Some(5)), Some(190_000));
    assert_eq!(next(&anchored(200_000), 100_000, None), Some(200_000));
    assert!(matches!(Trigger::every_ms(0), Err(Error::Interval)));
}

#[test]
fn a_calendar_time_the_clocks_skip_moves_to_the_first_that_exists() {
    let daily = calendar("02:30", Days::DAILY, "America/Los_Angeles");
    check(&daily, "2026-03-08T09:00:00Z", "2026-03-08T10:00:00Z");
    check(&daily, "2026-03-08T10:00:00Z", "2026-03-09T09:30:00Z");
}

#[test]
fn a_calendar_time_the_clocks_repeat_runs_once() {
    let daily = calendar("01:30", Days::DAILY, "America/Los_Angeles");
    check(&daily, "2026-11-01T08:00:00Z", "2026-11-01T08:30:00Z");
    check(&daily, "2026-11-01T08:30:00Z", "2026-11-02T09:30:00Z");
}

#[test]
fn a_calendar_reads_days_in_its_own_zone() {
    // Monday 08:00 in Auckland is still Sunday in UTC.
    let monday = calendar("08:00", Days::new([Day::Mon]).unwrap(), "Pacific/Auckland");
    check(&monday, "2026-06-03T00:00:00Z", "2026-06-07T20:00:00Z");
}

#[test]
fn cron_takes_five_to_seven_fields_in_a_zone() {
    check(
        &cron("0 9 * * *", "Europe/Paris"),
        "2024-02-01T00:00:00Z",
        "2024-02-01T08:00:00Z",
    );
    check(
        &cron("30 0 9 * * *", "UTC"),
        "2024-02-01T00:00:00Z",
        "2024-02-01T09:00:30Z",
    );
    check(
        &cron("0 0 9 1 2 * 2025", "UTC"),
        "2024-02-01T00:00:00Z",
        "2025-02-01T09:00:00Z",
    );
    check(
        &cron("0 17 * * MON-FRI", "America/Sao_Paulo"),
        "2024-02-02T21:00:00Z",
        "2024-02-05T20:00:00Z",
    );
}

/// Jobs are saved with these expressions: changing what they mean would move
/// them to another day without a word.
#[test]
fn cron_is_not_unix_cron() {
    // 2026-01-04 is a Sunday.
    check(
        &cron("0 9 * * 1", "UTC"),
        "2026-01-01T00:00:00Z",
        "2026-01-04T09:00:00Z",
    );
    assert!("0 9 * * 0".parse::<CronExpr>().is_err());
    // Friday the 13th, not every Friday and every 13th.
    check(
        &cron("0 9 13 * FRI", "UTC"),
        "2026-01-01T00:00:00Z",
        "2026-02-13T09:00:00Z",
    );
}

#[test]
fn a_preview_keeps_the_beat() {
    let times = Trigger::every_secs(60)
        .unwrap()
        .upcoming(UnixMillis(5))
        .take(3)
        .collect::<Vec<_>>();
    assert_eq!(times, [
        UnixMillis(60_005),
        UnixMillis(120_005),
        UnixMillis(180_005)
    ]);
}

#[test]
fn bad_parts_are_refused() {
    for text in ["9:00", "24:00", "12:60", "+1:00", "12:00:00", ""] {
        assert!(text.parse::<TimeOfDay>().is_err(), "{text}");
    }
    assert!("Mars/Olympus".parse::<Zone>().is_err());
    let error = "not valid".parse::<CronExpr>().unwrap_err();
    assert!(matches!(&error, Error::Cron { expr, .. } if expr == "not valid"));
    assert!(std::error::Error::source(&error).is_some());
    assert!(matches!(Days::new([]), Err(Error::NoDays)));
}

#[test]
fn triggers_survive_json_and_bad_json_is_refused() {
    let every = Trigger::every_secs(90).unwrap();
    let weekend = calendar("09:05", Days::WEEKENDS, "Europe/Paris");
    let json = serde_json::to_value(&weekend).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "kind": "calendar", "time": "09:05", "days": ["sat", "sun"], "zone": "Europe/Paris"
        })
    );
    for trigger in [Trigger::Manual, every, weekend, cron("0 9 * * MON", "UTC")] {
        let json = serde_json::to_string(&trigger).unwrap();
        assert_eq!(serde_json::from_str::<Trigger>(&json).unwrap(), trigger);
    }
    for bad in [
        r#"{"kind":"every","every_ms":0}"#,
        r#"{"kind":"calendar","time":"09:00","days":[],"zone":"UTC"}"#,
        r#"{"kind":"cron","expr":"nope","zone":"UTC"}"#,
    ] {
        assert!(serde_json::from_str::<Trigger>(bad).is_err(), "{bad}");
    }
}
