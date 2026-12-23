//! Dynamic OS hotkey lifecycle (binding `"Escape"` strictly while active),
//! Floating Bar toggle/open/close helpers, and human-takeover sensitivity mapping.

use std::sync::{Arc, Mutex as StdMutex};

use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
use agistack_runtime::{DesktopHotkeyBinding, DesktopSurfaceRequest, DesktopSurfaceResponse};
use serde_json::Value;

use super::{OpenskyInner, OpenskyState};

pub const HOTKEY_TOGGLE_BAR_ID: &str = "opensky.toggle_bar";
pub const HOTKEY_EMERGENCY_STOP_ID: &str = "opensky.emergency_stop";
pub const FLOATING_BAR_ROUTE: &str = "#/surface/agistack.opensky/opensky-bar";
pub const FLOATING_BAR_WIDTH: u32 = 560;
pub const FLOATING_BAR_HEIGHT: u32 = 68;

/// Sensitivity setting governing cursor-displacement human takeover threshold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OpenskySensitivity {
    Low,
    #[default]
    Normal,
    High,
}

impl OpenskySensitivity {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" | "relaxed" => Some(Self::Low),
            "normal" | "standard" => Some(Self::Normal),
            "high" | "strict" => Some(Self::High),
            _ => None,
        }
    }

    pub fn takeover_threshold_px(self) -> f64 {
        match self {
            Self::Low => 120.0,
            Self::Normal => 60.0,
            Self::High => 24.0,
        }
    }
}

/// Ref-counted RAII scope that dynamically binds global `"Escape"` while an
/// Opensky turn, desktop action batch, live voice session, or workflow runs,
/// and unbinds `"Escape"` immediately when the active scope count returns to 0.
pub struct ActiveEscapeGuard {
    state: Option<HotkeySyncHandle>,
}

#[derive(Clone)]
struct HotkeySyncHandle {
    host: ScopedHostApi,
    inner: Arc<StdMutex<OpenskyInner>>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl HotkeySyncHandle {
    async fn sync_hotkeys_inner(&self) {
        let _guard = self.lock.lock().await;
        if !self.host.is_current() || self.host.runtime_profile() != "desktop" {
            return;
        }
        let (hotkey, want_escape, synced_hotkey, synced_escape) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.lessons.retain(|_, lesson| !lesson.is_expired());
            let want_escape = st.active_escape_scopes > 0 || !st.lessons.is_empty();
            (
                st.hotkey.clone(),
                want_escape,
                st.last_synced_hotkey.clone(),
                st.last_synced_escape,
            )
        };
        let principal = PrincipalContext::local_desktop();
        if want_escape {
            if synced_hotkey.as_deref() != Some(hotkey.as_str()) || !synced_escape {
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    // Fail-safe: mark escape potentially bound before dispatching RPC so
                    // even a timeout or cancelled bridge reply still triggers UnbindHotkeys on idle.
                    st.last_synced_escape = true;
                }
                let bindings = vec![
                    DesktopHotkeyBinding {
                        id: HOTKEY_TOGGLE_BAR_ID.into(),
                        accelerator: hotkey.clone(),
                        description: Some("Toggle Opensky Floating Bar".into()),
                    },
                    DesktopHotkeyBinding {
                        id: HOTKEY_EMERGENCY_STOP_ID.into(),
                        accelerator: "Escape".into(),
                        description: Some("Opensky Emergency Stop".into()),
                    },
                ];
                if let Ok(resp) = self
                    .host
                    .desktop_surface_call(
                        &principal,
                        DesktopSurfaceRequest::BindHotkeys { bindings },
                    )
                    .await
                {
                    if resp.ok {
                        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        st.last_synced_hotkey = Some(hotkey);
                        st.last_synced_escape = true;
                    }
                }
            }
            return;
        }

