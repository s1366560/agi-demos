#![allow(dead_code)]
//! Test-only probe plugins, CUA stdio helper script, and shared assertions
//! for `opensky_desktop_boundary`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_adapters_cua::{CuaCallContext, CuaClient, CuaError, CuaInputMode};
use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_agent_runtime::AgentRuntimePlugin;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedRole, SessionEventPayload, StopReason, ToolCallSpec,
};
use agistack_desktop_control::{
    ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter, DesktopNativeDriver,
    FakeDesktopAction, FakeDesktopDriver, SurfaceBridgeTransport,
};
use agistack_harness::attachments::AttachmentStorePort;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog};
use agistack_opensky_contracts::{OpenskyCommandResponse, OPENSKY_PLUGIN_ID, TOOL_DESKTOP};
use agistack_opensky_plugin::OpenskyPlugin;
use agistack_runtime::{
    DesktopHotkeyBinding, DesktopInputRequest, DesktopLeaseScope, DesktopMouseButton,
    DesktopSurfaceRequest, HostKernel, InMemoryScopedStorage, PluginManifestV2, PluginRuntimeKind,
    PrincipalContext, RuntimeError, RuntimeResult, ScopedDesktopPort, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

use super::{
    build_desktop_port, dispatch_opensky_route, make_pay_control, wire_tokio_spawners,
    ControlledSurfaceBridge, MemAttachments, NoopWorkspace, ScriptedDesktopModel,
    ShellToolsProbePlugin,
};

pub struct CloudDesktopProbePlugin {
    pub captured_api: Arc<Mutex<Option<ScopedHostApi>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for CloudDesktopProbePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.cloud-desktop-probe",
            "Cloud Desktop Probe",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["desktop:surface".into(), "desktop:input".into()];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.captured_api.lock().unwrap() = Some(host.clone());
        Ok(())
    }
}

pub struct ParallelV2ProbePlugin {
    pub inner: OpenskyPlugin,
    pub candidate_bind_denied: Arc<Mutex<Option<bool>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for ParallelV2ProbePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = self.inner.manifest();
        m.version = "0.1.1".into();
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let attempt = host
            .desktop_surface_call(
                &PrincipalContext::local_desktop(),
                DesktopSurfaceRequest::BindHotkeys {
                    bindings: vec![DesktopHotkeyBinding {
                        id: "candidate.illegal".into(),
                        accelerator: "CommandOrControl+Shift+X".into(),
                        description: None,
                    }],
                },
            )
            .await;
        let denied = matches!(attempt, Err(RuntimeError::PermissionDenied { .. }));
        *self.candidate_bind_denied.lock().unwrap() = Some(denied);
        self.inner.activate(host).await
    }
}

pub struct FailingV2OpenskyPlugin;

#[async_trait]
impl ZeroPrivilegePlugin for FailingV2OpenskyPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = OpenskyPlugin::build_manifest();
        m.version = "0.1.1".into();
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let _ = host
            .desktop_surface_call(
                &PrincipalContext::local_desktop(),
                DesktopSurfaceRequest::BindHotkeys {
                    bindings: vec![DesktopHotkeyBinding {
                        id: "failing.v2".into(),
                        accelerator: "CommandOrControl+Shift+Z".into(),
                        description: None,
                    }],
                },
            )
            .await;
        Err(RuntimeError::Other(
            "simulated V2 candidate boot failure".into(),
        ))
    }
}

const CUA_ARBITER_HELPER: &str = r#"
import sys, struct, json, hmac, hashlib, os, time
while True:
    length = sys.stdin.buffer.read(4)
    if not length: break
    req = json.loads(sys.stdin.buffer.read(struct.unpack('<I', length)[0]))
    method, p = req['method'], req['params']
    if method == 'initialize':
        proof = hmac.new(p['secret'].encode(), p['nonce'].encode(), hashlib.sha256).hexdigest()
        res = dict(proof=proof, nonce=p['nonce'], server_api_version=p['client_api_version'])
    elif method == 'begin_session':
        res = dict(input_generation='cua-gen-1', input_mode=p['input_mode'])
    elif method == 'getCapabilities':
        res = dict(accessibility=True, screenRecording=True, systemInput=True)
    elif method == 'click':
        entered = p.get('entered_file')
        gate = p.get('gate_file')
        exited = p.get('exited_file')
        if entered:
            with open(entered, 'w') as f: f.write('entered')
        if gate:
            deadline = time.time() + 5.0
            while not os.path.exists(gate) and time.time() < deadline:
                time.sleep(0.01)
        if exited:
            with open(exited, 'w') as f: f.write('exited')
        res = dict(clicked=True)
    elif method == 'releaseHeldInputs':
        res = dict(released=1)
    elif method == 'end_session':
        res = dict(stopped=True)
    else:
        res = dict(ok=True)
    payload = json.dumps(dict(jsonrpc='2.0', id=req['id'], result=res)).encode()
    sys.stdout.buffer.write(struct.pack('<I', len(payload)) + payload)
    sys.stdout.buffer.flush()
