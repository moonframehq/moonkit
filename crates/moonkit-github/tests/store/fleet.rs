use super::*;

#[test]
fn three_fleet_members_agree_on_one_fetch_and_fail_over() -> Result<()> {
    use moonkit_github::{Request, Route};
    let mut caches = [Cache::default(), Cache::default(), Cache::default()];
    let request = Request {
        key: key(),
        resource: API,
        fields: vec![Field::CompleteChecks],
        since: NOW,
    };
    let mut leases = Vec::new();
    for me in [2, 0, 1] {
        let routed = request.route(&mut caches[me], NOW, &me, [2, 0, 1])?;
        let action = if me == 0 {
            routed
        } else {
            let Route::Forward {
                owner: 0,
                request: forwarded,
            } = routed
            else {
                return Err(Error::Invalid("expected owner zero"));
            };
            assert_eq!(forwarded.read, request);
            forwarded.route(&mut caches[0], NOW, &0, [1, 2])?
        };
        match action {
            Route::Local(Refresh::Fetch(lease)) => leases.push(lease),
            Route::Local(Refresh::InFlight(_)) => {},
            Route::Local(Refresh::Paused(_) | Refresh::Fresh) | Route::Forward { .. } => {
                return Err(Error::Invalid("unexpected route"));
            },
        }
    }
    assert_eq!(leases.len(), 1);
    assert!(caches[0].finish(&leases[0], report(NOW), NOW)?);
    let bytes = serde_json::to_vec(&report(NOW))?;
    for (me, cache) in caches.iter_mut().enumerate() {
        cache.observe(serde_json::from_slice(&bytes)?, NEXT)?;
        assert_eq!(
            request.route(cache, NEXT, &me, [0, 1, 2])?,
            Route::Local(Refresh::Fresh)
        );
        cache.invalidate(&key(), NEXT)?;
    }
    let Route::Forward {
        owner: 1,
        request: forwarded,
    } = request.route(&mut caches[2], NEXT, &2, [1])?
    else {
        return Err(Error::Invalid("expected owner one"));
    };
    assert_eq!(forwarded.read, Request {
        since: UnixMillis(NEXT.0 + 1),
        ..request.clone()
    });
    let Route::Local(Refresh::Fetch(lease)) = request.route(&mut caches[1], NEXT, &1, [2])? else {
        return Err(Error::Invalid("failover lease"));
    };
    let received = UnixMillis(NEXT.0 + 1);
    assert!(caches[1].finish(&lease, report(received), received)?);
    assert!(caches[2].observe(report(received), received)?);
    assert_eq!(
        request.route(&mut caches[2], received, &2, [1])?,
        Route::Local(Refresh::Fresh)
    );
    Ok(())
}

#[test]
fn a_follower_forwards_its_strict_webhook_cutoff_to_an_uninformed_owner() -> Result<()> {
    use moonkit_github::{Request, Route};
    let mut follower = Cache::default();
    let mut owner = Cache::default();
    follower.observe(report(NOW), NOW)?;
    follower.invalidate(&key(), NEXT)?;
    owner.observe(report(NEXT), NEXT)?;
    let request = Request {
        key: key(),
        resource: API,
        fields: vec![Field::Review],
        since: NOW,
    };
    let Route::Forward {
        owner: 1,
        request: forwarded,
    } = request.route(&mut follower, NEXT, &2, [1])?
    else {
        return Err(Error::Invalid("expected forwarding"));
    };
    let later = UnixMillis(NEXT.0 + 1);
    assert_eq!(forwarded.read.since, later);
    assert_eq!(
        forwarded.route(&mut owner, NEXT, &1, [2])?,
        Route::Local(Refresh::Paused(later))
    );
    assert_eq!(forwarded.read.fields, request.fields);
    let Route::Local(Refresh::Fetch(lease)) = forwarded.route(&mut owner, later, &1, [2])? else {
        return Err(Error::Invalid("expected an owner read"));
    };
    assert!(owner.finish(&lease, report(later), later)?);
    assert!(follower.observe(report(later), later)?);
    assert_eq!(
        request.route(&mut follower, later, &2, [1])?,
        Route::Local(Refresh::Fresh)
    );
    Ok(())
}

