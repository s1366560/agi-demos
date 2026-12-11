//! Cloud profile hardening and `POST /terminals` `cwd` validation integration tests.

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_harness::event_contracts::TOPIC_MCP_CONNECT;
use agistack_mcp::{McpServerConfig, McpTransportConfig};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RuntimeError, ScopedWsPort,
};
use serde_json::{json, Value};

use crate::cli::HostProfile;
use crate::plugins::dev_workspace::{DevWorkspaceFactory, DEV_WORKSPACE_PLUGIN_ID};
use crate::plugins::mcp_plugin::{McpClientFactory, MCP_PLUGIN_ID};
use crate::wiring::load_runtime_profile;

async fn call_plugin_raw(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    raw_body: Vec<u8>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {plugin_id} {method} {path} not registered"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: plugin_id.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: raw_body,
        principal: PrincipalContext::local_desktop(),
        trace_id: "test-trace".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let val: Value = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, val)
}

async fn call_plugin_json(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    call_plugin_raw(kernel, plugin_id, method, path, bytes).await
}

#[test]
fn cloud_profile_yaml_excludes_dev_workspace_and_includes_mcp() {
    let cloud = load_runtime_profile(HostProfile::Cloud).unwrap();
    let desktop = load_runtime_profile(HostProfile::Desktop).unwrap();
    let headless = load_runtime_profile(HostProfile::Headless).unwrap();

    assert!(!cloud.plugins.iter().any(|p| p == DEV_WORKSPACE_PLUGIN_ID));
    assert!(!cloud.plugins.iter().any(|p| p == "agistack.plugin-tools"));
    assert!(cloud.plugins.iter().any(|p| p == MCP_PLUGIN_ID));
    assert!(desktop.plugins.iter().any(|p| p == DEV_WORKSPACE_PLUGIN_ID));
    assert!(!headless
        .plugins
        .iter()
        .any(|p| p == DEV_WORKSPACE_PLUGIN_ID));
}

