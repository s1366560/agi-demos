//! Invoke with --ignored against an isolated, throwaway loopback MinIO server.
//! No endpoint, readiness, or bucket errors are treated as a skipped test.

use std::time::{SystemTime, UNIX_EPOCH};

use agistack_core::{agent::spill::MAX_BLOB_BYTES, ports::ObjectStore};
use agistack_storage_s3::{
    connect,
    prepared_spill_objects::{PreparedSpillObjects, PutSpillObject},
};

#[tokio::test]
#[ignore = "requires a private disposable loopback MinIO server"]
async fn real_minio_rejects_overwrite_and_retries_only_identical_bytes() {
    let endpoint = std::env::var("AGISTACK_MINIO_FIXTURE_ENDPOINT").expect("loopback fixture URL");
    assert!(endpoint
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0));
    let key = std::env::var("AGISTACK_MINIO_FIXTURE_ACCESS").expect("fixture access");
    let secret = std::env::var("AGISTACK_MINIO_FIXTURE_SECRET").expect("fixture secret");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let bucket = format!("agistack-spill-fixture-{nonce}");
    let first = connect(Some(&endpoint), "us-east-1", &key, &secret, &bucket)
        .await
        .expect("first MinIO fixture client");
    let second = connect(Some(&endpoint), "us-east-1", &key, &secret, &bucket)
        .await
        .expect("second MinIO fixture client");
    let a = PreparedSpillObjects::bind_authorized_scope(first.clone(), "t", "p", "a", "s").unwrap();
    let b = PreparedSpillObjects::bind_authorized_scope(second, "t", "p", "a", "s").unwrap();

    let left = "左侧\u{1F9EA}";
    let right = "右侧\u{1F9EA}";
    assert_eq!(left.len(), right.len());
    let (result_a, result_b) = tokio::join!(a.put_once("same", left), b.put_once("same", right));
    let (winner, loser, error) = match (result_a, result_b) {
        (Ok(PutSpillObject::Created), Err(error)) => (left, right, error),
        (Err(error), Ok(PutSpillObject::Created)) => (right, left, error),
        other => panic!("one conditional creation must win: {other:?}"),
    };
    assert!(
        error
            .to_string()
            .contains("immutable spill object conflict"),
        "{error}"
    );
    assert_eq!(a.load("same").await.unwrap().as_deref(), Some(winner));
    assert_eq!(
        b.put_once("same", winner).await.unwrap(),
        PutSpillObject::Identical
    );
    assert!(b.put_once("same", loser).await.is_err());
    assert_eq!(b.load("same").await.unwrap().as_deref(), Some(winner));

    for (tenant, project, account, session) in [
        ("other", "p", "a", "s"),
        ("t", "other", "a", "s"),
        ("t", "p", "other", "s"),
        ("t", "p", "a", "other"),
    ] {
        let other = PreparedSpillObjects::bind_authorized_scope(
            first.clone(),
            tenant,
            project,
            account,
            session,
        )
        .unwrap();
        assert_eq!(other.load("same").await.unwrap(), None);
        assert_eq!(
            other.put_once("same", "other scope").await.unwrap(),
            PutSpillObject::Created
        );
        assert_eq!(a.load("same").await.unwrap().as_deref(), Some(winner));
    }
    assert!(a.load("../same").await.is_err());
    assert!(a
        .put_once("oversized", &"a".repeat(MAX_BLOB_BYTES + 1))
        .await
        .is_err());
    assert_eq!(a.load("oversized").await.unwrap(), None);

    // Seed bad bytes using the existing attachment port to verify the
    // transport refuses even preexisting corrupted or oversized objects.
    for (id, invalid) in [
        ("bad-text", vec![0xff]),
        ("too-big", vec![b'x'; MAX_BLOB_BYTES + 1]),
    ] {
        first
            .put(&format!("agistack-spills/v1/t/p/a/s/{id}"), invalid, None)
            .await
            .unwrap();
        assert!(a.load(id).await.is_err());
    }
    // The fixture owns the temporary server and its data directory. No reuse
    // or delete against a production bucket is permitted here.
}
