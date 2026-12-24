//! Executable architectural boundary snapshot suite for `agistack.opensky`
//! and Host desktop primitives. Covers all 6 pinned Review Focus scenarios:
//!
//! 1. `cloud_profile_rejects_opensky_and_has_no_desktop_port`
//! 2. `parallel_v1_to_v2_upgrade_drains_open_approval_and_hands_off_singletons`
//! 3. `failed_v2_candidate_leaves_v1_hotkeys_and_surfaces_intact`
//! 4. `disable_or_revoke_capability_bumps_epoch_and_destroys_all_surfaces`
//! 5. `cua_and_opensky_coexist_under_shared_arbiter_without_interleaving`
//! 6. `floating_bar_turn_through_agent_runtime_blocks_shell_tools_and_avoids_double_approval`

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_agent_runtime_contracts::tool_invoke_topic;
use agistack_desktop_control::FakeDesktopAction;
use agistack_opensky_contracts::{OPENSKY_PLUGIN_ID, TOOL_DESKTOP};
use agistack_opensky_plugin::{OpenskyFactory, OpenskyPlugin};
use agistack_plugins::{CompatibilityState, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    DesktopAudioOpenRequest, DesktopInputRequest, DesktopLeaseScope, DesktopSurfaceRequest,
    EventEnvelope, HostKernel, InMemoryScopedStorage, PrincipalContext, RuntimeError,
    ScopedDesktopPort,
};
use serde_json::{json, Value};

mod opensky_boundary_support;
use opensky_boundary_support::plugins::{
    run_cua_and_opensky_coexistence_scenario, run_floating_bar_agent_runtime_scenario,
    CloudDesktopProbePlugin, FailingV2OpenskyPlugin, ParallelV2ProbePlugin,
};
use opensky_boundary_support::{
    build_desktop_port, dispatch_opensky_route, make_pay_control, wire_tokio_spawners,
    DesktopPortFixture,
};

