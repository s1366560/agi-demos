use super::*;
use crate::task_dispatcher::TaskDispatcher;
use agistack_cloud_edge_contracts::{DispatchTaskRequest, DispatchedTaskStatus};
use agistack_plugin_sdk::native::{journal::ScopedJournal, PluginManifestV2, ZeroPrivilegePlugin};
use agistack_runtime::HostKernel;
use async_trait::async_trait;

#[derive(Default)]
struct Capture(std::sync::OnceLock<ScopedHostApi>);

#[async_trait]
impl ZeroPrivilegePlugin for Capture {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.get_or_init(|| host.clone());
        Ok(())
    }
}

async fn registry() -> (HostKernel, SharedDeviceRegistry, PrincipalContext) {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let devices = Arc::new(DeviceRegistry::new(probe.0.get().unwrap().clone()));
    (kernel, devices, PrincipalContext::local_desktop())
}

async fn register(
    devices: &DeviceRegistry,
    owner: &PrincipalContext,
    id: &str,
) -> mpsc::Receiver<DeviceTunnelFrame> {
    let (tx, rx) = mpsc::channel(1);
    devices
        .register_tunnel_device(
            owner,
            TunnelDeviceInfo {
                device_id: id.into(),
                device_name: id.into(),
                kind: DeviceKind::Desktop,
                platform: "os".into(),
                arch: "test".into(),
                app_version: "test".into(),
                capabilities: vec!["local_agent".into()],
                workspaces: vec![],
            },
            "connection".into(),
            tx,
        )
        .await
        .unwrap();
    rx
}

#[tokio::test]
async fn expiry_drops_idle_tunnels_and_preserves_only_offline_metadata() {
    let (kernel, devices, owner) = registry().await;
    let rx = register(&devices, &owner, "mac").await;
    let browser = DevicePresenceRequest {
        device_id: "web-window".into(),
        ..Default::default()
    };
    let initial = devices
        .record_web_presence(&owner, browser.clone())
        .await
        .unwrap();
    assert!(devices.record_heartbeat(&owner, "mac", "connection", 2));
    assert!(!devices.record_heartbeat(&owner, "mac", "old", 0));
    let live = devices.list_for_principal(&owner).await.unwrap();
    assert_eq!(live[0].status, DeviceStatus::Busy);
    assert_eq!(live[0].active_tasks, 2);
    for item in devices.devices.write().unwrap().values_mut() {
        item.dto.last_seen_at_ms = 0;
    }
    let refresh = devices.record_web_presence(&owner, browser).await.unwrap();
    assert_eq!(refresh.connected_at_ms, initial.connected_at_ms);
    assert_eq!(devices.reap_stale(45).await, 1);
    assert!(rx.is_closed());
    assert!(!devices.record_heartbeat(&owner, "mac", "connection", 2));
    let list = devices.list_for_principal(&owner).await.unwrap();
    assert_eq!(list[0].status, DeviceStatus::Offline);
    assert_eq!(list[0].active_tasks, 0);
    assert_eq!(list[1].status, DeviceStatus::Online);
    assert!(devices.forget_device(&owner, "mac").await.unwrap());
    assert_eq!(devices.list_for_principal(&owner).await.unwrap().len(), 1);
    kernel.dispose().await;
}

#[tokio::test]
async fn browser_presence_follows_shared_heartbeats_and_forget_across_registries() {
    let (kernel, a, owner) = registry().await;
    let b = DeviceRegistry::new(a.host.clone());
    let browser = DevicePresenceRequest {
        device_id: "web-window".into(),
        ..Default::default()
    };
    let id = browser.device_id.clone();
    let mut initial = a
        .record_web_presence(&owner, browser.clone())
        .await
        .unwrap();
    assert_eq!(
        b.list_for_principal(&owner).await.unwrap(),
        vec![initial.clone()]
    );
    initial.last_seen_at_ms = 1;
    let key = DeviceKey::new(&owner.tenant_id, &owner.user_id, &id);
    a.host
        .storage_set(&owner.tenant_id, &key.storage_key(), json!(initial))
        .await
        .unwrap();
    assert_eq!(
        a.list_for_principal(&owner).await.unwrap()[0].status,
        DeviceStatus::Offline
    );
    let fresh = b.record_web_presence(&owner, browser).await.unwrap();
    a.backdate_last_seen_for_test(&owner, &id, 1);
    assert_eq!(a.reap_stale(45).await, 1);
    assert_eq!(a.list_for_principal(&owner).await.unwrap(), vec![fresh]);
    assert!(a.forget_device(&owner, &id).await.unwrap());
    assert!(b.list_for_principal(&owner).await.unwrap().is_empty());
    b.backdate_last_seen_for_test(&owner, &id, 1);
    assert_eq!(b.reap_stale(45).await, 1);
    assert!(a.list_for_principal(&owner).await.unwrap().is_empty());
    kernel.dispose().await;
}

