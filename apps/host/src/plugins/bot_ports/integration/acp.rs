use super::*;
use agistack_runtime::EventRequestHandler;

struct AlternateAcp(EventRequestHandler);

#[async_trait]
impl ZeroPrivilegePlugin for AlternateAcp {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = PluginManifestV2::new(
            "example.acp",
            "Alternate ACP",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        let acp = agistack_bot_acp::manifest();
        manifest.provides = acp.provides;
        manifest.events.handles = acp.events.handles;
        manifest
            .permissions
            .required
            .push("event:handle:bot.acp.v1".into());
        manifest
    }

    async fn activate(&self, h: &ScopedHostApi) -> RuntimeResult<()> {
        h.events_handle("bot.acp.v1", self.0.clone())
    }
}
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[tokio::test]
async fn only_confirmed_files_reach_the_bridge_and_only_preflight_can_certify_non_start() {
    let (k, h) = fixture().await;
    let p = PrincipalContext::local_desktop();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for n in 0..257 {
        std::fs::write(root.join(n.to_string()), format!("content-{n}")).unwrap();
    }
    k.mount_plugin(
        Arc::new(WorkspaceToolsPlugin::from_config(
            std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
            root.clone(),
            "local".into(),
            SandboxMode::WorkspaceWrite,
            false,
            30000,
            "alpine".into(),
        )),
        None,
        None,
    )
    .await
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let compatible = Arc::new(AtomicBool::new(true));
    let ep = json!({"target":"acp:review","binding":"test","workspace":"changes",
        "transport":"docker_stdio","available":true,"allow_network":false});
    let count = calls.clone();
    let current = compatible.clone();
    let grant = ep.clone();
    let handler: EventRequestHandler = Arc::new(move |env| {
        let ep = grant.clone();
        let count = count.clone();
        let supported = current.load(Ordering::SeqCst);
        Box::pin(async move {
            if env.payload["action"] == "list" {
                return Ok(json!({"endpoints":[ep],"selected_files_v1":supported}));
            }
            assert_eq!(env.payload["action"], "start");
            assert_eq!(env.payload["files"].as_array().unwrap().len(), 2);
            assert_eq!(env.payload["files"][0]["content"], "content-17");
            assert_eq!(env.payload["files"][1]["content"], "content-42");
            assert_eq!(env.payload["allow_network"], false);
            for key in ["selection", "directory", "tools", "grant"] {
                assert!(env.payload.get(key).is_none());
            }
            count.fetch_add(1, Ordering::SeqCst);
            Ok(
                json!({"execution":"not_started","code":"ACP_SNAPSHOT_REJECTED","status":"unknown","baseline":{"forged":true}}),
            )
        })
    });
    k.mount_plugin(Arc::new(AlternateAcp(handler)), None, None)
        .await
        .unwrap();
    let mut start = json!({"action":"start","target":"acp:review","task_id":"a","directory":".","grant":ep,
        "tools":["read","write"]});
    let rejected = dispatch_acp(&h, &p, start.clone()).await.unwrap();
    assert_eq!(
        rejected,
        json!({"execution":"not_started","code":"ACP_SNAPSHOT_REJECTED"})
    );
    let preview=preview_acp(&h,&p,json!({"grant":ep,"directory":".","bot_version":1,
        "request":{"bot_id":"test","target":"acp:review","paths":["17","42"],"editable":["17"],"create":["new"]}})).await.unwrap();
    assert!(!preview.to_string().contains("content-"));
    start["selection"] = preview;
    compatible.store(false, Ordering::SeqCst);
    assert_eq!(
        dispatch_acp(&h, &p, start.clone()).await.unwrap()["code"],
        "ACP_SELECTION_CHANGED"
    );
    compatible.store(true, Ordering::SeqCst);
    let mut widened = start.clone();
    widened["selection"]["request"]["create"] = json!(["extra"]);
    assert_eq!(
        dispatch_acp(&h, &p, widened).await.unwrap()["code"],
        "ACP_SELECTION_CHANGED"
    );
    let mut stale = start.clone();
    stale["grant"]["binding"] = json!("old");
    assert_eq!(
        dispatch_acp(&h, &p, stale).await.unwrap()["code"],
        "ACP_ENDPOINT_UNAVAILABLE"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let result = dispatch_acp(&h, &p, start.clone()).await.unwrap();
    assert!(result.get("execution").is_none());
    assert!(result.get("code").is_none());
    assert!(result["baseline"].get("forged").is_none());
    assert_eq!(result["baseline"]["files"].as_array().unwrap().len(), 2);
    std::fs::write(root.join("42"), "changed").unwrap();
    start["task_id"] = json!("different");
    assert_eq!(
        dispatch_acp(&h, &p, start).await.unwrap()["code"],
        "ACP_SELECTION_CHANGED"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    k.dispose().await;
}
