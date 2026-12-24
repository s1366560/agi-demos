//! A signed guest can continue an operation on a host-provided port. The
//! continuation has the same effects, principal, grants and lifetime as the
//! caller. No service installs a plugin or registers a public bus endpoint.
use super::*;
use crate::PluginFactory;
use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

const PREFIX: &str = "event:request:host.service.";
pub(crate) type Services = Arc<RwLock<BTreeMap<String, Arc<ServiceBinding>>>>;
type LoadAdapter = Box<dyn FnOnce() -> Arc<dyn PluginFactory> + Send + Sync>;

pub(crate) struct ServiceBinding {
    contract: PluginManifestV2,
    supported_contracts: Vec<crate::ServiceContractSpec>,
    factory: LazyLock<Arc<dyn PluginFactory>, LoadAdapter>,
}

#[async_trait::async_trait]
pub trait GuestServiceGate: Send + Sync {
    async fn select(&self, principal: PrincipalContext, op: &str) -> RuntimeResult<String>;
    fn artifact(&self) -> Option<&str> {
        None
    }
    async fn pinned_policy(
        &self,
        _principal: PrincipalContext,
        _artifact: &str,
        _op: &str,
        _input: Value,
    ) -> RuntimeResult<Value> {
        Err(RuntimeError::Other("bound policy unavailable".into()))
    }
    async fn policy(&self, _: PrincipalContext, _: &str, _: Value) -> RuntimeResult<Value> {
        Err(RuntimeError::Other("stream policy unavailable".into()))
    }
}

#[derive(Clone)]
pub(crate) struct Service {
    name: String,
    capability: String,
    gate: Arc<dyn GuestServiceGate>,
}

