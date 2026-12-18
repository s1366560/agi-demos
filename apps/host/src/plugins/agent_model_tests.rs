//! A missing model fails before user input reaches the turn log.
use super::super::agent_runtime_tests::{boot_cloud_agent_factory, call_route};
use super::*;
use agistack_contracts::recovery::{EffectStatus, RecoveryAction};
use agistack_runtime::PrincipalContext;
use serde_json::json;

#[tokio::test]
async fn no_model_rejects_before_input_for_legacy_and_durable_http_and_ws() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, pm, harness, sqlite, _) =
        boot_cloud_agent_factory(dir.path(), &dir.path().join("model.db"), true).await;
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let tenant = "tenant-live";
    identity.ensure_tenant(tenant, "Live").unwrap();
    let (user, _) = identity
        .create_user(
            "client@live.test",
            "Client",
            "Str0ngLiveTest!",
            tenant,
            TenantRole::Member,
        )
        .unwrap();
    let (_, key) = identity
        .mint_tenant_api_key(tenant, &user.id, "test-client", TenantRole::Member)
        .unwrap();
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(crate::HostIdentity {
        desktop: false,
        identity: identity.clone(),
    }));
    let mut p = PrincipalContext::anonymous(tenant);
    p.user_id = user.id;
    p.role = "member".into();
    p.auth_method = "jwt".into();
    let sid = "no-provider";
    for id in [None, Some("absent"), Some("absent")] {
        let mut body = json!({"message":"hello"});
        if let Some(id) = id {
            body["operation_id"] = json!(id);
        }
        let (status, reply) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions/no-provider/messages",
            Default::default(),
            p.clone(),
            Some(body),
        )
        .await;
        assert_eq!(status, 503, "{reply:?}");
        assert_eq!(reply["error"], "MODEL_UNAVAILABLE");
        assert_eq!(reply["failure"]["effect"], "none");
        assert!(reply["failure"]["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("retry_safe")));
        if id.is_some() {
            assert_eq!(reply["status"], "failed");
            assert_eq!(reply["operation_id"], "absent");
        }
    }
    let (status, receipt) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        "/operations/absent",
        std::collections::BTreeMap::from([("session_id".into(), sid.into())]),
        p,
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(receipt["status"], "failed");
    assert_eq!(receipt["failure"]["code"], "MODEL_UNAVAILABLE");
    let state = ApiState::new("cloud", kernel.clone(), pm, identity).with_require_auth(true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(state, None)).await;
    });
    let mut client = RawWsClient::connect(addr, "/api/v1/ws", &key.plaintext_once).await;
    for id in [None, Some("absent-ws")] {
        client
            .send_cmd(&ClientWireCommand::SendMessage {
                operation_id: id.map(String::from),
                session_id: sid.into(),
                message: "hello".into(),
                preset_id: None,
                attachment_ids: Vec::new(),
            })
            .await;
        let frame = client.recv_frame(3000).await.unwrap();
        let ServerWireFrame::Error {
            operation_id,
            failure: Some(failure),
            ..
        } = frame
        else {
            panic!("unavailable models must reject the turn")
        };
        assert_eq!(operation_id.as_deref(), id);
        assert_eq!(failure.code, "MODEL_UNAVAILABLE");
        assert_eq!(failure.effect, EffectStatus::None);
        assert!(failure.actions.contains(&RecoveryAction::RetrySafe));
    }
    assert_eq!(harness.snapshot(sid).await.unwrap().current_turn, 0);
    server.abort();
    kernel.dispose().await;
}
