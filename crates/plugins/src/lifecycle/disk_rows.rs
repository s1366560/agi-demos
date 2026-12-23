//! Resolve the package once. The host binds every registration and capability
//! to the row ID, while retaining the package ID for its code and declarations.
use crate::config::patch::ProfilePatchFile;
use crate::execution::PackageZeroPrivilegePlugin;
use crate::fiber_bridge::InstalledPackageState;
use crate::manager::PluginManager;
use agistack_runtime::{PluginManifestV2, PluginRuntimeKind, ZeroPrivilegePlugin};
use std::path::Path;
use std::sync::Arc;

pub(super) fn guest_bytes(dir: &Path, manifest: &PluginManifestV2) -> Result<Vec<u8>, String> {
    use std::io::Read;
    const MAX_BYTES: u64 = 32 * 1024 * 1024;
    manifest.validate()?;
    let entry = manifest
        .runtime
        .entry
        .as_deref()
        .ok_or("missing module entry")?;
    let root = dir.canonicalize().map_err(|_| "invalid plugin directory")?;
    let path = crate::manifest::safe_join(&root, entry, "runtime.entry")?;
    let metadata = path.metadata().map_err(|_| "cannot inspect wasm entry")?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err("invalid wasm module size or file".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| "cannot read wasm entry")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("oversized wasm module".into());
    }
    Ok(bytes)
}

impl PluginManager {
    pub(crate) async fn validate_package_runtime(
        &self,
        package_dir: &Path,
        manifest: &PluginManifestV2,
    ) -> Result<(), String> {
        if manifest.runtime.is_process() {
            let bytes = guest_bytes(package_dir, manifest)?;
            return crate::validate_process_module(manifest, &bytes).await;
        }
        if manifest.runtime.kind == PluginRuntimeKind::WasmModule {
            return self.compile_guest(package_dir, manifest).await.map(drop);
        }
        if manifest.runtime.kind != PluginRuntimeKind::WasmJs {
            return Ok(());
        }
        let entry = manifest
            .runtime
            .entry
            .as_deref()
            .ok_or_else(|| format!("wasm_js plugin '{}' missing runtime.entry", manifest.id))?;
        let entry_path = package_dir.join(entry);
        let source = std::fs::read_to_string(&entry_path)
            .map_err(|e| format!("read plugin entry '{}': {e}", entry_path.display()))?;
        let ptc = Arc::clone(&self.ptc);
        let cache = self.profile_dir.join("cache/quickjs");
        tokio::task::spawn_blocking(move || {
            ptc.validate_js_syntax(&source)?;
            crate::wasm_host::prepare_plugin(
                ptc.as_ref(),
                &source,
                &agistack_runtime::JsExecQuota::default(),
                Some(&cache),
            )
            .map(|_| ())
        })
        .await
        .map_err(|e| format!("JS syntax validation task failed: {e}"))?
        .map_err(|e| e.to_string())
    }

    pub(crate) fn instance_source(&self, package: &str) -> Option<String> {
        self.packages
            .read()
            .ok()?
            .contains_key(package)
            .then(|| "installed".to_owned())
    }

    pub(crate) fn has_instances(&self, package: &str) -> bool {
        self.patch
            .read()
            .map_or(true, |patch| patch.instances().any(|(_, p)| p == package))
    }

    pub(crate) fn disk_package_for(&self, id: &str) -> Option<InstalledPackageState> {
        let patch = self.patch.read().ok()?;
        let package = match patch
            .plugins
            .get(id)
            .filter(|row| row.op.as_deref() == Some("insert"))
        {
            Some(row) if row.source.as_deref() == Some("installed") => row.plugin_id.as_deref()?,
            Some(_) => return None,
            None => id,
        };
        self.packages.read().ok()?.get(package).cloned()
    }

    pub(crate) async fn compile_guest(
        &self,
        dir: &std::path::Path,
        manifest: &PluginManifestV2,
    ) -> Result<Arc<dyn ZeroPrivilegePlugin>, String> {
        let ptc = Arc::clone(&self.ptc);
        let manifest = manifest.clone();
        let dir = dir.to_owned();
        tokio::task::spawn_blocking(move || {
            let bytes = guest_bytes(&dir, &manifest)?;
            ptc.compile_wasm_module(&bytes, manifest)
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|_| "wasm compiler unavailable")?
    }

    pub(crate) async fn disk_implementation(
        &self,
        pkg: &InstalledPackageState,
        replacing: bool,
    ) -> Result<Arc<dyn ZeroPrivilegePlugin>, String> {
        self.prepare_disk_implementation(pkg, replacing, false)
            .await
    }

    pub(crate) async fn prepare_disk_implementation(
        &self,
        pkg: &InstalledPackageState,
        replacing: bool,
        restoring: bool,
    ) -> Result<Arc<dyn ZeroPrivilegePlugin>, String> {
        self.revalidate_mount(pkg)?;
        if pkg.manifest.runtime.parallel {
            self.validate_parallel_candidate(&pkg.manifest)?;
        }
        if pkg.manifest.runtime.kind == PluginRuntimeKind::NativeModule {
            return Err("disk package cannot load a native factory".into());
        }
        if pkg.manifest.runtime.is_process() {
            let bytes = crate::agipkg::process_module(pkg, &self.profile_dir)?;
            return Ok(Arc::new(crate::execution::process::ProcessPlugin::new(
                pkg.manifest.clone(),
                bytes,
                self.process_diagnostics.clone(),
                restoring,
            )));
        }
        let compiled = if agistack_runtime::session_module(&pkg.manifest)
            || self
                .kernel
                .retains_policy(&pkg.manifest)
                .map_err(|e| e.to_string())?
        {
            Some(self.compile_session_pair(pkg).await?)
        } else if pkg.manifest.runtime.kind == PluginRuntimeKind::WasmModule {
            Some(self.compile_guest(&pkg.dir, &pkg.manifest).await?)
        } else {
            None
        };
        let signed_js = if pkg.manifest.runtime.bytecode_entry.is_some() {
            let profile = self.profile_dir.clone();
            let dir = pkg.dir.clone();
            tokio::task::spawn_blocking(move || crate::agipkg::trusted_bytecode(&dir, &profile))
                .await
                .map_err(|e| e.to_string())?
        } else {
            None
        };
        Ok(Arc::new(PackageZeroPrivilegePlugin {
            sidecars: self.sidecars.clone(),
            replacing,
            compiled,
            signed_js,
            package_dir: pkg.dir.clone(),
            manifest: pkg.manifest.clone(),
            ptc: Arc::clone(&self.ptc),
        }))
    }

    pub(crate) async fn activate_patch_candidate(
        &self,
        manifest: &PluginManifestV2,
        patch: &ProfilePatchFile,
        config: serde_json::Value,
        grants: Vec<String>,
    ) -> Result<(), String> {
        let id = &manifest.id;
        let package = patch
            .plugins
            .get(id)
            .and_then(|row| row.plugin_id.as_deref())
            .unwrap_or(id);
        let disk = self
            .packages
            .read()
            .map_err(|_| "plugin registry unavailable")?
            .get(package)
            .cloned();
        let plugin = match disk {
            Some(pkg) => self.disk_implementation(&pkg, false).await?,
            None => self
                .native_factories
                .read()
                .map_err(|_| "factory registry unavailable")?
                .get(package)
                .cloned()
                .ok_or("unknown plugin factory")?
                .build(),
        };
        let resource = self.resource_id_for(patch, id)?;
        self.mount_prepared(manifest, plugin, config, grants, &resource)
            .await
    }
}
