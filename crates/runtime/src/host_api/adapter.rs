use std::sync::atomic::Ordering;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{ActiveManifestEntry, HostKernel, ZeroPrivilegePlugin};
use crate::context::{Context, Plugin, RuntimeResult};
use crate::event_bus::{TopicCatalogEntry, TopicKind};
use crate::manifest::PluginManifestV2;
use crate::plugin::PluginMetadata;
use crate::scoped_api::ScopedHostApi;
use crate::volatile::SettingsNamespaceSpec;

/// Internal bridge mounting any [`ZeroPrivilegePlugin`] as a tracked `Fiber` on [`Context`].
pub(super) struct ZeroPrivilegeFiberAdapter {
    pub(super) package_id: String,
    pub(super) resource_id: String,
    pub(super) grants: Vec<String>,
    pub(super) plugin: Arc<dyn ZeroPrivilegePlugin>,
    pub(super) manifest: PluginManifestV2,
    pub(super) initial_config: Option<Value>,
    pub(super) kernel: HostKernel,
}

#[async_trait]
impl Plugin for ZeroPrivilegeFiberAdapter {
    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn metadata(&self) -> PluginMetadata {
        let mut provides = self.manifest.provides.clone();
        for handled in &self.manifest.events.handles {
            let tag = format!("event:{}", handled.topic);
            if !provides.contains(&tag) {
                provides.push(tag);
            }
        }
        PluginMetadata {
            id: self.manifest.id.clone(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            description: self.manifest.description.clone(),
            kind: self.manifest.runtime.kind,
            provides,
            inject: self.manifest.required_dependency_targets(),
            config_namespace: Some(format!("plugin:{}", self.manifest.id)),
        }
    }

    async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
        let plugin_id = self.manifest.id.clone();
        // Context has reserved this ID and checked dependencies. A rejected
        // duplicate must never be able to replace another fiber's grants.
        self.kernel
            .permissions
            .set_plugin_grants(&plugin_id, self.grants.clone());
        let ns = format!("plugin:{plugin_id}");
        let settings = self.kernel.effective_settings(&self.manifest);
        let schema = settings
            .schema
            .clone()
            .unwrap_or_else(|| json!({ "type": "object" }));
        let config_cell = ctx.register_settings(SettingsNamespaceSpec {
            namespace: ns,
            title: self.manifest.name.clone(),
            description: self.manifest.description.clone(),
            json_schema: schema,
            default_value: settings.defaults.clone(),
            secret_fields: self.manifest.settings.effective_secret_fields(),
        });
        if let Some(init_cfg) = &self.initial_config {
            if init_cfg != &settings.defaults {
                config_cell.set(init_cfg.clone());
            }
        }

        // Register plugin-declared domain RBAC permissions (reversibly bound to EffectStack).
        self.kernel.permissions.register_declared_permissions(
            &self.package_id,
            &self.manifest.permissions.declares,
            ctx.effects(),
        );

        self.kernel.events.register_metadata_only_in(
            self.kernel.scope(),
            &plugin_id,
            &self.manifest.events.metadata_only_topics,
            ctx.effects(),
        );

        // Register event topic catalog entries declared by the plugin.
        for pub_spec in &self.manifest.events.publishes {
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: self.manifest.publish_mode(&pub_spec.topic),
                    topic: pub_spec.topic.clone(),
                    kind: TopicKind::Publish,
                    owner_plugin: plugin_id.clone(),
                    description: pub_spec.description.clone(),
                    schema: pub_spec.payload_schema.clone(),
                },
                ctx.effects(),
            );
        }
        for sub_spec in &self.manifest.events.subscribes {
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: None,
                    topic: sub_spec.topic.clone(),
                    kind: TopicKind::Subscribe,
                    owner_plugin: plugin_id.clone(),
                    description: sub_spec.description.clone(),
                    schema: None,
                },
                ctx.effects(),
            );
        }
        for handle_spec in &self.manifest.events.handles {
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: None,
                    topic: handle_spec.topic.clone(),
                    kind: TopicKind::RequestReply,
                    owner_plugin: plugin_id.clone(),
                    description: handle_spec.description.clone(),
                    schema: handle_spec.input_schema.clone(),
                },
                ctx.effects(),
            );
        }
        for intercept_spec in &self.manifest.events.intercepts {
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: None,
                    topic: intercept_spec.topic.clone(),
                    kind: TopicKind::Intercept,
                    owner_plugin: plugin_id.clone(),
                    description: intercept_spec.description.clone(),
                    schema: None,
                },
                ctx.effects(),
            );
        }

        let generation = self.kernel.next_generation.fetch_add(1, Ordering::Relaxed) + 1;

        // O(1) automatic teardown of any active model, realtime model, or sandbox provider binding owned by this plugin.
        let model_cleanup_kernel = self.kernel.clone();
        let model_owner_id = plugin_id.clone();
        ctx.effects().push_registration(move || {
            model_cleanup_kernel.clear_active_model_if_owner(&model_owner_id);
            model_cleanup_kernel
                .clear_active_realtime_model_if_owner_generation(&model_owner_id, generation);
            model_cleanup_kernel.clear_active_sandbox_provider_if_owner(&model_owner_id);
        });

        let scoped_api = ScopedHostApi {
            service: None,
            package_id: self.package_id.clone(),
            resource_id: self.resource_id.clone(),
            plugin_id: plugin_id.clone(),
            generation,
            desktop_lease_cleanup_armed: Arc::new(std::sync::Mutex::new(false)),
            next_desktop_lease_seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            manifest: self.manifest.clone(),
            effects: ctx.effects().clone(),
            config_cell,
            kernel: self.kernel.clone(),
        };

        self.kernel
            .context()
            .plugin_registry()
            .attach_effects(&plugin_id, ctx.effects());
        self.plugin.activate(&scoped_api).await?;

        // Track active manifest transactionally with monotonic registration_id so
        // concurrent drafts and stale disposers never clobber newer registrations.
        let registration_id = self.kernel.next_manifest_id.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = ActiveManifestEntry {
            registration_id,
            manifest: self.manifest.clone(),
        };
        self.kernel.active_manifests.edit(|guard| {
            guard.insert(plugin_id.clone(), entry.clone());
        });
        let manifests_ref = Arc::clone(&self.kernel.active_manifests);
        ctx.effects().push_registration(move || {
            manifests_ref.edit(|guard| {
                if guard
                    .get(&plugin_id)
                    .is_some_and(|current| current.registration_id == registration_id)
                {
                    guard.remove(&plugin_id);
                }
            });
        });
        Ok(())
    }
}