// ---------------------------------------------------------------------------
// Scenario 1: Cloud profile rejects agistack.opensky and has no DesktopPort
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cloud_profile_rejects_opensky_and_has_no_desktop_port() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("cloud");
    wire_tokio_spawners(&kernel);

    assert!(
        kernel.desktop_port().is_none(),
        "Cloud profile HostKernel must leave desktop_port() as None"
    );

    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("cloud", tmp.path(), kernel.clone(), ptc);
    pm.register_native_plugin(Arc::new(OpenskyFactory::new()));

    // Platform compatibility check must reject `platforms = ["desktop"]` on `cloud`.
    let err = pm
        .toggle_plugin(OPENSKY_PLUGIN_ID, true, false)
        .await
        .expect_err("agistack.opensky activation MUST be rejected on Cloud profile");
    assert!(
        err.contains("incompatible") && err.contains("desktop") && err.contains("cloud"),
        "expected platform compatibility rejection mentioning desktop/cloud, got: {err}"
    );
    assert!(
        !kernel
            .context()
            .plugin_registry()
            .is_active(OPENSKY_PLUGIN_ID),
        "agistack.opensky must never become active on Cloud"
    );

    let listed = pm.list_plugins().await;
    let opensky_row = listed
        .iter()
        .find(|row| row.id == OPENSKY_PLUGIN_ID)
        .expect("opensky should be visible in plugin catalog");
    assert_eq!(
        opensky_row.compatibility.state,
        CompatibilityState::Incompatible
    );
    assert!(!opensky_row.enabled);

    // Even if a plugin on Cloud holds desktop:* grants, desktop calls fail closed.
    let api_slot = Arc::new(Mutex::new(None));
    kernel
        .mount_plugin(
            Arc::new(CloudDesktopProbePlugin {
                captured_api: Arc::clone(&api_slot),
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let api = api_slot.lock().unwrap().take().unwrap();
    let principal = PrincipalContext::local_desktop();
    let surf_err = api
        .desktop_surface_call(&principal, DesktopSurfaceRequest::QueryState)
        .await
        .expect_err("desktop_surface_call must fail closed when desktop_port is None");
    assert!(matches!(surf_err, RuntimeError::Other(_)));
    let input_err = api
        .desktop_input_call(
            &principal,
            DesktopInputRequest::TypeText {
                text: "nope".into(),
            },
        )
        .await
        .expect_err("desktop_input_call must fail closed when desktop_port is None");
    assert!(matches!(input_err, RuntimeError::Other(_)));
}

// ---------------------------------------------------------------------------
// Scenario 2: Parallel V1 -> V2 upgrade drains open Approval Window & hands
//             off singleton hotkeys/Tray cleanly without touching them during
//             candidate preparation
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_v1_to_v2_upgrade_drains_open_approval_and_hands_off_singletons() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("desktop");
    wire_tokio_spawners(&kernel);
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));

    let DesktopPortFixture {
        port,
        arbiter,
        consent,
        driver,
        bridge,
    } = build_desktop_port(tmp.path().to_path_buf());
    driver.set_controls(vec![make_pay_control()]);
    kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

    // 1. Mount V1 and verify singleton hotkeys & Tray bound under generation G1.
    kernel
        .mount_plugin(Arc::new(OpenskyPlugin::new()), None, None)
        .await
        .unwrap();
    let v1_hotkey = bridge
        .calls_matching("surface.bind_hotkeys")
        .into_iter()
        .next()
        .expect("V1 must bind hotkeys on publish");
    let g1 = v1_hotkey.scope.expect("V1 hotkey scope").generation;
    assert_eq!(
        bridge
            .calls_matching("surface.set_tray_status")
            .last()
            .and_then(|c| c.scope.as_ref())
            .map(|s| s.generation),
        Some(g1)
    );

    // 2. Open an in-flight Approval Window on V1 inside a bound execution.
    let (consent_tx, consent_entered) = bridge.arm_consent_gate();
    let principal = PrincipalContext::local_desktop();
    let v1_binding = kernel
        .events()
        .bind_execution(kernel.scope(), &principal)
        .unwrap();
    let v1_kernel = kernel.clone();
    let v1_principal = principal.clone();
    let v1_task = tokio::spawn(async move {
        let env = EventEnvelope::new(
            tool_invoke_topic(TOOL_DESKTOP),
            "agistack.agent-runtime",
            &v1_principal,
            json!({
                "session_id": "v1-drain-session",
                "arguments": {
                    "actions": [{
                        "action": "click",
                        "effect": "Click Pay $100 button",
                        "x": 115.0,
                        "y": 95.0,
                    }]
                }
            }),
        );
        v1_binding.run(v1_kernel.events().request(env)).await
    });

    tokio::time::timeout(Duration::from_secs(3), consent_entered)
        .await
        .expect("V1 risky click must open Host Approval Window")
        .expect("consent entry channel must signal");
    assert!(
        consent.audio_muted(),
        "Host audio mute lock must be engaged while Approval Window is open"
    );
    let consent_call = bridge
        .calls_matching("consent.request")
        .pop()
        .expect("consent.request call recorded");
    assert_eq!(consent_call.scope.as_ref().map(|s| s.generation), Some(g1));

    // 3. Stage V2 as a parallel candidate while V1's Approval Window is still open.
    let epoch_before = arbiter.current_epoch();
    let hotkeys_before = bridge.calls_matching("surface.bind_hotkeys").len();
    let trays_before = bridge.calls_matching("surface.set_tray_status").len();

    let candidate_bind_denied = Arc::new(Mutex::new(None));
    let v2_plugin = Arc::new(ParallelV2ProbePlugin {
        inner: OpenskyPlugin::new(),
        candidate_bind_denied: Arc::clone(&candidate_bind_denied),
    });

    let batch = kernel
        .defer_lifecycle([OPENSKY_PLUGIN_ID].into_iter())
        .unwrap();
    batch.preserve_executions(OPENSKY_PLUGIN_ID).unwrap();
    batch
        .view()
        .run(async {
            kernel
                .unload_plugin(OPENSKY_PLUGIN_ID, false)
                .await
                .unwrap();
            kernel.mount_plugin(v2_plugin, None, None).await.unwrap();
        })
        .await;

    // Candidate preparation MUST reject mutating surface calls and touch ZERO hotkeys/Tray.
    assert_eq!(
        *candidate_bind_denied.lock().unwrap(),
        Some(true),
        "V2 candidate BindHotkeys attempt must fail closed before publish"
    );
    assert_eq!(
        bridge.calls_matching("surface.bind_hotkeys").len(),
        hotkeys_before,
        "V2 must touch ZERO hotkeys during candidate preparation"
    );
    assert_eq!(
        bridge.calls_matching("surface.set_tray_status").len(),
        trays_before,
        "V2 must touch ZERO Tray state during candidate preparation"
    );

    // 4. Publish V2: V2 claims singletons under G2 while V1 stays draining on G1.
    batch.commit().await;

    let hotkey_calls = bridge.calls_matching("surface.bind_hotkeys");
    assert_eq!(hotkey_calls.len(), hotkeys_before + 1);
    let g2 = hotkey_calls
        .last()
        .and_then(|c| c.scope.as_ref())
        .map(|s| s.generation)
        .expect("V2 hotkey scope");
    assert!(g2 > g1, "V2 generation ({g2}) must exceed V1 ({g1})");
    assert_eq!(
        bridge
            .calls_matching("surface.set_tray_status")
            .last()
            .and_then(|c| c.scope.as_ref())
            .map(|s| s.generation),
        Some(g2)
    );
    assert_eq!(
        arbiter.current_epoch(),
        epoch_before,
        "parallel cutover must NOT bump DesktopEpoch or cancel V1's Approval Window"
    );
    assert!(bridge.calls_matching("consent.cancel").is_empty());
    assert!(
        bridge.calls_matching("lease.release_generation").is_empty(),
        "V1 generation must NOT be released while its Approval Window is still draining"
    );

    // New commands after publication route to V2 under G2.
    let v2_leases_before = arbiter
        .active_leases_for(OPENSKY_PLUGIN_ID)
        .iter()
        .filter(|s| s.generation == g2)
        .count();
    let v2_cmd = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({ "text": "/scroll 600" })),
    )
    .await;
    assert_eq!(v2_cmd.status, 200);
    assert!(
        driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseScroll { .. })),
        "post-publish scroll command must execute MouseScroll through V2"
    );
    let v2_leases_after = arbiter
        .active_leases_for(OPENSKY_PLUGIN_ID)
        .iter()
        .filter(|s| s.generation == g2)
        .count();
    assert!(
        v2_leases_after > v2_leases_before,
        "new post-publish command must register a lease under V2 generation ({v2_leases_after} > {v2_leases_before})"
    );

    // 5. Resolve V1's open Approval Window -> V1 finishes click under G1 and reclaims G1 leases.
    consent_tx.send(json!({ "approved": true })).unwrap();
    let v1_result = tokio::time::timeout(Duration::from_secs(3), v1_task)
        .await
        .expect("V1 draining task should finish")
        .unwrap()
        .expect("V1 desktop tool invocation should succeed after physical approval");
    let v1_out: Value = serde_json::from_str(v1_result["output"].as_str().unwrap()).unwrap();
    assert_eq!(v1_out["ok"], true);
    assert!(
        driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "V1 must complete its approved click under its original lease"
    );

    // Wait for Retired::drop async cleanup task to release G1 cleanly.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let released_g1 = bridge
            .calls_matching("lease.release_generation")
            .iter()
            .any(|c| {
                c.params.get("plugin_id").and_then(Value::as_str) == Some(OPENSKY_PLUGIN_ID)
                    && c.params.get("generation").and_then(Value::as_u64) == Some(g1)
            });
        if released_g1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected V1 generation {g1} to be released after leases drained"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let remaining = arbiter.active_leases_for(OPENSKY_PLUGIN_ID);
    assert!(
        remaining.iter().all(|s| s.generation == g2),
        "V1 leases must hit 0 after drain while V2 stays intact, got: {remaining:?}"
    );
}

