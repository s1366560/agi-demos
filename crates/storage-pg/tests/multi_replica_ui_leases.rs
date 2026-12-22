//! Multi-replica PostgreSQL integration tests for atomic `PgUiLeaseStore::transact`
//! under project-scoped `pg_advisory_xact_lock`.
//!
//! Run against a live PostgreSQL instance with:
//! `TEST_DATABASE_URL=postgres://... cargo test -p agistack-storage-pg --test multi_replica_ui_leases -- --ignored --test-threads=1`

use agistack_storage_pg::{PgStore, PgUiLeaseRow};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::Executor;
use uuid::Uuid;

async fn setup_dual_replica_stores() -> Option<(PgStore, PgStore, String)> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let schema = format!("agistack_ui_leases_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect admin pg");
    sqlx::query(&format!("CREATE SCHEMA \"{schema}\""))
        .execute(&admin)
        .await
        .expect("create isolated schema");
    drop(admin);

    let connect = |schema_name: String, url_owned: String| async move {
        let pool = PgPoolOptions::new()
            .max_connections(12)
            .after_connect(move |conn, _meta| {
                let s = schema_name.clone();
                Box::pin(async move {
                    conn.execute(format!("SET search_path TO \"{s}\"").as_str())
                        .await?;
                    Ok(())
                })
            })
            .connect(&url_owned)
            .await
            .expect("connect replica pool");
        PgStore::from_pool(pool)
    };

    let replica_a = connect(schema.clone(), url.clone()).await;
    replica_a.migrate().await.expect("run migrations");
    let replica_b = connect(schema.clone(), url).await;
    Some((replica_a, replica_b, schema))
}

async fn teardown_schema(store: &PgStore, schema: &str) {
    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .execute(store.pool())
        .await;
}

fn make_row(id: &str, expires_at_ms: i64) -> PgUiLeaseRow {
    PgUiLeaseRow {
        lease_id: id.into(),
        owner_tenant: "demo".into(),
        owner_user: "usr-1".into(),
        plugin_id: "ext.pinned".into(),
        payload_json: json!({
            "plugin_id": "ext.pinned",
            "expires_at_ms": expires_at_ms,
        }),
        expires_at_ms,
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn concurrent_ui_lease_transactions_serialize_and_prevent_lost_updates_or_resurrection() {
    let Some((replica_a, replica_b, schema)) = setup_dual_replica_stores().await else {
        return;
    };

    // 1. 16 concurrent cross-pool inserts via `transact` must preserve every lease without clobbering.
    let mut handles = Vec::new();
    for idx in 0..16usize {
        let store = if idx % 2 == 0 {
            replica_a.ui_leases("proj-atomic")
        } else {
            replica_b.ui_leases("proj-atomic")
        };
        handles.push(tokio::spawn(async move {
            let lease_id = format!("lease-{idx:02}");
            store
                .transact(move |mut rows| {
                    rows.push(make_row(&lease_id, 10_000 + idx as i64));
                    Ok((Some(rows), ()))
                })
                .await
        }));
    }
    for handle in handles {
        handle.await.expect("task panic").expect("transact insert");
    }

    let leases_a = replica_a.ui_leases("proj-atomic");
    let leases_b = replica_b.ui_leases("proj-atomic");
    let all = leases_b.load_all().await.expect("load all leases");
    assert_eq!(
        all.len(),
        16,
        "all 16 concurrent lease inserts must persist"
    );

    // 2. No-op transaction (`Ok((None, result))`) returns result without mutating rows.
    let count = leases_a
        .transact(|rows| Ok((None, rows.len())))
        .await
        .expect("read-only transact");
    assert_eq!(count, 16);

    // 3. Concurrent delete on pool A and conditional renew on pool B never resurrects deleted lease.
    let del_store = leases_a.clone();
    let ren_store = leases_b.clone();
    let (del_res, ren_res) = tokio::join!(
        async move {
            del_store
                .transact(|mut rows| {
                    rows.retain(|r| r.lease_id != "lease-00");
                    Ok((Some(rows), ()))
                })
                .await
        },
        async move {
            ren_store
                .transact(|mut rows| {
                    if let Some(row) = rows.iter_mut().find(|r| r.lease_id == "lease-00") {
                        row.expires_at_ms = 99_999;
                        Ok((Some(rows), true))
                    } else {
                        Ok((None, false))
                    }
                })
                .await
        }
    );
    del_res.expect("delete transact");
    let _renewed_before_delete = ren_res.expect("renew transact");

    assert!(
        leases_a.get("lease-00", 0).await.unwrap().is_none()
            && leases_b.get("lease-00", 0).await.unwrap().is_none(),
        "deleted lease must not be resurrected regardless of serialization order"
    );
    assert_eq!(leases_a.load_all().await.unwrap().len(), 15);

    teardown_schema(&replica_a, &schema).await;
}
