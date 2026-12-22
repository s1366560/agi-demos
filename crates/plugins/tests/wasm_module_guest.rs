//! Run against the actual standalone wasm32 guest and Plugin Host built by make wasm.
use agistack_plugins::PluginTaskStatus;
use agistack_ptc_wasm::WasmModuleHost;
use agistack_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

#[path = "wasm_module_guest/fixture.rs"]
mod fixture;
#[path = "wasm_module_guest/process.rs"]
mod process;
#[path = "wasm_module_guest/rightbar.rs"]
mod rightbar;

use fixture::{request, Agent, Observer, ID};

// The Linux fault-injection test addresses one direct child of this test executable.
static PROCESS_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
#[ignore = "requires AGISTACK_TEST_GUEST from make wasm"]
async fn observability_guest_routes_use_the_host_caller_and_live_grants() {
    let _exclusive = PROCESS_TEST.lock().await;
    let observer = Observer::new();
    let manifest = &observer.manifest;
    let module = Arc::new(WasmModuleHost::compile(&observer.bytes, manifest.clone()).unwrap());
    let kernel = HostKernel::new("cloud");
    assert!(kernel
        .mount_plugin(module.clone(), None, None)
        .await
        .is_err());
    kernel
        .mount_plugin(Arc::new(Agent), None, None)
        .await
        .unwrap();
    let manager = observer.manager(&kernel);
    let unsigned = observer.install(&manager, manifest, false).await;
    assert_eq!(unsigned.status, PluginTaskStatus::Failed, "{unsigned:?}");
    let done = observer.install(&manager, manifest, true).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    // Mismatched guest declarations cannot replace the authorized instance.
    let mut tampered = manifest.clone();
    tampered.version = format!("{}-tampered", manifest.version);
    let failed = observer.install(&manager, &tampered, true).await;
    assert_eq!(failed.status, PluginTaskStatus::Failed, "{failed:?}");
    assert!(
        failed
            .error
            .as_deref()
            .unwrap()
            .contains("manifest mismatch"),
        "{failed:?}"
    );
    assert_eq!(manager.patch_revision().unwrap(), 1);
    assert_eq!(
        kernel.active_manifest(ID).unwrap().permissions,
        manifest.permissions
    );
    let audit = kernel.routes().match_route(ID, "GET", "/audit").unwrap();
    let summary = kernel.routes().match_route(ID, "GET", "/summary").unwrap();
    for tenant in ["tenant-a", "tenant-a", "tenant-b"] {
        let response = (audit.handler)(request("/audit", tenant)).await;
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(response.body.as_bytes().unwrap()).unwrap(),
            json!({"source": ID, "tenant": tenant, "user": "anonymous", "admin": false,
                "topic": "agent.audit.list", "payload": {"limit": 5, "kind": "routing"}})
        );
        assert!(kernel
            .events()
            .recent_events(Some(tenant), 10)
            .iter()
            .any(|event| event.source_plugin == ID
                && event.topic == "agent.audit.list"
                && event.delivered_count == 1));
    }
    let response = (summary.handler)(request("/summary", "tenant-b")).await;
    assert_eq!(response.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(response.body.as_bytes().unwrap()).unwrap()["topic"],
        "agent.telemetry.summary"
    );
    // The process proxy rejects missing grants before dispatching to a worker.
    let mut grants = kernel.permissions().plugin_grants(ID);
    grants.retain(|g| g != "event:request:agent.audit.list");
    kernel.permissions().set_plugin_grants(ID, grants);
    assert_eq!(
        (audit.handler)(request("/audit", "tenant-b")).await.status,
        403
    );
    assert!(kernel
        .permissions()
        .audit_log(10)
        .iter()
        .any(|entry| entry.plugin_id == ID
            && !entry.allowed
            && entry.capability == "event:request:agent.audit.list"));
    let task = manager.enqueue_uninstall(ID).unwrap();
    let done = manager.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert!(kernel.routes().match_route(ID, "GET", "/audit").is_none());
    assert_eq!(
        (audit.handler)(request("/audit", "tenant-b")).await.status,
        403
    );
    kernel.dispose().await;
}

#[test]
fn compiled_modules_require_a_portable_schema_and_a_relative_binary_path() {
    let mut manifest = PluginManifestV2::new(
        "test.binary",
        "Binary",
        "1.0.0",
        PluginRuntimeKind::WasmModule,
    );
    manifest.runtime.entry = Some("backend/plugin.wasm".into());
    assert!(manifest.validate().is_err());
    manifest.schema_version = "2.1".into();
    assert!(manifest.validate().is_ok());
    manifest.schema_version = "2.2".into();
    assert!(manifest.validate().is_ok());
    for path in [
        "../p.wasm",
        "/tmp/p.wasm",
        "C:/p.wasm",
        "p.js",
        "a/../p.wasm",
        "",
    ] {
        manifest.runtime.entry = Some(path.into());
        assert!(manifest.validate().is_err(), "{path}");
    }
}

