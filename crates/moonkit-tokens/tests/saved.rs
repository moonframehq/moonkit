//! What apps save and send keeps reading, name by name.

use {
    moonkit_tokens::{Range, Row, Span, Speed, Summary, Tokens, Totals, UnixMillis},
    serde_json::{Value, json},
};

#[test]
fn tokens_keep_their_saved_names_and_refuse_others() {
    let saved = json!({"input": 1, "cache_write_5m": 2, "cache_write_1h": 3,
        "cache_read": 4, "output": 5, "reasoning": 5});
    let tokens: Tokens = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(tokens.processed(), 15);
    assert_eq!(serde_json::to_value(tokens).unwrap(), saved);
    assert!(serde_json::from_value::<Tokens>(json!({"inputs": 1})).is_err());
}

#[test]
fn an_unknown_speed_adds_no_premium() {
    assert_eq!(Speed::from("fast"), Speed::Fast);
    assert_eq!(Speed::from("warp"), Speed::Standard);
    for speed in [Speed::Standard, Speed::Fast] {
        assert_eq!(serde_json::to_value(speed).unwrap(), speed.as_str());
    }
}

#[test]
fn a_damaged_count_is_made_to_add_up() {
    let damaged = Tokens {
        input: -5,
        output: 10,
        reasoning: 99,
        ..Tokens::default()
    };
    let clamped = damaged.clamped();
    assert_eq!((clamped.input, clamped.reasoning), (0, 10));
}

#[test]
fn sums_stop_at_the_largest_count() {
    let mut tokens = Tokens {
        input: i64::MAX,
        ..Tokens::default()
    };
    tokens += tokens;
    assert_eq!(tokens.processed(), i64::MAX);
}

/// The phone apps of Sheprd read these names.
#[test]
fn a_summary_keeps_its_names_and_plain_times() {
    let now = UnixMillis(1_794_916_800_000);
    let span = Span::ending(Range::Week, now, 0);
    let rows = [Row {
        at: now,
        session: "s1".into(),
        agent: "claude".into(),
        model: "claude-opus-5-5".into(),
        started_at: Some(now),
        tokens: Tokens {
            output: 1_000_000,
            ..Tokens::default()
        },
        ..Row::default()
    }];
    let summary = Summary::fold(&span, &rows, Totals::default(), Vec::new());
    let value = serde_json::to_value(&summary).unwrap();
    let mut names: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    names.sort_unstable();
    assert_eq!(names, [
        "agents", "bucket", "hosts", "machines", "models", "previous", "projects", "range",
        "series", "sessions", "since", "totals", "until",
    ]);
    assert_eq!(value["range"], "7d");
    assert_eq!(value["bucket"], "day");
    assert_eq!(value["until"], 1_794_916_800_000_i64);
    assert_eq!(value["sessions"][0]["started_at"], 1_794_916_800_000_i64);
    assert_eq!(value["totals"]["cost"]["output"], 20.);
    assert_eq!(serde_json::from_value::<Summary>(value).unwrap(), summary);
}

#[test]
fn a_summary_with_fields_missing_still_reads() {
    let summary: Summary = serde_json::from_value(json!({"range": "24h"})).unwrap();
    assert_eq!(summary.range, Range::Day);
    assert_eq!(summary.totals, Totals::default());
    assert!(serde_json::from_value::<Summary>(Value::Null).is_err());
}
