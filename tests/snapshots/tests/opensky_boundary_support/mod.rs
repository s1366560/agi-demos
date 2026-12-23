#![allow(dead_code)]
//! Shared test fixtures for `opensky_desktop_boundary` snapshot scenarios:
//! gated SurfaceBridge double, DesktopBoundaryHarness, scripted AgentRuntime
//! model, in-memory attachment store, and fake workspace shell-tool plugin.

pub mod plugins;

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_agent_runtime_contracts::tool_invoke_topic;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{DerivedModelMessage, EpochHeader};
use agistack_core::ports::CoreResult;
use agistack_desktop_control::{
    ConsentTokenRegistry, ControlBounds, DesktopControlNode, DesktopControlPort,
    DesktopHardwareArbiter, DesktopNativeDriver, FakeDesktopDriver, SurfaceBridgeNotification,
    SurfaceBridgeTransport,
};
use agistack_dev_workspace_contracts::{WorkspaceAccess, WorkspaceUpdate};
use agistack_harness::attachments::{AttachmentMeta, AttachmentStorePort};
use agistack_harness::event_contracts::TOPIC_TOOLS_CATALOG;
use agistack_opensky_contracts::OPENSKY_PLUGIN_ID;
use agistack_runtime::{
    DesktopLeaseScope, HostKernel, PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
    PluginRuntimeKind, PrincipalContext, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot};

/// Minimal valid 1x1 transparent PNG for deterministic preview crops.
pub const TINY_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// Recorded JSON-RPC invocation observed by [`ControlledSurfaceBridge`].
#[derive(Debug, Clone)]
pub struct BridgeCall {
    pub method: String,
    pub scope: Option<DesktopLeaseScope>,
    pub params: Value,
}

struct PendingConsent {
    entered: oneshot::Sender<()>,
    rx: oneshot::Receiver<Value>,
}

/// Deterministic SurfaceBridgeTransport supporting gated `consent.request`
/// pauses, full lease/generation recording, and bridge-side notification emission.
pub struct ControlledSurfaceBridge {
    calls: Mutex<Vec<BridgeCall>>,
    consent_gate: Mutex<Option<PendingConsent>>,
    notifications: broadcast::Sender<SurfaceBridgeNotification>,
}

impl Default for ControlledSurfaceBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlledSurfaceBridge {
    pub fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            consent_gate: Mutex::new(None),
            notifications: broadcast::channel(64).0,
        }
    }

    /// Arms a one-shot gate so the next `consent.request` signals `entered_rx`
    /// and suspends until `tx.send(verdict)` is invoked or `DesktopEpoch` bumps.
    pub fn arm_consent_gate(&self) -> (oneshot::Sender<Value>, oneshot::Receiver<()>) {
        let (tx, rx) = oneshot::channel();
        let (entered, entered_rx) = oneshot::channel();
        *self.consent_gate.lock().unwrap() = Some(PendingConsent { entered, rx });
        (tx, entered_rx)
    }

    pub fn recorded_calls(&self) -> Vec<BridgeCall> {
        self.calls.lock().unwrap().clone()
    }

    pub fn calls_matching(&self, method: &str) -> Vec<BridgeCall> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.method == method)
            .cloned()
            .collect()
    }

    pub fn emit_notification(&self, method: impl Into<String>, params: Value) {
        let _ = self.notifications.send(SurfaceBridgeNotification {
            method: method.into(),
            params,
        });
    }
}