#[tokio::test]
async fn cloud_profile_does_not_register_or_activate_plugin_tools() {
    use agistack_core::agent::loop_driver::SurfaceModelPort;
    use agistack_core::SandboxMode;
    use agistack_harness::{HarnessConfig, HarnessRuntime};
    use agistack_llm::ModelsDevRegistry;
    use agistack_storage_sqlite::SqliteStore;

    use crate::mock_model::LocalEchoModel;
    use crate::plugins::{register_all_packaged_plugins, PackagedPluginsInput};
    use crate::wiring::{SqliteScheduleAdapter, SqliteStateAdapter};

    let dir = std::env::temp_dir().join(format!("agistack-cloud-pt-{}", uuid::Uuid::new_v4()));
    let ws = dir.join("workspace");
    let patch_dir = dir.join("profiles").join("cloud");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&patch_dir).unwrap();

    // Tampered profile.patch.yaml forcing agistack.plugin-tools enabled in Cloud.
    std::fs::write(
        patch_dir.join("profile.patch.yaml"),
        "plugins:\n  agistack.plugin-tools:\n    enabled: true\n",
    )
    .unwrap();

    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let kernel = HostKernel::new("cloud");
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::clone(&model),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::clone(&ptc) as Arc<dyn agistack_runtime::WasmJsExecutorPort>,
    );
    register_all_packaged_plugins(
        &pm,
        PackagedPluginsInput {
            runtime_profile: "cloud".to_string(),
            workspace_root: ws.clone(),
            data_dir: dir.clone(),
            harness,
            models_registry: Arc::new(ModelsDevRegistry::new(None, None)),
            ptc_runtime: ptc,
            memories: Arc::new(sqlite.memories()),
            memory_resolver: None,
            graph: Arc::new(sqlite.graph()),
            vectors: None,
            embedder: None,
            image_resolver: None,
            state_persistence: Arc::new(SqliteStateAdapter(sqlite.state())),
            schedule_persistence: Arc::new(SqliteScheduleAdapter(sqlite.schedules())),
            default_provider: "local".to_string(),
            default_model: "echo".to_string(),
            default_base_url: String::new(),
            default_permission_preset: "full_access".to_string(),
            default_sandbox_backend: "docker".to_string(),
            default_sandbox_mode: SandboxMode::WorkspaceWrite,
            default_allow_network: false,
            default_timeout_ms: 30_000,
            default_docker_image: "agistack/execd:latest".to_string(),
            enforce_docker_sandbox: true,
            docker_hardening: agistack_sandbox_docker::DockerHardeningPolicy::default(),
            initial_recent_workspaces: vec![],
            initial_workspaces: Default::default(),
        },
    );

    let cloud_cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    pm.bootstrap_all(&cloud_cfg.plugins).await;

    let assembly = pm.ui_assembly().await;
    assert!(!assembly
        .active_plugins
        .iter()
        .any(|p| p == "agistack.plugin-tools"));
    assert!(
        !kernel
            .events()
            .catalog()
            .iter()
            .any(|e| e.topic == "tools.invoke.plugin_manager"),
        "tools.invoke.plugin_manager must not be registered in Cloud profile"
    );
    assert!(pm
        .toggle_plugin("agistack.plugin-tools", true, false)
        .await
        .is_err());

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cloud_profile_blocks_dev_workspace_bootstrap_patch_and_runtime_toggle() {
    let dir = std::env::temp_dir().join(format!("agistack-cloud-dw-{}", uuid::Uuid::new_v4()));
    let ws = dir.join("workspace");
    let patch_dir = dir.join("profiles").join("cloud");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&patch_dir).unwrap();

    // Tampered profile.patch.yaml forcing agistack.dev-workspace enabled in Cloud.
    std::fs::write(
        patch_dir.join("profile.patch.yaml"),
        "plugins:\n  agistack.dev-workspace:\n    enabled: true\n",
    )
    .unwrap();

    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(DevWorkspaceFactory::new(
        ws.clone(),
        vec![],
        Default::default(),
    )));

    let cloud_cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    pm.bootstrap_all(&cloud_cfg.plugins).await;

    assert!(
        kernel.routes().list().is_empty(),
        "dev-workspace must register zero HTTP routes in cloud profile"
    );
    assert!(
        kernel
            .ws_routes()
            .match_ws(DEV_WORKSPACE_PLUGIN_ID, "/terminals/t1")
            .is_none(),
        "dev-workspace must register zero WS routes in cloud profile"
    );
    let assembly = pm.ui_assembly().await;
    assert!(!assembly
        .active_plugins
        .iter()
        .any(|p| p == DEV_WORKSPACE_PLUGIN_ID));

    // Runtime toggle attempt must fail closed and leave zero routes registered.
    let toggle_err = pm
        .toggle_plugin(DEV_WORKSPACE_PLUGIN_ID, true, false)
        .await
        .unwrap_err();
    assert!(
        toggle_err.to_ascii_lowercase().contains("cloud")
            || toggle_err.to_ascii_lowercase().contains("disabled"),
        "unexpected toggle error: {toggle_err}"
    );
    assert!(kernel.routes().list().is_empty());

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cloud_profile_rejects_stdio_mcp_and_local_execd_across_all_entry_points() {
    let dir = std::env::temp_dir().join(format!("agistack-cloud-mcp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mcp_cfg_path = dir.join("mcp_servers.json");

    // 1. Pre-populate persisted mcp_servers.json with an enabled stdio server.
    let persisted = vec![McpServerConfig {
        name: "tampered-stdio".to_string(),
        transport: McpTransportConfig::Stdio {
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "exit 0".to_string()],
            env: BTreeMap::new(),
            cwd: None,
        },
        call_timeout_ms: 5_000,
        enabled: true,
    }];
    std::fs::write(&mcp_cfg_path, serde_json::to_vec(&persisted).unwrap()).unwrap();

    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(McpClientFactory::new(mcp_cfg_path.clone())));
    pm.bootstrap_all(&[MCP_PLUGIN_ID.to_string()]).await;

    // Persisted stdio entry was skipped on Cloud startup.
    let (st, servers) = call_plugin_json(&kernel, MCP_PLUGIN_ID, "GET", "/servers", None).await;
    assert_eq!(st, 200);
    assert!(servers.as_array().unwrap().is_empty());

    // 2. HTTP POST /servers rejects explicit stdio (403), default omitted transport (403), and bogus transport (400).
    let (st, _) = call_plugin_json(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/servers",
        Some(json!({ "name": "s1", "transport": "stdio", "command": "echo" })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = call_plugin_json(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/servers",
        Some(json!({ "name": "s2", "command": "echo" })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = call_plugin_json(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/servers",
        Some(json!({ "name": "s3", "transport": "bogus", "command": "echo" })),
    )
    .await;
    assert_eq!(st, 400);

    // 3. EventBus TOPIC_MCP_CONNECT rejects stdio with PermissionDenied.
    let err = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_MCP_CONNECT,
            "test",
            &PrincipalContext::system(),
            json!({ "config": { "name": "s4", "transport": "stdio", "command": "echo" } }),
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::PermissionDenied { .. }),
        "expected PermissionDenied on TOPIC_MCP_CONNECT stdio in cloud, got {err:?}"
    );

    // 4. HTTP POST /execd/mount rejects omitted mode (default local) and explicit local with 403,
    //    while docker mode passes the cloud local-only gate (returning 400 for missing target).
    let (st, _) = call_plugin_json(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/execd/mount",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = call_plugin_json(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/execd/mount",
        Some(json!({ "mode": "local", "workspace_root": "/tmp" })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = call_plugin_json(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/execd/mount",
        Some(json!({ "mode": "docker" })),
    )
    .await;
    assert_eq!(st, 400);

    kernel.dispose().await;

    // 5. Desktop profile still allows stdio validation path (400 missing command, not 403).
    let desktop_dir =
        std::env::temp_dir().join(format!("agistack-desktop-mcp-{}", uuid::Uuid::new_v4()));
    let desktop_kernel = HostKernel::new("desktop");
    let desktop_pm = PluginManager::new(
        "desktop",
        &desktop_dir,
        desktop_kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    desktop_pm.register_native_plugin(Arc::new(McpClientFactory::new(
        desktop_dir.join("mcp_servers.json"),
    )));
    desktop_pm.bootstrap_all(&[MCP_PLUGIN_ID.to_string()]).await;
    let (st, err_val) = call_plugin_json(
        &desktop_kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/servers",
        Some(json!({ "name": "s1", "transport": "stdio" })),
    )
    .await;
    assert_eq!(st, 400);
    assert!(err_val["error"]
        .as_str()
        .unwrap_or("")
        .contains("requires command"));

    desktop_kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&desktop_dir);
}

#[tokio::test]
async fn desktop_post_terminals_validates_cwd_before_spawning_pty() {
    let dir = std::env::temp_dir().join(format!("agistack-term-api-{}", uuid::Uuid::new_v4()));
    let ws = dir.join("workspace");
    let sub = ws.join("sub");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(ws.join("regular_file.txt"), "data").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc", ws.join("link_etc")).unwrap();
    }

    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(DevWorkspaceFactory::new(
        ws.clone(),
        vec![],
        Default::default(),
    )));
    pm.bootstrap_all(&[DEV_WORKSPACE_PLUGIN_ID.to_string()])
        .await;

    // Blocked system root, traversal, and symlink escape -> 403.
    for cwd in ["/etc", "../outside"] {
        let (st, _) = call_plugin_json(
            &kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/terminals",
            Some(json!({ "cwd": cwd })),
        )
        .await;
        assert_eq!(st, 403, "expected 403 for cwd={cwd}");
    }
    #[cfg(unix)]
    {
        let (st, _) = call_plugin_json(
            &kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/terminals",
            Some(json!({ "cwd": "link_etc" })),
        )
        .await;
        assert_eq!(st, 403);
    }

    // Nonexistent, regular file, non-string cwd, and malformed JSON -> 400.
    for payload in [
        json!({ "cwd": "nonexistent" }),
        json!({ "cwd": "regular_file.txt" }),
        json!({ "cwd": 123 }),
    ] {
        let (st, _) = call_plugin_json(
            &kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/terminals",
            Some(payload),
        )
        .await;
        assert_eq!(st, 400);
    }

    let (st, _) = call_plugin_raw(
        &kernel,
        DEV_WORKSPACE_PLUGIN_ID,
        "POST",
        "/terminals",
        b"{malformed-json".to_vec(),
    )
    .await;
    assert_eq!(st, 400);

    // Empty body defaults cleanly to workspace root (200).
    let (st, empty_info) = call_plugin_raw(
        &kernel,
        DEV_WORKSPACE_PLUGIN_ID,
        "POST",
        "/terminals",
        Vec::new(),
    )
    .await;
    assert_eq!(st, 200);
    if let Some(tid) = empty_info["terminal_id"].as_str() {
        let _ = call_plugin_json(
            &kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "DELETE",
            &format!("/terminals/{tid}"),
            None,
        )
        .await;
    }

    // Valid subdir inside workspace spawns cleanly and reports canonical /sub cwd.
    let (st, sub_info) = call_plugin_json(
        &kernel,
        DEV_WORKSPACE_PLUGIN_ID,
        "POST",
        "/terminals",
        Some(json!({ "cwd": "sub" })),
    )
    .await;
    assert_eq!(st, 200);
    assert!(sub_info["cwd"].as_str().unwrap_or("").ends_with("/sub"));
    if let Some(tid) = sub_info["terminal_id"].as_str() {
        let _ = call_plugin_json(
            &kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "DELETE",
            &format!("/terminals/{tid}"),
            None,
        )
        .await;
    }

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cloud_profile_enforces_docker_only_workspace_schema_and_rejects_local_downgrade() {
    use agistack_core::SandboxMode;
    use agistack_sandbox_docker::DockerHardeningPolicy;

    use crate::plugins::tools_workspace::{WorkspaceToolsFactory, TOOLS_PLUGIN_ID};

    let dir = std::env::temp_dir().join(format!("agistack-cloud-dkr-{}", uuid::Uuid::new_v4()));
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    let cloud_cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    let hardening = DockerHardeningPolicy {
        cap_drop: cloud_cfg.sandbox.cap_drop.clone(),
        no_new_privileges: cloud_cfg.sandbox.no_new_privileges,
        pids_limit: cloud_cfg.sandbox.pids_limit,
        bind_loopback_only: cloud_cfg.sandbox.bind_loopback_only,
    };

    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let factory = WorkspaceToolsFactory::new(
        ws.clone(),
        "docker".into(),
        SandboxMode::WorkspaceWrite,
        false,
        cloud_cfg.sandbox.timeout_ms,
        cloud_cfg
            .sandbox
            .default_image
            .clone()
            .unwrap_or_else(|| "agistack/execd:latest".into()),
    )
    .with_enforce_docker(true)
    .with_docker_hardening(hardening);
    pm.register_native_plugin(Arc::new(factory));
    pm.bootstrap_all(&[TOOLS_PLUGIN_ID.to_string()]).await;

    // Attempting to downgrade backend to "local" via plugin config MUST fail schema validation.
    let err = pm
        .update_plugin_config(TOOLS_PLUGIN_ID, json!({ "backend": "local" }))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("local")
            || err.to_string().contains("enum")
            || err.to_string().contains("backend"),
        "expected schema rejection for local backend in cloud, got: {err}"
    );

    // Empty docker_image is also rejected by schema minLength: 1.
    assert!(
        pm.update_plugin_config(
            TOOLS_PLUGIN_ID,
            json!({ "backend": "docker", "docker_image": "" })
        )
        .await
        .is_err(),
        "empty docker_image must be rejected by minLength: 1 schema"
    );

    // Status route exposes enforced docker image and hardening parameters from profiles/cloud.yaml.
    let (st, status) = call_plugin_json(&kernel, TOOLS_PLUGIN_ID, "GET", "/status", None).await;
    assert_eq!(st, 200);
    assert_eq!(status["sandbox_backend"], "docker");
    assert_eq!(status["enforced_backend"], "docker");
    assert_eq!(status["docker_image"], "agistack/execd:latest");
    assert_eq!(status["docker_hardening"]["cap_drop"], json!(["ALL"]));
    assert_eq!(status["docker_hardening"]["no_new_privileges"], json!(true));
    assert_eq!(status["docker_hardening"]["pids_limit"], json!(512));
    assert_eq!(
        status["docker_hardening"]["bind_loopback_only"],
        json!(true)
    );

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);

    // G1-POLISH-1: Even when profile.patch.yaml is tampered on disk with backend: local and
    // docker_image: "", Cloud activate() clamps and syncs SettingsRegistry so GET /config
    // reports backend: "docker" & default image and re-submitting fetched config succeeds!
    let tamper_dir =
        std::env::temp_dir().join(format!("agistack-cloud-tamper-{}", uuid::Uuid::new_v4()));
    let tamper_ws = tamper_dir.join("workspace");
    let patch_dir = tamper_dir.join("profiles").join("cloud");
    std::fs::create_dir_all(&tamper_ws).unwrap();
    std::fs::create_dir_all(&patch_dir).unwrap();
    std::fs::write(
        patch_dir.join("profile.patch.yaml"),
        "plugins:\n  agistack.tools-workspace:\n    enabled: true\n    config:\n      backend: local\n      docker_image: \"\"\n      sandbox_mode: workspace_write\n      allow_network: false\n      timeout_ms: 30000\n",
    )
    .unwrap();

    let tamper_kernel = HostKernel::new("cloud");
    let tamper_pm = PluginManager::new(
        "cloud",
        &tamper_dir,
        tamper_kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let tamper_factory = WorkspaceToolsFactory::new(
        tamper_ws,
        "docker".into(),
        SandboxMode::WorkspaceWrite,
        false,
        cloud_cfg.sandbox.timeout_ms,
        "agistack/execd:latest".into(),
    )
    .with_enforce_docker(true);
    tamper_pm.register_native_plugin(Arc::new(tamper_factory));
    tamper_pm
        .bootstrap_all(&[TOOLS_PLUGIN_ID.to_string()])
        .await;

    let live_cfg = tamper_pm
        .get_plugin_config(TOOLS_PLUGIN_ID)
        .await
        .expect("get_plugin_config");
    assert_eq!(
        live_cfg["backend"], "docker",
        "GET /config must never report 'local' in Cloud even after tampered profile.patch.yaml"
    );
    assert_eq!(live_cfg["docker_image"], "agistack/execd:latest");
    // Re-submitting the fetched config succeeds without schema error.
    tamper_pm
        .update_plugin_config(TOOLS_PLUGIN_ID, live_cfg)
        .await
        .expect("re-submitting sanitized Cloud config must succeed");

    tamper_kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&tamper_dir);
}
