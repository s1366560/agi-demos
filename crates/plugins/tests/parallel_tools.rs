//! Two independent Rust guests and stores. No checkout files or installed
//! packages are changed. Run explicitly with the wasm32 target installed.
use agistack_plugins::{
    agipkg::{keygen, pack, sign},
    PluginInstallRequest, PluginManager, PluginTaskStatus,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    event_bus::RequestSnapshot, management::TOPIC_HOST_PLUGINS_RUNTIME_INSPECT, EventEnvelope,
    HostKernel, PluginManifestV2, PrincipalContext, ScopePath,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Notify;
use tokio::time::timeout;

const ID: &str = "agistack.plugin-tools";
const INVOKE: &str = "tools.invoke.runtime_inspect";

fn compile_tools(dir: &Path, compact: bool) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let source = root.join("plugins").join(ID);
    let backend = dir.join("backend");
    fs::create_dir_all(backend.join("src")).unwrap();
    let mut manifest: toml::Value =
        toml::from_str(&fs::read_to_string(source.join("agistack-plugin.toml")).unwrap()).unwrap();
    manifest["runtime"]
        .as_table_mut()
        .unwrap()
        .insert("parallel".into(), true.into());
    let mut guest = fs::read_to_string(source.join("backend/src/plugin.rs")).unwrap();
    if compact {
        let mut version = semver::Version::parse(manifest["version"].as_str().unwrap()).unwrap();
        version.patch += 1;
        manifest["version"] = version.to_string().into();
        let inspect = manifest["runtime"]["tools"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|tool| tool["name"].as_str() == Some("runtime_inspect"))
            .unwrap();
        inspect["description"] = "Count active plugins in AGI Stack".into();
        // The second guest computes a different business result inside Wasm.
        guest = guest.replace(
            "let output = serde_json::to_string_pretty(&out)",
            r#"
        let out = if target_topic == TOPIC_HOST_PLUGINS_RUNTIME_INSPECT {
            json!({ "active_count": out["plugins"].as_array().map_or(0, Vec::len) })
        } else { out };
        let output = serde_json::to_string_pretty(&out)"#,
        );
    }
    fs::write(
        dir.join("agistack-plugin.toml"),
        toml::to_string(&manifest).unwrap(),
    )
    .unwrap();
    let mut cargo = fs::read_to_string(source.join("backend/Cargo.toml"))
        .unwrap()
        .replace(
            "../../../crates/",
            &format!("{}/", root.join("crates").display()),
        );
    cargo.push_str("\n[workspace]\n[profile.release]\nopt-level = \"s\"\nstrip = true\n");
    fs::write(backend.join("Cargo.toml"), cargo).unwrap();
    fs::copy(
        source.join("backend/src/lib.rs"),
        backend.join("src/lib.rs"),
    )
    .unwrap();
    fs::write(backend.join("src/plugin.rs"), guest).unwrap();
    fs::copy(root.join("Cargo.lock"), backend.join("Cargo.lock")).unwrap();
    let out = dir.join("target");
    let status = Command::new(env!("CARGO"))
        .current_dir(&backend)
        .args([
            "build",
            "--release",
            "--offline",
            "-j2",
            "--no-default-features",
            "--target",
            "wasm32-unknown-unknown",
            "--target-dir",
        ])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    fs::read(out.join("wasm32-unknown-unknown/release/agistack_plugin_tools.wasm")).unwrap()
}

fn signed_package(dir: &Path, bytes: &[u8]) -> PathBuf {
    let manifest: PluginManifestV2 =
        toml::from_str(&fs::read_to_string(dir.join("agistack-plugin.toml")).unwrap()).unwrap();
    assert!(manifest.runtime.parallel);
    let stage = dir.join("stage");
    fs::create_dir_all(stage.join("backend")).unwrap();
    fs::write(stage.join("backend/plugin.wasm"), bytes).unwrap();
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let archive = dir.join(format!("tools-{}.agipkg", manifest.version));
    pack(&stage, &archive).unwrap();
    sign(&archive, &dir.join("publisher.key")).unwrap();
    archive
}