#[async_trait]
impl SurfaceBridgeTransport for ControlledSurfaceBridge {
    async fn request(
        &self,
        method: &str,
        scope: Option<&DesktopLeaseScope>,
        params: Value,
    ) -> Result<Value, String> {
        self.calls.lock().unwrap().push(BridgeCall {
            method: method.to_string(),
            scope: scope.cloned(),
            params: params.clone(),
        });

        match method {
            "consent.request" => {
                let pending = self.consent_gate.lock().unwrap().take();
                if let Some(PendingConsent { entered, rx }) = pending {
                    let _ = entered.send(());
                    rx.await
                        .map_err(|_| "consent gate dropped before decision".to_string())
                } else {
                    Ok(json!({ "approved": true }))
                }
            }
            "browser.open" => Ok(json!({
                "session_id": "iso-snap-1",
                "origin": "https://example.com",
                "url": params.get("url").and_then(Value::as_str).unwrap_or("https://example.com/"),
            })),
            "browser.locate" => Ok(json!({
                "control_id": "ctrl-pay",
                "stable_frames": 2,
                "origin": "https://example.com",
                "url": "https://example.com/",
                "role": "button",
                "dom_state_hash": "dom-before",
            })),
            "browser.preview" => Ok(json!({
                "preview_image_base64": TINY_PNG_B64,
                "pixel_hash": "pix-before",
                "dom_state_hash": "dom-before",
            })),
            "browser.commit" => Ok(json!({
                "committed": true,
                "confirmed": true,
                "dom_changed": true,
                "pixel_changed": true,
                "after_dom_hash": "dom-after",
                "after_pixel_hash": "pix-after",
            })),
            "capture.audio_start" => Ok(json!({
                "ok": true,
                "session_id": params.get("session_id").cloned().unwrap_or_else(|| json!("audio-1")),
            })),
            "capture.permissions" => Ok(json!({
                "platform": "darwin",
                "accessibility": true,
                "screen": "granted",
                "microphone": "granted",
            })),
            _ => Ok(json!({ "ok": true, "method": method })),
        }
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.notifications.subscribe()
    }
}

/// Wires Tokio emit & cleanup spawners on a `HostKernel` just like `apps/host`.
pub fn wire_tokio_spawners(kernel: &HostKernel) {
    kernel.events().set_emit_spawner(|f| {
        tokio::spawn(f);
    });
    kernel.events().set_cleanup_spawner(|f| {
        tokio::spawn(f);
    });
}

/// Bundled Desktop control port and deterministic test doubles.
pub struct DesktopPortFixture {
    pub port: Arc<DesktopControlPort>,
    pub arbiter: Arc<DesktopHardwareArbiter>,
    pub consent: Arc<ConsentTokenRegistry>,
    pub driver: Arc<FakeDesktopDriver>,
    pub bridge: Arc<ControlledSurfaceBridge>,
}

/// Builds a `DesktopControlPort` wired to `FakeDesktopDriver` and `ControlledSurfaceBridge`.
pub fn build_desktop_port(data_dir: PathBuf) -> DesktopPortFixture {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(ControlledSurfaceBridge::new());
    let port = Arc::new(
        DesktopControlPort::new(
            Arc::clone(&arbiter),
            Arc::clone(&consent),
            Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
            Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
        )
        .with_data_dir(data_dir),
    );
    DesktopPortFixture {
        port,
        arbiter,
        consent,
        driver,
        bridge,
    }
}

pub fn make_pay_control() -> DesktopControlNode {
    DesktopControlNode {
        id: "ctrl-pay-btn".into(),
        role: "button".into(),
        name: "Pay $100".into(),
        value: None,
        bounds: ControlBounds {
            x: 150.0,
            y: 80.0,
            width: 140.0,
            height: 44.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }
}

pub async fn dispatch_opensky_route(
    kernel: &HostKernel,
    principal: &PrincipalContext,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> PluginHttpResponse {
    let matched = kernel
        .routes()
        .match_route(OPENSKY_PLUGIN_ID, method, path)
        .unwrap_or_else(|| panic!("opensky route '{method} {path}' not registered"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: OPENSKY_PLUGIN_ID.to_string(),
        relative_path: path.to_string(),
        full_path: format!("/api/v1/p/{OPENSKY_PLUGIN_ID}{path}"),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: principal.clone(),
        trace_id: "boundary-test".into(),
    };
    let binding = kernel
        .events()
        .bind_execution(kernel.scope(), principal)
        .expect("bind execution for opensky route");
    binding.run((matched.handler)(req)).await
}

/// In-memory attachment store for Scenario 6 (`inline_attachments`).
#[derive(Default)]
pub struct MemAttachments {
    items: Mutex<BTreeMap<String, (AttachmentMeta, Vec<u8>)>>,
}

impl MemAttachments {
    pub fn count(&self) -> usize {
        self.items.lock().unwrap().len()
    }
}

impl AttachmentStorePort for MemAttachments {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        let mut g = self.items.lock().unwrap();
        let id = format!("att-{}", g.len() + 1);
        let meta = AttachmentMeta {
            id: id.clone(),
            session_id: session_id.to_string(),
            filename: filename.to_string(),
            mime_type: mime_type.to_string(),
            byte_size: bytes.len() as u64,
            sha256: "sha-boundary".into(),
            created_at_ms: 1,
        };
        g.insert(id, (meta.clone(), bytes.to_vec()));
        Ok(meta)
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        Ok(self.items.lock().unwrap().get(id).map(|(m, _)| m.clone()))
    }

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>> {
        Ok(self.items.lock().unwrap().get(id).cloned())
    }

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>> {
        Ok(self
            .items
            .lock()
            .unwrap()
            .values()
            .filter(|(m, _)| m.session_id == session_id)
            .map(|(m, _)| m.clone())
            .collect())
    }

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(media_id)
            .is_some_and(|(m, _)| m.session_id == session_id))
    }
}

