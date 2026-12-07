//! Canonical first-party Capability Seam registration under protocol_v2 (ADR-0016).
//!
//! Mounts all 10 canonical seam contracts (`CANONICAL_SEAM_SERVICES`) inside an
//! active `DesktopSidecarHost` `PluginDefinitionV2` fiber so generation unload
//! cleanly unwinds every mounted seam via `ContextV2::effect`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agistack_plugin_host::{
    desktop_sidecar_host_definition_v2, desktop_sidecar_http_routes_definition_v2,
    parse_profile_snapshot_v2, ContextV2, DataPlaneTargetV2, GenerationManagerV2, LoaderV2,
    PluginDefinitionV2, PluginModuleRuntimeV2, RuntimeV2Error, CANONICAL_SEAM_SERVICES,
    DESKTOP_SIDECAR_HOST_MODULE_REF_V2, DESKTOP_SIDECAR_HTTP_ROUTES_MODULE_REF_V2,
};
use async_trait::async_trait;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SidecarSeamRegistration {
    pub(super) service_id: &'static str,
    pub(super) owner_entry_id: String,
    pub(super) generation: u64,
}

#[derive(Default, Clone)]
pub(super) struct SidecarSeamRegistryV2 {
    active: Arc<Mutex<BTreeMap<&'static str, SidecarSeamRegistration>>>,
}

impl SidecarSeamRegistryV2 {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn mount_canonical_seams(
        &self,
        ctx: &ContextV2,
        generation: u64,
    ) -> Result<usize, RuntimeV2Error> {
        let entry_id = ctx.entry_id().to_string();
        {
            let mut guard = self
                .active
                .lock()
                .map_err(|_| RuntimeV2Error::ServiceTypeMismatch("sidecar_seams_v2".into()))?;
            for &service_id in CANONICAL_SEAM_SERVICES.iter() {
                guard.insert(
                    service_id,
                    SidecarSeamRegistration {
                        service_id,
                        owner_entry_id: entry_id.clone(),
                        generation,
                    },
                );
            }
        }

        let active = Arc::clone(&self.active);
        ctx.effect(
            format!("sidecar.canonical_seams.gen-{generation}"),
            Box::new(move || {
                let active = Arc::clone(&active);
                Box::pin(async move {
                    if let Ok(mut guard) = active.lock() {
                        guard.retain(|_, reg| reg.generation != generation);
                    }
                    Ok(())
                })
            }),
        )?;

        Ok(CANONICAL_SEAM_SERVICES.len())
    }

    pub(super) fn registered_seams(&self) -> Vec<&'static str> {
        self.active
            .lock()
            .map(|guard| guard.keys().copied().collect())
            .unwrap_or_default()
    }
}

struct SidecarSeamHostModuleV2 {
    inner: Arc<dyn PluginModuleRuntimeV2>,
    registry: SidecarSeamRegistryV2,
    generation: u64,
}

#[async_trait]
impl PluginModuleRuntimeV2 for SidecarSeamHostModuleV2 {
    async fn apply(
        &self,
        context: &mut ContextV2,
        config: &BTreeMap<String, Value>,
    ) -> Result<(), RuntimeV2Error> {
        self.inner.apply(context, config).await?;
        let _ = self
            .registry
            .mount_canonical_seams(context, self.generation)?;
        Ok(())
    }
}

pub(super) async fn bootstrap_sidecar_seam_generation(
    profile_json: &str,
) -> Result<(GenerationManagerV2, SidecarSeamRegistryV2), RuntimeV2Error> {
    let mut snapshot = parse_profile_snapshot_v2(profile_json)
        .map_err(|e| RuntimeV2Error::Module(e.to_string()))?;
    snapshot.entries.retain(|entry| {
        entry.module_ref == DESKTOP_SIDECAR_HOST_MODULE_REF_V2
            || entry.module_ref == DESKTOP_SIDECAR_HTTP_ROUTES_MODULE_REF_V2
    });
    let generation_num = snapshot.generation;
    let base_host = desktop_sidecar_host_definition_v2();
    let registry = SidecarSeamRegistryV2::new();
    let wrapped_host = PluginDefinitionV2 {
        module_ref: base_host.module_ref,
        contract_digest: base_host.contract_digest,
        module: Arc::new(SidecarSeamHostModuleV2 {
            inner: base_host.module,
            registry: registry.clone(),
            generation: generation_num,
        }),
    };
    let loader = LoaderV2::for_target(
        DataPlaneTargetV2::DesktopSidecar,
        [wrapped_host, desktop_sidecar_http_routes_definition_v2()],
    );
    let generation = loader.stage(snapshot).await?;
    let manager = GenerationManagerV2::new();
    manager.publish(generation).await;
    Ok((manager, registry))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOTSTRAP: &str =
        include_str!("../../../../../../shared/profiles/memstack-default-bootstrap.v2.json");

    #[tokio::test]
    async fn canonical_seams_mount_and_dispose_with_generation() {
        let (manager, registry) = bootstrap_sidecar_seam_generation(BOOTSTRAP)
            .await
            .expect("bootstrap canonical seams generation");
        assert_eq!(
            registry.registered_seams().len(),
            CANONICAL_SEAM_SERVICES.len()
        );
        for service in CANONICAL_SEAM_SERVICES {
            assert!(registry.registered_seams().contains(&service));
        }
        manager.clear_current().dispose().await;
        assert!(
            registry.registered_seams().is_empty(),
            "all canonical seams must unwind when generation disposes"
        );
    }
}
