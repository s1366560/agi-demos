//! Shared fixture for the signed process integration checks and compiled benchmark.
use agistack_plugins::{
    agipkg::{keygen, pack, sign},
    PluginInstallRequest, PluginManager, PluginTaskSnapshot,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::*;
use async_trait::async_trait;
use serde_json::json;
use std::{fs, sync::Arc};

pub const ID: &str = "agistack.observability";

pub struct Agent;

#[async_trait]
impl ZeroPrivilegePlugin for Agent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = PluginManifestV2::new(
            "test.agent",
            "Agent",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        manifest.provides.push("capability:agent-runtime".into());
        manifest
            .permissions
            .required
            .push("event:handle:agent.*".into());
        manifest
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            "agent.*",
            Arc::new(|event| {
                Box::pin(async move {
                    Ok(json!({
                        "source": event.source_plugin, "topic": event.topic,
                        "tenant": event.tenant_id, "user": event.user_id,
                        "admin": event.caller_superadmin, "payload": event.payload
                    }))
                })
            }),
        )
    }
}

pub fn request(path: &str, tenant: &str) -> PluginHttpRequest {
    PluginHttpRequest {
        method: "GET".into(),
        plugin_id: ID.into(),
        relative_path: path.into(),
        full_path: format!("/api/v1/p/{ID}{path}"),
        path_params: Default::default(),
        query: [
            ("kind".into(), "routing".into()),
            ("limit".into(), "5".into()),
        ]
        .into(),
        headers: Default::default(),
        body: vec![],
        principal: PrincipalContext::anonymous(tenant),
        trace_id: String::new(),
    }
}

pub struct SignedPackage {
    dir: tempfile::TempDir,
    pub bytes: Vec<u8>,
    pub manifest: PluginManifestV2,
}

impl SignedPackage {
    pub fn from_env(env_var: &str, manifest_toml: &str, ui_files: &[(&str, &str)]) -> Self {
        let bytes =
            fs::read(std::env::var_os(env_var).unwrap_or_else(|| panic!("set {env_var}"))).unwrap();
        let manifest: PluginManifestV2 = toml::from_str(manifest_toml).unwrap();
        Self::new(bytes, manifest, ui_files)
    }

    pub fn new(bytes: Vec<u8>, manifest: PluginManifestV2, ui_files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("source");
        fs::create_dir_all(package.join("backend")).unwrap();
        for (rel, content) in ui_files {
            let full = package.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, content).unwrap();
        }
        let key = dir.path().join("publisher.key");
        keygen(&key).unwrap();
        let trust = dir.path().join("profiles/cloud");
        fs::create_dir_all(&trust).unwrap();
        fs::write(
            trust.join("trusted_publishers.json"),
            json!([fs::read_to_string(key.with_extension("pub"))
                .unwrap()
                .trim()])
            .to_string(),
        )
        .unwrap();
        Self {
            dir,
            bytes,
            manifest,
        }
    }

    pub fn manager(&self, kernel: &HostKernel) -> Arc<PluginManager> {
        PluginManager::new(
            "cloud",
            self.dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        )
    }

    pub async fn install(
        &self,
        manager: &Arc<PluginManager>,
        manifest: &PluginManifestV2,
        signed: bool,
    ) -> PluginTaskSnapshot {
        let package = self.dir.path().join("source");
        let archive = self.dir.path().join("package.agipkg");
        fs::write(package.join("backend/plugin.wasm"), &self.bytes).unwrap();
        fs::write(
            package.join("agistack-plugin.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap();
        pack(&package, &archive).unwrap();
        if signed {
            sign(&archive, &self.dir.path().join("publisher.key")).unwrap();
        }
        let task = manager
            .enqueue_install(PluginInstallRequest {
                spec: archive.to_str().unwrap().into(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        manager.tasks().wait_for(&task.id, 90_000).await.unwrap()
    }
}

pub struct Observer {
    inner: SignedPackage,
    pub bytes: Vec<u8>,
    pub manifest: PluginManifestV2,
}

impl Observer {
    pub fn new() -> Self {
        let inner = SignedPackage::from_env(
            "AGISTACK_TEST_GUEST",
            include_str!("../../../../plugins/agistack.observability/agistack-plugin.toml"),
            &[("ui/client.mjs", "export default () => null;")],
        );
        assert!(inner.manifest.runtime.is_process());
        let bytes = inner.bytes.clone();
        let manifest = inner.manifest.clone();
        Self {
            inner,
            bytes,
            manifest,
        }
    }

    pub fn manager(&self, kernel: &HostKernel) -> Arc<PluginManager> {
        self.inner.manager(kernel)
    }

    pub async fn install(
        &self,
        manager: &Arc<PluginManager>,
        manifest: &PluginManifestV2,
        signed: bool,
    ) -> PluginTaskSnapshot {
        let package = self.inner.dir.path().join("source");
        let archive = self.inner.dir.path().join("observer.agipkg");
        fs::write(package.join("backend/plugin.wasm"), &self.bytes).unwrap();
        fs::write(
            package.join("agistack-plugin.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap();
        pack(&package, &archive).unwrap();
        if signed {
            sign(&archive, &self.inner.dir.path().join("publisher.key")).unwrap();
        }
        let task = manager
            .enqueue_install(PluginInstallRequest {
                spec: archive.to_str().unwrap().into(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        manager.tasks().wait_for(&task.id, 90_000).await.unwrap()
    }
}

/// Count only our direct children running this build's binary. The optional
/// /proc/<pid>/task/<tid>/children interface is absent on some Linux kernels.
#[cfg(target_os = "linux")]
pub fn workers() -> std::collections::BTreeSet<u32> {
    let binary = agistack_plugins::plugin_host_executable()
        .unwrap()
        .canonicalize()
        .unwrap();
    let parent = std::process::id();
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            let dir = entry.path();
            if fs::read_link(dir.join("exe")).ok()? != binary {
                return None;
            }
            let status = fs::read_to_string(dir.join("status")).ok()?;
            let ppid = status.lines().find_map(|line| line.strip_prefix("PPid:"))?;
            (ppid.trim().parse::<u32>().ok()? == parent).then_some(pid)
        })
        .collect()
}