"#;

pub async fn run_cua_and_opensky_coexistence_scenario() {
    let tmp = tempfile::tempdir().unwrap();
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(ControlledSurfaceBridge::new());
    let port = Arc::new(
        DesktopControlPort::new(
            Arc::clone(&arbiter),
            Arc::new(ConsentTokenRegistry::new()),
            Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
            Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
        )
        .with_data_dir(tmp.path().to_path_buf()),
    );

    let cua = Arc::new(
        CuaClient::builder()
            .helper_path("python3")
            .helper_args(["-c", CUA_ARBITER_HELPER])
            .hardware_arbiter(Arc::clone(&arbiter))
            .request_timeout(Duration::from_secs(5))
            .build(),
    );

    let ctx = CuaCallContext {
        user_id: "u1".into(),
        tenant_id: "default".into(),
        project_id: "p1".into(),
        device_id: "d1".into(),
        conversation_id: "c1".into(),
        run_id: "r1".into(),
        session_id: "cua-coexist-1".into(),
        input_mode: CuaInputMode::Foreground,
    };

    let caps = cua
        .request_in_session(&ctx, "getCapabilities", json!({}))
        .await
        .expect("warm up CUA helper");
    assert_eq!(caps["systemInput"], true);

    // 1. Strict non-interleaving under shared physical input mutex.
    //    CUA writes `exited_1` strictly BEFORE writing its JSON-RPC response
    //    (while still holding the shared physical input mutex), so checking
    //    `exited_1.exists()` inside OpenSky's `on_input_hook` proves strict
    //    serialization with zero post-unlock scheduling race.
    let entered_1 = tmp.path().join("cua_entered_1");
    let gate_1 = tmp.path().join("cua_gate_1");
    let exited_1 = tmp.path().join("cua_exited_1");
    let trace = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let trace_hook = Arc::clone(&trace);
    let exited_hook = exited_1.clone();
    driver.set_on_input_hook(Some(Arc::new(move |action, _| {
        if matches!(action, FakeDesktopAction::MouseClick { .. }) {
            assert!(
                exited_hook.exists(),
                "OpenSky click must never execute until CUA click completes under shared arbiter"
            );
            trace_hook.lock().unwrap().push("opensky_click");
        }
    })));

    let cua_1 = Arc::clone(&cua);
    let ctx_1 = ctx.clone();
    let e1_str = entered_1.to_string_lossy().into_owned();
    let g1_str = gate_1.to_string_lossy().into_owned();
    let x1_str = exited_1.to_string_lossy().into_owned();
    let cua_task = tokio::spawn(async move {
        cua_1
            .request_in_session(
                &ctx_1,
                "click",
                json!({
                    "entered_file": e1_str,
                    "gate_file": g1_str,
                    "exited_file": x1_str,
                }),
            )
            .await
    });

    let deadline_1 = tokio::time::Instant::now() + Duration::from_secs(3);
    while !entered_1.exists() {
        assert!(
            tokio::time::Instant::now() < deadline_1,
            "CUA click did not enter"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let opensky_port = Arc::clone(&port);
    let opensky_task = tokio::spawn(async move {
        opensky_port
            .input_call(
                &PrincipalContext::local_desktop(),
                DesktopLeaseScope {
                    plugin_id: OPENSKY_PLUGIN_ID.into(),
                    generation: 1,
                    lease_id: "agistack.opensky:1:0".into(),
                },
                DesktopInputRequest::Click {
                    x: 200.0,
                    y: 200.0,
                    button: DesktopMouseButton::Left,
                    clicks: 1,
                    modifiers: vec![],
                    takeover_threshold_px: None,
                },
            )
            .await
    });

    let lease_1_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !arbiter
        .active_leases_for(OPENSKY_PLUGIN_ID)
        .iter()
        .any(|s| s.lease_id == "agistack.opensky:1:0")
    {
        assert!(
            tokio::time::Instant::now() < lease_1_deadline,
            "OpenSky input task did not enter execute_input_call"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(!exited_1.exists());
    assert!(
        trace.lock().unwrap().is_empty(),
        "OpenSky physical input MUST NOT interleave while CUA holds shared arbiter"
    );

    std::fs::write(&gate_1, "go").unwrap();
    let cua_res = cua_task.await.unwrap().expect("CUA click succeeds");
    assert_eq!(cua_res["clicked"], true);
    let opensky_res = opensky_task
        .await
        .unwrap()
        .expect("OpenSky input call succeeds");
    assert!(opensky_res.ok);
    assert!(exited_1.exists());
    assert_eq!(
        *trace.lock().unwrap(),
        vec!["opensky_click"],
        "OpenSky physical click must run strictly after CUA click exits the shared arbiter"
    );

    // 2. Shared DesktopEpoch abort propagation across BOTH CuaClient and DesktopControlPort.
    driver.set_on_input_hook(None);
    driver.clear_actions();
    let entered_2 = tmp.path().join("cua_entered_2");
    let gate_2 = tmp.path().join("cua_gate_2");
    let e2_str = entered_2.to_string_lossy().into_owned();
    let g2_str = gate_2.to_string_lossy().into_owned();

    let cua_2 = Arc::clone(&cua);
    let ctx_2 = ctx.clone();
    let cua_aborted_task = tokio::spawn(async move {
        cua_2
            .request_in_session(
                &ctx_2,
                "click",
                json!({ "entered_file": e2_str, "gate_file": g2_str }),
            )
            .await
    });

    let deadline_2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while !entered_2.exists() {
        assert!(
            tokio::time::Instant::now() < deadline_2,
            "second CUA click did not enter"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let opensky_port_2 = Arc::clone(&port);
    let opensky_queued_task = tokio::spawn(async move {
        opensky_port_2
            .input_call(
                &PrincipalContext::local_desktop(),
                DesktopLeaseScope {
                    plugin_id: OPENSKY_PLUGIN_ID.into(),
                    generation: 1,
                    lease_id: "agistack.opensky:1:1".into(),
                },
                DesktopInputRequest::TypeText {
                    text: "must-abort-before-typing".into(),
                },
            )
            .await
    });

    let lease_2_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !arbiter
        .active_leases_for(OPENSKY_PLUGIN_ID)
        .iter()
        .any(|s| s.lease_id == "agistack.opensky:1:1")
    {
        assert!(
            tokio::time::Instant::now() < lease_2_deadline,
            "queued OpenSky task did not enter execute_input_call before epoch bump"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    let bumped = arbiter.bump_epoch();
    assert_eq!(cua.current_desktop_epoch(), Some(bumped));

    let cua_abort = tokio::time::timeout(Duration::from_secs(3), cua_aborted_task)
        .await
        .expect("CUA must abort immediately on shared epoch bump")
        .unwrap();
    assert!(
        matches!(
            cua_abort,
            Err(CuaError::Request { ref kind, .. }) if kind == "user_stopped_session"
        ),
        "expected user_stopped_session from CuaClient, got: {cua_abort:?}"
    );

    let opensky_abort = tokio::time::timeout(Duration::from_secs(3), opensky_queued_task)
        .await
        .expect("queued OpenSky waiter must abort immediately on shared epoch bump")
        .unwrap()
        .unwrap();
    assert!(!opensky_abort.ok);
    assert_eq!(
        opensky_abort.error.as_deref(),
        Some("aborted_by_epoch_bump")
    );
    assert!(
        !driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::TypeText { .. })),
        "aborted OpenSky waiter must never dispatch TypeText"
    );

    let _ = std::fs::write(&gate_2, "cleanup");
    cua.shutdown().await;
}

pub async fn run_floating_bar_agent_runtime_scenario() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("desktop");
    wire_tokio_spawners(&kernel);
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));

    let super::DesktopPortFixture {
        port,
        driver,
        bridge,
        ..
    } = build_desktop_port(tmp.path().to_path_buf());
    driver.set_controls(vec![make_pay_control()]);
    kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

    let sessions = Arc::new(InMemorySessionPersistence::new());
    let attachments = Arc::new(MemAttachments::default());
    let model = Arc::new(ScriptedDesktopModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![
                ToolCallSpec {
                    call_id: "call-shell-blocked".into(),
                    name: "bash".into(),
                    raw_arguments: json!({ "command": "echo forbidden" }).to_string(),
                },
                ToolCallSpec {
                    call_id: "call-desktop-pay".into(),
                    name: TOOL_DESKTOP.into(),
                    raw_arguments: json!({
                        "actions": [{
                            "action": "click",
                            "effect": "Click Pay $100",
                            "x": 115.0,
                            "y": 95.0,
                        }]
                    })
                    .to_string(),
                },
            ],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Paid via desktop tool only.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        sessions,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_attachments(Arc::clone(&attachments) as Arc<dyn AttachmentStorePort>)
    .with_event_bus(kernel.events().clone())
    .with_presets(Arc::new(PresetCatalog::builtin_default()))
    .into_arc();

    let shell_probe = Arc::new(ShellToolsProbePlugin::new());
    kernel
        .mount_plugin(
            Arc::clone(&shell_probe) as Arc<dyn ZeroPrivilegePlugin>,
            None,
            None,
        )
        .await
        .unwrap();

    let mut opensky_grants = OpenskyPlugin::build_manifest().permissions.required.clone();
    opensky_grants.push("event:request:agent.command.send_message".into());
    opensky_grants.push("event:request:agent.command.cancel".into());
    kernel
        .mount_plugin(Arc::new(OpenskyPlugin::new()), None, Some(opensky_grants))
        .await
        .unwrap();

    kernel
        .mount_plugin(
            Arc::new(AgentRuntimePlugin::new(
                Arc::clone(&harness),
                "workspace_write".into(),
                Arc::new(NoopWorkspace),
            )),
            None,
            None,
        )
        .await
        .unwrap();

    let principal = PrincipalContext::local_desktop();
    let session_id = "opensky-boundary-sess";

    // Turn 1: Floating Bar AI turn under WorkspaceWrite.
    let turn1_resp = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({
            "text": "Please pay the invoice visible on screen",
            "session_id": session_id,
        })),
    )
    .await;
    assert_eq!(
        turn1_resp.status,
        200,
        "turn 1 failed: {}",
        String::from_utf8_lossy(turn1_resp.body_bytes())
    );
    let cmd1: OpenskyCommandResponse = serde_json::from_slice(turn1_resp.body_bytes()).unwrap();
    assert!(!cmd1.handled_locally);
    assert_eq!(cmd1.status, "completed");
    assert_eq!(cmd1.message, "Paid via desktop tool only.");

    let headers = model.headers.lock().unwrap().clone();
    assert_eq!(headers[0].tool_names, vec![TOOL_DESKTOP.to_string()]);
    assert!(
        attachments.count() >= 1,
        "inline screenshot attachment must be persisted"
    );
    let has_image_ref = model.messages.lock().unwrap()[0].iter().any(|m| {
        m.role == DerivedRole::User
            && m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::ImageRef { .. }))
    });
    assert!(
        has_image_ref,
        "user turn must carry inline screenshot ImageRef"
    );

    assert_eq!(
        shell_probe
            .bash_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        shell_probe
            .write_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(
        harness.list_pending_approvals(session_id).is_empty(),
        "WorkspaceWrite must NOT stage a duplicate chat approval for host_consent_surface tool"
    );
    assert_eq!(
        bridge.calls_matching("consent.request").len(),
        1,
        "Host Approval Window must handle risky desktop consent exactly once"
    );
    assert!(
        driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "desktop click must execute after Host Approval Window approval"
    );

    let events_t1 = harness
        .load_events_range(session_id, 0, None)
        .await
        .unwrap();
    let bash_result = events_t1
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::ToolResult {
                call_id, is_error, ..
            } if call_id == "call-shell-blocked" => Some(*is_error),
            _ => None,
        })
        .expect("expected ToolResult for blocked bash call");
    assert!(
        bash_result,
        "blocked bash tool call must record is_error=true"
    );

    let desktop_result = events_t1
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::ToolResult {
                call_id, is_error, ..
            } if call_id == "call-desktop-pay" => Some(*is_error),
            _ => None,
        })
        .expect("expected ToolResult for desktop call");
    assert!(
        !desktop_result,
        "approved desktop call must record is_error=false"
    );

    // Turn 2: Switch to ReadOnly -> mutating `desktop` call MUST be denied fail-closed.
    harness.set_permission_preset(PermissionPreset::ReadOnly);
    driver.clear_actions();
    let consents_before_ro = bridge.calls_matching("consent.request").len();

    model.push_steps(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "call-desktop-readonly".into(),
                name: TOOL_DESKTOP.into(),
                raw_arguments: json!({
                    "actions": [{
                        "action": "click",
                        "effect": "Click Pay $100 under ReadOnly",
                        "x": 115.0,
                        "y": 95.0,
                    }]
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Desktop mutation blocked by read_only preset.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]);

    let turn2_resp = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({
            "text": "Click the pay button again",
            "session_id": session_id,
        })),
    )
    .await;
    assert_eq!(turn2_resp.status, 200);
    assert_eq!(
        bridge.calls_matching("consent.request").len(),
        consents_before_ro,
        "ReadOnly must deny mutating desktop calls BEFORE reaching Host Approval Window"
    );
    assert!(
        !driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "ReadOnly must block all physical desktop mutations"
    );

    let events_t2 = harness
        .load_events_range(session_id, 0, None)
        .await
        .unwrap();
    let (ro_is_error, ro_text) = events_t2
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::ToolResult {
                call_id,
                is_error,
                content,
                ..
            } if call_id == "call-desktop-readonly" => {
                let txt = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                Some((*is_error, txt))
            }
            _ => None,
        })
        .expect("expected ToolResult for ReadOnly desktop denial");
    assert!(
        ro_is_error,
        "ReadOnly desktop denial must record is_error=true"
    );
    assert!(
        ro_text.contains("PERMISSION_READ_ONLY") || ro_text.contains("read_only"),
        "expected PERMISSION_READ_ONLY denial reason, got: {ro_text}"
    );
}