async fn install(pm: &Arc<PluginManager>, package: &Path) -> (String, u64) {
    let task = pm
        .enqueue_install(PluginInstallRequest {
            spec: package.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let done = pm.tasks().wait_for(&task.id, 30_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    pm.parallel_entry(ID).unwrap()
}

fn request(wait: bool) -> EventEnvelope {
    EventEnvelope::new(
        INVOKE,
        "agistack.agent-runtime",
        &PrincipalContext::system(),
        json!({
            "session_id": "test", "arguments": {"scope": "plugins", "wait": wait}
        }),
    )
}

async fn invoke(batch: &RequestSnapshot, wait: bool) -> Value {
    let result = batch.request_to(ID, request(wait)).await.unwrap();
    serde_json::from_str(result["output"].as_str().unwrap()).unwrap()
}

async fn assert_session_delegation(host: &HostKernel) {
    let mut session = PrincipalContext::anonymous("default");
    session.user_id = "session:test".into();
    session.auth_method = "session_tool".into();
    session.role = "member".into();
    let scope = ScopePath::for_session("default", "test");
    let batch = host.events().request_snapshot_in(&scope, &session);
    let request = |id: &str| {
        EventEnvelope::new(
            INVOKE,
            "agistack.agent-runtime",
            &session,
            json!({"session_id": id, "arguments": {"scope": "plugins"}}),
        )
    };
    assert!(batch.request_to(ID, request("other")).await.is_err());
    let response = batch.request_to(ID, request("test")).await.unwrap();
    assert!(response["output"].as_str().unwrap().contains("plugins"));
}

async fn discover(host: &HostKernel, compact: bool) -> RequestSnapshot {
    let scope = ScopePath::for_session("default", "test");
    let principal = PrincipalContext::system();
    let batch = host.events().request_snapshot_in(&scope, &principal);
    let env = EventEnvelope::new(
        "tools.catalog",
        "agistack.agent-runtime",
        &principal,
        json!({"tools":[]}),
    );
    let result = batch
        .binding()
        .unwrap()
        .run(host.events().run_intercept_in(
            &scope,
            env,
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        ))
        .await
        .unwrap();
    let tools = result["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    let manifest = host.active_manifest(ID).unwrap();
    assert!(manifest.runtime.is_on_tool());
    assert_eq!(manifest.runtime.tools.len(), tools.len());
    for (actual, spec) in tools.iter().zip(manifest.runtime.tools) {
        let mut expected = serde_json::to_value(spec).unwrap();
        expected["plugin_id"] = json!(ID);
        assert_eq!(actual, &expected);
    }
    let inspect = tools
        .iter()
        .find(|item| item["name"] == "runtime_inspect")
        .unwrap();
    assert_eq!(
        inspect["description"]
            .as_str()
            .unwrap()
            .starts_with("Count"),
        compact
    );
    batch
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "builds two independent plugin-tools Rust guests with wasm32-unknown-unknown"]
async fn v2_answers_while_v1_is_suspended_and_both_survive_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let host = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        dir.path(),
        host.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let key = dir.path().join("publisher.key");
    keygen(&key).unwrap();
    fs::write(
        dir.path().join("profiles/desktop/trusted_publishers.json"),
        json!([fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .trim()])
        .to_string(),
    )
    .unwrap();
    let original = compile_tools(dir.path(), false);
    let first = signed_package(dir.path(), &original);
    let replacement = compile_tools(dir.path(), true);
    assert!(original != replacement);
    let second = signed_package(dir.path(), &replacement);

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (start, resume) = (entered.clone(), release.clone());
    host.events()
        .handle_in(
            &ScopePath::for_tenant("default"),
            "host",
            TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
            Arc::new(move |env| {
                let (start, resume) = (start.clone(), resume.clone());
                Box::pin(async move {
                    if env.payload.get("wait").is_none() {
                        assert!(!env.caller_superadmin);
                        assert_eq!(env.caller_auth_method, "session_delegate");
                        assert_eq!(env.user_id, "session:test");
                        assert_eq!(env.payload, json!({"scope": "plugins"}));
                    }
                    if env.payload["wait"] == true {
                        start.notify_one();
                        resume.notified().await;
                    }
                    Ok(json!({"plugins": ["one", "two"]}))
                })
            }),
            host.context().effects(),
        )
        .unwrap();
    let initial = install(&pm, &first).await;
    let v1 = Arc::new(discover(&host, false).await);
    assert_session_delegation(&host).await;
    let held = Arc::clone(&v1);
    let call = tokio::spawn(async move { invoke(&held, true).await });
    timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let next = install(&pm, &second).await;
    assert_ne!(initial.0, next.0);
    assert!(initial.1 < next.1);
    let v2 = discover(&host, true).await;
    let count = json!({"active_count": 2});
    let listing = json!({"plugins": ["one", "two"]});
    assert_eq!(
        timeout(Duration::from_secs(2), invoke(&v2, false))
            .await
            .unwrap(),
        count
    );
    assert!(!call.is_finished());
    assert!(host.has_retired_executions(ID));
    release.notify_one();
    assert_eq!(call.await.unwrap(), listing);
    assert_eq!(invoke(&v1, false).await, listing);
    assert!(pm.enqueue_rollback(ID, initial.1).is_err());
    let rollback = pm.enqueue_rollback(ID, next.1).unwrap();
    let done = pm.tasks().wait_for(&rollback.id, 30_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let restored = pm.parallel_entry(ID).unwrap();
    assert_eq!(restored.0, initial.0);
    assert!(restored.1 > next.1);
    assert_eq!(invoke(&discover(&host, false).await, false).await, listing);
    assert_eq!(invoke(&v2, false).await, count);
    assert_eq!(invoke(&v1, false).await, listing);

    let mut other = request(false);
    other.tenant_id = "other".into();
    assert!(v1.request_to(ID, other).await.is_err());
    let cancel = tokio::spawn(async move { invoke(&v1, true).await });
    timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    cancel.abort();
    assert!(cancel.await.unwrap_err().is_cancelled());
    assert_eq!(invoke(&v2, false).await, count);
    let v2 = Arc::new(v2);
    let held = Arc::clone(&v2);
    let blocked = tokio::spawn(async move { held.request_to(ID, request(true)).await });
    timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    host.permissions().revoke_plugin_grants(ID);
    release.notify_one();
    assert!(
        blocked.await.unwrap().is_err(),
        "must not hand a privileged result to a revoked caller"
    );
    assert!(v2.request_to(ID, request(false)).await.is_err());
    drop(v2);
    assert!(!host.has_retired_executions(ID));
    host.dispose().await;
}