        if synced_escape {
            if let Ok(resp) = self
                .host
                .desktop_surface_call(
                    &principal,
                    DesktopSurfaceRequest::UnbindHotkeys {
                        ids: vec![HOTKEY_EMERGENCY_STOP_ID.into()],
                    },
                )
                .await
            {
                if resp.ok {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.last_synced_escape = false;
                }
            }
        }
        if synced_hotkey.as_deref() != Some(hotkey.as_str()) {
            let bindings = vec![DesktopHotkeyBinding {
                id: HOTKEY_TOGGLE_BAR_ID.into(),
                accelerator: hotkey.clone(),
                description: Some("Toggle Opensky Floating Bar".into()),
            }];
            if let Ok(resp) = self
                .host
                .desktop_surface_call(&principal, DesktopSurfaceRequest::BindHotkeys { bindings })
                .await
            {
                if resp.ok {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.last_synced_hotkey = Some(hotkey);
                }
            }
        }
    }

    async fn sync_hotkeys_now(&self) {
        if !self.host.is_current() || self.host.runtime_profile() != "desktop" {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let sync = self.clone();
            let join = rt.spawn(async move {
                sync.sync_hotkeys_inner().await;
            });
            let _ = join.await;
        } else {
            self.sync_hotkeys_inner().await;
        }
    }

    fn spawn_sync(&self) {
        if !self.host.is_current() || self.host.runtime_profile() != "desktop" {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let sync = self.clone();
            handle.spawn(async move {
                sync.sync_hotkeys_inner().await;
            });
        }
    }
}

impl ActiveEscapeGuard {
    /// Releases this active escape scope and awaits hotkey reconciliation immediately.
    /// Cancel-safe: `sync_hotkeys_now()` detaches the RPC task onto the Tokio runtime
    /// before awaiting completion, so dropping `release()` never cancels `UnbindHotkeys`.
    pub async fn release(mut self) {
        if let Some(handle) = self.state.take() {
            {
                let mut st = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
                st.active_escape_scopes = st.active_escape_scopes.saturating_sub(1);
            }
            handle.sync_hotkeys_now().await;
        }
    }
}

impl Drop for ActiveEscapeGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.state.take() {
            {
                let mut st = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
                st.active_escape_scopes = st.active_escape_scopes.saturating_sub(1);
            }
            handle.spawn_sync();
        }
    }
}

impl OpenskyState {
    fn hotkey_sync_handle(&self) -> HotkeySyncHandle {
        HotkeySyncHandle {
            host: self.host.clone(),
            inner: Arc::clone(&self.inner),
            lock: Arc::clone(&self.hotkey_sync_lock),
        }
    }

    /// Reconciles OS hotkeys immediately (binding only `opensky.toggle_bar` when idle,
    /// and adding `"Escape"` strictly while active scopes or learning sessions exist).
    pub async fn sync_hotkeys_now(&self) {
        self.hotkey_sync_handle().sync_hotkeys_now().await;
    }

    /// Schedules asynchronous hotkey reconciliation on the active tokio runtime.
    pub fn spawn_sync_hotkeys(&self) {
        self.hotkey_sync_handle().spawn_sync();
    }

    /// Increments the active escape scope counter, binds `"Escape"` if transitioning
    /// from idle -> active, and returns an RAII guard that unbinds `"Escape"` on exit.
    /// Cancel-safe: `ActiveEscapeGuard` is constructed before awaiting hotkey sync so
    /// dropping the future mid-await decrements the counter and schedules unbind.
    pub async fn enter_active_escape_scope(&self) -> ActiveEscapeGuard {
        let handle = self.hotkey_sync_handle();
        {
            let mut st = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.active_escape_scopes = st.active_escape_scopes.saturating_add(1);
        }
        let guard = ActiveEscapeGuard {
            state: Some(handle.clone()),
        };
        handle.sync_hotkeys_now().await;
        guard
    }