// Deliberately different from the first-party package ID. The signed consumer
// must resolve the exact handlers by capability inside its execution binding.
const PROVIDER: &str = "test.metrics-provider";

struct AuditAgent {
    release: u32,
    pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

#[async_trait]
impl ZeroPrivilegePlugin for AuditAgent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = Agent.manifest();
        m.id = PROVIDER.into();
        m.schema_version = "2.1".into();
        m.version = format!("1.0.{}", self.release);
        m.runtime.parallel = true;
        m.permissions.required.clear();
        for topic in ["agent.telemetry.summary", "agent.audit.list"] {
            m.permissions.required.push(format!("event:handle:{topic}"));
            m.events.handles.push(EventHandleSpec {
                topic: topic.into(),
                description: String::new(),
                input_schema: None,
                output_schema: None,
            });
        }
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let release = self.release;
        let pause = self.pause.clone();
        host.events_handle(
            "agent.telemetry.summary",
            Arc::new(move |_| {
                let pause = pause.clone();
                Box::pin(async move {
                    if let Some((entered, resume)) = pause {
                        entered.notify_one();
                        resume.notified().await;
                    }
                    Ok(json!({
                        "total_sessions": release, "total_turns": 0, "prompt_tokens": 0,
                        "completion_tokens": 0, "cached_tokens": 0, "cache_write_tokens": 0,
                        "kv_cache_hit_rate": 0.0, "audit_events_count": 1, "dynamic_providers": []
                    }))
                })
            }),
        )?;
        host.events_handle(
            "agent.audit.list",
            Arc::new(move |_| {
                Box::pin(async move {
                    Ok(json!([{
                        "id": release.to_string(), "kind": "routing", "session_id": null,
                        "agent_id": "audit", "tool_name": "route", "verdict": "ok",
                        "rationale": "", "latency_ms": 1, "payload": {}, "created_at_ms": 1
                    }]))
                })
            }),
        )
    }
}

#[tokio::test]
#[ignore = "requires AGISTACK_TEST_GUEST from make wasm"]
async fn upgrade_between_summary_and_audit_cannot_mix_sources() {
    let _exclusive = PROCESS_TEST.lock().await;
    let mut observer = Observer::new();
    let kernel = HostKernel::new("cloud");
    kernel.events().set_cleanup_spawner(|cleanup| {
        tokio::spawn(cleanup);
    });
    let manager = observer.manager(&kernel);
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    kernel
        .mount_plugin(
            Arc::new(AuditAgent {
                release: 1,
                pause: Some((entered.clone(), resume.clone())),
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let done = observer.install(&manager, &observer.manifest, true).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let refresh = || async {
        let mut req = request("/summary", "tenant-a");
        req.query.insert("include_audit".into(), "true".into());
        let binding = kernel
            .events()
            .bind_execution(&ScopePath::Global, &req.principal)
            .unwrap();
        let endpoint = kernel.routes().match_route(ID, "GET", "/summary").unwrap();
        let reply = binding.run((endpoint.handler)(req)).await;
        assert_eq!(reply.status, 200);
        serde_json::from_slice::<Value>(reply.body.as_bytes().unwrap()).unwrap()
    };
    let mut pending = Box::pin(refresh());
    tokio::select! {
        _ = entered.notified() => (),
        result = &mut pending => panic!("did not reach the original provider: {result}"),
    }
    let candidate = Arc::new(AuditAgent {
        release: 2,
        pause: None,
    });
    let change = kernel.defer_lifecycle([PROVIDER].into_iter()).unwrap();
    change.preserve_executions(PROVIDER).unwrap();
    change
        .view()
        .run(async {
            change.retire_provider(&candidate.manifest()).unwrap();
            kernel.mount_plugin(candidate, None, None).await.unwrap();
        })
        .await;
    change.commit().await;
    resume.notify_one();
    let old = pending.await;
    let new = refresh().await;
    for (result, release) in [(&old, 1), (&new, 2)] {
        assert!(result["failed_stage"].is_null(), "{result}");
        assert_eq!(result["summary"]["total_sessions"], release);
        assert_eq!(result["audit"][0]["id"], release.to_string());
    }
    assert_ne!(old["source_instance"], new["source_instance"]);
    process::replace_and_rollback(&mut observer, &kernel, &manager).await;
    assert_eq!(refresh().await, new);
    kernel.dispose().await;
}
