//! Fail-Closed `ScopedHostApi` handle passed to every `ZeroPrivilegePlugin` (`wasm32-clean`).

use std::sync::Arc;

mod events;
pub mod guest;
pub mod service;
mod transport;

use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::{EffectStack, EffectState};
use crate::event_bus::{EventEnvelope, EventInterceptor, EventRequestHandler, EventSubscriber};
use crate::host_api::HostKernel;
use crate::host_ports::{
    HostModelBinding, HostModelMetadata, SandboxAvailability, SandboxExecRequest,
    SandboxExecResult, ScopedSecretPort,
};
use crate::manifest::{PluginManifestV2, PluginRouteSpec, RouteAuthMode};
use crate::routes::{normalize_relative_path, PluginRouteHandler, RegisteredRouteInfo};
use crate::security::PrincipalContext;
use crate::volatile::{SettingsLookupContext, Volatile, VolatileReader};
use crate::waterfall::WaterfallTerminal;
use crate::ws_routes::{auth_mode_is_at_least_as_strict, ScopedWsHandler, ScopedWsPort};

/// The ONLY Host handle exposed to plugins during `activate(&self, host)`.
///
/// Every method enforces Fail-Closed capability checks against
/// [`crate::PermissionGrantTable`] and strict `(tenant_id, plugin_id)` isolation.
#[derive(Clone)]
pub struct ScopedHostApi {
    pub(crate) service: Option<service::Service>,
    pub(crate) package_id: String,
    pub(crate) resource_id: String,
    pub(crate) plugin_id: String,
    pub(crate) manifest: PluginManifestV2,
    pub(crate) effects: EffectStack,
    pub(crate) config_cell: Arc<Volatile<Value>>,
    pub(crate) kernel: HostKernel,
}

impl ScopedHostApi {
    /// Factory identity remains stable even when the runtime ID is a profile row.
    pub fn package_id(&self) -> &str {
        &self.package_id
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn runtime_profile(&self) -> &str {
        self.kernel.context().label()
    }

    pub fn manifest(&self) -> &PluginManifestV2 {
        &self.manifest
    }

    pub fn effects(&self) -> &EffectStack {
        &self.effects
    }

    pub fn scope(&self) -> &crate::ScopePath {
        self.kernel.scope()
    }

    pub(crate) fn mount_tenant(&self) -> &str {
        self.scope().tenant_id().unwrap_or("*")
    }

    pub fn bind_execution(
        &self,
        caller: &PrincipalContext,
    ) -> RuntimeResult<crate::ExecutionBinding> {
        self.kernel.events().bind_execution(self.scope(), caller)
    }

    pub fn is_current(&self) -> bool {
        self.effects.state() == EffectState::Active
            && !self.private_candidate()
            && self
                .kernel
                .context()
                .settings()
                .owns_cell(&format!("plugin:{}", self.plugin_id), &self.config_cell)
    }

    pub fn on_published<F, Fut>(&self, start: F) -> RuntimeResult<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let live = self.clone();
        self.kernel.after_publication(Box::pin(async move {
            if live.is_current() {
                start().await;
            }
        }))
    }

    pub(crate) fn private_candidate(&self) -> bool {
        self.manifest.runtime.parallel
            && crate::registry::in_lifecycle_view()
            && self
                .kernel
                .events()
                .inner
                .current()
                .is_some_and(|branch| branch.tracks(&self.effects))
    }

    fn check_scope(&self, tenant_id: &str, capability: &str) -> RuntimeResult<()> {
        self.check_scope_for(tenant_id, capability, None)
    }

