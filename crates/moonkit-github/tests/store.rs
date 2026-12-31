#![allow(clippy::unwrap_used, clippy::expect_used)]

use {
    moonkit_github::{
        Account, Cache, Check, Checks, Error, Field, Key, Lease, Limit, MemoryStore, Outcome,
        Quota, Refresh, Report, Resource, Result, Review, Scope, State, Store, Summary, UnixMillis,
    },
    std::sync::Barrier,
};

const NOW: UnixMillis = UnixMillis(100_000);
const NEXT: UnixMillis = UnixMillis(100_001);
const RESET: UnixMillis = UnixMillis(200_000);
const API: Resource = Resource::GraphQl;

fn key() -> Key {
    Scope::new(
        Account::new("GitHub.com", "user:1").unwrap(),
        "work",
        "Org/Repo",
    )
    .unwrap()
    .pull(7)
    .unwrap()
}

fn report(at: UnixMillis) -> Report {
    Report {
        key: key(),
        source: "desktop".into(),
        observed: at,
        summary: Summary {
            title: "Fix a bug".into(),
            head_oid: "abc".into(),
            head_branch: "fix".into(),
            base_branch: "main".into(),
            state: State::Open,
            updated_at: NOW,
        },
        checks: Some(Checks::Complete(vec![Check {
            name: "build".into(),
            outcome: Outcome::Passed,
        }])),
        review: Some(Review::Approved),
        description: Some("Fixes #6".into()),
    }
}

fn claim(cache: &mut Cache, at: UnixMillis) -> Result<Lease> {
    let Refresh::Fetch(lease) = cache.begin(&key(), API, &[], at, at)? else {
        return Err(Error::Invalid("expected a new lease"));
    };
    Ok(lease)
}

fn contract(store: &impl Store<Error = Error>) -> Result<()> {
    let lease = store.transaction(|c| claim(c, NOW))?;
    store.transaction(|c| {
        assert_eq!(
            c.begin(&key(), API, &[], NOW, NOW)?,
            Refresh::InFlight(lease.expires())
        );
        assert!(c.finish(&lease, report(NOW), NEXT)?);
        assert_eq!(
            c.begin(
                &key(),
                API,
                &[Field::CompleteChecks, Field::Review, Field::Description],
                NOW,
                NEXT
            )?,
            Refresh::Fresh
        );
        Ok(())
    })?;
    let failed: Result<()> = store.transaction(|c| {
        c.forget_account(key().scope.account());
        Err(Error::Invalid("abort"))
    });
    assert!(matches!(failed, Err(Error::Invalid("abort"))));
    store.transaction(|c| {
        let worker = claim(c, NEXT)?;
        c.release(&worker);
        c.record_limit(key().scope.account(), Limit::Retry(API, RESET), NEXT)
    })?;
    paused(store)
}

fn paused(store: &impl Store<Error = Error>) -> Result<()> {
    store.transaction(|c| {
        assert_eq!(
            c.begin(&key(), API, &[], NEXT, NEXT)?,
            Refresh::Paused(RESET)
        );
        let cached = c.get(&key(), NEXT).unwrap();
        assert_eq!(cached.summary.observed, NOW);
        assert_eq!(cached.checks.as_ref().unwrap().source, "desktop");
        assert_eq!(cached.description.as_ref().unwrap().value, "Fixes #6");
        assert_eq!(
            c.begin(&key().scope.pull(2)?, API, &[], NEXT, NEXT)?,
            Refresh::Paused(RESET)
        );
        Ok(())
    })
}

fn concurrent<S: Store<Error = Error> + Sync>(stores: [&S; 3]) {
    let barrier = Barrier::new(3);
    std::thread::scope(|scope| {
        let handles = stores.map(|store| {
            scope.spawn(|| {
                barrier.wait();
                store
                    .transaction(|c| c.begin(&key(), API, &[], NOW, NOW))
                    .unwrap()
            })
        });
        let decisions = handles.map(|handle| handle.join().unwrap());
        assert_eq!(
            decisions
                .iter()
                .filter(|d| matches!(d, Refresh::Fetch(_)))
                .count(),
            1
        );
        assert_eq!(
            decisions
                .iter()
                .filter(|d| matches!(d, Refresh::InFlight(_)))
                .count(),
            2
        );
    });
}

