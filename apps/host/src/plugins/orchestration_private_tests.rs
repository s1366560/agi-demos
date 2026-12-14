//! A legacy session can become private on migration while the orchestration
//! plugin still holds session-scoped metadata from the previous installation.
use super::*;
use agistack_core::agent::session::SessionPersistencePort;

#[tokio::test]
async fn private_sessions_hide_jobs_and_schedules_even_from_platform_admins() {
    let directory = tempfile::tempdir().unwrap();
    let stack = CloudStack::boot(
        directory.path(),
        Arc::new(crate::mock_model::LocalEchoModel),
    )
    .await;
    let k = &stack.kernel;
    let owner = principal(k, "tenant-a", "member");
    let admin = principal(k, "default", "superadmin");
    let sid = "ordinary-session-id";
    assert_eq!(create_sess(k, &owner, sid).await, 200);
    let schedule = json!({"scope_id":sid,"title":"private schedule","prompt":"private","kind":"every","interval_secs":3600});
    let (status, created) =
        call_plugin(k, ORCH, "POST", "/schedules", &[], &owner, Some(schedule)).await;
    assert_eq!(status, 200);
    let id = created["id"].as_str().unwrap();
    stack.orch_jobs.register_job(sid, "private output");
    let jobs = [("session_id", sid)];
    let scope = [("scope", sid)];
    for caller in [&owner, &admin] {
        assert_eq!(
            get_q(k, ORCH, "/jobs", &jobs, caller)
                .await
                .1
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            get_q(k, ORCH, "/schedules", &scope, caller)
                .await
                .1
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    // Replace only the durable header, retaining the old plugin caches.
    assert!(stack.sqlite.sessions().delete_session(sid).await.unwrap());
    stack
        .harness
        .open_private_session(sid, "tenant-a", "sample.worker", &owner.user_id)
        .await
        .unwrap();
    for caller in [&admin, &owner] {
        for (path, q) in [
            ("/jobs", &jobs[..]),
            ("/schedules", &scope[..]),
            ("/schedules", &[][..]),
        ] {
            let (status, body) = get_q(k, ORCH, path, q, caller).await;
            assert!(
                matches!(status, 403 | 404) || (status == 200 && body == json!([])),
                "{path} should exclude private records"
            );
        }
        let (status, _) = call_plugin(
            k,
            ORCH,
            "DELETE",
            &format!("/schedules/{id}"),
            &[],
            caller,
            None,
        )
        .await;
        assert!(matches!(status, 403 | 404));
    }
    let public =
        json!({"title":"tenant schedule","prompt":"public","kind":"every","interval_secs":3600});
    assert_eq!(
        call_plugin(k, ORCH, "POST", "/schedules", &[], &owner, Some(public))
            .await
            .0,
        200
    );
    let list = get_q(k, ORCH, "/schedules", &[], &owner).await;
    assert_eq!(list.1.as_array().unwrap().len(), 1);
    assert_eq!(list.1[0]["title"], "tenant schedule");
    assert_eq!(get_q(k, ORCH, "/jobs", &[], &admin).await, (200, json!([])));
    k.dispose().await;
}
