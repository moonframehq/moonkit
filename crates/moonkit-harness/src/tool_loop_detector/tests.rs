use {super::*, serde_json::json};

fn fp(tool: &str, args: Value, err: Option<&str>) -> ToolCallFingerprint {
    ToolCallFingerprint::failure(tool, &args, err, 2048)
}

#[test]
fn window_zero_disables_detection() {
    let mut d = ToolLoopDetector::new(0, true);
    assert!(matches!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    ));
    assert!(matches!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    ));
    assert!(matches!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    ));
}

#[test]
fn three_identical_failures_fire_nudge() {
    let mut d = ToolLoopDetector::new(3, true);
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing 'command'"))),
        LoopDetectorAction::None
    );
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing 'command'"))),
        LoopDetectorAction::None
    );
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing 'command'"))),
        LoopDetectorAction::InjectNudge
    );
    assert_eq!(d.stage(), InterventionStage::Nudged);
}

#[test]
fn fourth_failure_after_nudge_strips_tools() {
    let mut d = ToolLoopDetector::new(3, true);
    for _ in 0..3 {
        let _ = d.record(fp("exec", json!({}), Some("missing")));
    }
    assert_eq!(d.stage(), InterventionStage::Nudged);
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::StripTools
    );
    assert_eq!(d.stage(), InterventionStage::StripTools);
}

#[test]
fn strip_tools_disabled_stays_in_nudged() {
    let mut d = ToolLoopDetector::new(3, false);
    for _ in 0..3 {
        let _ = d.record(fp("exec", json!({}), Some("missing")));
    }
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    );
    assert_eq!(d.stage(), InterventionStage::Nudged);
}

#[test]
fn success_resets_state() {
    let mut d = ToolLoopDetector::new(3, true);
    for _ in 0..2 {
        let _ = d.record(fp("exec", json!({}), Some("missing")));
    }
    d.reset();
    assert_eq!(d.stage(), InterventionStage::None);

    // Need 3 more failures to fire.
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    );
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    );
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::InjectNudge
    );
}

#[test]
fn different_args_same_tool_same_error_still_fires() {
    // Same tool + same error text, different args. Should still fire because
    // `all_match` accepts "all same error".
    let mut d = ToolLoopDetector::new(3, true);
    let err = Some("missing 'command' parameter");
    let _ = d.record(fp("exec", json!({}), err));
    let _ = d.record(fp("exec", json!({"cmd": ""}), err));
    assert_eq!(
        d.record(fp("exec", json!({"cmd": " "}), err)),
        LoopDetectorAction::InjectNudge
    );
}

#[test]
fn different_tools_do_not_fire() {
    let mut d = ToolLoopDetector::new(3, true);
    let _ = d.record(fp("exec", json!({}), Some("e")));
    let _ = d.record(fp("browser", json!({}), Some("e")));
    assert_eq!(
        d.record(fp("exec", json!({}), Some("e"))),
        LoopDetectorAction::None
    );
}

#[test]
fn legitimate_retry_pattern_does_not_fire() {
    // Fail → retry with new args → succeed. This should NOT fire.
    let mut d = ToolLoopDetector::new(3, true);
    let _ = d.record(fp("exec", json!({"command": "ls"}), Some("no such dir")));
    d.reset();
    assert_eq!(d.stage(), InterventionStage::None);
}

#[test]
fn clear_strip_tools_resets_state_fully() {
    let mut d = ToolLoopDetector::new(3, true);
    for _ in 0..3 {
        let _ = d.record(fp("exec", json!({}), Some("missing")));
    }
    let _ = d.record(fp("exec", json!({}), Some("missing")));
    assert_eq!(d.stage(), InterventionStage::StripTools);
    d.clear_strip_tools();
    // A hard reset — not just a stage transition — so the next reflex
    // failure after tools are restored cannot immediately re-fire
    // stage 2 with a still-full deque (the oscillation Greptile flagged).
    assert_eq!(d.stage(), InterventionStage::None);
    assert!(d.window().is_empty());
}

#[test]
fn post_strip_single_failure_does_not_immediately_refire() {
    // Regression: after stage 2 has fired and the runner calls
    // clear_strip_tools(), a single identical failure must NOT jump
    // straight back to StripTools. It should take another `window` fresh
    // failures to fire stage 1 again.
    let mut d = ToolLoopDetector::new(3, true);
    // Build up and fire both stages.
    for _ in 0..3 {
        let _ = d.record(fp("exec", json!({}), Some("missing")));
    }
    assert_eq!(d.stage(), InterventionStage::Nudged);
    let _ = d.record(fp("exec", json!({}), Some("missing")));
    assert_eq!(d.stage(), InterventionStage::StripTools);

    // Runner processes the forced-text turn and resets state.
    d.clear_strip_tools();

    // One fresh failure must not re-escalate.
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    );
    assert_eq!(d.stage(), InterventionStage::None);
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::None
    );
    // Third identical failure since reset → fresh nudge, not StripTools.
    assert_eq!(
        d.record(fp("exec", json!({}), Some("missing"))),
        LoopDetectorAction::InjectNudge
    );
    assert_eq!(d.stage(), InterventionStage::Nudged);
}

#[test]
fn argument_order_does_not_change_loop_detection() {
    let a = json!({"a": 1, "b": 2});
    let b = json!({"b": 2, "a": 1});
    let mut d = ToolLoopDetector::new(2, true);
    d.record(fp("exec", a, Some("first")));
    assert_eq!(
        d.record(fp("exec", b, Some("second"))),
        LoopDetectorAction::InjectNudge
    );
}

#[test]
fn consume_pending_action_none_when_empty() {
    let mut d = ToolLoopDetector::new(3, true);
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::None);
}