// ---------------------------------------------------------------------------
// Scenario 3: Failed V2 candidate leaves V1 hotkeys, Tray, bar, and live
//             commands completely intact
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_v2_candidate_leaves_v1_hotkeys_and_surfaces_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("desktop");
    wire_tokio_spawners(&kernel);
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));

    let DesktopPortFixture {
        port,
        arbiter,
        driver,
        bridge,
        ..
    } = build_desktop_port(tmp.path().to_path_buf());
    kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

    kernel
        .mount_plugin(Arc::new(OpenskyPlugin::new()), None, None)
        .await
        .unwrap();
    let g1 = bridge
        .calls_matching("surface.bind_hotkeys")
        .last()
        .and_then(|c| c.scope.as_ref())
        .map(|s| s.generation)
        .expect("V1 bound hotkeys");

    let principal = PrincipalContext::local_desktop();
    let g1_scope = DesktopLeaseScope {
        plugin_id: OPENSKY_PLUGIN_ID.into(),
        generation: g1,
        lease_id: format!("{OPENSKY_PLUGIN_ID}:{g1}:bar"),
    };
    port.surface_call(
        &principal,
        g1_scope,
        DesktopSurfaceRequest::OpenFloatingBar {
            route: Some("#/surface/agistack.opensky/opensky-bar".into()),
            width: Some(640),
            height: Some(84),
            payload: None,
        },
    )
    .await
    .unwrap();

    let epoch_before = arbiter.current_epoch();
    let hotkeys_before = bridge.calls_matching("surface.bind_hotkeys").len();
    let trays_before = bridge.calls_matching("surface.set_tray_status").len();

    let batch = kernel
        .defer_lifecycle([OPENSKY_PLUGIN_ID].into_iter())
        .unwrap();
    batch.preserve_executions(OPENSKY_PLUGIN_ID).unwrap();
    let stage_res = batch
        .view()
        .run(async {
            kernel.unload_plugin(OPENSKY_PLUGIN_ID, false).await?;
            kernel
                .mount_plugin(Arc::new(FailingV2OpenskyPlugin), None, None)
                .await
        })
        .await;
    assert!(
        stage_res.is_err(),
        "failing V2 candidate must fail activation"
    );
    batch.rollback().await;

    assert_eq!(
        bridge.calls_matching("surface.bind_hotkeys").len(),
        hotkeys_before
    );
    assert_eq!(
        bridge.calls_matching("surface.set_tray_status").len(),
        trays_before
    );
    assert!(bridge.calls_matching("lease.release_generation").is_empty());
    assert!(bridge.calls_matching("lease.revoke_plugin").is_empty());
    assert_eq!(arbiter.current_epoch(), epoch_before);
    assert!(kernel
        .context()
        .plugin_registry()
        .is_active(OPENSKY_PLUGIN_ID));

    let status_resp = dispatch_opensky_route(&kernel, &principal, "GET", "/status", None).await;
    assert_eq!(status_resp.status, 200);
    let scroll_resp = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({ "text": "/scroll 600" })),
    )
    .await;
    assert_eq!(scroll_resp.status, 200);
    assert!(
        driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseScroll { .. })),
        "V1 live commands must remain functional after V2 rollback"
    );
}