pub fn stream_service(m: &PluginManifestV2) -> bool {
    m.runtime.parallel && matches!(service_name(m), Ok(Some(_)))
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

/// A pre-parallel service without UI can keep serving existing tasks when
/// its successor adds its first client module UI (slot and optional matching
/// client_module settings_view). This checks compatibility only; the installer
/// still has to authorize the new grants before publishing.
pub fn first_ui_transition(before: &PluginManifestV2, after: &PluginManifestV2) -> bool {
    let [slot] = after.ui.slots.as_slice() else {
        return false;
    };
    let settings_ok = after.ui.settings_view.as_ref().is_none_or(|sv| {
        sv.renderer == crate::manifest::PluginUiRenderer::ClientModule && sv.entry == slot.entry
    });
    if before.runtime.parallel
        || !after.runtime.parallel
        || before.assets.ui_dir.is_some()
        || before.ui != Default::default()
        || after.assets.ui_dir.is_none()
        || !after.ui.views.is_empty()
        || !after.ui.commands.is_empty()
        || !settings_ok
        || before
            .permissions
            .required
            .iter()
            .chain(&before.permissions.optional)
            .any(|p| p.starts_with("ui:"))
    {
        return false;
    }
    let slot = format!("ui:slot:{}", slot.slot);
    let mut expected = after.permissions.clone();
    let mut required_ui = vec!["ui:client_module", slot.as_str()];
    if after.ui.settings_view.is_some() {
        required_ui.push("ui:view");
    }
    if !required_ui
        .iter()
        .all(|cap| expected.required.iter().any(|p| p == cap))
    {
        return false;
    }
    expected
        .required
        .retain(|p| !required_ui.contains(&p.as_str()));
    before.permissions.same_backend_permissions(&expected)
}

impl HostKernel {
    pub fn guest_service_contracts(&self) -> Vec<PluginManifestV2> {
        self.services
            .read()
            .expect("guest services")
            .values()
            .map(|binding| binding.contract.clone())
            .collect()
    }

    /// Declare a platform continuation. Discovery and rejected packages must
    /// never touch the native resources. First use is shared by all revisions.
    pub fn register_guest_adapter(
        &self,
        contract: PluginManifestV2,
        load: impl FnOnce() -> Arc<dyn PluginFactory> + Send + Sync + 'static,
    ) -> RuntimeResult<()> {
        self.register_guest_adapter_with_contracts(contract, Vec::new(), load)
    }

    /// Declare a platform continuation along with explicit supported service
    /// contract revisions so contract discovery, capability snapshots, and
    /// preflight checks evaluate metadata lazily without running `load`.
    pub fn register_guest_adapter_with_contracts(
        &self,
        contract: PluginManifestV2,
        supported_contracts: Vec<crate::ServiceContractSpec>,
        load: impl FnOnce() -> Arc<dyn PluginFactory> + Send + Sync + 'static,
    ) -> RuntimeResult<()> {
        let name = service_name(&contract)?
            .filter(|_| {
                !contract.id.is_empty()
                    && contract.runtime.kind == crate::PluginRuntimeKind::WasmModule
            })
            .ok_or_else(|| RuntimeError::Other("invalid guest adapter contract".into()))?
            .to_owned();
        for spec in &supported_contracts {
            let valid_service = spec.service == name
                && service_name(&spec.manifest)?.is_some_and(|svc| svc == name);
            let valid_version =
                crate::contract_version_satisfies(&spec.contract_version, "*").is_ok();
            if !valid_service
                || !valid_version
                || spec.manifest.id != contract.id
                || spec.manifest.runtime.kind != crate::PluginRuntimeKind::WasmModule
                || (spec.parallel && !contract.runtime.parallel)
            {
                return Err(RuntimeError::Other(format!(
                    "invalid supported service contract for '{name}'"
                )));
            }
        }
        let mut services = self.services.write().expect("guest services");
        if services.contains_key(&name) {
            return Err(RuntimeError::Other(format!(
                "duplicate guest adapter: {name}"
            )));
        }
        services.insert(
            name,
            Arc::new(ServiceBinding {
                contract,
                supported_contracts,
                factory: LazyLock::new(Box::new(load)),
            }),
        );
        Ok(())
    }

    pub fn preflight_guest_service(&self, manifest: &PluginManifestV2) -> RuntimeResult<()> {
        self.preflight_guest_service_with_contracts(
            manifest,
            &crate::CompatibilityContracts::default(),
        )
    }

    /// Authoritative preflight verifying profile restrictions, required host
    /// capabilities, explicit `compatibility.service_contracts` requirements,
    /// and guest service authorization surface compatibility.
    pub fn preflight_guest_service_with_contracts(
        &self,
        manifest: &PluginManifestV2,
        contracts: &crate::CompatibilityContracts,
    ) -> RuntimeResult<()> {
        contracts.validate().map_err(RuntimeError::Other)?;
        let profile = self.context().label();
        if !contracts.allows_profile(profile) {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' does not support host profile '{profile}' (allowed: [{}])",
                manifest.id,
                contracts.profiles.join(", ")
            )));
        }
        if !contracts.required_capabilities.is_empty() {
            let available = self
                .host_capabilities
                .read()
                .map_err(|_| RuntimeError::Other("host capabilities lock poisoned".into()))?;
            for req_cap in &contracts.required_capabilities {
                if !available.contains(req_cap) {
                    return Err(RuntimeError::Other(format!(
                        "plugin '{}' requires unsupported host capability '{req_cap}'",
                        manifest.id
                    )));
                }
            }
        }
        for (req_service, req_range) in &contracts.service_contracts {
            let binding = self
                .services
                .read()
                .ok()
                .and_then(|s| s.get(req_service).cloned())
                .ok_or_else(|| {
                    RuntimeError::Other(format!(
                        "unavailable guest service: {req_service} (requires '{req_range}')"
                    ))
                })?;
            let specs = effective_service_contracts(req_service, &binding);
            let satisfied = specs.iter().any(|spec| {
                spec.service == *req_service
                    && crate::contract_version_satisfies(&spec.contract_version, req_range)
                        .unwrap_or(false)
            });
            if !satisfied {
                return Err(RuntimeError::Other(format!(
                    "incompatible guest service contract: {req_service} (requires '{req_range}')"
                )));
            }
        }
        if let Some(name) = service_name(manifest)? {
            self.service_binding_with_contracts(manifest, contracts, name)?;
        }
        Ok(())
    }

    /// Collect all Host-supported service contract summaries across registered
    /// guest adapters without triggering lazy native adapter loaders.
    pub fn service_contract_summaries(
        &self,
    ) -> BTreeMap<String, Vec<crate::ServiceContractSummary>> {
        let bindings: Vec<(String, Arc<ServiceBinding>)> = self
            .services
            .read()
            .expect("guest services")
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut out = BTreeMap::new();
        for (name, binding) in bindings {
            let summaries = effective_service_contracts(&name, &binding)
                .iter()
                .map(crate::ServiceContractSpec::summary)
                .collect();
            out.insert(name, summaries);
        }
        out
    }

    /// Build an authoritative [`crate::HostCapabilitiesSnapshot`] describing
    /// this Host's API version, profile, platform target, capabilities, and
    /// registered service contract revisions.
    pub fn capabilities_snapshot(
        &self,
        host_version: impl Into<String>,
        host_api: impl Into<String>,
        os_arch: impl Into<String>,
        capabilities: Vec<String>,
    ) -> crate::HostCapabilitiesSnapshot {
        let mut merged: std::collections::BTreeSet<String> =
            self.host_capabilities().into_iter().collect();
        merged.extend(capabilities);
        crate::HostCapabilitiesSnapshot::new(
            host_version,
            host_api,
            self.context().label(),
            os_arch,
            merged.into_iter().collect(),
            self.service_contract_summaries(),
        )
    }

    pub fn retains_policy(&self, m: &PluginManifestV2) -> RuntimeResult<bool> {
        if !stream_service(m) {
            return Ok(false);
        }
        match service_name(m)? {
            Some(name) => Ok(self.service_factory(m, name)?.retains_policy()),
            None => Ok(false),
        }
    }
    pub fn policy_journal(
        &self,
        m: &PluginManifestV2,
    ) -> RuntimeResult<Option<crate::journal::PolicyJournal>> {
        if !self.retains_policy(m)? {
            return Ok(None);
        }
        let name =
            service_name(m)?.ok_or_else(|| RuntimeError::Other("missing guest contract".into()))?;
        let factory = self.service_factory(m, name)?;
        match factory.journal_retention() {
            Some(spec) => self.shared_policy_journal(&m.id, spec),
            None => Ok(None),
        }
    }

    pub async fn policy_in_use(&self, m: &PluginManifestV2, artifact: &str) -> RuntimeResult<bool> {
        if !self.retains_policy(m)? {
            return Ok(false);
        }
        let name =
            service_name(m)?.ok_or_else(|| RuntimeError::Other("missing guest contract".into()))?;
        let factory = self.service_factory(m, name)?;
        if factory.policy_in_use(artifact)? {
            return Ok(true);
        }
        match factory.journal_retention() {
            Some(spec) => self.shared_policy_in_use(&m.id, &spec, artifact).await,
            None => Ok(false),
        }
    }

    pub fn effective_settings(
        &self,
        manifest: &PluginManifestV2,
    ) -> crate::manifest::PluginSettingsSpec {
        let mut spec = service_name(manifest)
            .ok()
            .flatten()
            .and_then(|name| self.service_factory(manifest, name).ok())
            .map_or_else(|| manifest.settings.clone(), |f| f.manifest().settings);
        if let Some(overlay) = self
            .settings_default_overlays
            .read()
            .ok()
            .and_then(|map| map.get(&manifest.id).cloned())
        {
            if spec.defaults.is_object() && overlay.is_object() {
                crate::merge_json_overlay(&mut spec.defaults, &overlay);
            } else if overlay.is_object() {
                spec.defaults = overlay;
            }
        }
        spec
    }

    /// Run authoritative preflight for `manifest` with explicit sidecar
    /// `contracts` and, on success, bind those verified `service_contracts`
    /// declarations to `(id, version, authorization_contract_fingerprint)` so
    /// subsequent runtime service lookups (`retains_policy`, `policy_journal`,
    /// `policy_in_use`, `effective_settings`, `activate_guest_service`) honor
    /// them without weakening undeclared `preflight_guest_service`.
    pub fn record_verified_package_contracts(
        &self,
        manifest: &PluginManifestV2,
        contracts: &crate::CompatibilityContracts,
    ) -> RuntimeResult<()> {
        self.preflight_guest_service_with_contracts(manifest, contracts)?;
        if !contracts.service_contracts.is_empty() {
            let key = (
                manifest.id.clone(),
                manifest.version.clone(),
                crate::authorization_contract_fingerprint(manifest),
            );
            if let Ok(mut guard) = self.verified_package_contracts.write() {
                guard.insert(key, contracts.clone());
            }
        }
        Ok(())
    }

    fn service_factory(
        &self,
        manifest: &PluginManifestV2,
        name: &str,
    ) -> RuntimeResult<Arc<dyn PluginFactory>> {
        let recorded = self.verified_package_contracts.read().ok().and_then(|map| {
            let key = (
                manifest.id.clone(),
                manifest.version.clone(),
                crate::authorization_contract_fingerprint(manifest),
            );
            map.get(&key).cloned()
        });
        let binding = match recorded.as_ref() {
            Some(contracts) => self.service_binding_with_contracts(manifest, contracts, name)?,
            None => self.service_binding(manifest, name)?,
        };
        // Do not call an initializer under the registry lock.
        let factory = LazyLock::force(&binding.factory);
        if factory.guest_contract() != binding.contract {
            return Err(RuntimeError::Other(format!(
                "adapter contract mismatch: {name}"
            )));
        }
        Ok(factory.clone())
    }

    fn service_binding(
        &self,
        manifest: &PluginManifestV2,
        name: &str,
    ) -> RuntimeResult<Arc<ServiceBinding>> {
        self.service_binding_with_contracts(
            manifest,
            &crate::CompatibilityContracts::default(),
            name,
        )
    }

    fn service_binding_with_contracts(
        &self,
        manifest: &PluginManifestV2,
        contracts: &crate::CompatibilityContracts,
        name: &str,
    ) -> RuntimeResult<Arc<ServiceBinding>> {
        let binding = self
            .services
            .read()
            .ok()
            .and_then(|s| s.get(name).cloned())
            .ok_or_else(|| RuntimeError::Other(format!("unavailable guest service: {name}")))?;
        let profile = self.context().label();

        // Explicit service contract declarations must match both SemVer range
        // and the declared contract authorization surface (fail closed) using
        // declaration metadata only so rejected packages never force `load`.
        if let Some(req_range) = contracts.service_contracts.get(name) {
            if manifest.id != binding.contract.id
                || manifest.runtime.kind != crate::PluginRuntimeKind::WasmModule
            {
                return Err(RuntimeError::Other(format!(
                    "incompatible guest service contract: {name}"
                )));
            }
            if effective_service_contracts(name, &binding)
                .iter()
                .any(|spec| {
                    spec.service == name
                        && crate::contract_version_satisfies(&spec.contract_version, req_range)
                            .unwrap_or(false)
                        && (!manifest.runtime.parallel || spec.parallel)
                        && matches_contract(manifest, &spec.manifest)
                })
            {
                return Ok(binding);
            }
            return Err(RuntimeError::Other(format!(
                "incompatible guest service contract: {name} (requires '{req_range}')"
            )));
        }

        if matches_contract(manifest, &binding.contract) {
            return Ok(binding);
        }
        // Check eagerly declared supported service contract revisions lazily
        // before falling back to legacy native factory hooks.
        let base_version = manifest
            .version
            .split(['-', '+'])
            .next()
            .unwrap_or_default();
        if manifest.id == binding.contract.id
            && manifest.runtime.kind == crate::PluginRuntimeKind::WasmModule
            && binding.supported_contracts.iter().any(|spec| {
                spec.service == name
                    && (spec.legacy_versions.is_empty()
                        || spec.legacy_versions.iter().any(|v| v == base_version))
                    && (!manifest.runtime.parallel || spec.parallel)
                    && matches_contract(manifest, &spec.manifest)
            })
        {
            return Ok(binding);
        }
        // Adapters declaring `supported_contracts` enumerate every supported
        // contract revision up front, so rejected packages never force `load`.
        if !binding.supported_contracts.is_empty() {
            return Err(RuntimeError::Other(format!(
                "incompatible guest service contract: {name}"
            )));
        }
        // Older parallel contracts on adapters without `supported_contracts`
        // must be explicitly declared via versioned `legacy_guest_contract`.
        // Reject non-earlier parallel versions before forcing the lazy loader.
        if manifest.id == binding.contract.id
            && manifest.runtime.kind == crate::PluginRuntimeKind::WasmModule
        {
            let version = manifest
                .version
                .split(['-', '+'])
                .next()
                .unwrap_or_default();
            if manifest.runtime.parallel && !earlier_release(version, &binding.contract.version) {
                return Err(RuntimeError::Other(format!(
                    "incompatible guest service contract: {name}"
                )));
            }
            let factory = LazyLock::force(&binding.factory);
            if factory.guest_contract() == binding.contract
                && factory
                    .legacy_guest_contract(profile, version)
                    .is_some_and(|expected| {
                        (!manifest.runtime.parallel
                            || (binding.contract.runtime.parallel && expected.version == version))
                            && matches_contract(manifest, &expected)
                    })
            {
                return Ok(binding);
            }
        }
        Err(RuntimeError::Other(format!(
            "incompatible guest service contract: {name}"
        )))
    }
}

