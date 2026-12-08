use std::num::NonZeroU64;

use agistack_adapters_postgres::{
    ExecutionAllocation, ExecutionAllocationRequest, PgAgentInbox, PgPool,
};
use agistack_core::agent::inbox::{InboxLane, InboxScope};
use sqlx::postgres::PgPoolOptions;

async fn pool(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

fn inbox(pool: &PgPool, run: &str) -> PgAgentInbox {
    PgAgentInbox::for_authorized_run(
        pool.clone(),
        InboxScope::from_authorized_run("t", "p", "a", "s", run).unwrap(),
    )
}

fn request<'a>(
    id: &'a str,
    worker: &'a str,
    predecessor: Option<NonZeroU64>,
) -> ExecutionAllocationRequest<'a> {
    ExecutionAllocationRequest {
        request_id: id,
        worker_id: worker,
        expected_predecessor: predecessor,
    }
}

fn current(result: ExecutionAllocation) -> NonZeroU64 {
    match result {
        ExecutionAllocation::Current(epoch) => epoch,
        ExecutionAllocation::Superseded => panic!("expected a current allocation"),
    }
}

#[tokio::test]
#[ignore = "requires a private disposable allocation-receipt PostgreSQL database"]
async fn lost_receipt_recovers_without_minting_an_epoch_or_reviving_a_previous_owner() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let p1 = pool(&dsn).await;
    let p2 = pool(&dsn).await;
    let (db, left_pid): (String, i32) =
        sqlx::query_as("SELECT current_database(), pg_backend_pid()")
            .fetch_one(&p1)
            .await
            .unwrap();
    assert_eq!(db, "agistack_inbox_allocation_fixture");
    let right_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&p2)
        .await
        .unwrap();
    assert_ne!(left_pid, right_pid);
    sqlx::raw_sql(include_str!("../sql/agent_inbox_v1.sql"))
        .execute(&p1)
        .await
        .unwrap();

    let first = inbox(&p1, "loses-response");
    let second = inbox(&p2, "loses-response");
    let original = request("initial", "worker-a", None);
    let (a, b) = tokio::join!(
        first.take_execution_with_receipt(original),
        second.take_execution_with_receipt(original),
    );
    let epoch = current(a.unwrap());
    assert_eq!(epoch.get(), 1);
    assert_eq!(current(b.unwrap()), epoch);
    assert!(second
        .take_execution_with_receipt(request("initial", "different-worker", None))
        .await
        .is_err());
    assert!(second
        .take_execution_with_receipt(request("initial", "worker-a", Some(epoch)))
        .await
        .is_err());

    p1.close().await;
    let reopened = pool(&dsn).await;
    let recovered = inbox(&reopened, "loses-response");
    assert_eq!(
        current(
            recovered
                .take_execution_with_receipt(original)
                .await
                .unwrap()
        ),
        epoch
    );
    recovered
        .enqueue("steer", InboxLane::Steer, "fixture input")
        .await
        .unwrap();
    assert!(recovered
        .claim_next(InboxLane::Steer, epoch)
        .await
        .unwrap()
        .is_some());

    let (take_b, take_c) = tokio::join!(
        recovered.take_execution_with_receipt(request("successor-b", "worker-b", Some(epoch))),
        second.take_execution_with_receipt(request("successor-c", "worker-c", Some(epoch))),
    );
    let successor = match (take_b, take_c) {
        (Ok(value), Err(e)) | (Err(e), Ok(value)) if e.to_string().contains("compare-and-set") => {
            current(value)
        }
        results => panic!("expected exactly one next allocation: {results:?}"),
    };
    assert_eq!(successor.get(), 2);
    assert_eq!(
        recovered
            .take_execution_with_receipt(original)
            .await
            .unwrap(),
        ExecutionAllocation::Superseded
    );
    assert!(recovered.claim_next(InboxLane::Steer, epoch).await.is_err());
    assert!(recovered
        .claim_next(InboxLane::Steer, successor)
        .await
        .unwrap()
        .is_some());

    let isolated = inbox(&p2, "independent-run");
    assert_eq!(
        current(
            isolated
                .take_execution_with_receipt(original)
                .await
                .unwrap()
        )
        .get(),
        1
    );

    // If the receipt INSERT fails after the epoch UPDATE, the transaction
    // must not advance the fence or leave a usable allocation.
    let failing = inbox(&p2, "receipt-write-fails");
    sqlx::raw_sql(
        "CREATE FUNCTION public.reject_allocation_fixture() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fixture rejected allocation receipt'; END; $$;
         CREATE TRIGGER reject_receipt_fixture BEFORE INSERT ON public.agistack_agent_inbox_allocation_receipts_v1
         FOR EACH ROW WHEN (NEW.run_id = 'receipt-write-fails')
         EXECUTE FUNCTION public.reject_allocation_fixture();"
    ).execute(&reopened).await.unwrap();
    assert!(failing.take_execution_with_receipt(original).await.is_err());
    assert!(failing.claim_next(InboxLane::Steer, epoch).await.is_err());
    sqlx::raw_sql(
        "DROP TRIGGER reject_receipt_fixture ON public.agistack_agent_inbox_allocation_receipts_v1;
         DROP FUNCTION public.reject_allocation_fixture();",
    )
    .execute(&reopened)
    .await
    .unwrap();
    assert_eq!(
        current(failing.take_execution_with_receipt(original).await.unwrap()).get(),
        1
    );

    // Receipt limits must not evict an older key and allow duplicate work.
    let capped = inbox(&reopened, "bounded");
    let mut epoch = None;
    for idx in 0..256 {
        let id = format!("alloc-{idx}");
        epoch = Some(current(
            capped
                .take_execution_with_receipt(request(&id, "worker", epoch))
                .await
                .unwrap(),
        ));
    }
    assert!(capped
        .take_execution_with_receipt(request("overflow", "worker", epoch))
        .await
        .unwrap_err()
        .to_string()
        .contains("limit"));
    assert_eq!(
        capped
            .take_execution_with_receipt(request("alloc-0", "worker", None))
            .await
            .unwrap(),
        ExecutionAllocation::Superseded
    );
    let last = NonZeroU64::new(255);
    assert_eq!(
        current(
            capped
                .take_execution_with_receipt(request("alloc-255", "worker", last))
                .await
                .unwrap()
        )
        .get(),
        256
    );
}