    fn check_scope_for(
        &self,
        tenant_id: &str,
        capability: &str,
        principal: Option<&PrincipalContext>,
    ) -> RuntimeResult<()> {
        let retained = || {
            // User grants and plugin grants are separate namespaces. Verify
            // the old declaration here as well as the live role below, so
            // neither a wider replacement nor an expired role grants access.
            if let Some(p) = principal {
                if !self.manifest.permissions.declares.iter().any(|d| {
                    d.id == capability
                        && (p.has_permission(capability) || d.default_roles.contains(&p.role))
                }) {
                    return false;
                }
            }
            self.kernel.events().retired_allows(
                self.scope(),
                &self.effects,
                tenant_id,
                principal.is_none().then_some(capability),
            )
        };
        let reason = if self.effects.state() != EffectState::Active
            || !self
                .kernel
                .context()
                .settings()
                .owns_cell(&format!("plugin:{}", self.plugin_id), &self.config_cell)
                && !retained()
        {
            "plugin instance is no longer active"
        } else if self.private_candidate()
            && !self.preparation_read(capability)
            && ![
                "event:handle:",
                "event:subscribe:",
                "event:intercept:",
                "route:register:",
                "projection:register:",
                "settings:validate",
            ]
            .iter()
            .any(|prefix| capability.starts_with(prefix))
        {
            "parallel candidate may only register until published"
        } else if self
            .scope()
            .tenant_id()
            .is_some_and(|bound| bound != tenant_id)
        {
            "caller tenant is outside the plugin scope"
        } else {
            return Ok(());
        };
        self.kernel.permissions().record_audit(
            &self.plugin_id,
            tenant_id,
            capability,
            false,
            reason,
        );
        Err(RuntimeError::PermissionDenied {
            plugin: self.plugin_id.clone(),
            capability: capability.into(),
            reason: reason.into(),
        })
    }

