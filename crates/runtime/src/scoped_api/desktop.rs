//! Fail-closed desktop & realtime model ports on [`ScopedHostApi`] (`wasm32-clean`).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::ScopedHostApi;
use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::EffectState;
use crate::host_ports::{
    DesktopAudioOpenRequest, DesktopAudioRequest, DesktopAudioResponse, DesktopAudioStream,
    DesktopBrowserRequest, DesktopBrowserResponse, DesktopConsentProposal, DesktopConsentVerdict,
    DesktopInputRequest, DesktopInputResponse, DesktopInspectRequest, DesktopInspectResponse,
    DesktopLeaseScope, DesktopSurfaceRequest, DesktopSurfaceResponse, HostRealtimeModelBinding,
    HostRealtimeModelMetadata, ScopedDesktopPort,
};
use crate::security::PrincipalContext;

impl ScopedHostApi {
    /// Monotonic generation ID uniquely identifying this plugin activation on its [`crate::HostKernel`].
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn require_desktop_capability(
        &self,
        tenant_id: &str,
        capability: &str,
        allow_in_candidate: bool,
    ) -> RuntimeResult<()> {
        self.check_scope_with_candidate(tenant_id, capability, None, allow_in_candidate)?;
        self.kernel
            .permissions()
            .check_plugin_capability(&self.plugin_id, tenant_id, capability)
            .map_err(|reason| RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: capability.to_string(),
                reason,
            })?;
        // Re-verify ownership after checking grants to prevent TOCTOU across publication.
        self.check_scope_with_candidate(tenant_id, capability, None, allow_in_candidate)
    }

    fn prepare_desktop_call(
        &self,
        tenant_id: &str,
        capability: &str,
        allow_in_candidate: bool,
    ) -> RuntimeResult<(Arc<dyn ScopedDesktopPort>, DesktopLeaseScope)> {
        self.require_desktop_capability(tenant_id, capability, allow_in_candidate)?;
        let port = self
            .kernel
            .desktop_port()
            .ok_or_else(|| RuntimeError::Other("host desktop port is not attached".into()))?;
        self.arm_desktop_lease_cleanup(&port)?;
        let seq = self.next_desktop_lease_seq.fetch_add(1, Ordering::Relaxed);
        let scope = DesktopLeaseScope {
            plugin_id: self.plugin_id.clone(),
            generation: self.generation,
            lease_id: format!("{}:{}:{seq}", self.plugin_id, self.generation),
        };
        Ok((port, scope))
    }

    pub(super) fn arm_desktop_lease_cleanup(
        &self,
        port: &Arc<dyn ScopedDesktopPort>,
    ) -> RuntimeResult<()> {
        let mut armed = self
            .desktop_lease_cleanup_armed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *armed {
            if self.effects.state() != EffectState::Active {
                return Err(RuntimeError::Other(format!(
                    "plugin '{}' is disposing or disposed; cannot acquire desktop lease",
                    self.plugin_id
                )));
            }
            return Ok(());
        }
        let port = Arc::clone(port);
        let plugin_id = self.plugin_id.clone();
        let generation = self.generation;
        if self
            .effects
            .try_push_async(move || async move {
                let _ = port.release_plugin_generation(&plugin_id, generation).await;
            })
            .is_none()
        {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot acquire desktop lease",
                self.plugin_id
            )));
        }
        *armed = true;
        Ok(())
    }

    // ---- Fail-Closed Desktop Primitive Ports ----

    pub async fn desktop_surface_call(
        &self,
        principal: &PrincipalContext,
        request: DesktopSurfaceRequest,
    ) -> RuntimeResult<DesktopSurfaceResponse> {
        let (port, scope) = self.prepare_desktop_call(
            &principal.tenant_id,
            "desktop:surface",
            request.is_read_only(),
        )?;
        port.surface_call(principal, scope, request).await
    }

    pub async fn desktop_consent_request(
        &self,
        principal: &PrincipalContext,
        proposal: DesktopConsentProposal,
    ) -> RuntimeResult<DesktopConsentVerdict> {
        let (port, scope) =
            self.prepare_desktop_call(&principal.tenant_id, "desktop:consent", false)?;
        port.consent_request(principal, scope, proposal).await
    }

    pub async fn desktop_input_call(
        &self,
        principal: &PrincipalContext,
        request: DesktopInputRequest,
    ) -> RuntimeResult<DesktopInputResponse> {
        let (port, scope) =
            self.prepare_desktop_call(&principal.tenant_id, "desktop:input", false)?;
        port.input_call(principal, scope, request).await
    }

    pub async fn desktop_inspect_call(
        &self,
        principal: &PrincipalContext,
        request: DesktopInspectRequest,
    ) -> RuntimeResult<DesktopInspectResponse> {
        let (port, scope) = self.prepare_desktop_call(
            &principal.tenant_id,
            "desktop:inspect",
            request.is_preparation_probe(),
        )?;
        port.inspect_call(principal, scope, request).await
    }

    pub async fn desktop_browser_call(
        &self,
        principal: &PrincipalContext,
        request: DesktopBrowserRequest,
    ) -> RuntimeResult<DesktopBrowserResponse> {
        let (port, scope) =
            self.prepare_desktop_call(&principal.tenant_id, "desktop:browser_isolated", false)?;
        port.browser_call(principal, scope, request).await
    }

    pub async fn desktop_audio_call(
        &self,
        principal: &PrincipalContext,
        request: DesktopAudioRequest,
    ) -> RuntimeResult<DesktopAudioResponse> {
        let (port, scope) =
            self.prepare_desktop_call(&principal.tenant_id, "desktop:audio", false)?;
        port.audio_call(principal, scope, request).await
    }

    pub async fn desktop_open_audio_stream(
        &self,
        principal: &PrincipalContext,
        request: DesktopAudioOpenRequest,
    ) -> RuntimeResult<Box<dyn DesktopAudioStream>> {
        let (port, scope) =
            self.prepare_desktop_call(&principal.tenant_id, "desktop:audio", false)?;
        port.open_audio_stream(principal, scope, request).await
    }

    // ---- Capability-Gated Zero-Copy Active Realtime Model Binding ----

    /// Bind the active zero-copy realtime model handle inside the Host kernel (requires `"llm:bind"`).
    /// Automatically cleared by the Host's O(1) `EffectStack` disposer when this plugin unloads.
    pub fn realtime_model_bind<T: Send + Sync + 'static>(
        &self,
        provider: impl Into<String>,
        model: impl Into<String>,
        base_url: Option<String>,
        handle: Arc<T>,
    ) -> RuntimeResult<()> {
        if self.effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active realtime model",
                self.plugin_id
            )));
        }
        if !self.private_candidate() {
            if !self.is_current() {
                return Err(RuntimeError::Other(format!(
                    "plugin '{}' is no longer the current instance; cannot bind active realtime model",
                    self.plugin_id
                )));
            }
            self.current_writer()?;
        }
        self.require_capability(self.mount_tenant(), "llm:bind")?;
        let binding = HostRealtimeModelBinding::new(
            self.plugin_id.clone(),
            provider,
            model,
            base_url,
            handle,
        )
        .with_owner_generation(self.generation);
        self.kernel
            .set_active_realtime_model(&self.effects, binding)
    }

    /// Clear the active zero-copy realtime model handle inside the Host kernel if owned by
    /// this plugin activation generation (requires `"llm:bind"`).
    pub fn realtime_model_unbind(&self) -> RuntimeResult<()> {
        if self.effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot clear active realtime model",
                self.plugin_id
            )));
        }
        if !self.private_candidate() {
            if !self.is_current() {
                return Err(RuntimeError::Other(format!(
                    "plugin '{}' is no longer the current instance; cannot clear active realtime model",
                    self.plugin_id
                )));
            }
            self.current_writer()?;
        }
        self.require_capability(self.mount_tenant(), "llm:bind")?;
        self.kernel
            .clear_active_realtime_model(&self.effects, &self.plugin_id, self.generation)
    }

    /// Read the currently bound active realtime model handle from the Host kernel
    /// (requires `"llm:realtime"` on caller and live `"llm:bind"` on the binding owner).
    pub fn realtime_model_handle<T: Send + Sync + 'static>(
        &self,
    ) -> RuntimeResult<Option<(HostRealtimeModelMetadata, Arc<T>)>> {
        self.require_capability(self.mount_tenant(), "llm:realtime")?;
        let Some(binding) = self.kernel.active_realtime_model_binding() else {
            return Ok(None);
        };
        let tenant = self
            .kernel
            .events()
            .execution_tenant()
            .unwrap_or_else(|| self.mount_tenant().to_string());
        if self
            .kernel
            .permissions()
            .check_plugin_capability(&binding.metadata.owner_plugin, &tenant, "llm:bind")
            .is_err()
        {
            return Ok(None);
        }
        let handle = binding.downcast::<T>().ok_or_else(|| {
            RuntimeError::Other(format!(
                "bound realtime model handle owned by '{}' does not match requested type",
                binding.metadata.owner_plugin
            ))
        })?;
        Ok(Some((binding.metadata, handle)))
    }
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "realtime_tests.rs"]
mod realtime_tests;