#[test]
fn consume_pending_action_returns_nudge_once_then_none() {
    let mut d = ToolLoopDetector::new(3, true);
    for _ in 0..3 {
        let _ = d.record(fp("exec", json!({}), Some("err")));
    }
    // Runner calls consume at end of batch — expect nudge.
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::InjectNudge);
    // Second call in the same cycle (e.g. next batch without more
    // failures) must not re-fire the nudge.
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::None);
}

#[test]
fn consume_pending_action_strip_only_after_nudge_delivered() {
    let mut d = ToolLoopDetector::new(3, true);
    for _ in 0..3 {
        let _ = d.record(fp("exec", json!({}), Some("err")));
    }
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::InjectNudge);
    // Next batch: another identical failure advances stage to StripTools.
    let _ = d.record(fp("exec", json!({}), Some("err")));
    assert_eq!(d.stage(), InterventionStage::StripTools);
    // Nudge WAS delivered in the prior cycle, so we progress to strip.
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::StripTools);
}

#[test]
fn trailing_success_in_same_batch_suppresses_intervention() {
    // Greptile finding #1: [fail, fail, success] in one batch.
    // Before the batch the detector already has 2 identical failures
    // recorded; the first fail in the batch pushes the window full and
    // record() would return InjectNudge. But the trailing success in the
    // same batch immediately resets the detector. The runner must not
    // apply an intervention that the detector has already abandoned.
    let mut d = ToolLoopDetector::new(3, true);
    let _ = d.record(fp("exec", json!({}), Some("err"))); // 1/3
    let _ = d.record(fp("exec", json!({}), Some("err"))); // 2/3
    // Start of a new batch:
    let action_on_third = d.record(fp("exec", json!({}), Some("err")));
    assert_eq!(action_on_third, LoopDetectorAction::InjectNudge);
    // ...but the next record in the same batch is a success (reset).
    d.reset();
    assert_eq!(d.stage(), InterventionStage::None);
    // At end-of-batch the runner queries consume_pending_action — must
    // return None because the success already abandoned the intervention.
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::None);
}

#[test]
fn stage_skip_in_one_batch_delivers_nudge_first() {
    // Greptile finding #2: [fail, fail, fail, fail] in one batch with
    // window = 3 — call 3 fires InjectNudge and call 4 immediately fires
    // StripTools. Per-call return values would skip the nudge entirely.
    // consume_pending_action must demote the stage back to Nudged and
    // return InjectNudge so the nudge lands first.
    let mut d = ToolLoopDetector::new(3, true);
    let r1 = d.record(fp("exec", json!({}), Some("err")));
    let r2 = d.record(fp("exec", json!({}), Some("err")));
    let r3 = d.record(fp("exec", json!({}), Some("err"))); // → Nudged
    let r4 = d.record(fp("exec", json!({}), Some("err"))); // → StripTools
    assert_eq!(r1, LoopDetectorAction::None);
    assert_eq!(r2, LoopDetectorAction::None);
    assert_eq!(r3, LoopDetectorAction::InjectNudge);
    assert_eq!(r4, LoopDetectorAction::StripTools);
    assert_eq!(d.stage(), InterventionStage::StripTools);

    // End-of-batch: runner asks for the authoritative action.
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::InjectNudge);
    // Stage demoted back so strip can fire next batch.
    assert_eq!(d.stage(), InterventionStage::Nudged);
    // Same batch/cycle: subsequent consume calls yield nothing.
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::None);

    // Next batch with another identical failure → promotes to StripTools
    // again, this time the runner applies it (nudge already delivered).
    let _ = d.record(fp("exec", json!({}), Some("err")));
    assert_eq!(d.stage(), InterventionStage::StripTools);
    assert_eq!(d.consume_pending_action(), LoopDetectorAction::StripTools);
}

#[test]
fn failure_without_error_string_still_counts_as_failure() {
    // Greptile P2: a tool returning `{success: false}` without an `error`
    // field was previously treated as success because is_failure derived
    // from error_hash.is_some(). Now `failed` is an explicit field, so
    // Fingerprint::failure with error=None is still a failure.
    let mut d = ToolLoopDetector::new(3, true);
    let _ = d.record(ToolCallFingerprint::failure(
        "browser",
        &json!({}),
        None,
        2048,
    ));
    let _ = d.record(ToolCallFingerprint::failure(
        "browser",
        &json!({}),
        None,
        2048,
    ));
    let action = d.record(ToolCallFingerprint::failure(
        "browser",
        &json!({}),
        None,
        2048,
    ));
    // Must fire because all three are failures with matching args.
    assert_eq!(action, LoopDetectorAction::InjectNudge);
    // Conversely, a success resets as expected.
    d.reset();
    assert_eq!(d.stage(), InterventionStage::None);
}

#[test]
fn intervention_message_contains_evidence() {
    let window = VecDeque::from([
        fp("exec", json!({}), Some("missing 'command'")),
        fp("exec", json!({}), Some("missing 'command'")),
        fp("exec", json!({}), Some("missing 'command'")),
    ]);
    let msg = format_intervention_message(&window);
    assert!(msg.contains("LOOP DETECTED"));
    assert!(msg.contains("exec"));
    assert!(msg.contains("missing 'command'"));
    assert!(msg.contains("Do NOT"));
    assert!(msg.contains("plain text"));
}

#[test]
fn embedded_quotes_cannot_turn_one_argument_into_two() {
    let mut detector = ToolLoopDetector::new(2, true);
    detector.record(fp("exec", json!({"a":"x\",\"b\":\"y"}), Some("first")));
    assert_eq!(
        detector.record(fp("exec", json!({"a":"x","b":"y"}), Some("second"))),
        LoopDetectorAction::None
    );
}