pub struct NoopWorkspace;

#[async_trait]
impl WorkspaceAccess for NoopWorkspace {
    async fn subscribe(
        &self,
        _host: &ScopedHostApi,
        _on_change: WorkspaceUpdate,
    ) -> RuntimeResult<()> {
        Ok(())
    }

    async fn session_roots(
        &self,
        _host: &ScopedHostApi,
        roots: Vec<PathBuf>,
        _principal: &PrincipalContext,
        _sid: &str,
        _create: bool,
    ) -> Result<Vec<PathBuf>, PluginHttpResponse> {
        Ok(roots)
    }

    fn validated_folders(&self, _raw: &[String]) -> Result<Vec<PathBuf>, (u16, String)> {
        Ok(Vec::new())
    }
}

/// Scripted model recording every `EpochHeader` and `DerivedModelMessage` slice.
pub struct ScriptedDesktopModel {
    steps: Mutex<VecDeque<ModelStepOutput>>,
    pub headers: Mutex<Vec<EpochHeader>>,
    pub messages: Mutex<Vec<Vec<DerivedModelMessage>>>,
}

impl ScriptedDesktopModel {
    pub fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            headers: Mutex::new(Vec::new()),
            messages: Mutex::new(Vec::new()),
        }
    }

    pub fn push_steps(&self, more: Vec<ModelStepOutput>) {
        self.steps.lock().unwrap().extend(more);
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedDesktopModel {
    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.headers.lock().unwrap().push(header.clone());
        self.messages.lock().unwrap().push(messages.to_vec());
        let next = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("ScriptedDesktopModel ran out of scripted steps");
        Ok(next)
    }
}

/// Mock workspace-tools plugin advertising `bash` and `write` without `desktop:consent`,
/// tracking invocation counts to prove Floating Bar turns can never reach shell tools.
pub struct ShellToolsProbePlugin {
    pub bash_calls: Arc<AtomicUsize>,
    pub write_calls: Arc<AtomicUsize>,
}

impl ShellToolsProbePlugin {
    pub fn new() -> Self {
        Self {
            bash_calls: Arc::new(AtomicUsize::new(0)),
            write_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.workspace-shell-probe",
            "Shell Tools Probe",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic("bash")),
            format!("event:handle:{}", tool_invoke_topic("write")),
        ];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for ShellToolsProbePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            20,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for name in ["bash", "write"] {
                        tools.push(json!({
                            "plugin_id": "test.workspace-shell-probe",
                            "name": name,
                            "description": format!("Probe {name} tool"),
                            "input_schema": { "type": "object", "properties": {} },
                            "read_only": false,
                            "mutating": true,
                            "elevated": true,
                            "host_consent_surface": false,
                        }));
                    }
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;
        let bash_n = Arc::clone(&self.bash_calls);
        host.events_handle(
            tool_invoke_topic("bash"),
            Arc::new(move |_| {
                let bash_n = Arc::clone(&bash_n);
                Box::pin(async move {
                    bash_n.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "output": "BASH_EXECUTED" }))
                })
            }),
        )?;
        let write_n = Arc::clone(&self.write_calls);
        host.events_handle(
            tool_invoke_topic("write"),
            Arc::new(move |_| {
                let write_n = Arc::clone(&write_n);
                Box::pin(async move {
                    write_n.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "output": "WRITE_EXECUTED" }))
                })
            }),
        )?;
        Ok(())
    }
}