// ---------------------------------------------------------------------------
// Scenario 4: Disabling agistack.opensky OR revoking a desktop capability
//             bumps DesktopEpoch, tears down all surfaces/leases, and
//             releases held inputs
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disable_or_revoke_capability_bumps_epoch_and_destroys_all_surfaces() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("desktop");
    wire_tokio_spawners(&kernel);
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));

    let DesktopPortFixture {
        port,
        arbiter,
        driver,
        bridge,
        ..
    } = build_desktop_port(tmp.path().to_path_buf());
    kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("desktop", tmp.path(), kernel.clone(), ptc);
    pm.register_native_plugin(Arc::new(OpenskyFactory::new()));
    pm.bootstrap_all(&[OPENSKY_PLUGIN_ID.into()]).await;

    let principal = PrincipalContext::local_desktop();
    let g1 = bridge
        .calls_matching("surface.bind_hotkeys")
        .last()
        .and_then(|c| c.scope.as_ref())
        .map(|s| s.generation)
        .expect("opensky bound hotkeys on bootstrap");

    // 4a. Acquire Floating Bar, Overlay, Browser, Audio, held modifier, and open Approval Window.
    let scope_g1 = DesktopLeaseScope {
        plugin_id: OPENSKY_PLUGIN_ID.into(),
        generation: g1,
        lease_id: format!("{OPENSKY_PLUGIN_ID}:{g1}:surface"),
    };
    port.surface_call(
        &principal,
        scope_g1.clone(),
        DesktopSurfaceRequest::OpenFloatingBar {
            route: Some("#/surface/agistack.opensky/opensky-bar".into()),
            width: Some(640),
            height: Some(84),
            payload: None,
        },
    )
    .await
    .unwrap();
    port.surface_call(
        &principal,
        scope_g1.clone(),
        DesktopSurfaceRequest::OverlayMark {
            mark_id: Some("badge-1".into()),
            x: 100.0,
            y: 100.0,
            width: Some(40.0),
            height: Some(40.0),
            label: Some("1".into()),
            duration_ms: Some(10_000),
        },
    )
    .await
    .unwrap();
    let mut audio_stream = port
        .open_audio_stream(
            &principal,
            scope_g1,
            DesktopAudioOpenRequest {
                sample_rate_hz: 16_000,
                channels: 1,
                frame_ms: 20,
            },
        )
        .await
        .unwrap();
    driver.hold_modifier("Shift");

    let open_browser = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({ "text": "/browser open https://example.com" })),
    )
    .await;
    assert_eq!(open_browser.status, 200);

    let (_consent_tx_a, consent_entered_a) = bridge.arm_consent_gate();
    let k_a = kernel.clone();
    let p_a = principal.clone();
    let pending_approval_a = tokio::spawn(async move {
        dispatch_opensky_route(
            &k_a,
            &p_a,
            "POST",
            "/command",
            Some(json!({ "text": "/browser click Pay" })),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), consent_entered_a)
        .await
        .expect("browser click must open Approval Window")
        .expect("consent entry channel A must signal");

    let epoch_before_disable = arbiter.current_epoch();
    pm.toggle_plugin(OPENSKY_PLUGIN_ID, false, false)
        .await
        .expect("disable agistack.opensky");

    assert!(
        arbiter.current_epoch() > epoch_before_disable,
        "disabling agistack.opensky MUST bump DesktopEpoch"
    );
    let aborted_a = tokio::time::timeout(Duration::from_secs(3), pending_approval_a)
        .await
        .expect("open Approval Window must abort on disable")
        .unwrap();
    assert_eq!(aborted_a.status, 403);
    let body_a = String::from_utf8_lossy(aborted_a.body_bytes());
    assert!(
        body_a.contains("epoch_bumped") || body_a.contains("forbidden"),
        "expected epoch_bumped or revoked forbidden response on disable, got: {body_a}"
    );
    assert!(!bridge.calls_matching("consent.cancel").is_empty());
    assert!(bridge.calls_matching("browser.commit").is_empty());
    assert!(bridge
        .calls_matching("lease.revoke_plugin")
        .iter()
        .any(|c| { c.params.get("plugin_id").and_then(Value::as_str) == Some(OPENSKY_PLUGIN_ID) }));
    assert!(!bridge.calls_matching("capture.audio_stop").is_empty());
    assert!(arbiter.active_leases_for(OPENSKY_PLUGIN_ID).is_empty());
    assert!(driver.held_modifiers().is_empty());
    assert!(driver
        .recorded_actions()
        .contains(&FakeDesktopAction::ReleaseAllModifiers));
    assert!(
        tokio::time::timeout(Duration::from_secs(2), audio_stream.next_frame())
            .await
            .expect("revoked audio stream must close immediately")
            .is_none()
    );

    // 4a-inactive: Disabling, editing permissions, or batch-disabling an already-disabled
    // desktop plugin MUST NOT spuriously bump DesktopEpoch (protecting concurrent CUA sessions).
    let epoch_after_disable = arbiter.current_epoch();
    let revokes_after_disable = bridge.calls_matching("lease.revoke_plugin").len();
    pm.toggle_plugin(OPENSKY_PLUGIN_ID, false, false)
        .await
        .expect("idempotent disable of inactive desktop plugin");
    assert_eq!(
        arbiter.current_epoch(),
        epoch_after_disable,
        "disabling an already-disabled desktop plugin MUST NOT bump DesktopEpoch"
    );
    assert_eq!(
        bridge.calls_matching("lease.revoke_plugin").len(),
        revokes_after_disable
    );

    pm.update_plugin_permissions(OPENSKY_PLUGIN_ID, Vec::new())
        .await
        .expect("edit permissions on already-disabled desktop plugin");
    assert_eq!(
        arbiter.current_epoch(),
        epoch_after_disable,
        "editing permissions on an already-disabled desktop plugin MUST NOT bump DesktopEpoch"
    );
    assert_eq!(
        bridge.calls_matching("lease.revoke_plugin").len(),
        revokes_after_disable
    );

    let patch_rev = pm.patch_revision().unwrap();
    pm.toggle_plugins_at_revision(vec![(OPENSKY_PLUGIN_ID.into(), false)], patch_rev)
        .await
        .expect("batch disable of already-disabled desktop plugin");
    assert_eq!(
        arbiter.current_epoch(),
        epoch_after_disable,
        "batch-disabling an already-disabled desktop plugin MUST NOT bump DesktopEpoch"
    );
    pm.update_plugin_permissions(
        OPENSKY_PLUGIN_ID,
        OpenskyPlugin::build_manifest().permissions.required,
    )
    .await
    .expect("restore required permissions while inactive");
    assert_eq!(arbiter.current_epoch(), epoch_after_disable);

    // 4b. Re-enable, open Approval Window + held modifier, then revoke desktop capabilities.
    pm.toggle_plugin(OPENSKY_PLUGIN_ID, true, false)
        .await
        .expect("re-enable agistack.opensky");
    let open_browser_b = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({ "text": "/browser open https://example.com" })),
    )
    .await;
    assert_eq!(open_browser_b.status, 200);
    driver.hold_modifier("Control");
    let (_consent_tx_b, consent_entered_b) = bridge.arm_consent_gate();
    let k_b = kernel.clone();
    let p_b = principal.clone();
    let pending_approval_b = tokio::spawn(async move {
        dispatch_opensky_route(
            &k_b,
            &p_b,
            "POST",
            "/command",
            Some(json!({ "text": "/browser click Pay" })),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), consent_entered_b)
        .await
        .expect("second Approval Window must open")
        .expect("consent entry channel B must signal");

    let epoch_before_revoke = arbiter.current_epoch();
    let revokes_before = bridge.calls_matching("lease.revoke_plugin").len();
    let cancels_before = bridge.calls_matching("consent.cancel").len();
    let hotkeys_before_revoke = bridge.calls_matching("surface.bind_hotkeys").len();
    let reduced_grants: Vec<String> = OpenskyPlugin::build_manifest()
        .permissions
        .required
        .into_iter()
        .filter(|cap| cap != "desktop:surface" && cap != "desktop:input")
        .collect();
    pm.update_plugin_permissions(OPENSKY_PLUGIN_ID, reduced_grants)
        .await
        .expect("update_plugin_permissions revoking desktop:surface and desktop:input");

    assert!(
        arbiter.current_epoch() > epoch_before_revoke,
        "revoking desktop capabilities MUST bump DesktopEpoch"
    );
    assert!(bridge.calls_matching("lease.revoke_plugin").len() > revokes_before);
    assert!(driver.held_modifiers().is_empty());
    let aborted_b = tokio::time::timeout(Duration::from_secs(3), pending_approval_b)
        .await
        .expect("open Approval Window must abort on capability revocation")
        .unwrap();
    assert_eq!(aborted_b.status, 403);
    let body_b = String::from_utf8_lossy(aborted_b.body_bytes());
    assert!(
        body_b.contains("epoch_bumped") || body_b.contains("forbidden"),
        "expected epoch_bumped or revoked forbidden response on capability revocation, got: {body_b}"
    );
    assert!(bridge.calls_matching("consent.cancel").len() > cancels_before);
    assert!(bridge.calls_matching("browser.commit").is_empty());
    assert_eq!(
        bridge.calls_matching("surface.bind_hotkeys").len(),
        hotkeys_before_revoke,
        "revoked desktop:surface must block re-binding hotkeys"
    );
    let blocked_scroll = dispatch_opensky_route(
        &kernel,
        &principal,
        "POST",
        "/command",
        Some(json!({ "text": "/scroll 600" })),
    )
    .await;
    assert_ne!(
        blocked_scroll.status, 200,
        "scroll command must fail closed when desktop:input is revoked"
    );
}

// ---------------------------------------------------------------------------
// Scenario 5: CuaClient and DesktopControlPort coexist under shared arbiter
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cua_and_opensky_coexist_under_shared_arbiter_without_interleaving() {
    run_cua_and_opensky_coexistence_scenario().await;
}

// ---------------------------------------------------------------------------
// Scenario 6: Floating Bar AI turn through agistack.agent-runtime blocks shell
//             tools, avoids double approval under WorkspaceWrite, and denies
//             mutating desktop calls fail-closed under ReadOnly
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn floating_bar_turn_through_agent_runtime_blocks_shell_tools_and_avoids_double_approval() {
    run_floating_bar_agent_runtime_scenario().await;
}
