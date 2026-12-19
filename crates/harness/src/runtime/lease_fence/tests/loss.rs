use super::*;

#[tokio::test]
async fn heartbeat_loss_cancels_turn_and_fences_late_results() {
    let sessions = Arc::new(InMemorySessionPersistence::new());
    let store = Arc::new(InMemoryLeaseStore::new(sessions.clone()));
    let guard = TurnLeaseGuard::acquire(store.clone(), "loss", None, "a".into(), 1_000)
        .await
        .unwrap();
    let fenced = guard.fenced_persistence(sessions);
    let cancel = LoopCancellation::new();
    guard.cancel_on_loss(&cancel);
    let notified = Arc::new(tokio::sync::Notify::new());
    let signal = notified.clone();
    cancel.on_cancel(move || signal.notify_one());
    store.force_steal("loss", "b", chrono::Utc::now().timestamp_millis() + 60_000);
    tokio::time::timeout(Duration::from_secs(3), notified.notified())
        .await
        .expect("lease loss must signal cancellation");
    assert!(fenced
        .append_events("loss", &[])
        .await
        .unwrap_err()
        .to_string()
        .contains("lease lost"));
    guard.release().await;
    assert_eq!(
        store.leases.lock().unwrap()["loss"].owner.as_deref(),
        Some("b")
    );
}