fn earlier_release(version: &str, current: &str) -> bool {
    fn number(v: &str) -> Option<[u64; 3]> {
        let mut parts = v.split(['-', '+']).next()?.split('.');
        let fields = [
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ];
        parts.next().is_none().then_some(fields)
    }
    matches!((number(version), number(current)), (Some(v), Some(c)) if v < c)
}

fn effective_service_contracts(
    name: &str,
    binding: &ServiceBinding,
) -> Vec<crate::ServiceContractSpec> {
    if binding.supported_contracts.is_empty() {
        vec![crate::ServiceContractSpec::from_manifest(
            name.to_owned(),
            binding.contract.version.clone(),
            binding.contract.clone(),
        )]
    } else {
        binding.supported_contracts.clone()
    }
}

fn matches_contract(manifest: &PluginManifestV2, expected: &PluginManifestV2) -> bool {
    // Bind the canonical authorization contract (routes, backend permissions,
    // events, tools, host tools, MCP servers, dependencies, provides, settings
    // schema/secrets/scope) while ignoring cosmetic UI/description/version copy.
    manifest.runtime.kind == crate::PluginRuntimeKind::WasmModule
        && (!manifest.runtime.parallel || expected.runtime.parallel)
        && manifest.id == expected.id
        && (manifest
            .permissions
            .same_backend_permissions(&expected.permissions)
            || first_ui_transition(manifest, expected))
        && crate::host_capabilities::canonical_non_permission_surface_eq(manifest, expected)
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
        let mut bound = self.clone();
        bound.service = Some(Service {
            name: name.to_owned(),
            capability: capability.clone(),
            gate,
        });
        let caller = PrincipalContext::anonymous(self.mount_tenant());
        bound.require_capability(self.mount_tenant(), &capability)?;
        if bound.has_stream_policy() {
            if bound
                .service
                .as_ref()
                .expect("bound")
                .gate
                .select(caller, &capability)
                .await?
                != name
            {
                return Err(RuntimeError::Other("guest rejected stream port".into()));
            }
        } else {
            bound.check_operation(&caller, &capability).await?;
        }
        factory.build().activate(&bound).await
    }

    /// Only the registered adapter can supply input. The guest never has host
    /// imports while evaluating a stream policy, including during preparation.
    pub fn has_stream_policy(&self) -> bool {
        self.service.is_some() && self.manifest.runtime.parallel
    }

    /// Check the committed registry even from a draining execution or a
    /// cancelled candidate. Does not give access to any replacement resources.
    pub fn has_published_replacement(&self) -> bool {
        self.kernel
            .context()
            .plugin_registry()
            .has_replacement(self.plugin_id(), &self.effects)
    }

    /// Instance selection is local to the registered adapter. It grants no
    /// privilege and must never be inferred from an event payload.
    pub fn execution_activation(&self, plugin_id: &str) -> Option<u64> {
        self.kernel
            .events()
            .activation(&self.kernel, plugin_id)
            .map(|(id, _)| id)
    }

    pub fn on_activation_dispose(
        &self,
        plugin_id: &str,
        activation: u64,
        callback: impl FnOnce() + Send + 'static,
    ) -> RuntimeResult<()> {
        self.kernel
            .events()
            .activation(&self.kernel, plugin_id)
            .filter(|(id, _)| *id == activation)
            .and_then(|(_, effects)| effects.try_push_sync(callback))
            .map(|_| ())
            .ok_or_else(|| RuntimeError::Other("activation no longer available".into()))
    }

    pub fn on_execution_end(&self, callback: impl FnOnce() + Send + 'static) -> RuntimeResult<()> {
        self.kernel.events().on_execution_end(callback)
    }

    pub fn execution_principal(&self) -> Option<PrincipalContext> {
        self.kernel.events().execution_principal()
    }

    pub fn execution_identity(&self) -> Option<crate::event_bus::ExecutionIdentity> {
        self.kernel.events().execution_identity()
    }

    pub fn same_execution(&self, owner: &crate::event_bus::ExecutionIdentity) -> bool {
        owner.matches(self.kernel.events())
    }

    pub fn require_execution_capability(&self, capability: &str) -> RuntimeResult<()> {
        let tenant = self.kernel.events().execution_tenant();
        self.require_capability(
            tenant.as_deref().unwrap_or_else(|| self.mount_tenant()),
            capability,
        )
    }

    pub fn policy_artifact(&self) -> Option<&str> {
        self.service.as_ref()?.gate.artifact()
    }

    /// Only a trusted adapter can supply the artifact from a verified run record.
    pub async fn pinned_policy(
        &self,
        caller: &PrincipalContext,
        artifact: &str,
        op: &str,
        input: Value,
    ) -> RuntimeResult<Value> {
        self.evaluate_policy(caller, Some(artifact), op, input)
            .await
    }

    pub async fn stream_policy(
        &self,
        caller: &PrincipalContext,
        op: &str,
        input: Value,
    ) -> RuntimeResult<Value> {
        self.evaluate_policy(caller, None, op, input).await
    }
    async fn evaluate_policy(
        &self,
        caller: &PrincipalContext,
        artifact: Option<&str>,
        op: &str,
        input: Value,
    ) -> RuntimeResult<Value> {
        let service = self
            .service
            .as_ref()
            .filter(|_| self.has_stream_policy())
            .ok_or_else(|| RuntimeError::Other("stream adapter not attached".into()))?;
        let mut principal = caller.clone();
        if principal.is_platform_superadmin() {
            if let Some(tenant) = self.kernel.events().execution_tenant() {
                principal.tenant_id = tenant;
            }
        }
        let tenant = &principal.tenant_id;
        self.require_capability(tenant, &service.capability)?;
        let value = match artifact {
            Some(digest) => {
                service
                    .gate
                    .pinned_policy(principal.clone(), digest, op, input)
                    .await?
            }
            None => service.gate.policy(principal.clone(), op, input).await?,
        };
        self.require_capability(tenant, &service.capability)?;
        Ok(value)
    }

    pub(super) fn preparation_read(&self, capability: &str) -> bool {
        if self.manifest.runtime.kind == crate::PluginRuntimeKind::Declarative
            && self.manifest.runtime.parallel
        {
            return match capability {
                "event:request:skills.mount_dir" | "event:request:skills.unmount_dir" => {
                    self.manifest.assets.skills_dir.is_some()
                }
                "event:request:rules.mount_dir" | "event:request:rules.unmount_dir" => {
                    self.manifest.assets.rules_dir.is_some()
                }
                _ => false,
            };
        }
        if self.manifest.runtime.kind == crate::PluginRuntimeKind::Mcp
            && self.manifest.runtime.parallel
        {
            return matches!(
                capability,
                "event:request:workspace.snapshot"
                    | "event:request:mcp.server.connect"
                    | "event:request:mcp.server.disconnect"
                    | "event:request:mcp.server.status"
            );
        }
        self.has_stream_policy()
            && (matches!(
                capability,
                "secret:self"
                    | "storage:kv:self"
                    | "llm:bind"
                    | "llm:use"
                    | "llm:realtime"
                    | "sandbox:provider:bind"
                    | "event:request:workspace.snapshot"
            ) || self
                .service
                .as_ref()
                .is_some_and(|s| s.capability == capability))
    }

    pub(crate) async fn check_operation(
        &self,
        principal: &PrincipalContext,
        op: &str,
    ) -> RuntimeResult<()> {
        if self.private_candidate() {
            return Err(RuntimeError::Other(
                "parallel candidate has not been published".into(),
            ));
        }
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
