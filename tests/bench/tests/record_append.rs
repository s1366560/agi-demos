//! Exercise the same SQLite writer used by two draining package versions.
use agistack_storage_sqlite::SqliteStore;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[tokio::test]
#[ignore = "release-mode measurements run via make bench"]
async fn append_and_retry_in_a_shared_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("records.sqlite");
    let a = SqliteStore::open(&path).unwrap().state();
    let b = SqliteStore::open(&path).unwrap().state();
    let prefix = "kv:tenant:plugin:cards:1:s:";
    let mut samples = Vec::new();
    for i in 0..512 {
        let call = format!("call-{i}");
        let body = format!(r#"{{"id":"{call}","content":"{}"}}"#, "x".repeat(4096));
        let start = Instant::now();
        let (first, retry) = tokio::join!(
            a.append_setting_once(
                prefix.into(),
                call.clone(),
                body.clone(),
                i,
                Arc::new(|| true)
            ),
            b.append_setting_once(prefix.into(), call, body.clone(), i, Arc::new(|| true))
        );
        samples.push(start.elapsed());
        assert_eq!(first.unwrap(), body);
        assert_eq!(retry.unwrap(), body);
    }
    let keys = b.list_setting_keys(prefix.into()).await.unwrap();
    assert_eq!(keys.len(), samples.len());
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(*key, format!("{prefix}{i:016}:call-{i}"));
    }
    samples.sort_unstable();
    let p95 = samples[samples.len() * 95 / 100];
    println!("SQLite append plus concurrent retry (512 records, 4 KiB) p95={p95:?}");
    assert!(p95 < Duration::from_millis(50), "append/retry p95={p95:?}");
}
