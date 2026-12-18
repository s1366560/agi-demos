//! Resolve settings only while creating a panel. A recovered reference is
//! never allowed to read the current release's values as a fallback.
use agistack_runtime::{
    collect_secret_field_names, redact_event_payload, redact_value, SettingsLookupContext,
};
use serde_json::{json, Value};

use super::{BTreeMap, Lease, Pin, PluginManager, PrincipalContext};
use crate::fiber_bridge::InstalledPackageState;

impl PluginManager {
    pub fn client_config(&self, id: &str, principal: &PrincipalContext) -> Value {
        let scope = SettingsLookupContext {
            tenant_id: Some(principal.tenant_id.clone()),
            user_id: Some(principal.user_id.clone()),
            workspace_id: None,
        };
        self.kernel
            .context()
            .settings()
            .resolve_scoped_redacted(&format!("plugin:{id}"), &scope)
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    }

    pub(super) fn capture_ui_configs(
        &self,
        pins: &BTreeMap<String, Pin>,
        principal: &PrincipalContext,
    ) -> BTreeMap<String, Value> {
        // Keep the lookup context transient. Apply the host's additional
        // credential-key filter before persisting any plugin-provided keys.
        pins.keys()
            .filter_map(|name| {
                let config = self.client_config(name, principal);
                (!config.as_object()?.is_empty())
                    .then(|| (name.clone(), redact_event_payload(&config)))
            })
            .collect()
    }

    pub(super) fn restored_ui_configs(
        &self,
        lease: &Lease,
        packages: &BTreeMap<String, InstalledPackageState>,
    ) -> Option<BTreeMap<String, Value>> {
        let mut configs = BTreeMap::new();
        // Iterate only over the verified graph, never over serialized keys.
        // Tightening the secret policy cannot make an older value visible.
        for (name, package) in packages {
            let Some(config) = lease.configs.get(name).filter(|v| v.is_object()) else {
                continue;
            };
            let current = self.kernel.active_manifest(name)?;
            let mut secrets = collect_secret_field_names(&package.manifest);
            secrets.extend(collect_secret_field_names(&current));
            let fields = secrets.iter().map(String::as_str).collect();
            configs.insert(
                name.clone(),
                redact_value(&redact_event_payload(config), &fields),
            );
        }
        Some(configs)
    }
}
