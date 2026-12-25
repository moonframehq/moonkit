//! Cron triggers, whose dialect decides which day a saved job runs.

#![cfg(feature = "cron")]
#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    chrono::DateTime,
    moonkit_schedule::{CronExpr, Error, Trigger, UnixMillis},
};

fn at(text: &str) -> UnixMillis {
    UnixMillis(
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .timestamp_millis(),
    )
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
fn a_bad_expression_keeps_the_parser_error() {
    let error = "not valid".parse::<CronExpr>().unwrap_err();
    assert!(matches!(&error, Error::Cron { expr, .. } if expr == "not valid"));
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn it_survives_json_and_bad_json_is_refused() {
    let trigger = cron("0 9 * * MON", "UTC");
    let json = serde_json::to_string(&trigger).unwrap();
    assert_eq!(json, r#"{"kind":"cron","expr":"0 9 * * MON","zone":"UTC"}"#);
    assert_eq!(serde_json::from_str::<Trigger>(&json).unwrap(), trigger);
    let bad = r#"{"kind":"cron","expr":"nope","zone":"UTC"}"#;
    assert!(serde_json::from_str::<Trigger>(bad).is_err());
}
