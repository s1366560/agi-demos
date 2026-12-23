//! Desktop port attachment and optional Realtime multimodal model slot on
//! [`HostKernel`] (`wasm32-clean`).

use std::sync::Arc;

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::{EffectStack, EffectState};
use crate::host_ports::{HostRealtimeModelBinding, HostRealtimeModelMetadata, ScopedDesktopPort};

use super::HostKernel;

impl HostKernel {
    pub fn attach_desktop_port(&self, port: Arc<dyn ScopedDesktopPort>) {
        if let Ok(mut guard) = self.desktop.write() {
            *guard = Some(port);
        }
    }

    pub fn desktop_port(&self) -> Option<Arc<dyn ScopedDesktopPort>> {
        self.desktop.read().ok().and_then(|g| g.clone())
    }

    /// Bind the active realtime model handle for an active plugin [`EffectStack`].
    pub fn set_active_realtime_model(
        &self,
        effects: &EffectStack,
        binding: HostRealtimeModelBinding,
    ) -> RuntimeResult<()> {
        let mut guard = self
            .active_realtime_model
            .write()
            .map_err(|_| RuntimeError::Other("active realtime model lock poisoned".into()))?;
        if effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active realtime model",
                binding.metadata.owner_plugin
            )));
        }
        *guard = Some(binding);
        Ok(())
    }

    pub(crate) fn active_realtime_model_binding(&self) -> Option<HostRealtimeModelBinding> {
        self.active_realtime_model
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Return metadata for the currently bound active realtime model.
    pub fn active_realtime_model_metadata(&self) -> Option<HostRealtimeModelMetadata> {
        self.active_realtime_model
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|b| b.metadata.clone()))
    }

    /// Return both metadata and downcast handle for the currently bound active realtime model.
    pub fn active_realtime_model_handle<T: Send + Sync + 'static>(
        &self,
    ) -> Option<(HostRealtimeModelMetadata, Arc<T>)> {
        let binding = self.active_realtime_model_binding()?;
        let typed = binding.downcast::<T>()?;
        Some((binding.metadata, typed))
    }

    /// Clear the active realtime model binding if owned by `(plugin_id, owner_generation)`
    /// for an active [`EffectStack`].
    pub(crate) fn clear_active_realtime_model(
        &self,
        effects: &EffectStack,
        plugin_id: &str,
        owner_generation: u64,
    ) -> RuntimeResult<()> {
        let mut guard = self
            .active_realtime_model
            .write()
            .map_err(|_| RuntimeError::Other("active realtime model lock poisoned".into()))?;
        if effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{plugin_id}' is disposing or disposed; cannot clear active realtime model"
            )));
        }
        if guard.as_ref().is_some_and(|binding| {
            binding.metadata.owner_plugin == plugin_id
                && binding.owner_generation() == owner_generation
        }) {
            *guard = None;
        }
        Ok(())
    }

    /// Clear the active realtime model binding only if owned by `(plugin_id, owner_generation)`.
    pub(crate) fn clear_active_realtime_model_if_owner_generation(
        &self,
        plugin_id: &str,
        owner_generation: u64,
    ) {
        if let Ok(mut guard) = self.active_realtime_model.write() {
            if guard.as_ref().is_some_and(|binding| {
                binding.metadata.owner_plugin == plugin_id
                    && binding.owner_generation() == owner_generation
            }) {
                *guard = None;
            }
        }
    }

    /// Clear the active realtime model binding if it is owned by `plugin_id`.
    pub fn clear_active_realtime_model_if_owner(&self, plugin_id: &str) {
        if let Ok(mut guard) = self.active_realtime_model.write() {
            if guard
                .as_ref()
                .is_some_and(|binding| binding.metadata.owner_plugin == plugin_id)
            {
                *guard = None;
            }
        }
    }
}
