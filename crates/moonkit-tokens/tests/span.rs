//! Which times a summary covers, and where its points start.

use moonkit_tokens::{Error, Range, Row, Span, Summary, Totals, UnixMillis};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

#[test]
fn days_start_at_the_viewers_midnight() {
    // 2026-11-17T01:00:00Z is 02:00 for a viewer one hour east.
    let now = UnixMillis(1_794_877_200_000);
    let span = Span::ending(Range::Week, now, HOUR);
    assert_eq!((span.since().0 + HOUR) % DAY, 0);
    assert_eq!(span.bucket_of(now).0, span.since().0 + 6 * DAY);
    // Eight hours west it is still the day before.
    let west = Span::ending(Range::Week, now, -8 * HOUR);
    assert_eq!(west.bucket_of(now).0, now.0 - 17 * HOUR);
}

#[test]
fn the_span_before_is_as_long_and_ends_where_this_one_starts_at_most() {
    let now = UnixMillis(1_794_877_200_000);
    for range in Range::ALL {
        let span = Span::ending(range, now, HOUR);
        let before = span.previous();
        let length = range.points() * range.bucket().millis();
        assert_eq!(span.since().0 - before.since().0, length);
        assert_eq!(before.until().0, now.0 - length);
        assert!(before.until() < span.since());
        assert_eq!(before.bucket_of(before.since()), before.since());
    }
}

#[test]
fn a_range_reads_back_from_its_name() {
    for range in Range::ALL {
        assert_eq!(range.as_str().parse(), Ok(range));
        let saved = serde_json::to_string(&range).unwrap();
        assert_eq!(saved, format!("\"{}\"", range.as_str()));
    }
    assert_eq!("6h".parse::<Range>(), Err(Error::Range("6h".to_owned())));
}

/// Times come from logs, which can be damaged or hostile.
#[test]
fn a_time_at_either_end_of_what_a_number_holds_is_no_panic() {
    let ends = [UnixMillis(i64::MIN), UnixMillis(0), UnixMillis(i64::MAX)];
    for range in Range::ALL {
        for offset in [-14 * HOUR, 0, 14 * HOUR] {
            for now in ends {
                let span = Span::ending(range, now, offset);
                let rows = ends.map(|at| Row {
                    at,
                    ..Row::default()
                });
                let summary = Summary::fold(&span, &rows, Totals::default(), Vec::new());
                assert_eq!(summary.series.len() as i64, range.points());
                assert!(span.previous().since() <= span.since());
            }
        }
    }
}
