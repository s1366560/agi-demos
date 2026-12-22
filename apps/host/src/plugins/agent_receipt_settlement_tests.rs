use super::*;

#[tokio::test]
async fn completed_answer_waits_for_the_live_receipt_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, _rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("settlement.db")).await;
    let journal = Arc::new(HoldReservation {
        inner: sqlite.journal(),
        reserved: Default::default(),
        release: Default::default(),
    });
    kernel.attach_journal_port(journal.clone());
    kernel.attach_identity_port(Arc::new(Members));
    let mut user = make_principal("tenant-a", "member");
    user.user_id = "held-settlement".into();
    let read = async || {
        call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            "/operations/op123",
            BTreeMap::from([
                ("session_id".into(), "demo".into()),
                ("include_final_text".into(), "true".into()),
            ]),
            user.clone(),
            None,
        )
        .await
    };
    let observe = async {
        journal.reserved.notified().await;
        let seen = read().await;
        journal.release.notify_one();
        seen
    };
    let ((_, committed), (status, early)) =
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::join!(submit(&kernel, &user, "answer before settlement"), observe)
        })
        .await
        .expect("completion should reach the operation journal");
    assert_eq!(status, 200);
    assert!(
        matches!(early["status"].as_str(), Some("accepted" | "running")),
        "must not report completion on the reserved revision: {early}"
    );
    assert!(early.get("final_text").is_none());
    let (code, answer) = read().await;
    assert_eq!(code, 200);
    assert_eq!(answer["status"], "completed");
    assert_eq!(answer["revision"], committed["revision"]);
    assert_ne!(early["revision"], answer["revision"]);
    assert!(answer["final_text"].as_str().is_some_and(|s| !s.is_empty()));
    kernel.dispose().await;
}
