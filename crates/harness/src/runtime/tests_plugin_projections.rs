use super::*;
use agistack_core::agent::session::SessionLog;
use agistack_runtime::{
    HostKernel, PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};

struct Counter(&'static str);

#[async_trait]
impl ZeroPrivilegePlugin for Counter {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(self.0, "Counter", "1", PluginRuntimeKind::NativeModule);
        m.projections = serde_json::from_value(
            json!([{"id":"count","event_types":["add"],"initial_state":{"n":0}}]),
        )
        .unwrap();
        m.permissions
            .required
            .push("projection:register:count".into());
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        assert!(host
            .register_projection("other", |state, _| Ok(state))
            .is_err());
        host.register_projection("count", |state, event| {
            let n = state["n"].as_u64().unwrap()
                + event["payload"]["data"]["payload"].as_u64().unwrap();
            Ok(json!({"n":n}))
        })
    }
}

#[tokio::test]
async fn live_projection_replay_reconnect_fork_and_unload() {
    let kernel = HostKernel::new("projection");
    assert!(kernel
        .mount_plugin(Arc::new(Counter("denied")), None, Some(vec![]))
        .await
        .is_err());
    for id in ["alice", "bob"] {
        kernel
            .mount_plugin(Arc::new(Counter(id)), None, None)
            .await
            .unwrap();
    }
    let store = Arc::new(InMemorySessionPersistence::new());
    let reconnect = || {
        HarnessRuntime::new(
            HarnessConfig::default(),
            store.clone(),
            Arc::new(PtcCallingModel(AtomicUsize::new(0))),
        )
        .with_event_bus(kernel.events().clone())
    };
    let rt = reconnect();
    rt.create_session_header_if_absent_for_tenant("s", "default", None, None, None)
        .await
        .unwrap();
    let mut session = SessionLog::new("s");
    for (owner, ty, n) in [
        ("alice", "add", 1),
        ("bob", "add", 7),
        ("alice", "skip", 100),
    ] {
        let entry = session
            .append(
                SessionEventPayload::PluginCustom {
                    plugin_id: owner.into(),
                    event_type: ty.into(),
                    payload: json!(n),
                },
                1,
                None,
                vec![],
                "",
                false,
            )
            .unwrap();
        assert!(entry.ignorable);
    }
    store
        .append_events_for_tenant("s", "default", session.events())
        .await
        .unwrap();
    let expected = rt.snapshot("s").await.unwrap().custom_views;
    assert_eq!(expected["alice:count"], json!({"n":1}));
    assert_eq!(expected["bob:count"], json!({"n":7}));
    assert_eq!(rt.snapshot("s").await.unwrap().custom_views, expected);
    assert_eq!(
        reconnect().snapshot("s").await.unwrap().custom_views,
        expected
    );
    let mut child = rt
        .fork_session_for_tenant("s", "child", "default")
        .await
        .unwrap();
    let e = child
        .append(
            SessionEventPayload::PluginCustom {
                plugin_id: "alice".into(),
                event_type: "add".into(),
                payload: json!(3),
            },
            2,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    store
        .append_events_for_tenant("child", "default", &[e])
        .await
        .unwrap();
    assert_eq!(
        rt.snapshot("child").await.unwrap().custom_views["alice:count"],
        json!({"n":4})
    );
    assert_eq!(rt.snapshot("s").await.unwrap().custom_views, expected);
    kernel.permissions().revoke_plugin_grants("bob");
    kernel.unload_plugin("alice", false).await.unwrap();
    assert!(rt.snapshot("s").await.unwrap().custom_views.is_empty());
}
