use agistack_adapters_postgres::{PgAgentInbox, PgPool};
use agistack_core::agent::{
    inbox::{InboxDisposition, InboxLane, InboxScope},
    Role, SessionState,
};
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

fn starting_state() -> SessionState {
    let mut state = SessionState::new("s", "bounded fixture", Some("p"));
    state.round = 4;
    state
}

#[tokio::test]
#[ignore = "requires the private disposable steering checkpoint PostgreSQL fixture"]
async fn checkpoint_and_ack_are_atomic_under_both_owner_orders() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let left = pool(&dsn).await;
    let right = pool(&dsn).await;
    let (db, pid): (String, i32) = sqlx::query_as("SELECT current_database(), pg_backend_pid()")
        .fetch_one(&left)
        .await
        .unwrap();
    assert_eq!(db, "agistack_steering_checkpoint_fixture");
    let other: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&right)
        .await
        .unwrap();
    assert_ne!(pid, other);
    sqlx::raw_sql(include_str!("../sql/agent_inbox_v1.sql"))
        .execute(&left)
        .await
        .unwrap();

    let first = inbox(&left, "takeover-first");
    let replacement = inbox(&right, "takeover-first");
    assert!(first
        .initialize_steering_checkpoint(SessionState::new("outside", "invalid", Some("p")))
        .await
        .is_err());
    first
        .initialize_steering_checkpoint(starting_state())
        .await
        .unwrap();
    first
        .initialize_steering_checkpoint(starting_state())
        .await
        .unwrap();
    first
        .enqueue("steer", InboxLane::Steer, "keep\0边界")
        .await
        .unwrap();
    let epoch = first.take_execution(None).await.unwrap();
    let old = first
        .claim_next(InboxLane::Steer, epoch)
        .await
        .unwrap()
        .unwrap();
    assert!(first.settle(&old, InboxDisposition::Applied).await.is_err());
    let successor = replacement.take_execution(Some(epoch)).await.unwrap();
    assert!(first.apply_steering_checkpoint(&old, 0, 4).await.is_err());

    let clean = replacement.steering_checkpoint().await.unwrap().unwrap();
    assert_eq!(clean.revision(), 0);
    assert_eq!(clean.state(), &starting_state());
    assert_eq!(replacement.disposition("steer").await.unwrap(), None);
    let active = replacement
        .claim_next(InboxLane::Steer, successor)
        .await
        .unwrap()
        .unwrap();
    assert!(replacement
        .apply_steering_checkpoint(&active, 1, 4)
        .await
        .is_err());
    assert!(replacement
        .apply_steering_checkpoint(&active, 0, 5)
        .await
        .is_err());
    assert_eq!(replacement.disposition("steer").await.unwrap(), None);
    let receipt = replacement
        .apply_steering_checkpoint(&active, 0, 4)
        .await
        .unwrap();
    assert_eq!(receipt.checkpoint_revision, 1);
    assert_eq!(
        replacement
            .apply_steering_checkpoint(&active, 0, 4)
            .await
            .unwrap(),
        receipt
    );
    assert!(replacement
        .apply_steering_checkpoint(&active, 1, 4)
        .await
        .is_err());
    let applied = first.steering_checkpoint().await.unwrap().unwrap();
    assert_eq!(applied.revision(), 1);
    assert_eq!(applied.state().applied_steering_ids, ["steer"]);
    assert_eq!(applied.state().transcript.len(), 1);
    assert_eq!(applied.state().transcript[0].role, Role::Human);
    assert_eq!(applied.state().transcript[0].content, "keep\0边界");

    let writer = inbox(&left, "checkpoint-first");
    writer
        .initialize_steering_checkpoint(starting_state())
        .await
        .unwrap();
    writer
        .enqueue("steer", InboxLane::Steer, "ordinary steer")
        .await
        .unwrap();
    let epoch = writer.take_execution(None).await.unwrap();
    let old = writer
        .claim_next(InboxLane::Steer, epoch)
        .await
        .unwrap()
        .unwrap();
    // DROP the successful return value to model an unobserved commit; the
    // next worker has never held the original claim/receipt.
    writer.apply_steering_checkpoint(&old, 0, 4).await.unwrap();
    let resumed = inbox(&right, "checkpoint-first");
    let next_epoch = resumed.take_execution(Some(epoch)).await.unwrap();
    assert!(writer.apply_steering_checkpoint(&old, 0, 4).await.is_err());
    assert!(resumed
        .claim_next(InboxLane::Steer, next_epoch)
        .await
        .unwrap()
        .is_none());
    let restored = resumed.steering_checkpoint().await.unwrap().unwrap();
    assert_eq!(restored.receipt("steer").unwrap().checkpoint_revision, 1);
    assert_eq!(restored.revision(), 1);
    assert_eq!(restored.state().applied_steering_ids, ["steer"]);
    assert_eq!(restored.state().transcript.len(), 1);
    assert_eq!(
        resumed.disposition("steer").await.unwrap(),
        Some(InboxDisposition::Applied)
    );

    let rejected = inbox(&left, "write-fails");
    rejected
        .initialize_steering_checkpoint(starting_state())
        .await
        .unwrap();
    rejected
        .enqueue("steer", InboxLane::Steer, "fail then retry")
        .await
        .unwrap();
    let epoch = rejected.take_execution(None).await.unwrap();
    let claim = rejected
        .claim_next(InboxLane::Steer, epoch)
        .await
        .unwrap()
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION public.reject_inbox_receipt_fixture() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fixture rejected only the inbox write'; END; $$;
         CREATE TRIGGER fail_receipt_fixture BEFORE UPDATE ON public.agistack_agent_inboxes_v1
         FOR EACH ROW WHEN (NEW.run_id = 'write-fails' AND OLD.snapshot IS DISTINCT FROM NEW.snapshot)
         EXECUTE FUNCTION public.reject_inbox_receipt_fixture();"
    ).execute(&right).await.unwrap();
    assert!(rejected
        .apply_steering_checkpoint(&claim, 0, 4)
        .await
        .is_err());
    let view = rejected.steering_checkpoint().await.unwrap().unwrap();
    assert_eq!(view.revision(), 0);
    assert!(view.receipt("steer").is_none());
    assert!(view.state().applied_steering_ids.is_empty());
    assert_eq!(rejected.disposition("steer").await.unwrap(), None);
    sqlx::raw_sql(
        "DROP TRIGGER fail_receipt_fixture ON public.agistack_agent_inboxes_v1;
         DROP FUNCTION public.reject_inbox_receipt_fixture();",
    )
    .execute(&right)
    .await
    .unwrap();
    assert_eq!(
        rejected
            .apply_steering_checkpoint(&claim, 0, 4)
            .await
            .unwrap()
            .checkpoint_revision,
        1
    );

    // Another run's token, even when all other dimensions and IDs match,
    // cannot be committed; a follow-up never becomes a steering message.
    let outside = inbox(&right, "outside");
    outside
        .initialize_steering_checkpoint(starting_state())
        .await
        .unwrap();
    outside
        .enqueue("steer", InboxLane::Steer, "fail then retry")
        .await
        .unwrap();
    let epoch = outside.take_execution(None).await.unwrap();
    assert_eq!(epoch, claim.epoch());
    assert_eq!(
        outside
            .claim_next(InboxLane::Steer, epoch)
            .await
            .unwrap()
            .unwrap()
            .input(),
        claim.input()
    );
    assert!(outside
        .apply_steering_checkpoint(&claim, 0, 4)
        .await
        .is_err());
    assert_eq!(outside.disposition("steer").await.unwrap(), None);
    outside
        .enqueue("follow", InboxLane::FollowUp, "not steering")
        .await
        .unwrap();
    let follow_up = outside
        .claim_next(InboxLane::FollowUp, epoch)
        .await
        .unwrap()
        .unwrap();
    assert!(outside
        .apply_steering_checkpoint(&follow_up, 0, 4)
        .await
        .is_err());
    assert_eq!(
        outside
            .steering_checkpoint()
            .await
            .unwrap()
            .unwrap()
            .revision(),
        0
    );
}