    /// Validate a live grant before accessing a private native resource.
    pub fn require_capability(&self, tenant_id: &str, capability: &str) -> RuntimeResult<()> {
        self.check_scope(tenant_id, capability)?;
        self.kernel
            .permissions()
            .check_plugin_capability(&self.plugin_id, tenant_id, capability)
            .map_err(|reason| RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: capability.to_string(),
                reason,
            })?;
        // A concurrent publication can swap grants after the first ownership
        // check. A previous row must never consume its successor's grant.
        self.check_scope(tenant_id, capability)
    }

    // ---- Routes API ----

    /// Register an HTTP handler for a route declared in `manifest.routes`.
    /// Mounted strictly at `/api/v1/p/{plugin_id}{path}` and auto-unregistered on dispose.
    pub fn routes_register(
        &self,
        method: &str,
        relative_path: &str,
        handler: PluginRouteHandler,
    ) -> RuntimeResult<RegisteredRouteInfo> {
        let method_upper = method.trim().to_ascii_uppercase();
        let spec = self
            .manifest
            .routes
            .iter()
            .find(|r| {
                r.method.eq_ignore_ascii_case(&method_upper) && r.path == relative_path
            })
            .ok_or_else(|| {
                let cap = format!("route:register:{relative_path}");
                let reason = format!(
                    "route '{method_upper} {relative_path}' is not declared in plugin '{}' manifest",
                    self.plugin_id
                );
                self.kernel
                    .permissions()
                    .record_audit(&self.plugin_id, self.mount_tenant(), &cap, false, &reason);
                RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap,
                    reason,
                }
            })?;

        let cap = format!("route:register:{relative_path}");
        self.require_capability(self.mount_tenant(), &cap)?;
        let handler = self.bound_http_handler(cap, handler);
        self.kernel
            .routes()
            .register(&self.plugin_id, spec, handler, &self.effects)
    }

    /// Register a transport-agnostic WebSocket handler for a `WS` route declared
    /// in `manifest.routes`. Enforces Fail-Closed `route:register:{path}`, prevents
    /// auth/permission downgrade relative to the manifest, and unregisters on dispose.
    pub fn ws_register(
        &self,
        relative_path: &str,
        auth: RouteAuthMode,
        permission: Option<String>,
        handler: ScopedWsHandler,
    ) -> RuntimeResult<RegisteredRouteInfo> {
        let normalized_req = normalize_relative_path(relative_path)?;
        let cap = format!("route:register:{normalized_req}");
        let declared = self
            .manifest
            .routes
            .iter()
            .find(|r| {
                r.method.eq_ignore_ascii_case("WS")
                    && normalize_relative_path(&r.path).is_ok_and(|norm| norm == normalized_req)
            })
            .ok_or_else(|| {
                let reason = format!(
                    "WS route 'WS {normalized_req}' is not declared in plugin '{}' manifest",
                    self.plugin_id
                );
                self.kernel.permissions().record_audit(
                    &self.plugin_id,
                    self.mount_tenant(),
                    &cap,
                    false,
                    &reason,
                );
                RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap.clone(),
                    reason,
                }
            })?;

        if !auth_mode_is_at_least_as_strict(declared.auth, auth) {
            let reason = format!(
                "WS route 'WS {normalized_req}' cannot weaken declared auth mode ({:?} -> {:?})",
                declared.auth, auth
            );
            self.kernel.permissions().record_audit(
                &self.plugin_id,
                self.mount_tenant(),
                &cap,
                false,
                &reason,
            );
            return Err(RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: cap,
                reason,
            });
        }

        if let Some(declared_perm) = declared.permission.as_deref() {
            if permission.as_deref() != Some(declared_perm) {
                let reason = format!(
                    "WS route 'WS {normalized_req}' cannot drop or alter declared permission '{declared_perm}'"
                );
                self.kernel.permissions().record_audit(
                    &self.plugin_id,
                    self.mount_tenant(),
                    &cap,
                    false,
                    &reason,
                );
                return Err(RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap,
                    reason,
                });
            }
        }

        self.require_capability(self.mount_tenant(), &cap)?;

        let handler = self.bound_ws_handler(cap, handler);
        let effective_spec = PluginRouteSpec {
            response_mode: crate::RouteResponseMode::DuplexWs,
            method: "WS".to_string(),
            path: normalized_req,
            auth,
            permission: permission.or_else(|| declared.permission.clone()),
            description: declared.description.clone(),
            request_schema: declared.request_schema.clone(),
            response_schema: declared.response_schema.clone(),
        };
        self.kernel.ws_routes().register_ws(
            &self.plugin_id,
            &effective_spec,
            handler,
            &self.effects,
        )
    }

    // ---- Isolated Settings API ----

    /// Keep a live read handle for an executor. Changes go through
    /// [`Self::settings_update`] for validation, ownership and lifecycle checks.
    ///
    /// ```compile_fail
    /// fn bypass(api: &agistack_runtime::ScopedHostApi) {
    ///     api.settings_cell().set(serde_json::json!({}));
    /// }
    /// ```
    pub fn settings_cell(&self) -> VolatileReader<Value> {
        Arc::clone(&self.config_cell).into()
    }

    pub fn settings_get(&self) -> Value {
        (*self.config_cell.get()).clone()
    }

    pub fn settings_resolve(&self, ctx: &SettingsLookupContext) -> Value {
        if self.effects.state() != EffectState::Active {
            return Value::Null;
        }
        let mut ctx = ctx.clone();
        if let Some(tenant) = self.scope().tenant_id() {
            ctx.tenant_id = Some(tenant.into());
        }
        if let Some(workspace) = self.scope().workspace_id() {
            ctx.workspace_id = Some(workspace.into());
        }
        let ns = format!("plugin:{}", self.plugin_id);
        self.kernel
            .context()
            .settings()
            .resolve_bound(&ns, &ctx, &self.config_cell)
            .or_else(|| {
                self.kernel
                    .events()
                    .retired_settings(self.scope(), &self.plugin_id, &self.effects)?
                    .resolve(&ctx)
            })
            .unwrap_or(Value::Null)
    }

    pub fn settings_update(&self, value: Value) -> RuntimeResult<u64> {
        self.check_scope(self.mount_tenant(), "settings:update")?;
        let ns = format!("plugin:{}", self.plugin_id);
        self.kernel
            .context()
            .settings()
            .update_bound(&ns, value, None, Some(&self.config_cell))
            .map_err(RuntimeError::Other)
    }

    /// Perform a read-modify-write without overwriting concurrent settings changes.
    pub fn settings_edit(&self, edit: impl FnOnce(&mut Value)) -> RuntimeResult<u64> {
        self.check_scope(self.mount_tenant(), "settings:update")?;
        let ns = format!("plugin:{}", self.plugin_id);
        let settings = self.kernel.context().settings();
        let revision = settings
            .revision(&ns)
            .ok_or_else(|| RuntimeError::Other("settings unavailable".into()))?;
        let mut value = self.settings_get();
        edit(&mut value);
        settings
            .update_bound(&ns, value, Some(revision), Some(&self.config_cell))
            .map_err(RuntimeError::Other)
    }

    /// Validate edits to this instance's settings before publication.
    pub fn register_settings_validator(
        &self,
        validator: impl Fn(&Value) -> Result<(), String> + Send + Sync + 'static,
    ) -> RuntimeResult<()> {
        self.check_scope(self.mount_tenant(), "settings:validate")?;
        self.kernel
            .context()
            .settings()
            .register_bound_validator(
                &format!("plugin:{}", self.plugin_id),
                &self.effects,
                Some(&self.config_cell),
                validator,
            )
            .map_err(RuntimeError::Other)
    }

    /// Compare both sides of an atomic update without retaining secret snapshots.
    pub fn on_settings_update(&self, cb: impl Fn(&Value, &Value) + Send + Sync + 'static) {
        self.config_cell.subscribe_change(&self.effects, cb);
    }

    pub fn on_settings_change<F>(&self, cb: F)
    where
        F: Fn(&Value) + Send + Sync + 'static,
    {
        self.config_cell.subscribe(&self.effects, cb);
    }

    fn current_writer(&self) -> RuntimeResult<()> {
        if self.manifest.runtime.parallel
            && !self.is_current()
            && (self.has_stream_policy() || self.private_candidate())
        {
            return Err(RuntimeError::Other("inactive writer".into()));
        }
        Ok(())
    }

    // ---- Isolated Secrets API ----

    fn checked_secret_port(
        &self,
        tenant_id: &str,
        key: &str,
    ) -> RuntimeResult<Arc<dyn ScopedSecretPort>> {
        const CAPABILITY: &str = "secret:self";
        self.require_capability(tenant_id, CAPABILITY)?;
        // Host configuration and rollback records share the row's resource
        // ID. The vault uses the original key bytes as authenticated data.
        if key.starts_with("__host_cfg") {
            let reason = "secret key is reserved for host configuration";
            self.kernel.permissions().record_audit(
                &self.plugin_id,
                tenant_id,
                CAPABILITY,
                false,
                reason,
            );
            return Err(RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: CAPABILITY.into(),
                reason: reason.into(),
            });
        }
        self.kernel
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))
    }

    pub async fn secret_get(&self, tenant_id: &str, key: &str) -> RuntimeResult<Option<String>> {
        self.checked_secret_port(tenant_id, key)?
            .get_secret(tenant_id, &self.resource_id, key)
            .await
    }

    pub async fn secret_set(&self, tenant_id: &str, key: &str, value: &str) -> RuntimeResult<()> {
        self.current_writer()?;
        self.checked_secret_port(tenant_id, key)?
            .set_secret(tenant_id, &self.resource_id, key, value)
            .await
    }

    pub async fn secret_delete(&self, tenant_id: &str, key: &str) -> RuntimeResult<bool> {
        self.current_writer()?;
        self.checked_secret_port(tenant_id, key)?
            .delete_secret(tenant_id, &self.resource_id, key)
            .await
    }

    // ---- Isolated KV Storage API ----

    pub async fn storage_append_once(
        &self,
        tenant: &str,
        prefix: &str,
        item: &str,
        value: Value,
    ) -> RuntimeResult<Value> {
        let cap = "storage:kv:self";
        self.require_capability(tenant, cap)?;
        if self.private_candidate()
            || prefix.is_empty()
            || item.is_empty()
            || prefix.len() + item.len() + 17 > 512
            || prefix.contains(char::is_control)
            || item.contains(char::is_control)
        {
            return Err(RuntimeError::Other("invalid append identity".into()));
        }
        self.kernel
            .storage_port()?
            .append_once(
                tenant,
                &self.resource_id,
                prefix,
                item,
                value,
                self.capability_check(tenant, cap),
            )
            .await
    }

    pub async fn storage_get(&self, tenant_id: &str, key: &str) -> RuntimeResult<Option<Value>> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        port.get_value(tenant_id, &self.resource_id, key).await
    }

    pub async fn storage_set(&self, tenant_id: &str, key: &str, value: Value) -> RuntimeResult<()> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        self.current_writer()?;
        port.set_value(tenant_id, &self.resource_id, key, value)
            .await
    }

    pub async fn storage_delete(&self, tenant_id: &str, key: &str) -> RuntimeResult<bool> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        self.current_writer()?;
        port.delete_value(tenant_id, &self.resource_id, key).await
    }

    pub async fn storage_list(&self, tenant_id: &str, prefix: &str) -> RuntimeResult<Vec<String>> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        port.list_keys(tenant_id, &self.resource_id, prefix).await
    }

    // ---- Capability-Gated Zero-Copy Active Model Binding ----

    /// Bind the active zero-copy model handle inside the Host kernel (requires `"llm:bind"`).
    /// Automatically cleared by the Host's O(1) `EffectStack` disposer when this plugin unloads.
    pub fn model_bind<T: Send + Sync + 'static>(
        &self,
        provider: impl Into<String>,
        model: impl Into<String>,
        llm_intelligence: bool,
        context_limit: Option<usize>,
        handle: Arc<T>,
    ) -> RuntimeResult<()> {
        if self.effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active model",
                self.plugin_id
            )));
        }
        if !self.private_candidate() {
            self.current_writer()?;
        }
        self.require_capability(self.mount_tenant(), "llm:bind")?;
        let binding = HostModelBinding::new(
            self.plugin_id.clone(),
            provider,
            model,
            llm_intelligence,
            context_limit,
            handle,
        );
        self.kernel.set_active_model(&self.effects, binding)
    }

    /// Read the currently bound active model handle from the Host kernel (requires `"llm:use"`).
    pub fn model_current<T: Send + Sync + 'static>(
        &self,
    ) -> RuntimeResult<Option<(HostModelMetadata, Arc<T>)>> {
        self.require_capability(self.mount_tenant(), "llm:use")?;
        let Some(binding) = self.kernel.active_model_binding() else {
            return Ok(None);
        };
        let handle = binding.downcast::<T>().ok_or_else(|| {
            RuntimeError::Other(format!(
                "bound model handle owned by '{}' does not match requested type",
                binding.metadata.owner_plugin
            ))
        })?;
        Ok(Some((binding.metadata, handle)))
    }

    // ---- Host Security & Sandbox Primitives ----

    pub fn check_principal_permission(
        &self,
        principal: &PrincipalContext,
        required_permission: &str,
    ) -> RuntimeResult<()> {
        let check =
            || self.check_scope_for(&principal.tenant_id, required_permission, Some(principal));
        check()?;
        self.kernel
            .permissions()
            .check_principal_permission(principal, required_permission)
            .map_err(|reason| RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: required_permission.to_string(),
                reason,
            })?;
        check()
    }

    pub async fn sandbox_exec(
        &self,
        principal: &PrincipalContext,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let port = self
            .kernel
            .sandbox_port()
            .ok_or_else(|| RuntimeError::Other("host sandbox engine is not attached".into()))?;
        port.exec(principal, &self.plugin_id, request).await
    }

    pub async fn sandbox_fs(
        &self,
        principal: &PrincipalContext,
        request: crate::host_ports::SandboxFsRequest,
    ) -> RuntimeResult<crate::host_ports::SandboxFsResult> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let port = self
            .kernel
            .sandbox_port()
            .ok_or_else(|| RuntimeError::Other("host sandbox engine is not attached".into()))?;
        port.fs_op(principal, &self.plugin_id, request).await
    }

    pub fn sandbox_uses_remote_fs(&self, session_id: Option<&str>) -> bool {
        self.kernel
            .sandbox_port()
            .is_some_and(|port| port.uses_remote_fs(session_id))
    }

    /// Bind the active zero-copy cloud sandbox provider handle inside the Host kernel
    /// (requires `"sandbox:provider:bind"`). Automatically cleared when this plugin unloads.
    pub fn sandbox_provider_bind<T: Send + Sync + 'static>(
        &self,
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        remote_fs_enabled: bool,
        handle: Arc<T>,
    ) -> RuntimeResult<()> {
        if self.effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active sandbox provider",
                self.plugin_id
            )));
        }
        self.require_capability(self.mount_tenant(), "sandbox:provider:bind")?;
        let binding = crate::host_ports::HostSandboxProviderBinding::new(
            self.plugin_id.clone(),
            provider_id,
            display_name,
            remote_fs_enabled,
            handle,
        );
        self.kernel
            .set_active_sandbox_provider(&self.effects, binding)
    }

    /// Read the currently bound active cloud sandbox provider handle (requires `"sandbox:exec"`).
    pub fn sandbox_provider_current<T: Send + Sync + 'static>(
        &self,
    ) -> RuntimeResult<Option<(crate::host_ports::HostSandboxProviderMetadata, Arc<T>)>> {
        self.require_capability(self.mount_tenant(), "sandbox:exec")?;
        let Some(binding) = self.kernel.active_sandbox_provider_binding() else {
            return Ok(None);
        };
        let handle = binding.downcast::<T>().ok_or_else(|| {
            RuntimeError::Other(format!(
                "bound sandbox provider owned by '{}' does not match requested type",
                binding.metadata.owner_plugin
            ))
        })?;
        Ok(Some((binding.metadata, handle)))
    }

    pub async fn sandbox_image_available(
        &self,
        principal: &PrincipalContext,
        image: &str,
    ) -> RuntimeResult<bool> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let Some(port) = self.kernel.sandbox_port() else {
            return Ok(false);
        };
        port.docker_image_available(image).await
    }

    pub async fn sandbox_availability(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<SandboxAvailability> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let Some(port) = self.kernel.sandbox_port() else {
            return Ok(SandboxAvailability::default());
        };
        port.availability().await
    }

    // ---- Lifecycle Cleanup ----

    pub fn on_dispose_sync<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        self.effects.push_sync(f);
    }

    pub fn on_dispose_async<F, Fut>(&self, f: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.effects.push_async(f);
    }
}

