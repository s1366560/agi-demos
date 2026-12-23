#![cfg(feature = "in-host")]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_SEND,
};
use agistack_desktop_control::{
    CapturedFrame, ConsentTokenRegistry, ControlBounds, DesktopControlNode, DesktopControlPort,
    DesktopHardwareArbiter, DesktopNativeDriver, FakeDesktopDriver, FakeSurfaceBridge,
    SurfaceBridgeTransport,
};
use agistack_opensky_contracts::{DesktopActionDto, OPENSKY_PLUGIN_ID, TOOL_DESKTOP};
use agistack_opensky_plugin::{OpenskyFactory, OpenskyImageStore};
use agistack_runtime::{
    EventEnvelope, HostKernel, InMemoryScopedStorage, PluginFactory, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeResult,
    ScopedDesktopPort, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::{json, Value};

pub struct TempDataDirGuard(std::path::PathBuf);

impl TempDataDirGuard {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("agistack-opensky-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create opensky test data_dir");
        Self(dir)
    }
}

impl Drop for TempDataDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Harness {
    pub kernel: HostKernel,
    pub driver: Arc<FakeDesktopDriver>,
    pub bridge: Arc<FakeSurfaceBridge>,
    pub arbiter: Arc<DesktopHardwareArbiter>,
    _data_dir: TempDataDirGuard,
}

pub fn solid_png_frame(r: u8, g: u8, b: u8) -> CapturedFrame {
    let mut img = RgbaImage::new(64, 64);
    for (_, _, px) in img.enumerate_pixels_mut() {
        *px = Rgba([r, g, b, 255]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    CapturedFrame {
        mime_type: "image/png".into(),
        width: 64,
        height: 64,
        data_base64: BASE64_STANDARD.encode(buf.into_inner()),
        display_id: Some("display-1".into()),
        window_id: Some("win-1".into()),
    }
}

pub fn make_control(id: &str, role: &str, name: &str, x: f64, y: f64) -> DesktopControlNode {
    DesktopControlNode {
        id: id.into(),
        role: role.into(),
        name: name.into(),
        value: None,
        bounds: ControlBounds {
            x,
            y,
            width: 120.0,
            height: 36.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }
}

pub fn memory_image_store() -> OpenskyImageStore {
    let counter = Arc::new(AtomicUsize::new(0));
    Arc::new(move |session_id: &str, mime: &str, bytes: &[u8]| {
        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
        let ext = if mime == "image/jpeg" { "jpg" } else { "png" };
        Ok(format!(
            "mem://opensky/{session_id}/frame-{n}-{}.{ext}",
            bytes.len()
        ))
    })
}

pub async fn setup_opensky(initial_config: Option<Value>, extra_grants: &[&str]) -> Harness {
    setup_opensky_with_options(initial_config, extra_grants, Some(memory_image_store())).await
}

pub async fn setup_opensky_with_options(
    initial_config: Option<Value>,
    extra_grants: &[&str],
    image_store: Option<OpenskyImageStore>,
) -> Harness {
    let data_dir = TempDataDirGuard::new();
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let port = Arc::new(
        DesktopControlPort::new(
            Arc::clone(&arbiter),
            consent,
            Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
            Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
        )
        .with_data_dir(data_dir.0.clone()),
    );
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let factory = OpenskyFactory::new().with_image_store(image_store);
    let plugin = factory.build();
    let mut grants: Vec<String> = plugin.manifest().permissions.required.clone();
    for g in extra_grants {
        grants.push((*g).to_string());
    }
    kernel
        .mount_plugin(plugin, initial_config, Some(grants))
        .await
        .expect("mount agistack.opensky");

    Harness {
        kernel,
        driver,
        bridge,
        arbiter,
        _data_dir: data_dir,
    }
}

pub async fn call_route(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> PluginHttpResponse {
    call_route_as(
        kernel,
        &PrincipalContext::local_desktop(),
        method,
        path,
        body,
    )
    .await
}

pub async fn call_route_as(
    kernel: &HostKernel,
    principal: &PrincipalContext,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> PluginHttpResponse {
    let matched = kernel
        .routes()
        .match_route(OPENSKY_PLUGIN_ID, method, path)
        .unwrap_or_else(|| panic!("route '{method} {path}' not registered"));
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
        trace_id: "test-trace".into(),
    };
    (matched.handler)(req).await
}

pub fn parse_json<T: serde::de::DeserializeOwned>(resp: &PluginHttpResponse) -> T {
    let bytes = resp.body_bytes();
    serde_json::from_slice(bytes).unwrap_or_else(|e| {
        panic!(
            "failed to decode JSON (status {}): {e}; body={}",
            resp.status,
            String::from_utf8_lossy(bytes)
        )
    })
}

pub async fn invoke_desktop_tool(
    kernel: &HostKernel,
    actions: Vec<DesktopActionDto>,
) -> RuntimeResult<Value> {
    invoke_desktop_tool_with_args(
        kernel,
        &PrincipalContext::local_desktop(),
        "opensky-test-session",
        json!({ "actions": actions }),
    )
    .await
}

pub async fn invoke_desktop_tool_with_args(
    kernel: &HostKernel,
    principal: &PrincipalContext,
    session_id: &str,
    arguments: Value,
) -> RuntimeResult<Value> {
    let env = EventEnvelope::new(
        tool_invoke_topic(TOOL_DESKTOP),
        AGENT_RUNTIME_PLUGIN_ID,
        principal,
        json!({
            "session_id": session_id,
            "arguments": arguments,
        }),
    );
    kernel.events().request(env).await
}

pub fn make_action(action: &str, effect: &str) -> DesktopActionDto {
    DesktopActionDto {
        action: action.into(),
        effect: effect.into(),
        x: None,
        y: None,
        to_x: None,
        to_y: None,
        w: None,
        h: None,
        dx: None,
        dy: None,
        text: None,
        control_ref: None,
        duration_ms: None,
    }
}

pub struct MockAgentRuntime {
    pub recorded_sends: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for MockAgentRuntime {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            AGENT_RUNTIME_PLUGIN_ID,
            "Mock Agent Runtime",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides = vec!["capability:agent-runtime".into()];
        m.permissions.required = vec![format!("event:handle:{TOPIC_AGENT_CMD_SEND}")];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let sends = Arc::clone(&self.recorded_sends);
        host.events_handle(
            TOPIC_AGENT_CMD_SEND,
            Arc::new(move |env| {
                let sends = Arc::clone(&sends);
                Box::pin(async move {
                    sends.lock().unwrap().push(env.payload.clone());
                    Ok(json!({
                        "session_id": env.payload["session_id"],
                        "turn": 1,
                        "steps_executed": 1,
                        "reason": "completed",
                        "final_text": "Q4 revenue summary completed via desktop tool.",
                    }))
                })
            }),
        )?;
        Ok(())
    }
}