#[tokio::test]
async fn saturated_tunnel_does_not_leave_an_unsent_task_pending_forever() {
    let (kernel, devices, owner) = registry().await;
    let mut rx = register(&devices, &owner, "mac").await;
    let tasks = TaskDispatcher::new(devices.host.clone(), devices.clone());
    let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let journal = ScopedJournal::owned(crate::CLOUD_EDGE_PLUGIN_ID, Arc::new(store.journal()));
    let req = |prompt: &str| DispatchTaskRequest {
        device_id: "mac".into(),
        prompt: prompt.into(),
        ..Default::default()
    };
    let first = tasks
        .dispatch_task(&owner, &journal, req("first"))
        .await
        .unwrap();
    let blocked = tasks
        .dispatch_task(&owner, &journal, req("second"))
        .await
        .unwrap();
    assert_eq!(blocked.status, DispatchedTaskStatus::Failed);
    assert_eq!(blocked.error.as_deref(), Some("DEVICE_NOT_ENQUEUED"));
    assert!(
        matches!(rx.try_recv(), Ok(DeviceTunnelFrame::TaskDispatch{task_id,..}) if task_id==first.task_id)
    );
    let replay = tasks
        .dispatch_task(&owner, &journal, req("second"))
        .await
        .unwrap();
    assert_eq!(replay, blocked);
    assert!(rx.try_recv().is_err());
    tasks
        .query_pending(&owner, &journal, "mac", "connection", 0)
        .await
        .unwrap();
    assert!(
        matches!(rx.try_recv(),Ok(DeviceTunnelFrame::TaskReceiptQuery{task_id}) if task_id==first.task_id)
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn unconfirmed_receipt_clears_only_after_matching_device_acknowledges_again() {
    let (kernel, devices, owner) = registry().await;
    let _rx = register(&devices, &owner, "mac").await;
    let tasks = TaskDispatcher::new(devices.host.clone(), devices);
    let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let journal = ScopedJournal::owned(crate::CLOUD_EDGE_PLUGIN_ID, Arc::new(store.journal()));
    let req = DispatchTaskRequest {
        device_id: "mac".into(),
        prompt: "probe".into(),
        ..Default::default()
    };
    let task = tasks.dispatch_task(&owner, &journal, req).await.unwrap();
    let ack = |sid: &str| DeviceTunnelFrame::TaskAck {
        task_id: task.task_id.clone(),
        remote_session_id: sid.into(),
    };
    let unconfirmed = DeviceTunnelFrame::TaskFailed {
        task_id: task.task_id.clone(),
        error: "AGENT_COMPLETION_UNCONFIRMED".into(),
    };
    for frame in [ack("actual"), unconfirmed, ack("different")] {
        tasks
            .apply_frame(&owner, &journal, "mac", "connection", &frame)
            .await
            .unwrap();
    }
    let pending = tasks
        .get_task(&owner, &journal, &task.task_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pending.error.as_deref(),
        Some("AGENT_COMPLETION_UNCONFIRMED")
    );
    tasks
        .apply_frame(&owner, &journal, "mac", "connection", &ack("actual"))
        .await
        .unwrap();
    let confirmed = tasks
        .get_task(&owner, &journal, &task.task_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(confirmed.error, None);
    assert_eq!(confirmed.status, DispatchedTaskStatus::Running);
    kernel.dispose().await;
}

#[tokio::test]
async fn ordinary_tasks_do_not_authorize_an_unverified_approval() {
    let (kernel, devices, owner) = registry().await;
    let mut rx = register(&devices, &owner, "mac").await;
    let tasks = TaskDispatcher::new(devices.host.clone(), devices);
    let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let journal = ScopedJournal::owned(crate::CLOUD_EDGE_PLUGIN_ID, Arc::new(store.journal()));
    let req = DispatchTaskRequest {
        device_id: "mac".into(),
        prompt: "check".into(),
        ..Default::default()
    };
    let task = tasks.dispatch_task(&owner, &journal, req).await.unwrap();
    assert!(matches!(
        rx.try_recv(),
        Ok(DeviceTunnelFrame::TaskDispatch { .. })
    ));
    assert!(tasks
        .resolve_approval(
            &owner,
            &journal,
            &task.task_id,
            "unguarded".into(),
            "approve_once".into()
        )
        .await
        .is_err());
    assert!(rx.try_recv().is_err());
    kernel.dispose().await;
}
