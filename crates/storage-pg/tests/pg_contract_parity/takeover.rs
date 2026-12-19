use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn expired_writer_cannot_renew_or_commit_with_stale_time_and_one_successor_wins() {
    let Some((store, schema)) = setup_isolated_pg_store().await else {
        return;
    };
    let a = store.multi_tenant_sessions("project");
    let b = store.multi_tenant_sessions("project");
    let sid = "takeover";
    let tenant = Some("one");
    let now = chrono::Utc::now().timestamp_millis();
    a.write_header(&make_header(sid, "one", now as u64))
        .await
        .unwrap();
    // A caller can wait longer than the TTL for the pool or row lock. The
    // returned token must still have a usable deadline on the database clock.
    let delayed = now - 60_000;
    let original = a
        .acquire_session_lease(sid, tenant, "a", delayed, 10_000)
        .await
        .unwrap()
        .unwrap();
    assert!(original.expires_at_ms > now);
    let original = a
        .renew_session_lease(sid, tenant, "a", original.epoch, delayed, 10_000)
        .await
        .unwrap()
        .unwrap();
    assert!(original.expires_at_ms > now);
    assert!(b
        .acquire_session_lease(sid, tenant, "fast", now + 60_000, 10_000)
        .await
        .unwrap()
        .is_none());
    let claim = [make_user_event(sid, 0, "claim", now as u64)];

    // Model a request timestamp sampled before a long row-lock wait. The lease
    // has already expired by the time the request is admitted by PostgreSQL.
    sqlx::query("UPDATE session_headers SET lease_expires_at_ms = $1 WHERE session_id = $2")
        .bind(now - 1)
        .bind(sid)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(a
        .append_events_with_lease(sid, tenant, &original, now - 2, &claim)
        .await
        .is_err());
    assert!(a
        .renew_session_lease(sid, tenant, "a", original.epoch, now - 2, 10_000)
        .await
        .unwrap()
        .is_none());
    let (left, right) = tokio::join!(
        a.acquire_session_lease(sid, tenant, "b", now, 10_000),
        b.acquire_session_lease(sid, tenant, "c", now, 10_000),
    );
    let winner = match (left.unwrap(), right.unwrap()) {
        (Some(winner), None) | (None, Some(winner)) => winner,
        _ => panic!("expected exactly one lease holder"),
    };
    assert!(winner.epoch > original.epoch);
    assert!(a
        .append_events_with_lease(sid, tenant, &original, now, &claim)
        .await
        .is_err());
    assert!(!a
        .release_session_lease(sid, tenant, "a", original.epoch)
        .await
        .unwrap());
    assert!(b
        .append_events_with_lease(sid, Some("two"), &winner, now, &claim)
        .await
        .is_err());
    b.append_events_with_lease(sid, tenant, &winner, now, &claim)
        .await
        .unwrap();
    assert!(b
        .append_events_with_lease(sid, tenant, &winner, now, &claim)
        .await
        .is_err());
    assert_eq!(a.load_events(sid).await.unwrap().len(), 1);
    teardown_schema(&store, &schema).await;
}
