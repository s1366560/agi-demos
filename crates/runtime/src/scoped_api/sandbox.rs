//! Sandbox ports and provider lifetimes within a single plugin scope.
use super::*;

impl ScopedHostApi {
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
}