#[test]
fn memory_contract() -> Result<()> {
    contract(&MemoryStore::default())?;
    let shared = MemoryStore::default();
    concurrent([&shared; 3]);
    Ok(())
}

#[cfg(feature = "json")]
#[test]
fn json_reopens_paused_and_serializes_independent_handles() -> Result<()> {
    use moonkit_github::JsonStore;
    let dir = tempfile::tempdir()?;
    let open = || JsonStore::open(dir.path());
    contract(&open()?)?;
    paused(&open()?)?;
    open()?.transaction(|c| {
        c.forget_account(key().scope.account());
        Ok(())
    })?;
    concurrent([&open()?, &open()?, &open()?]);
    let file = dir.path().join("github.json");
    assert!(!std::fs::read_to_string(&file)?.contains("Fix"));
    std::fs::write(&file, b"{")?;
    assert!(matches!(
        open()?.transaction(|_| Ok(())),
        Err(Error::Encoding(_))
    ));
    assert_eq!(std::fs::read(file)?, b"{");
    Ok(())
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_reopens_paused_and_serializes_independent_connections() -> Result<()> {
    use moonkit_github::SqliteStore;
    contract(&SqliteStore::in_memory()?)?;
    let dir = tempfile::tempdir()?;
    let open = || SqliteStore::open(dir.path().join("github.db"));
    contract(&open()?)?;
    paused(&open()?)?;
    open()?.transaction(|c| {
        c.forget_account(key().scope.account());
        Ok(())
    })?;
    concurrent([&open()?, &open()?, &open()?]);
    Ok(())
}

#[test]
fn app_owned_store_can_round_trip_the_cache() -> Result<()> {
    #[derive(Default)]
    struct App(std::cell::RefCell<Option<Vec<u8>>>);
    impl Store for App {
        type Error = Error;

        fn transaction<T>(&self, f: impl FnOnce(&mut Cache) -> Result<T>) -> Result<T> {
            let mut bytes = self.0.borrow_mut();
            let mut cache = bytes
                .as_deref()
                .map(Cache::decode)
                .transpose()?
                .unwrap_or_default();
            let value = f(&mut cache)?;
            *bytes = Some(cache.encode()?);
            Ok(value)
        }
    }
    contract(&App::default())
}

#[test]
fn details_keep_their_own_age_and_never_follow_a_changed_head() -> Result<()> {
    let mut c = Cache::default();
    c.observe(report(NOW), NOW)?;
    let mut badge = report(NEXT);
    badge.checks = None;
    badge.review = None;
    badge.description = None;
    badge.source = "laptop".into();
    c.observe(badge.clone(), NEXT)?;
    let snapshot = c.get(&key(), NEXT).unwrap();
    assert!(snapshot.covers(&[Field::CompleteChecks], NOW));
    assert!(!snapshot.covers(&[Field::Checks], NEXT));
    assert_eq!(snapshot.checks.as_ref().unwrap().source, "desktop");
    assert_eq!(snapshot.summary.source, "laptop");
    badge.observed = RESET;
    badge.summary.head_oid = "def".into();
    c.observe(badge, RESET)?;
    let new = c.get(&key(), RESET).unwrap();
    assert!(new.checks.is_none() && new.review.is_none());
    assert!(!c.observe(report(NOW), RESET)?);
    assert!(c.get(&key(), UnixMillis(RESET.0 + 86_400_000)).is_none());
    Ok(())
}

#[test]
fn partial_checks_cannot_answer_a_request_for_all_checks() -> Result<()> {
    let mut c = Cache::default();
    let mut partial = report(NOW);
    partial.checks = Some(Checks::Partial(vec![]));
    c.observe(partial, NOW)?;
    let read = c.get(&key(), NOW).unwrap();
    assert!(read.covers(&[Field::Checks], NOW));
    assert!(!read.covers(&[Field::CompleteChecks], NOW));
    Ok(())
}

#[test]
fn stale_workers_cannot_undo_a_nudge_expiry_revocation_or_merge() -> Result<()> {
    let mut c = Cache::default();
    let first = claim(&mut c, NOW)?;
    c.invalidate(&key(), NEXT)?;
    assert!(!c.finish(&first, report(NOW), NEXT)?);
    let second = claim(&mut c, NEXT)?;
    let third = claim(&mut c, second.expires())?;
    assert!(!c.finish(&second, report(NEXT), second.expires())?);
    c.forget_scope(&key().scope);
    assert!(!c.finish(&third, report(NEXT), second.expires())?);
    let mut merged = report(NOW);
    merged.summary.state = State::Merged;
    c.observe(merged, NEXT)?;
    assert!(!c.observe(report(NEXT), NEXT)?);
    assert_eq!(
        c.get(&key(), NEXT).unwrap().summary.value.state,
        State::Merged
    );
    Ok(())
}

#[test]
fn limits_are_scoped_and_never_summed_or_shortened_by_replay() -> Result<()> {
    let mut c = Cache::default();
    let key = key();
    let account = key.scope.account();
    let quota = |remaining| {
        Limit::Primary(API, Quota {
            remaining,
            limit: 5000,
            reset: RESET,
        })
    };
    for remaining in [5, 0, 10] {
        c.record_limit(account, quota(remaining), NOW)?;
    }
    c.record_limit(account, Limit::Retry(API, NEXT), NOW)?;
    assert_eq!(c.budget(account, API, NOW).quota.unwrap().remaining, 0);
    assert_eq!(c.budget(account, API, NOW).paused_until, Some(RESET));
    assert_eq!(c.budget(account, Resource::Rest, NOW).paused_until, None);
    assert_eq!(
        c.budget(&Account::new("ghe.test", "user:1")?, API, NOW)
            .paused_until,
        None
    );
    c.record_limit(account, Limit::Secondary(NEXT), NOW)?;
    assert_eq!(
        c.budget(account, Resource::Rest, NOW).paused_until,
        Some(NEXT)
    );
    assert_eq!(c.budget(account, API, RESET).paused_until, None);
    Ok(())
}

#[test]
fn normalize_server_and_repo_but_isolate_grants_ports_and_accounts() -> Result<()> {
    let mut c = Cache::default();
    c.observe(report(NOW), NOW)?;
    for (host, user, grant) in [
        ("github.com:123", "user:1", "work"),
        ("github.com", "user:2", "work"),
        ("github.com", "user:1", "other"),
    ] {
        let k = Scope::new(Account::new(host, user)?, grant, "org/repo")?.pull(7)?;
        assert!(c.get(&k, NOW).is_none());
    }
    assert_eq!(
        key(),
        Scope::new(Account::new("github.com", "user:1")?, "work", "org/repo")?.pull(7)?
    );
    assert!(key().scope.pull(0).is_err());
    assert!(Scope::new(key().scope.account().clone(), "work", "org/repo/extra").is_err());
    assert!(serde_json::from_str::<Account>(r#"["","user:1"]"#).is_err());
    assert!(matches!(
        c.observe(report(NEXT), NOW),
        Err(Error::Invalid(_))
    ));
    Ok(())
}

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
            assert_eq!(routed, Route::Forward {
                owner: 0,
                request: request.clone()
            });
            request.route(&mut caches[0], NOW, &0, [1, 2])?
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
    assert_eq!(
        request.route(&mut caches[2], NEXT, &2, [1])?,
        Route::Forward {
            owner: 1,
            request: Request {
                since: UnixMillis(NEXT.0 + 1),
                ..request.clone()
            }
        }
    );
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

#[cfg(feature = "sqlite")]
#[test]
fn a_long_lived_sqlite_reader_sees_external_commits_and_revocations() -> Result<()> {
    use moonkit_github::SqliteStore;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("shared.db");
    let first = SqliteStore::open(&path)?;
    let second = SqliteStore::open(&path)?;
    let mut another = report(NOW);
    another.key = Scope::new(key().scope.account().clone(), "personal", "org/repo")?.pull(7)?;
    first.transaction(|cache| cache.observe(report(NOW), NOW))?;
    second.transaction(|cache| cache.observe(another.clone(), NOW))?;
    first.transaction(|cache| {
        assert!(cache.get(&another.key, NEXT).is_some());
        cache.forget_scope(&key().scope);
        Ok(())
    })?;
    second.transaction(|cache| {
        assert!(cache.get(&key(), NEXT).is_none());
        assert!(cache.get(&another.key, NEXT).is_some());
        Ok(())
    })
}

#[cfg(feature = "async")]
#[test]
fn async_memory_store_shares_claims_with_blocking_callers() -> Result<()> {
    use {
        moonkit_github::AsyncStore,
        std::task::{Context, Poll, Waker},
    };
    let store = MemoryStore::default();
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(lease) = store
        .transaction_async(|cache| claim(cache, NOW))
        .as_mut()
        .poll(&mut cx)
    else {
        return Err(Error::Invalid("memory transaction yielded"));
    };
    let lease = lease?;
    store.transaction(|c| {
        assert_eq!(
            c.begin(&key(), API, &[], NEXT, NEXT)?,
            Refresh::InFlight(lease.expires())
        );
        Ok(())
    })
}

#[test]
fn eviction_preserves_live_claims_and_corrupt_files_are_rejected() -> Result<()> {
    let mut c = Cache::default();
    let lease = claim(&mut c, NOW)?;
    for n in 8..=520 {
        let mut item = report(NOW);
        item.key = key().scope.pull(n)?;
        item.observed = UnixMillis(NOW.0 + n as i64);
        c.observe(item, UnixMillis(NOW.0 + 520))?;
    }
    assert!(c.get(&key().scope.pull(8)?, RESET).is_none());
    assert!(c.get(&key().scope.pull(520)?, RESET).is_some());
    assert!(c.finish(&lease, report(NOW), UnixMillis(NOW.0 + 521))?);
    let bytes = c.encode()?;
    assert_eq!(Cache::decode(&bytes)?, c);
    let mut newer = serde_json::from_slice::<serde_json::Value>(&bytes)?;
    newer["version"] = 2.into();
    assert!(matches!(
        Cache::decode(&serde_json::to_vec(&newer)?),
        Err(Error::Version(2))
    ));
    let mut too_large = report(NEXT);
    too_large.description = Some("a".repeat(256 * 1024 + 1));
    assert!(matches!(c.observe(too_large, NEXT), Err(Error::Capacity)));
    Ok(())
}

#[test]
fn a_nudge_keeps_old_checks_visible_but_due_after_a_summary_refresh() -> Result<()> {
    let mut cache = Cache::default();
    cache.observe(report(NOW), NOW)?;
    let lease = claim(&mut cache, NEXT)?;
    cache.invalidate(&key(), NEXT)?;
    assert!(!cache.finish(&lease, report(NEXT), NEXT)?);
    let next = claim(&mut cache, NEXT)?;
    let mut badge = report(NEXT);
    badge.checks = None;
    assert!(cache.finish(&next, badge, NEXT)?);
    assert!(cache.get(&key(), NEXT).unwrap().checks.is_some());
    assert_eq!(cache.begin(&key(), API, &[], NOW, NEXT)?, Refresh::Fresh);
    assert!(matches!(
        cache.begin(&key(), API, &[Field::Checks], NOW, NEXT)?,
        Refresh::Fetch(_)
    ));
    Ok(())
}

#[test]
fn nudge_in_the_same_millisecond_still_requires_one_new_read() -> Result<()> {
    let mut cache = Cache::default();
    cache.observe(report(NOW), NOW)?;
    cache.invalidate(&key(), NOW)?;
    let lease = claim(&mut cache, NOW)?;
    assert!(cache.finish(&lease, report(NOW), NOW)?);
    assert_eq!(cache.begin(&key(), API, &[], NOW, NOW)?, Refresh::Fresh);
    Ok(())
}

#[test]
fn webhook_before_first_report_survives_restart_and_rejects_earlier_reads() -> Result<()> {
    let mut cache = Cache::default();
    cache.invalidate(&key(), NEXT)?;
    let mut cache = Cache::decode(&cache.encode()?)?;
    assert!(!cache.observe(report(NOW), NEXT)?);
    assert!(!cache.observe(report(NEXT), NEXT)?);
    assert!(cache.get(&key(), NEXT).is_none());
    let lease = claim(&mut cache, NEXT)?;
    assert!(cache.finish(&lease, report(NEXT), NEXT)?);
    assert_eq!(cache.begin(&key(), API, &[], NOW, NEXT)?, Refresh::Fresh);
    Ok(())
}

#[test]
fn delayed_details_fill_gaps_without_replacing_newer_fields_or_summary() -> Result<()> {
    let mut cache = Cache::default();
    let mut badge = report(RESET);
    badge.source = "laptop".into();
    badge.summary.title = "More recent title".into();
    badge.checks = None;
    badge.description = None;
    badge.review = Some(Review::ChangesRequested);
    cache.observe(badge, RESET)?;
    cache.record_limit(
        key().scope.account(),
        Limit::Secondary(UnixMillis(RESET.0 + 1000)),
        RESET,
    )?;
    assert!(cache.observe(report(NEXT), RESET)?);
    let snapshot = cache.get(&key(), RESET).unwrap();
    assert_eq!(snapshot.summary.observed, RESET);
    assert_eq!(snapshot.summary.source, "laptop");
    assert_eq!(snapshot.summary.value.title, "More recent title");
    assert_eq!(
        snapshot.review.as_ref().unwrap().value,
        Review::ChangesRequested
    );
    assert_eq!(snapshot.description.as_ref().unwrap().observed, NEXT);
    assert_eq!(snapshot.checks.as_ref().unwrap().source, "desktop");
    assert!(snapshot.covers(&[Field::CompleteChecks], NEXT));
    assert!(!snapshot.covers(&[Field::Checks], RESET));
    assert!(!cache.observe(report(NOW), RESET)?);
    assert!(!cache.observe(report(NEXT), RESET)?);
    Ok(())
}

#[test]
fn delayed_reports_never_cross_a_webhook_head_base_or_revision_change() -> Result<()> {
    let mut cache = Cache::default();
    cache.invalidate(&key(), NEXT)?;
    let mut badge = report(RESET);
    badge.checks = None;
    badge.review = None;
    badge.description = None;
    cache.observe(badge, RESET)?;
    assert!(!cache.observe(report(NOW), RESET)?);
    let mut different_head = report(RESET);
    different_head.summary.head_oid = "def".into();
    let mut different_base = report(RESET);
    different_base.summary.base_branch = "release".into();
    let mut different_revision = report(RESET);
    different_revision.summary.updated_at = UnixMillis(NOW.0 - 1);
    for other in [different_head, different_base, different_revision] {
        assert!(!cache.observe(other, RESET)?);
    }
    assert!(cache.observe(report(RESET), RESET)?);
    assert!(!cache.observe(report(RESET), RESET)?);
    Ok(())
}

#[test]
fn equal_time_reports_can_complete_checks_but_never_truncate_them() -> Result<()> {
    let mut cache = Cache::default();
    let mut partial = report(NOW);
    partial.checks = Some(Checks::Partial(vec![]));
    cache.observe(partial.clone(), NOW)?;
    assert!(cache.observe(report(NOW), NOW)?);
    assert!(!cache.observe(partial, NOW)?);
    assert!(
        cache
            .get(&key(), NOW)
            .unwrap()
            .covers(&[Field::CompleteChecks], NOW)
    );
    Ok(())
}

#[test]
fn a_webhook_cannot_displace_an_active_claim() -> Result<()> {
    let mut cache = Cache::default();
    let lease = claim(&mut cache, NOW)?;
    for n in 8..=518 {
        let pull = key().scope.pull(n)?;
        assert!(matches!(
            cache.begin(&pull, API, &[], NOW, NOW)?,
            Refresh::Fetch(_)
        ));
    }
    let missing = key().scope.pull(519)?;
    assert!(matches!(
        cache.invalidate(&missing, NEXT),
        Err(Error::Capacity)
    ));
    cache.release(&lease);
    cache.invalidate(&missing, NEXT)?;
    let mut late = report(NOW);
    late.key = missing;
    assert!(!cache.observe(late, NEXT)?);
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
    assert_eq!(forwarded.since, later);
    assert_eq!(
        forwarded.route(&mut owner, NEXT, &1, [2])?,
        Route::Local(Refresh::Paused(later))
    );
    assert_eq!(forwarded.fields, request.fields);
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

fn badge(at: UnixMillis) -> Report {
    Report {
        checks: None,
        review: None,
        description: None,
        ..report(at)
    }
}

#[test]
fn retained_details_at_the_webhook_millisecond_are_display_only_until_refreshed() -> Result<()> {
    for at in [NOW, NEXT] {
        let mut c = Cache::default();
        c.observe(report(NOW), NOW)?;
        c.invalidate(&key(), NOW)?;
        let lease = claim(&mut c, at)?;
        assert!(c.finish(&lease, badge(at), at)?);
        let mut c = Cache::decode(&c.encode()?)?;
        for field in [Field::Checks, Field::Review, Field::Description] {
            assert!(c.get(&key(), at).unwrap().covers(&[field], NOW));
            let Refresh::Fetch(lease) = c.begin(&key(), API, &[field], NOW, at)? else {
                return Err(Error::Invalid("retained field counted as fresh"));
            };
            let mut detail = badge(at);
            match field {
                Field::Checks | Field::CompleteChecks => {
                    detail.checks = Some(Checks::Partial(vec![]))
                },
                Field::Review => detail.review = Some(Review::ChangesRequested),
                Field::Description => detail.description = Some("new".into()),
            }
            assert!(c.finish(&lease, detail, at)?);
            c = Cache::decode(&c.encode()?)?;
            assert_eq!(c.begin(&key(), API, &[field], NOW, at)?, Refresh::Fresh);
        }
        let visible = c.get(&key(), at).unwrap();
        assert!(matches!(
            visible.checks.as_ref().unwrap().value,
            Checks::Partial(_)
        ));
        assert_eq!(
            visible.review.as_ref().unwrap().value,
            Review::ChangesRequested
        );
        assert_eq!(visible.description.as_ref().unwrap().value, "new");
    }
    Ok(())
}

#[test]
fn a_newer_upstream_merge_wins_even_when_its_request_started_earlier() -> Result<()> {
    let mut c = Cache::default();
    let lease = claim(&mut c, NOW)?;
    c.observe(report(NEXT), NEXT)?;
    let mut merged = badge(NOW);
    merged.summary.updated_at = NEXT;
    merged.summary.state = State::Merged;
    assert!(c.finish(&lease, merged, NEXT)?);
    let visible = c.get(&key(), NEXT).unwrap();
    assert_eq!(visible.summary.observed, NOW);
    assert_eq!(visible.summary.value.state, State::Merged);
    assert!(visible.review.is_none());
    let mut reopen = report(RESET);
    reopen.summary.updated_at = RESET;
    assert!(!c.observe(reopen, RESET)?);
    assert!(matches!(
        c.begin(&key(), API, &[], NEXT, NEXT)?,
        Refresh::Fetch(_)
    ));
    Ok(())
}

#[test]
fn equal_time_completeness_and_state_changes_are_independent_of_origin_and_arrival() -> Result<()> {
    for local_last in [false, true] {
        for reverse in [false, true] {
            let partial = Report {
                checks: Some(Checks::Partial(vec![])),
                ..report(NOW)
            };
            let mut draft = badge(NEXT);
            draft.summary.state = State::Draft;
            for (first, second, expected) in [
                (partial, report(NOW), State::Open),
                (report(NOW), draft, State::Draft),
            ] {
                let (first, second) = if reverse {
                    (second, first)
                } else {
                    (first, second)
                };
                let mut cache = Cache::default();
                let lease = claim(&mut cache, NOW)?;
                if local_last {
                    cache.observe(first, NEXT)?;
                    cache.finish(&lease, second, NEXT)?;
                } else {
                    cache.finish(&lease, first, NEXT)?;
                    cache.observe(second, NEXT)?;
                }
                let snapshot = cache.get(&key(), NEXT).unwrap();
                assert_eq!(snapshot.summary.value.state, expected);
                if expected == State::Draft {
                    assert!(snapshot.review.is_none());
                } else {
                    assert!(snapshot.covers(&[Field::CompleteChecks], NOW));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn reject_impossible_updates_but_allow_changes_in_flight_and_clock_skew() -> Result<()> {
    let mut c = Cache::default();
    let mut future = report(NOW);
    for updated in [i64::MAX, RESET.0 + 300_001] {
        future.summary.updated_at = UnixMillis(updated);
        assert!(matches!(
            c.observe(future.clone(), RESET),
            Err(Error::Invalid(_))
        ));
        assert!(c.get(&key(), RESET).is_none());
    }
    future.summary.updated_at = UnixMillis(RESET.0 + 300_000);
    assert!(c.observe(future, RESET)?);
    assert_eq!(Cache::decode(&c.encode()?)?, c);
    Ok(())
}

#[test]
fn a_foreign_lease_cannot_finish_or_release_an_identical_generation_after_reload() -> Result<()> {
    let mut a = Cache::default();
    let mut b = Cache::default();
    let first = claim(&mut a, NOW)?;
    let second = claim(&mut b, NOW)?;
    let mut reopened = Cache::decode(&b.encode()?)?;
    assert!(!reopened.finish(&first, report(NOW), NOW)?);
    reopened.release(&first);
    assert_eq!(
        reopened.begin(&key(), API, &[], NOW, NOW)?,
        Refresh::InFlight(second.expires())
    );
    assert!(reopened.finish(&second, report(NOW), NOW)?);
    Ok(())
}

#[test]
fn blocking_limits_displace_counters_even_across_accounts_but_never_other_pauses() -> Result<()> {
    let mut cache = Cache::default();
    let key = key();
    let noisy = Account::new("github.com", "noisy")?;
    for i in 0..512 {
        cache.record_limit(
            &noisy,
            Limit::Primary(API, Quota {
                limit: 5,
                remaining: 3,
                reset: UnixMillis(RESET.0 + i),
            }),
            NOW,
        )?;
    }
    cache.record_limit(key.scope.account(), Limit::Secondary(RESET), NOW)?;
    assert_eq!(
        cache.begin(&key, API, &[], NOW, NOW)?,
        Refresh::Paused(RESET)
    );
    for i in 0..511 {
        cache.record_limit(
            &noisy,
            Limit::Primary(API, Quota {
                limit: 5,
                remaining: 0,
                reset: UnixMillis(NEXT.0 + i),
            }),
            NOW,
        )?;
    }
    assert!(matches!(
        cache.record_limit(&noisy, Limit::Retry(API, RESET), NOW),
        Err(Error::Capacity)
    ));
    assert_eq!(
        cache.begin(&key, API, &[], NOW, NOW)?,
        Refresh::Paused(RESET)
    );
    Ok(())
}

#[path = "store/persistence.rs"]
mod persistence;

#[test]
fn repeated_byte_eviction_skips_empty_entries_and_preserves_live_claims() -> Result<()> {
    let store = MemoryStore::default();
    let now = UnixMillis(NOW.0 + 200);
    let scope = key().scope;
    let webhook = scope.pull(600)?;
    let lease = store.transaction(|cache| {
        let lease = claim(cache, NOW)?;
        // 111 full descriptions leave less than one page below 28 MiB.
        for number in 10..=120 {
            let mut item = report(UnixMillis(NOW.0 + number as i64));
            item.key = scope.pull(number)?;
            item.description = Some("a".repeat(256 * 1024));
            assert!(cache.observe(item, now)?);
        }
        assert!(cache.get(&scope.pull(10)?, now).is_some());
        cache.invalidate(&webhook, now)?;
        Ok(lease)
    })?;
    for number in 121..=123 {
        store.transaction(|cache| {
            let mut item = report(UnixMillis(NOW.0 + number as i64));
            item.key = scope.pull(number)?;
            item.description = Some("a".repeat(256 * 1024));
            assert!(cache.observe(item, now)?);
            assert!(cache.get(&scope.pull(number - 111)?, now).is_none());
            assert!(cache.get(&scope.pull(number)?, now).is_some());
            Ok(())
        })?;
    }
    store.transaction(|cache| {
        let mut stale = report(NOW);
        stale.key = webhook;
        assert!(!cache.observe(stale, now)?);
        assert!(cache.finish(&lease, report(NOW), now)?);
        Ok(())
    })
}
