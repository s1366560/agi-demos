use agistack_adapters_postgres::{PgAgentInbox, PgPool};
use agistack_core::agent::inbox::{InboxDisposition, InboxLane, InboxScope};
use sqlx::postgres::PgPoolOptions;

async fn pool(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

fn inbox(pool: &PgPool, scope: [&str; 5]) -> PgAgentInbox {
    let [tenant, project, account, session, run] = scope;
    PgAgentInbox::for_authorized_run(
        pool.clone(),
        InboxScope::from_authorized_run(tenant, project, account, session, run).unwrap(),
    )
}

#[tokio::test]
#[ignore = "requires the private disposable PostgreSQL Agent inbox database"]
async fn durable_claim_recovers_after_reconnect_and_only_the_successor_can_settle() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let p1 = pool(&dsn).await;
    let p2 = pool(&dsn).await;
    let (db, backend1): (String, i32) =
        sqlx::query_as("SELECT current_database(), pg_backend_pid()")
            .fetch_one(&p1)
            .await
            .unwrap();
    assert_eq!(db, "agistack_agent_inbox_fixture");
    let backend2: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&p2)
        .await
        .unwrap();
    assert_ne!(backend1, backend2);
    sqlx::raw_sql(include_str!("../sql/agent_inbox_v1.sql"))
        .execute(&p1)
        .await
        .unwrap();
    let scope = ["t", "p", "a", "s", "r"];
    let first = inbox(&p1, scope);
    let second = inbox(&p2, scope);
    let original = "精确\0字节🧪";
    let (one, two) = tokio::join!(
        first.enqueue("exact", InboxLane::Steer, original),
        second.enqueue("exact", InboxLane::Steer, original),
    );
    assert_eq!(one.unwrap(), two.unwrap());
    assert!(first
        .enqueue("exact", InboxLane::Steer, "different")
        .await
        .is_err());

    let (left, right) = tokio::join!(first.take_execution(None), second.take_execution(None));
    let initial = match (left, right) {
        (Ok(epoch), Err(e)) | (Err(e), Ok(epoch)) if e.to_string().contains("compare-and-set") => {
            epoch
        }
        other => panic!("exactly one initial owner: {other:?}"),
    };
    let old = first
        .claim_next(InboxLane::Steer, initial)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.input().body(), original);
    second
        .enqueue("next", InboxLane::Steer, "next input")
        .await
        .unwrap();

    // A new adapter and TCP connection restore the unacknowledged first claim.
    drop(first);
    drop(second);
    p1.close().await;
    p2.close().await;
    let reconnected = pool(&dsn).await;
    let resumed = inbox(&reconnected, scope);
    assert_eq!(
        resumed
            .claim_next(InboxLane::Steer, initial)
            .await
            .unwrap()
            .unwrap(),
        old
    );
    let successor = resumed.take_execution(Some(initial)).await.unwrap();
    assert_eq!(successor.get(), initial.get() + 1);
    assert!(resumed.take_execution(Some(initial)).await.is_err());
    assert!(resumed
        .settle(&old, InboxDisposition::Applied)
        .await
        .is_err());

    let active = resumed
        .claim_next(InboxLane::Steer, successor)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.input(), old.input());
    for foreign in [
        ["different", "p", "a", "s", "r"],
        ["t", "different", "a", "s", "r"],
        ["t", "p", "different", "s", "r"],
        ["t", "p", "a", "different", "r"],
        ["t", "p", "a", "s", "different"],
    ] {
        let outside = inbox(&reconnected, foreign);
        let initial = outside.take_execution(None).await.unwrap();
        let own = outside.take_execution(Some(initial)).await.unwrap();
        assert_eq!(own, successor);
        outside
            .enqueue("exact", InboxLane::Steer, original)
            .await
            .unwrap();
        assert!(outside
            .claim_next(InboxLane::Steer, own)
            .await
            .unwrap()
            .is_some());
        assert!(outside
            .settle(&active, InboxDisposition::Applied)
            .await
            .is_err());
        assert!(outside.disposition("exact").await.unwrap().is_none());
    }

    resumed
        .settle(&active, InboxDisposition::Applied)
        .await
        .unwrap();
    resumed
        .settle(&active, InboxDisposition::Applied)
        .await
        .unwrap();
    assert!(resumed
        .settle(&active, InboxDisposition::Rejected)
        .await
        .is_err());
    assert_eq!(
        resumed.disposition("exact").await.unwrap(),
        Some(InboxDisposition::Applied)
    );
    assert_eq!(
        resumed
            .claim_next(InboxLane::Steer, successor)
            .await
            .unwrap()
            .unwrap()
            .input()
            .request_id(),
        "next"
    );
    let p3 = pool(&dsn).await;
    assert_eq!(
        inbox(&p3, scope).disposition("exact").await.unwrap(),
        Some(InboxDisposition::Applied)
    );

    // Storage corruption is not a cue to reinitialize and replay the queue.
    sqlx::query(
        "UPDATE public.agistack_agent_inboxes_v1 SET snapshot=$1 WHERE
        tenant_id='t' AND project_id='p' AND account_id='a' AND session_id='s' AND run_id='r'",
    )
    .bind(b"{}".as_slice())
    .execute(&p3)
    .await
    .unwrap();
    assert!(resumed
        .claim_next(InboxLane::Steer, successor)
        .await
        .is_err());
    assert!(resumed
        .enqueue("unconfirmed", InboxLane::Steer, "no replay")
        .await
        .is_err());
}