#[test]
fn an_owner_cannot_satisfy_a_forwarded_miss_with_checks_from_an_older_head() -> Result<()> {
    use moonkit_github::{Request, Route};
    let mut follower = Cache::default();
    let mut owner = Cache::default();
    let mut updated = badge(NEXT);
    updated.summary.head_oid = "def".into();
    updated.summary.updated_at = NEXT;
    follower.observe(updated.clone(), NEXT)?;
    owner.observe(report(RESET), RESET)?;
    let request = Request {
        key: key(),
        resource: API,
        fields: vec![Field::CompleteChecks],
        since: NOW,
    };
    let Route::Forward {
        request: forwarded, ..
    } = request.route(&mut follower, RESET, &2, [1])?
    else {
        return Err(Error::Invalid("expected forwarding"));
    };
    let forwarded: moonkit_github::ForwardedRequest =
        serde_json::from_slice(&serde_json::to_vec(&forwarded)?)?;
    let mut paused = owner.clone();
    let deadline = UnixMillis(RESET.0 + 1);
    paused.record_limit(key().scope.account(), Limit::Secondary(deadline), RESET)?;
    assert_eq!(
        forwarded.route(&mut paused, RESET, &1, [2])?,
        Route::Local(Refresh::Paused(deadline))
    );
    let Route::Local(Refresh::Fetch(lease)) = forwarded.route(&mut owner, RESET, &1, [2])? else {
        return Err(Error::Invalid("expected owner read"));
    };
    assert_eq!(
        forwarded.route(&mut owner, RESET, &1, [2])?,
        Route::Local(Refresh::InFlight(lease.expires()))
    );
    updated.observed = RESET;
    updated.checks = Some(Checks::Complete(vec![]));
    assert!(owner.finish(&lease, updated.clone(), RESET)?);
    assert_eq!(
        forwarded.route(&mut owner, RESET, &1, [2])?,
        Route::Local(Refresh::Fresh)
    );
    assert!(follower.observe(updated, RESET)?);
    assert_eq!(
        request.route(&mut follower, RESET, &2, [1])?,
        Route::Local(Refresh::Fresh)
    );
    Ok(())
}

#[test]
fn queued_misses_share_a_refresh_that_discovers_a_new_revision() -> Result<()> {
    use moonkit_github::{Request, Route};
    let mut reader = Cache::default();
    let mut owner = Cache::default();
    reader.observe(badge(NOW), NOW)?;
    let read = Request {
        key: key(),
        resource: API,
        fields: vec![Field::CompleteChecks],
        since: NOW,
    };
    let Route::Forward { request, .. } = read.route(&mut reader, NEXT, &2, [1])? else {
        return Err(Error::Invalid("expected forwarding"));
    };
    let Route::Local(Refresh::Fetch(lease)) = request.route(&mut owner, NEXT, &1, [2])? else {
        return Err(Error::Invalid("expected owner read"));
    };
    let mut updated = report(NEXT);
    updated.summary.head_oid = "def".into();
    updated.summary.updated_at = NEXT;
    assert!(owner.finish(&lease, updated.clone(), NEXT)?);
    // A second copy reaches the owner before the reader receives the first reply.
    assert_eq!(
        request.route(&mut owner, NEXT, &1, [2])?,
        Route::Local(Refresh::Fresh)
    );
    assert!(reader.observe(updated, NEXT)?);
    assert_eq!(
        read.route(&mut reader, NEXT, &2, [1])?,
        Route::Local(Refresh::Fresh)
    );
    Ok(())
}

#[test]
fn forwarded_hits_accept_a_confirmed_merge_but_never_reopen_one() -> Result<()> {
    use moonkit_github::{Request, Route};
    let read = Request {
        key: key(),
        resource: API,
        fields: vec![Field::Review],
        since: NOW,
    };
    for (known, incoming, updated_at) in [
        (State::Open, State::Merged, NOW),
        (State::Merged, State::Open, NEXT),
    ] {
        let mut reader = Cache::default();
        let mut owner = Cache::default();
        let mut prior = badge(NOW);
        prior.summary.state = known;
        reader.observe(prior, NOW)?;
        let mut reply = report(NEXT);
        reply.summary.state = incoming;
        reply.summary.updated_at = updated_at;
        owner.observe(reply.clone(), NEXT)?;
        let Route::Forward { request, .. } = read.route(&mut reader, NEXT, &2, [1])? else {
            return Err(Error::Invalid("expected forwarding"));
        };
        let decision = request.route(&mut owner, NEXT, &1, [2])?;
        if incoming == State::Merged {
            assert_eq!(decision, Route::Local(Refresh::Fresh));
            assert!(reader.observe(reply, NEXT)?);
        } else {
            assert!(matches!(decision, Route::Local(Refresh::Fetch(_))));
            assert!(!reader.observe(reply, NEXT)?);
        }
    }
    Ok(())
}

#[test]
fn old_wire_requests_remain_readable_and_partial_checks_set_a_forwarding_floor() -> Result<()> {
    use moonkit_github::{ForwardedRequest, Request, Route};
    let read = Request {
        key: key(),
        resource: API,
        fields: vec![Field::CompleteChecks],
        since: NOW,
    };
    let old: ForwardedRequest = serde_json::from_slice(&serde_json::to_vec(&read)?)?;
    let mut owner = Cache::default();
    owner.observe(report(NOW), NEXT)?;
    assert_eq!(
        old.route(&mut owner, NEXT, &1, [2])?,
        Route::Local(Refresh::Fresh)
    );
    let mut reader = Cache::default();
    reader.observe(
        Report {
            checks: Some(Checks::Partial(vec![])),
            ..report(NEXT)
        },
        NEXT,
    )?;
    let Route::Forward { request, .. } = read.route(&mut reader, NEXT, &2, [1])? else {
        return Err(Error::Invalid("expected forwarding"));
    };
    assert_eq!(request.read.since, NEXT);
    assert!(matches!(
        request.route(&mut owner, NEXT, &1, [2])?,
        Route::Local(Refresh::Fetch(_))
    ));
    Ok(())
}
