use super::wasm_host::WasmPluginToolHost;
use agistack_runtime::scoped_api::guest::{GuestCallbacks, GuestEventKind};
use agistack_runtime::{
    route_handler, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi, WasmJsExecutorPort, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// Disk-installed external plugin adapter implementing [`ZeroPrivilegePlugin`]
/// strictly through [`ScopedHostApi`].
pub(crate) struct PackageZeroPrivilegePlugin {
    pub(crate) sidecars: super::PublishedSidecars,
    pub(crate) replacing: bool,
    pub(crate) package_dir: PathBuf,
    pub(crate) manifest: PluginManifestV2,
    pub(crate) ptc: Arc<dyn WasmJsExecutorPort>,
    pub(crate) signed_js: Option<Vec<u8>>,
    pub(crate) compiled: Option<Arc<dyn ZeroPrivilegePlugin>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for PackageZeroPrivilegePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let plugin_id = host.plugin_id().to_owned();

        if self.manifest.runtime.kind == PluginRuntimeKind::WasmModule {
            self.compiled
                .as_ref()
                .ok_or_else(|| RuntimeError::Other("missing compiled backend".into()))?
                .activate(host)
                .await?;
        }

        // 1. Activate QuickJS-NG WASM runtime (Tools + HTTP Routes + Events).
        if self.manifest.runtime.kind == PluginRuntimeKind::WasmJs {
            let mut manifest = self.manifest.clone();
            manifest.id = plugin_id.clone();
            let wasm = WasmPluginToolHost::from_runtime_spec_source(
                &manifest.id,
                &self.package_dir,
                &manifest.runtime,
                Arc::clone(&self.ptc),
                host.settings_cell(),
            )
            .map_err(RuntimeError::Other)?
            .with_verified_code(self.signed_js.as_deref())?;
            // Fail while the package transaction can still restore the old
            // implementation, before registering any handlers or host access.
            wasm.preflight(&manifest, self.signed_js.as_deref()).await?;
            let wasm = Arc::new(wasm.with_host(host.clone()));

            let disposable = Arc::clone(&wasm);
            host.effects().push_async(move || async move {
                disposable.dispose().await;
            });

            agistack_runtime::scoped_api::guest::bind_guest(host, wasm.clone())?;

            // Register declared isolated HTTP routes `/api/v1/p/{plugin_id}{path}`.
            for route in &self.manifest.routes {
                if route.method.eq_ignore_ascii_case("WS") {
                    return Err(RuntimeError::Other(
                        "unsupported QuickJS WebSocket route".into(),
                    ));
                }
                let w = Arc::clone(&wasm);
                host.routes_register(
                    &route.method,
                    &route.path,
                    route_handler(move |req| {
                        let w_inner = Arc::clone(&w);
                        async move { w_inner.call_route(req).await }
                    }),
                )?;
            }
        }

        // 2. Mount declarative Skills/Workflows/Rules via decoupled Host Event Bus requests.
        let system = PrincipalContext::system();
        let assets = &self.manifest.assets;
        for (rel, mount, unmount) in [
            (&assets.skills_dir, "skills.mount_dir", "skills.unmount_dir"),
            (
                &assets.workflows_dir,
                "workflows.mount_dir",
                "workflows.unmount_dir",
            ),
            (&assets.rules_dir, "rules.mount_dir", "rules.unmount_dir"),
        ] {
            let Some(rel) = rel else { continue };
            let mount_id = host.execution_activation(&plugin_id);
            let dir = self.package_dir.join(rel);
            if !dir.is_dir() {
                if self.manifest.runtime.parallel {
                    return Err(RuntimeError::Other("missing package directory".into()));
                }
                continue;
            }
            if let Err(err) = host
                .events_request_with_cleanup(
                    &system,
                    mount,
                    json!({ "plugin_id": plugin_id, "mount_id": mount_id, "dir": dir.to_string_lossy() }),
                    unmount,
                    json!({ "plugin_id": plugin_id, "mount_id": mount_id }),
                )
                .await
            {
                if self.manifest.runtime.parallel { return Err(err); }
                tracing::warn!(plugin = %plugin_id, topic = mount, error = %err, "failed to mount plugin directory");
            }
        }

        // 3. Connect declared MCP servers (including declarative sidecars) via Host Event Bus.
        super::mcp_sidecar::activate_mcp_servers(
            &self.manifest,
            host,
            &plugin_id,
            self.replacing,
            &self.package_dir,
            &self.sidecars,
        )
        .await?;

        Ok(())
    }
}

#[cfg(test)]
#[path = "fiber_bridge_tests.rs"]
mod tests;

#[async_trait]
impl GuestCallbacks for WasmPluginToolHost {
    async fn tool(
        &self,
        name: &str,
        args: Value,
        principal: PrincipalContext,
    ) -> RuntimeResult<Value> {
        self.call_tool_with_principal(name, &args.to_string(), principal)
            .await
            .map(Value::String)
    }

    async fn event(
        &self,
        kind: GuestEventKind,
        env: agistack_runtime::EventEnvelope,
    ) -> RuntimeResult<Value> {
        match kind {
            GuestEventKind::Subscribe => self.call_event(env).await,
            GuestEventKind::Request => self.call_event_request(env).await,
            GuestEventKind::Intercept => self.call_event_intercept(env).await,
        }
        .map_err(RuntimeError::Other)
    }
}
