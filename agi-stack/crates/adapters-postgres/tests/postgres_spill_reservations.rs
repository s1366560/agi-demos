use agistack_adapters_postgres::{PgSpillReservations, ReservationState};
use sqlx::{postgres::PgPoolOptions, PgPool};

async fn pool(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

fn ledger(
    pool: &PgPool,
    t: &str,
    p: &str,
    a: &str,
    namespace: &str,
    budget: usize,
) -> PgSpillReservations {
    PgSpillReservations::bind_authorized_scope(
        pool.clone(),
        t.into(),
        p.into(),
        a.into(),
        namespace.into(),
        budget,
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires the private PostgreSQL spill reservation fixture database"]
async fn reservations_charge_once_and_publish_only_verified_bytes() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let a = pool(&dsn).await;
    let b = pool(&dsn).await;
    let (database, pid): (String, i32) =
        sqlx::query_as("SELECT current_database(), pg_backend_pid()")
            .fetch_one(&a)
            .await
            .unwrap();
    assert_eq!(database, "agistack_spill_reservations_fixture");
    let distinct_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&b)
        .await
        .unwrap();
    assert_ne!(pid, distinct_pid);
    sqlx::raw_sql(include_str!("../sql/spill_reservations_v1.sql"))
        .execute(&a)
        .await
        .unwrap();

    let first = ledger(&a, "t", "p", "a", "transport-1", 4);
    let other_connection = ledger(&b, "t", "p", "a", "transport-1", 4);
    let expected = "🧪";
    let wrong = "🦀";
    assert_eq!(expected.len(), wrong.len());
    let (left, right) = tokio::join!(
        first.reserve("s1", "x", expected),
        other_connection.reserve("s2", "x", expected)
    );
    let (winner, loser) = match (left, right) {
        (Ok(ReservationState::Pending), Err(e)) if e.to_string().contains("quota exhausted") => {
            ("s1", "s2")
        }
        (Err(e), Ok(ReservationState::Pending)) if e.to_string().contains("quota exhausted") => {
            ("s2", "s1")
        }
        result => panic!("expected one reservation at full quota: {result:?}"),
    };
    assert!(first
        .confirmed_identity(winner, "x")
        .await
        .unwrap()
        .is_none());
    assert!(first
        .confirm_verified_object(loser, "x", expected)
        .await
        .is_err());
    assert!(first
        .confirm_verified_object(winner, "x", wrong)
        .await
        .is_err());
    assert!(first.reserve(winner, "x", wrong).await.is_err());

    // Simulate a vanished PUT response and process reconnect: there was no
    // callback, so the entry remains invisible and still holds the full quota.
    drop(first);
    drop(other_connection);
    a.close().await;
    b.close().await;
    let reopened = pool(&dsn).await;
    let recovered = ledger(&reopened, "t", "p", "a", "transport-1", 4);
    assert!(recovered
        .confirmed_identity(winner, "x")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        recovered.reserve(winner, "x", expected).await.unwrap(),
        ReservationState::Pending
    );
    assert!(recovered.reserve(loser, "x", expected).await.is_err());

    recovered
        .confirm_verified_object(winner, "x", expected)
        .await
        .unwrap();
    recovered
        .confirm_verified_object(winner, "x", expected)
        .await
        .unwrap();
    let proof = recovered
        .confirmed_identity(winner, "x")
        .await
        .unwrap()
        .unwrap();
    assert!(proof.matches(expected));
    assert!(!proof.matches(wrong));
    assert_eq!(
        recovered.reserve(winner, "x", expected).await.unwrap(),
        ReservationState::Confirmed
    );
    assert!(recovered.reserve(loser, "x", expected).await.is_err());

    for bad in [
        ledger(&reopened, "t", "p", "a", "transport-2", 4),
        ledger(&reopened, "t", "p", "a", "transport-1", 8),
    ] {
        assert!(bad.reserve(winner, "x", expected).await.is_err());
        assert!(bad
            .confirm_verified_object(winner, "x", expected)
            .await
            .is_err());
        assert!(bad.confirmed_identity(winner, "x").await.unwrap().is_none());
    }
    for (t, p, a) in [
        ("other", "p", "a"),
        ("t", "other", "a"),
        ("t", "p", "other"),
    ] {
        let independent = ledger(&reopened, t, p, a, "transport-1", 4);
        assert!(independent
            .confirm_verified_object(winner, "x", expected)
            .await
            .is_err());
        assert!(independent
            .confirmed_identity(winner, "x")
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            independent.reserve(winner, "x", wrong).await.unwrap(),
            ReservationState::Pending
        );
    }
    assert!(recovered.reserve("../s", "x", "").await.is_err());

    let count = ledger(&reopened, "t", "p", "count", "transport-1", 1);
    for idx in 0..256 {
        assert_eq!(
            count
                .reserve("s", &format!("empty-{idx}"), "")
                .await
                .unwrap(),
            ReservationState::Pending
        );
    }
    assert!(count
        .reserve("s", "extra", "")
        .await
        .unwrap_err()
        .to_string()
        .contains("quota exhausted"));
    assert_eq!(
        count.reserve("s", "empty-255", "").await.unwrap(),
        ReservationState::Pending
    );
}
