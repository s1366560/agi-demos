use super::*;
use agistack_runtime::{
    PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};

const TOPIC: &str = "agent.command.plugin_event";

struct Counter;
#[async_trait::async_trait]
impl ZeroPrivilegePlugin for Counter {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.count",
            "Counter",
            "1",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            "projection:register:total".into(),
            format!("event:request:{TOPIC}"),
        ];
        m.projections =
            serde_json::from_value(json!([{"id":"total","event_types":["add"]}])).unwrap();
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.register_projection("total", |_, event| {
            Ok(event["payload"]["data"]["payload"].clone())
        })
    }
}

#[tokio::test]
async fn session_projection_source_is_verified_and_persisted() {
    let dir = std::env::temp_dir().join(format!("agistack-project-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let (kernel, _pm, rt, _db) = boot_cloud_agent_stack(&dir, &db_path).await;
    kernel
        .mount_plugin(Arc::new(Counter), None, None)
        .await
        .unwrap();
    rt.create_session_header_if_absent_for_tenant("s", "acme", None, None, None)
        .await
        .unwrap();
    let member = make_principal("acme", "member");
    let input = json!({"session_id":"s","event_type":"add","payload":{"n":1}});
    let send = |owner: &str, p: &PrincipalContext, body: Value| {
        kernel
            .events()
            .request(EventEnvelope::new(TOPIC, owner, p, body))
    };
    assert!(send("other", &member, input.clone()).await.is_err());
    assert!(send(
        "demo.count",
        &make_principal("another", "member"),
        input.clone()
    )
    .await
    .is_err());
    assert!(send(
        "demo.count",
        &make_principal("acme", "viewer"),
        input.clone()
    )
    .await
    .is_err());
    let mut spoof = input.clone();
    spoof["plugin_id"] = "other".into();
    assert!(send("demo.count", &member, spoof).await.is_err());
    let mut undeclared = input.clone();
    undeclared["event_type"] = "secret".into();
    assert!(send("demo.count", &member, undeclared).await.is_err());
    send("demo.count", &member, input.clone()).await.unwrap();
    kernel.permissions().revoke_plugin_grants("demo.count");
    assert!(send("demo.count", &member, input).await.is_err());
    let restored = rt.load_session("s").await.unwrap();
    assert_eq!(restored.events().len(), 1);
    assert!(restored.events()[0].ignorable);
    let (kernel, _pm, _rt, _db) = boot_cloud_agent_stack(&dir, &db_path).await;
    kernel
        .mount_plugin(Arc::new(Counter), None, None)
        .await
        .unwrap();
    let frame = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SNAPSHOT,
            "host.ws",
            &member,
            json!({"session_id":"s"}),
        ))
        .await
        .unwrap();
    let agistack_contracts::ServerWireFrame::Projection { snapshot, .. } =
        serde_json::from_value(frame).unwrap()
    else {
        panic!("unexpected frame")
    };
    assert_eq!(
        snapshot.plugin_projections["demo.count:total"],
        json!({"n":1})
    );
    std::fs::remove_dir_all(dir).unwrap();
}
