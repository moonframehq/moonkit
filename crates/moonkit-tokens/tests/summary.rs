//! A span of replies folded into totals, a series and shares.

use moonkit_tokens::{
    MAX_SHARES, Range, Row, Span, Speed, Summary, TOP_SESSIONS, Tokens, Totals, UnixMillis, project,
};

/// 2026-11-17T12:00:00Z
const NOW: UnixMillis = UnixMillis(1_794_916_800_000);
const HOUR: i64 = 3_600_000;

fn row(session: &str, model: &str, hours_ago: i64, output: i64) -> Row {
    Row {
        at: UnixMillis(NOW.0 - hours_ago * HOUR),
        session: session.into(),
        agent: "claude".into(),
        host_id: "h1".into(),
        host: "box".into(),
        cwd: Some("/home/me/.herdr/worktrees/app/feature-x".into()),
        model: model.into(),
        tokens: Tokens {
            output,
            ..Tokens::default()
        },
        ..Row::default()
    }
}

fn fold(range: Range, rows: &[Row]) -> Summary {
    let span = Span::ending(range, NOW, 0);
    Summary::fold(&span, rows, Totals::default(), Vec::new())
}

#[test]
fn a_reply_lands_in_its_point_and_empty_points_are_kept() {
    let rows = [
        row("s1", "claude-opus-5-5", 2, 50),
        row("s1", "claude-opus-5-5", 1, 10),
    ];
    let summary = fold(Range::Day, &rows);
    assert_eq!(summary.series.len(), 24);
    let used: Vec<usize> = (0..24)
        .filter(|index| !summary.series[*index].agents.is_empty())
        .collect();
    assert_eq!(used, [21, 22]);
    assert_eq!(summary.series[21].agents[0].tokens, 50);
    assert_eq!(summary.projects[0].key, "app");
    assert_eq!(summary.hosts[0].label, "box");
}

#[test]
fn a_session_counts_once_across_days_models_and_speeds() {
    let mut fast = row("s1", "claude-opus-5-5", 1, 1_000_000);
    fast.speed = Speed::Fast;
    let rows = [
        row("s1", "claude-haiku-5-5", 30, 5),
        row("s1", "claude-opus-5-5", 1, 1_000_000),
        fast,
    ];
    let summary = fold(Range::Week, &rows);
    let totals = &summary.totals;
    assert_eq!((totals.sessions, totals.active), (1, 2));
    assert_eq!(totals.processed, 2_000_005);
    // Fast costs 40 where standard costs 20.
    assert!((totals.fast_cost - 40.).abs() < 1e-9);
    assert!((totals.fast_premium - 20.).abs() < 1e-9);
    assert_eq!(summary.sessions.len(), 1);
    assert!((summary.sessions[0].cost - totals.cost.total()).abs() < 1e-9);
}

#[test]
fn replies_added_up_by_point_first_give_the_same_summary() {
    let span = Span::ending(Range::Day, NOW, 0);
    let apart = [
        Row {
            at: UnixMillis(NOW.0 - 3 * HOUR + 5),
            ..row("s1", "claude-opus-5-5", 0, 1_000_000)
        },
        Row {
            at: UnixMillis(NOW.0 - 2 * HOUR - 1),
            ..row("s1", "claude-opus-5-5", 0, 2_000_000)
        },
    ];
    let together = [row("s1", "claude-opus-5-5", 3, 3_000_000)];
    assert_eq!(span.bucket_of(apart[1].at), together[0].at);
    assert_eq!(fold(Range::Day, &apart), fold(Range::Day, &together));
}

#[test]
fn tokens_without_a_price_are_counted_but_cost_nothing() {
    let rows = [
        row("s1", "qwen3-coder", 1, 700),
        row("s2", "claude-opus-5-5", 1, 1_000_000),
    ];
    let summary = fold(Range::Day, &rows);
    assert_eq!(summary.totals.unpriced, 700);
    assert_eq!(summary.totals.cost.total(), 20.);
    let unknown = &summary.models[1];
    assert_eq!(
        (unknown.key.as_str(), unknown.priced),
        ("qwen3-coder", false)
    );
    assert!(summary.models[0].priced);
}

#[test]
fn the_costliest_session_leads_even_with_fewer_tokens() {
    let mut rows: Vec<Row> = (0..70)
        .map(|index| row(&format!("cheap{index}"), "claude-haiku-5-5", 2, 10_000_000))
        .collect();
    rows.push(row("dear", "claude-opus-5-5", 2, 1_000_000));
    let summary = fold(Range::Week, &rows);
    assert_eq!(summary.totals.sessions, 71);
    assert_eq!(summary.sessions.len(), TOP_SESSIONS);
    assert_eq!(summary.sessions[0].id, "dear");
}

#[test]
fn a_model_two_agents_used_names_neither() {
    let mut other = row("s2", "claude-opus-5-5", 1, 10);
    other.agent = "opencode".into();
    let mut rows = [
        row("s1", "claude-opus-5-5", 1, 10),
        other,
        row("s1", "claude-haiku-5-5", 1, 10),
    ];
    for _ in 0..2 {
        let models = fold(Range::Day, &rows).models;
        assert_eq!(
            (models[0].key.as_str(), models[0].tokens),
            ("claude-opus-5-5", 20)
        );
        assert_eq!(models[0].agent, None);
        assert_eq!(models[1].agent.as_deref(), Some("claude"));
        rows.reverse();
    }
}

#[test]
fn shares_stop_at_their_limit() {
    let rows: Vec<Row> = (0..40)
        .map(|index| row("s1", &format!("model-{index}"), 1, 1 + index))
        .collect();
    assert_eq!(fold(Range::Day, &rows).models.len(), MAX_SHARES);
}

#[test]
fn a_span_without_use_has_every_point_and_no_shares() {
    let span = Span::ending(Range::Quarter, NOW, 0);
    let summary = Summary::empty(&span);
    assert_eq!(summary.series.len(), 90);
    assert_eq!(summary.totals, Totals::default());
    assert!(summary.agents.is_empty() && summary.projects.is_empty());
}

#[test]
fn a_worktree_belongs_to_its_repository() {
    assert_eq!(project("/home/me/.herdr/worktrees/app/feature-x"), "app");
    assert_eq!(project("/home/me/code/app"), "app");
    assert_eq!(project("C:\\code\\app\\"), "app");
    assert_eq!(project("/srv/worktrees"), "worktrees");
    assert_eq!(project(""), "");
}