#[test]
fn retiring_user_permissions_require_original_and_live_authority() {
    use crate::{DeclaredPermission, PluginRuntimeKind, ZeroPrivilegePlugin};
    use std::sync::OnceLock;
    const ROW: &str = "demo.actor";
    const PERMISSION: &str = "demo.actor:write";

    struct Actor {
        roles: Vec<String>,
        api: Arc<OnceLock<ScopedHostApi>>,
    }
    #[async_trait::async_trait]
    impl ZeroPrivilegePlugin for Actor {
        fn manifest(&self) -> PluginManifestV2 {
            let mut spec =
                PluginManifestV2::new(ROW, "actor", "1.0.0", PluginRuntimeKind::NativeModule);
            spec.permissions.declares.push(DeclaredPermission {
                id: PERMISSION.into(),
                description: "submit".into(),
                default_roles: self.roles.clone(),
            });
            spec
        }
        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            assert!(self.api.set(host.clone()).is_ok());
            Ok(())
        }
    }

    futures::executor::block_on(async {
        let host = HostKernel::new("test");
        let before = Arc::new(OnceLock::new());
        host.mount_plugin(
            Arc::new(Actor {
                roles: vec!["member".into(), "owner".into()],
                api: before.clone(),
            }),
            None,
            None,
        )
        .await
        .unwrap();
        let old = before.get().unwrap();
        let caller = |tenant: &str, role: &str| {
            let mut p = PrincipalContext::anonymous(tenant);
            p.role = role.into();
            p
        };
        let owner = caller("a", "owner");
        let admission = host.events().bind_execution(host.scope(), &owner).unwrap();
        let change = host.defer_lifecycle([ROW].into_iter()).unwrap();
        change.preserve_executions(ROW).unwrap();
        change
            .view()
            .run(async {
                host.unload_plugin(ROW, false).await.unwrap();
                host.mount_plugin(
                    Arc::new(Actor {
                        roles: vec!["viewer".into(), "owner".into()],
                        api: Default::default(),
                    }),
                    None,
                    None,
                )
                .await
                .unwrap();
            })
            .await;
        change.commit().await;
        let allowed = |p: &PrincipalContext| {
            admission.select(|| old.check_principal_permission(p, PERMISSION).is_ok())
        };
        assert!(allowed(&owner));
        assert!(!allowed(&caller("b", "owner")));
        assert!(!allowed(&caller("a", "member")));
        assert!(!allowed(&caller("a", "viewer")));
        assert!(!admission.select(|| old.require_capability("a", PERMISSION).is_ok()));
        host.unload_plugin(ROW, false).await.unwrap();
        assert!(!allowed(&owner));
    });
}
