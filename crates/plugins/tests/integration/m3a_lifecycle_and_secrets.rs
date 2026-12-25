use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use agistack_plugin_tools::PluginToolsFactory;
use agistack_plugins::{PluginInstallRequest, PluginManager, PluginTaskStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::PluginFactory;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginDependencySpec, PluginManifestV2, PluginRuntimeKind,
    PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi, ScopedSecretPort,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

#[derive(Default)]
struct SharedMemoryVault {
    records: RwLock<BTreeMap<(String, String, String), String>>,
}

impl SharedMemoryVault {
    fn snapshot(&self) -> BTreeMap<(String, String, String), String> {
        self.records.read().unwrap().clone()
    }
}

#[async_trait]
impl ScopedSecretPort for SharedMemoryVault {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        assert!(
            !key.contains(':'),
            "vault key must not contain colon: {key}"
        );
        assert!(
            !key.contains('/'),
            "vault key must not contain slash: {key}"
        );
        assert!(
            !key.contains(".."),
            "vault key must not contain dotdot: {key}"
        );
        Ok(self
            .records
            .read()
            .unwrap()
            .get(&(tenant_id.into(), plugin_id.into(), key.into()))
            .cloned())
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        assert!(
            !key.contains(':'),
            "vault key must not contain colon: {key}"
        );
        assert!(
            !value.is_empty(),
            "vault put must never receive empty plaintext"
        );
        self.records.write().unwrap().insert(
            (tenant_id.into(), plugin_id.into(), key.into()),
            value.into(),
        );
        Ok(())
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        assert!(
            !key.contains(':'),
            "vault key must not contain colon: {key}"
        );
        Ok(self
            .records
            .write()
            .unwrap()
            .remove(&(tenant_id.into(), plugin_id.into(), key.into()))
            .is_some())
    }
}

struct SimpleNativePlugin {
    manifest: PluginManifestV2,
    fail_activate: bool,
}

#[async_trait]
impl ZeroPrivilegePlugin for SimpleNativePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, _host: &ScopedHostApi) -> RuntimeResult<()> {
        if self.fail_activate {
            return Err(RuntimeError::Other("synthetic activation failure".into()));
        }
        Ok(())
    }
}

struct SimpleFactory {
    manifest: PluginManifestV2,
    fail_activate: bool,
}

impl PluginFactory for SimpleFactory {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(SimpleNativePlugin {
            manifest: self.manifest.clone(),
            fail_activate: self.fail_activate,
        })
    }
}