    /// Opens and focuses the Opensky Floating Bar surface window.
    pub async fn open_floating_bar(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<DesktopSurfaceResponse> {
        self.host
            .desktop_surface_call(
                principal,
                DesktopSurfaceRequest::OpenFloatingBar {
                    route: Some(FLOATING_BAR_ROUTE.into()),
                    width: Some(FLOATING_BAR_WIDTH),
                    height: Some(FLOATING_BAR_HEIGHT),
                    payload: None,
                },
            )
            .await
    }

    /// Closes the Opensky Floating Bar surface window.
    pub async fn close_floating_bar(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<DesktopSurfaceResponse> {
        self.host
            .desktop_surface_call(principal, DesktopSurfaceRequest::CloseFloatingBar)
            .await
    }

    /// Queries current Floating Bar visibility and toggles it open/closed cleanly.
    pub async fn toggle_floating_bar(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<(bool, DesktopSurfaceResponse)> {
        let query = self
            .host
            .desktop_surface_call(principal, DesktopSurfaceRequest::QueryState)
            .await?;
        let visible = query.ok
            && query
                .data
                .get("floating_bar")
                .and_then(|fb| fb.get("visible"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if visible {
            let resp = self.close_floating_bar(principal).await?;
            Ok((false, resp))
        } else {
            let resp = self.open_floating_bar(principal).await?;
            Ok((true, resp))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use agistack_desktop_control::{
        ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter, DesktopNativeDriver,
        FakeDesktopDriver, SurfaceBridgeNotification, SurfaceBridgeTransport,
    };
    use agistack_opensky_contracts::OPENSKY_PLUGIN_ID;
    use agistack_runtime::{
        DesktopLeaseScope, HostKernel, InMemoryScopedStorage, PluginManifestV2, PluginRuntimeKind,
        RuntimeResult, ScopedDesktopPort, ZeroPrivilegePlugin,
    };
    use async_trait::async_trait;
    use serde_json::{json, Value};
    use tokio::sync::{broadcast, oneshot};

    use super::{OpenskyState, HOTKEY_EMERGENCY_STOP_ID, HOTKEY_TOGGLE_BAR_ID};

    type MethodGate = (String, oneshot::Sender<()>, oneshot::Receiver<()>);

    struct PausingBridge {
        calls: Mutex<Vec<(String, Value)>>,
        gates: Mutex<VecDeque<MethodGate>>,
        tx: broadcast::Sender<SurfaceBridgeNotification>,
    }

    impl PausingBridge {
        fn new() -> Arc<Self> {
            let (tx, _) = broadcast::channel(16);
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                gates: Mutex::new(VecDeque::new()),
                tx,
            })
        }

        fn pause_next(&self, method: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (resume_tx, resume_rx) = oneshot::channel();
            self.gates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back((method.to_string(), entered_tx, resume_rx));
            (entered_rx, resume_tx)
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait]
    impl SurfaceBridgeTransport for PausingBridge {
        async fn request(
            &self,
            method: &str,
            _scope: Option<&DesktopLeaseScope>,
            params: Value,
        ) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((method.to_string(), params));
            let gate = {
                let mut guard = self.gates.lock().unwrap_or_else(|e| e.into_inner());
                if guard.front().is_some_and(|(m, _, _)| m == method) {
                    guard.pop_front()
                } else {
                    None
                }
            };
            if let Some((_, entered_tx, resume_rx)) = gate {
                let _ = entered_tx.send(());
                let _ = resume_rx.await;
            }
            Ok(json!({ "ok": true }))
        }

        fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
            self.tx.subscribe()
        }
    }

    struct CaptureStatePlugin {
        manifest: PluginManifestV2,
        slot: Arc<Mutex<Option<Arc<OpenskyState>>>>,
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for CaptureStatePlugin {
        fn manifest(&self) -> PluginManifestV2 {
            self.manifest.clone()
        }

        async fn activate(
            &self,
            host: &agistack_plugin_sdk::native::ScopedHostApi,
        ) -> RuntimeResult<()> {
            let state = Arc::new(OpenskyState::new(host.clone(), None));
            *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
            Ok(())
        }
    }

    async fn setup_state_with_bridge() -> (HostKernel, Arc<PausingBridge>, Arc<OpenskyState>) {
        let kernel = HostKernel::new("desktop");
        kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
        let bridge = PausingBridge::new();
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let consent = Arc::new(ConsentTokenRegistry::new());
        let driver = Arc::new(FakeDesktopDriver::new());
        let port = Arc::new(DesktopControlPort::new(
            arbiter,
            consent,
            driver as Arc<dyn DesktopNativeDriver>,
            Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
        ));
        kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

        let mut manifest = PluginManifestV2::new(
            OPENSKY_PLUGIN_ID,
            "Opensky Test",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        );
        manifest.permissions.required = vec!["desktop:surface".into()];
        let slot = Arc::new(Mutex::new(None));
        let plugin = Arc::new(CaptureStatePlugin {
            manifest,
            slot: Arc::clone(&slot),
        });
        kernel
            .mount_plugin(plugin, None, Some(vec!["desktop:surface".into()]))
            .await
            .expect("mount test plugin");

        let state = slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("state captured");
        (kernel, bridge, state)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_enter_and_release_mid_rpc_never_leaks_idle_escape_binding() {
        let (_kernel, bridge, state) = setup_state_with_bridge().await;

        // 1. Pause `surface.bind_hotkeys` and drop `enter_active_escape_scope()` mid-await.
        let (bind_entered, bind_resume) = bridge.pause_next("surface.bind_hotkeys");
        {
            let enter_fut = state.enter_active_escape_scope();
            tokio::pin!(enter_fut);
            let mut enter_done = false;
            tokio::select! {
                _ = &mut enter_fut => { enter_done = true; }
                res = bind_entered => { res.expect("bind entered"); }
            }
            assert!(!enter_done, "enter should still be paused at bridge RPC");
            // Dropping `enter_fut` here must drop the inner `ActiveEscapeGuard`,
            // resetting `active_escape_scopes` back to 0 and scheduling unbind.
        }
        {
            let st = state.inner.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(st.active_escape_scopes, 0);
            assert!(st.last_synced_escape);
        }
        let _ = bind_resume.send(());

        // Wait for the detached follow-up sync to unbind `"Escape"` cleanly.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let unbind_seen = bridge.calls().iter().any(|(m, p)| {
                m == "surface.unbind_hotkeys"
                    && p.get("ids")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| arr.iter().any(|v| v == HOTKEY_EMERGENCY_STOP_ID))
            });
            let synced_escape = state
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_synced_escape;
            if unbind_seen && !synced_escape {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for idle Escape unbind after cancelled enter; calls={:?}",
                bridge.calls()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 2. Enter normally, then pause `surface.unbind_hotkeys` and drop `release()` mid-await.
        let guard = state.enter_active_escape_scope().await;
        let (unbind_entered, unbind_resume) = bridge.pause_next("surface.unbind_hotkeys");
        let unbinds_before = bridge
            .calls()
            .iter()
            .filter(|(m, _)| m == "surface.unbind_hotkeys")
            .count();
        {
            let release_fut = guard.release();
            tokio::pin!(release_fut);
            let mut release_done = false;
            tokio::select! {
                _ = &mut release_fut => { release_done = true; }
                res = unbind_entered => { res.expect("unbind entered"); }
            }
            assert!(
                !release_done,
                "release should still be paused at unbind RPC"
            );
            // Dropping `release_fut` must NOT abort the detached `UnbindHotkeys` task.
        }
        let _ = unbind_resume.send(());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let unbinds_now = bridge
                .calls()
                .iter()
                .filter(|(m, _)| m == "surface.unbind_hotkeys")
                .count();
            let (scopes, synced_escape, synced_hotkey) = {
                let st = state.inner.lock().unwrap_or_else(|e| e.into_inner());
                (
                    st.active_escape_scopes,
                    st.last_synced_escape,
                    st.last_synced_hotkey.clone(),
                )
            };
            if unbinds_now > unbinds_before && scopes == 0 && !synced_escape {
                assert!(synced_hotkey.is_some());
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for detached UnbindHotkeys completion after cancelled release"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Sanity: toggle hotkey remains recorded while Escape is unbound.
        assert!(bridge.calls().iter().any(|(m, p)| {
            m == "surface.bind_hotkeys"
                && p.get("bindings")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|b| b["id"] == HOTKEY_TOGGLE_BAR_ID))
        }));
    }
}
