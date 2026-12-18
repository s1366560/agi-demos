//! A signed guest can continue an operation on a host-provided port. The
//! continuation has the same effects, principal, grants and lifetime as the
//! caller. No service installs a plugin or registers a public bus endpoint.
use super::*;
use crate::PluginFactory;
use std::collections::BTreeMap;
use std::sync::RwLock;

const PREFIX: &str = "event:request:host.service.";
pub(crate) type Services = Arc<RwLock<BTreeMap<String, Arc<dyn PluginFactory>>>>;

#[async_trait::async_trait]
pub trait GuestServiceGate: Send + Sync {
    async fn select(&self, principal: PrincipalContext, op: &str) -> RuntimeResult<String>;
}

#[derive(Clone)]
pub(crate) struct Service {
    name: String,
    capability: String,
    gate: Arc<dyn GuestServiceGate>,
}

pub fn service_name(manifest: &PluginManifestV2) -> RuntimeResult<Option<&str>> {
    let mut services = manifest
        .permissions
        .required
        .iter()
        .filter_map(|cap| cap.strip_prefix(PREFIX));
    let name = services.next();
    if services.next().is_some() || name.is_some_and(|s| s.is_empty() || s.contains('*')) {
        return Err(RuntimeError::Other(
            "expected one concrete guest service".into(),
        ));
    }
    Ok(name)
}

impl HostKernel {
    pub fn guest_service_contracts(&self) -> Vec<PluginManifestV2> {
        let factories: Vec<_> = self
            .services
            .read()
            .expect("guest services")
            .values()
            .cloned()
            .collect();
        factories.iter().map(|f| f.guest_contract()).collect()
    }

    pub fn register_guest_service(&self, name: &str, factory: Arc<dyn PluginFactory>) {
        self.services
            .write()
            .expect("guest services")
            .insert(name.into(), factory);
    }

    pub fn preflight_guest_service(&self, manifest: &PluginManifestV2) -> RuntimeResult<()> {
        if let Some(name) = service_name(manifest)? {
            self.service_factory(manifest, name)?;
        }
        Ok(())
    }

    pub fn effective_settings(
        &self,
        manifest: &PluginManifestV2,
    ) -> crate::manifest::PluginSettingsSpec {
        service_name(manifest)
            .ok()
            .flatten()
            .and_then(|name| self.service_factory(manifest, name).ok())
            .map_or_else(|| manifest.settings.clone(), |f| f.manifest().settings)
    }

    fn service_factory(
        &self,
        manifest: &PluginManifestV2,
        name: &str,
    ) -> RuntimeResult<Arc<dyn PluginFactory>> {
        let factory = self
            .services
            .read()
            .ok()
            .and_then(|s| s.get(name).cloned())
            .ok_or_else(|| RuntimeError::Other(format!("unavailable guest service: {name}")))?;
        if matches_contract(manifest, &factory.guest_contract()) {
            return Ok(factory);
        }
        let version = manifest
            .version
            .split(['-', '+'])
            .next()
            .unwrap_or_default();
        if factory
            .legacy_guest_contract(self.context().label(), version)
            .is_some_and(|expected| matches_contract(manifest, &expected))
        {
            return Ok(factory);
        }
        Err(RuntimeError::Other(format!(
            "incompatible guest service contract: {name}"
        )))
    }
}

fn matches_contract(manifest: &PluginManifestV2, expected: &PluginManifestV2) -> bool {
    // Bind the authorization contract, including route roles and tool risk.
    // UI, localized descriptions, version and profile defaults may change.
    manifest.runtime.kind == crate::PluginRuntimeKind::WasmModule
        && manifest.id == expected.id
        && manifest.routes == expected.routes
        && manifest.permissions == expected.permissions
        && manifest.events == expected.events
        && manifest.runtime.tools == expected.runtime.tools
        && manifest.runtime.allowed_host_tools == expected.runtime.allowed_host_tools
        && manifest.runtime.mcp_servers == expected.runtime.mcp_servers
        && manifest.dependencies == expected.dependencies
        && manifest.provides == expected.provides
        && manifest.multi_instance == expected.multi_instance
        && manifest.settings.schema == expected.settings.schema
        && manifest.settings.effective_secret_fields()
            == expected.settings.effective_secret_fields()
        && manifest.settings.scope == expected.settings.scope
}

impl ScopedHostApi {
    pub async fn activate_guest_service(
        &self,
        gate: Arc<dyn GuestServiceGate>,
    ) -> RuntimeResult<()> {
        let name = service_name(&self.manifest)?
            .ok_or_else(|| RuntimeError::Other("missing service".into()))?;
        let factory = self.kernel.service_factory(&self.manifest, name)?;
        let capability = format!("{PREFIX}{name}");
        self.require_capability(self.mount_tenant(), &capability)?;
        let mut bound = self.clone();
        bound.service = Some(Service {
            name: name.to_owned(),
            capability: capability.clone(),
            gate,
        });
        let caller = PrincipalContext::anonymous(self.mount_tenant());
        bound.check_operation(&caller, &capability).await?;
        factory.build().activate(&bound).await
    }

    pub(crate) async fn check_operation(
        &self,
        principal: &PrincipalContext,
        op: &str,
    ) -> RuntimeResult<()> {
        let tenant = &principal.tenant_id;
        self.require_capability(tenant, op)?;
        if let Some(service) = &self.service {
            self.require_capability(tenant, &service.capability)?;
            if service.gate.select(principal.clone(), op).await? != service.name {
                return Err(RuntimeError::Other("guest rejected operation".into()));
            }
            // The operation may have been queued while the grant was revoked.
            self.require_capability(tenant, &service.capability)?;
            self.require_capability(tenant, op)?;
        }
        Ok(())
    }
}