#[tokio::test]
async fn plugin_tools_decoupled_event_bus_enforces_superadmin_and_zero_arc_cycle() {
    let dir = std::env::temp_dir().join(format!("agistack-m3a-tools-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let kernel = HostKernel::new("desktop");
    let mgr = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );

    // Unit-struct PluginToolsFactory requires ZERO PluginManager handle!
    mgr.register_native_plugin(Arc::new(PluginToolsFactory::new()));
    mgr.toggle_plugin("agistack.plugin-tools", true, false)
        .await
        .unwrap();

    // Superadmin caller succeeds through EventBus `host.plugins.runtime_inspect`.
    let sa_resp = kernel
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.runtime_inspect",
            "agent",
            &PrincipalContext::local_desktop(),
            json!({ "arguments": { "scope": "runtime" } }),
        ))
        .await
        .unwrap();
    assert!(sa_resp["output"]
        .as_str()
        .unwrap()
        .contains("\"profile\": \"desktop\""));

    // Non-superadmin caller fails closed at `host.plugins.*` defense-in-depth check!
    let member = PrincipalContext {
        tenant_id: "t1".into(),
        user_id: "u1".into(),
        email: String::new(),
        role: "member".into(),
        permissions: BTreeSet::new(),
        auth_method: "jwt".into(),
    };
    let err = kernel
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.plugin_manager",
            "agent",
            &member,
            json!({ "arguments": { "action": "list" } }),
        ))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("superadmin") || err.to_string().contains("PermissionDenied"),
        "expected superadmin denial, got: {err}"
    );

    // In Cloud profile, even a default-tenant session:* caller fails closed!
    let cloud_dir =
        std::env::temp_dir().join(format!("agistack-m3a-cloud-tools-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&cloud_dir).unwrap();
    let cloud_kernel = HostKernel::new("cloud");
    let cloud_mgr = PluginManager::new(
        "cloud",
        &cloud_dir,
        cloud_kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    cloud_mgr.register_native_plugin(Arc::new(PluginToolsFactory::new()));
    cloud_mgr
        .toggle_plugin("agistack.plugin-tools", true, false)
        .await
        .unwrap();
    let session_caller = PrincipalContext {
        tenant_id: "default".into(),
        user_id: "session:s-cloud".into(),
        email: String::new(),
        role: "member".into(),
        permissions: BTreeSet::new(),
        auth_method: "session_tool".into(),
    };
    let cloud_err = cloud_kernel
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.plugin_manager",
            "agent",
            &session_caller,
            json!({ "arguments": { "action": "list" } }),
        ))
        .await
        .unwrap_err();
    assert!(
        cloud_err.to_string().contains("superadmin")
            || cloud_err.to_string().contains("PermissionDenied"),
        "expected cloud fail-closed denial, got: {cloud_err}"
    );

    let _ = std::fs::remove_dir_all(&cloud_dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn config_secrets_persist_in_vault_hydrate_across_restart_and_purge_on_uninstall() {
    let dir = std::env::temp_dir().join(format!("agistack-m3a-sec-{}", uuid::Uuid::new_v4()));
    let pkg_dir = dir.join("pkg-src");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(
        pkg_dir.join("index.js"),
        r#"
        async function handleTool(_t, _a, cfg) {
            return { prefix: cfg.prefix, token: cfg.api_token };
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        pkg_dir.join("agistack-plugin.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": "2.0",
            "id": "ext.vaulted.demo",
            "name": "Vaulted Demo",
            "version": "1.0.0",
            "runtime": {
                "kind": "wasm_js",
                "entry": "index.js",
                "tools": [{ "name": "read_cfg", "description": "Read config", "read_only": true }]
            },
            "permissions": {
                "required": ["event:intercept:tools.catalog", "event:handle:tools.invoke.read_cfg"]
            },
            "settings": {
                "scope": "tenant",
                "schema": {
                    "type": "object",
                    "properties": {
                        "prefix": { "type": "string" },
                        "api_token": { "type": "string", "format": "password" }
                    }
                },
                "defaults": { "prefix": "init", "api_token": "" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let shared_vault = Arc::new(SharedMemoryVault::default());

    // Boot 1: install, set secret, verify redaction & YAML cleanliness, echo [REDACTED].
    {
        let kernel = HostKernel::new("desktop");
        kernel.attach_secret_port(Arc::clone(&shared_vault) as Arc<dyn ScopedSecretPort>);
        let mgr = PluginManager::new(
            "desktop",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        let task = mgr
            .enqueue_install(PluginInstallRequest {
                spec: pkg_dir.to_string_lossy().into_owned(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        let done = mgr.tasks().wait_for(&task.id, 90_000).await.unwrap();
        assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");

        let updated = mgr
            .update_plugin_config(
                "ext.vaulted.demo",
                json!({ "prefix": "vaulted", "api_token": "super-secret-xyz" }),
            )
            .await
            .unwrap();
        assert_eq!(updated.config["api_token"], "[REDACTED]");
        assert_eq!(updated.config["prefix"], "vaulted");

        let fetched = mgr.get_plugin_config("ext.vaulted.demo").await.unwrap();
        assert_eq!(fetched["api_token"], "[REDACTED]");
        assert_eq!(fetched["prefix"], "vaulted");

        // Echoing [REDACTED] preserves the secret in live settings and vault.
        let echo_upd = mgr
            .update_plugin_config(
                "ext.vaulted.demo",
                json!({ "prefix": "vaulted-2", "api_token": "[REDACTED]" }),
            )
            .await
            .unwrap();
        assert_eq!(echo_upd.config["api_token"], "[REDACTED]");

        let patch_yaml =
            std::fs::read_to_string(dir.join("profiles/desktop/profile.patch.yaml")).unwrap();
        assert!(!patch_yaml.contains("super-secret-xyz"));
        assert!(!patch_yaml.contains("[REDACTED]"));
        assert!(!shared_vault.snapshot().is_empty());
    }

    // Boot 2 (simulated full restart): fresh HostKernel & PluginManager hydrate secret from vault!
    {
        let kernel = HostKernel::new("desktop");
        kernel.attach_secret_port(Arc::clone(&shared_vault) as Arc<dyn ScopedSecretPort>);
        let mgr = PluginManager::new(
            "desktop",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        mgr.bootstrap_all(&[]).await;

        let tool_res = kernel
            .events()
            .request(EventEnvelope::new(
                "tools.invoke.read_cfg",
                "agent",
                &PrincipalContext::local_desktop(),
                json!({ "arguments": {} }),
            ))
            .await
            .unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(tool_res["output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["prefix"], "vaulted-2");
        assert_eq!(parsed["token"], "super-secret-xyz");

        // Clearing secret with "" deletes from vault cleanly (no empty-plaintext vault error).
        let cleared = mgr
            .update_plugin_config(
                "ext.vaulted.demo",
                json!({ "prefix": "cleared", "api_token": "" }),
            )
            .await
            .unwrap();
        assert_eq!(cleared.config["api_token"], "");
        assert!(shared_vault.snapshot().is_empty());

        // Set again, then uninstall -> vault secrets purged.
        mgr.update_plugin_config(
            "ext.vaulted.demo",
            json!({ "prefix": "again", "api_token": "to-be-purged" }),
        )
        .await
        .unwrap();
        assert!(!shared_vault.snapshot().is_empty());
        let un_task = mgr.enqueue_uninstall("ext.vaulted.demo").unwrap();
        let un_done = mgr.tasks().wait_for(&un_task.id, 60_000).await.unwrap();
        assert_eq!(un_done.status, PluginTaskStatus::Done);
        assert!(shared_vault.snapshot().is_empty());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lifecycle_cascade_reenable_inactive_disable_persist_and_install_rollback_restore() {
    let dir = std::env::temp_dir().join(format!("agistack-m3a-life-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let kernel = HostKernel::new("desktop");
    let mgr = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );

    let root_m = PluginManifestV2::new(
        "demo.root",
        "Root",
        "1.0.0",
        PluginRuntimeKind::NativeModule,
    );
    let mut dep_m =
        PluginManifestV2::new("demo.dep", "Dep", "1.0.0", PluginRuntimeKind::NativeModule);
    dep_m.dependencies.push(PluginDependencySpec {
        target: "demo.root".into(),
        version_range: None,
        optional: false,
    });
    let mut opt_in_m = PluginManifestV2::new(
        "demo.optin",
        "OptIn",
        "1.0.0",
        PluginRuntimeKind::NativeModule,
    );
    opt_in_m.dependencies.push(PluginDependencySpec {
        target: "demo.root".into(),
        version_range: None,
        optional: false,
    });

    mgr.register_native_plugin(Arc::new(SimpleFactory {
        manifest: root_m,
        fail_activate: false,
    }));
    mgr.register_native_plugin(Arc::new(SimpleFactory {
        manifest: dep_m,
        fail_activate: false,
    }));
    mgr.register_native_plugin(Arc::new(SimpleFactory {
        manifest: opt_in_m,
        fail_activate: false,
    }));

    // Bootstrap only root and dep (demo.optin is disabled-by-default).
    mgr.bootstrap_all(&["demo.root".into(), "demo.dep".into()])
        .await;
    assert!(kernel.context().plugin_registry().is_active("demo.root"));
    assert!(kernel.context().plugin_registry().is_active("demo.dep"));
    assert!(!kernel.context().plugin_registry().is_active("demo.optin"));

    // Cascade disable root -> unloads dep too.
    let dis = mgr.toggle_plugin("demo.root", false, true).await.unwrap();
    assert!(dis.affected_plugins.contains(&"demo.root".to_string()));
    assert!(dis.affected_plugins.contains(&"demo.dep".to_string()));
    assert!(!kernel.context().plugin_registry().is_active("demo.dep"));

    // Disabling already-inactive plugin persists cleanly without error.
    mgr.toggle_plugin("demo.dep", false, false).await.unwrap();
    let patch_after_dis =
        std::fs::read_to_string(dir.join("profiles/desktop/profile.patch.yaml")).unwrap();
    assert!(patch_after_dis.contains("demo.dep"));

    // Cascade re-enable root -> restores root & dep, NEVER activates opt-in plugin!
    let ena = mgr.toggle_plugin("demo.root", true, true).await.unwrap();
    assert!(ena.affected_plugins.contains(&"demo.root".to_string()));
    assert!(ena.affected_plugins.contains(&"demo.dep".to_string()));
    assert!(kernel.context().plugin_registry().is_active("demo.root"));
    assert!(kernel.context().plugin_registry().is_active("demo.dep"));
    assert!(!kernel.context().plugin_registry().is_active("demo.optin"));

    // Idempotent enable of already-active dependent succeeds cleanly.
    let idem = mgr.toggle_plugin("demo.dep", true, false).await.unwrap();
    assert!(idem.enabled);

    // Broken JS syntax install fails cleanly before touching mounts.
    let broken_dir = dir.join("broken-pkg");
    std::fs::create_dir_all(&broken_dir).unwrap();
    std::fs::write(
        broken_dir.join("index.js"),
        "async function bad( { return (((;",
    )
    .unwrap();
    std::fs::write(
        broken_dir.join("agistack-plugin.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": "2.0",
            "id": "ext.broken.syntax",
            "name": "Broken",
            "version": "1.0.0",
            "runtime": { "kind": "wasm_js", "entry": "index.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    let broken_task = mgr
        .enqueue_install(PluginInstallRequest {
            spec: broken_dir.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let broken_done = mgr.tasks().wait_for(&broken_task.id, 90_000).await.unwrap();
    assert_eq!(broken_done.status, PluginTaskStatus::Failed);
    assert!(!kernel
        .context()
        .plugin_registry()
        .is_active("ext.broken.syntax"));

    // Failed replacement of native plugin rolls back BOTH native demo.root AND cascaded demo.dep!
    let bad_replace = dir.join("bad-replace-root");
    std::fs::create_dir_all(&bad_replace).unwrap();
    std::fs::write(
        bad_replace.join("index.js"),
        "async function handleRoute() { return { ok: true }; }",
    )
    .unwrap();
    std::fs::write(
        bad_replace.join("agistack-plugin.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": "2.0",
            "id": "demo.root",
            "name": "Bad Root Replacement",
            "version": "2.0.0",
            "runtime": { "kind": "wasm_js", "entry": "index.js" },
            "routes": [{ "method": "GET", "path": "/boom", "auth": "required" }]
            // Intentionally omits route:register:/boom permission so mount fails!
        }))
        .unwrap(),
    )
    .unwrap();
    let rep_task = mgr
        .enqueue_install(PluginInstallRequest {
            spec: bad_replace.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let rep_done = mgr.tasks().wait_for(&rep_task.id, 90_000).await.unwrap();
    assert_eq!(rep_done.status, PluginTaskStatus::Failed);
    // BOTH replaced native root AND its cascaded dependent MUST be active again!
    assert!(kernel.context().plugin_registry().is_active("demo.root"));
    assert!(kernel.context().plugin_registry().is_active("demo.dep"));

    let _ = std::fs::remove_dir_all(&dir);
}

fn make_test_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write as _;
    let mut tar = Vec::new();
    for &(name, body) in entries {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        hdr[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
        hdr[100..107].copy_from_slice(b"0000644");
        hdr[108..115].copy_from_slice(b"0000000");
        hdr[116..123].copy_from_slice(b"0000000");
        let sz = format!("{:011o}", body.len());
        hdr[124..135].copy_from_slice(sz.as_bytes());
        hdr[136..147].copy_from_slice(b"00000000000");
        hdr[148..156].fill(b' ');
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u64 = hdr.iter().map(|b| u64::from(*b)).sum();
        let chk = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(chk.as_bytes());
        tar.extend_from_slice(&hdr);
        tar.extend_from_slice(body);
        let pad = (512 - (body.len() % 512)) % 512;
        tar.resize(tar.len() + pad, 0);
    }
    tar.resize(tar.len() + 1024, 0);
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&tar).unwrap();
    enc.finish().unwrap()
}

fn make_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let crc32 = |data: &[u8]| -> u32 {
        let mut s = 0xFFFF_FFFFu32;
        for &b in data {
            let mut c = (s ^ u32::from(b)) & 0xFF;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            s = c ^ (s >> 8);
        }
        !s
    };
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, body) in entries {
        let off = out.len() as u32;
        let crc = crc32(body);
        let nb = name.as_bytes();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(body);

        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    let cd_off = out.len() as u32;
    let cd_len = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[tokio::test]
async fn local_archive_install_supports_tgz_zip_file_uri_and_blocks_malicious_symlink_and_passwd() {
    let dir = std::env::temp_dir().join(format!("agistack-m3a-arch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let kernel = HostKernel::new("desktop");
    let mgr = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );

    let js = br#"async function handleRoute() { return { status: 200, body: { pong: true } }; }"#;
    let tgz_manifest = serde_json::to_vec(&json!({
        "schema_version": "2.0",
        "id": "ext.local.tgz",
        "name": "Local TGZ",
        "version": "1.0.0",
        "permissions": { "required": ["route:register:/ping"] },
        "routes": [{ "method": "GET", "path": "/ping", "auth": "required" }],
        "runtime": { "kind": "wasm_js", "entry": "index.js" }
    }))
    .unwrap();
    let tgz_path = dir.join("local-plugin.tar.gz");
    std::fs::write(
        &tgz_path,
        make_test_tar_gz(&[
            ("pkg/agistack-plugin.json", &tgz_manifest),
            ("pkg/index.js", js),
        ]),
    )
    .unwrap();

    // 1. Valid wrapped .tar.gz installed via file:// URI mounts cleanly and serves /ping!
    let file_uri = format!("file://{}", tgz_path.display());
    let t1 = mgr
        .enqueue_install(PluginInstallRequest {
            spec: file_uri,
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let d1 = mgr.tasks().wait_for(&t1.id, 90_000).await.unwrap();
    assert_eq!(d1.status, PluginTaskStatus::Done, "{d1:?}");
    assert!(kernel
        .context()
        .plugin_registry()
        .is_active("ext.local.tgz"));

    // 2. Valid local .zip inspects and installs cleanly!
    let zip_manifest = serde_json::to_vec(&json!({
        "schema_version": "2.0",
        "id": "ext.local.zip",
        "name": "Local ZIP",
        "version": "1.0.0",
        "permissions": { "required": ["route:register:/ping"] },
        "routes": [{ "method": "GET", "path": "/ping", "auth": "required" }],
        "runtime": { "kind": "wasm_js", "entry": "index.js" }
    }))
    .unwrap();
    let zip_path = dir.join("local-plugin.zip");
    std::fs::write(
        &zip_path,
        make_test_zip(&[("agistack-plugin.json", &zip_manifest), ("index.js", js)]),
    )
    .unwrap();
    let inspected = mgr.inspect_spec(zip_path.to_str().unwrap()).await.unwrap();
    assert_eq!(inspected.id, "ext.local.zip");
    assert!(inspected.entries_valid);

    let t2 = mgr
        .enqueue_install(PluginInstallRequest {
            spec: zip_path.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let d2 = mgr.tasks().wait_for(&t2.id, 90_000).await.unwrap();
    assert_eq!(d2.status, PluginTaskStatus::Done, "{d2:?}");
    assert!(kernel
        .context()
        .plugin_registry()
        .is_active("ext.local.zip"));

    // 3. Malicious local .tar.gz with path traversal fails closed via extract_archive_safe!
    let evil_tgz = dir.join("evil.tar.gz");
    std::fs::write(&evil_tgz, make_test_tar_gz(&[("../escape.txt", b"pwn")])).unwrap();
    let t3 = mgr
        .enqueue_install(PluginInstallRequest {
            spec: evil_tgz.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let d3 = mgr.tasks().wait_for(&t3.id, 60_000).await.unwrap();
    assert_eq!(d3.status, PluginTaskStatus::Failed);
    assert!(
        d3.error.as_deref().unwrap_or("").contains("traversal"),
        "expected extractor traversal rejection, got: {d3:?}"
    );
    assert!(!dir.join("escape.txt").exists());

    // 4. Symlink archive rejected fail-closed before reading!
    #[cfg(unix)]
    {
        let sym_path = dir.join("link.tar.gz");
        std::os::unix::fs::symlink(&tgz_path, &sym_path).unwrap();
        let t4 = mgr
            .enqueue_install(PluginInstallRequest {
                spec: sym_path.to_string_lossy().into_owned(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        let d4 = mgr.tasks().wait_for(&t4.id, 60_000).await.unwrap();
        assert_eq!(d4.status, PluginTaskStatus::Failed);
        assert!(
            d4.error.as_deref().unwrap_or("").contains("symlink"),
            "expected symlink rejection, got: {d4:?}"
        );
    }

    // 5. Non-archive local file (file:///etc/passwd) rejected cleanly with zero read / zero leak!
    let t5 = mgr
        .enqueue_install(PluginInstallRequest {
            spec: "file:///etc/passwd".into(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let d5 = mgr.tasks().wait_for(&t5.id, 60_000).await.unwrap();
    assert_eq!(d5.status, PluginTaskStatus::Failed);
    let err5 = d5.error.as_deref().unwrap_or("");
    assert!(err5.contains("unable to resolve plugin spec"), "{d5:?}");
    assert!(!err5.contains("root:"), "must never leak /etc/passwd");

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
