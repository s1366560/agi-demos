use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::protocol_v2::{
    plugin_contract_digest_v2, ArtifactReferenceV2, ContextV2, DataPlaneTargetV2, EventContractsV2,
    FailurePolicyV2, GenerationManagerV2, JsonSchemaV2, LoaderV2, PluginContractV2,
    PluginDefinitionV2, PluginManifestV2, PluginModuleRuntimeV2, PluginModuleV2, ProfileEntryV2,
    ProfileSnapshotV2, PublicationStatusV2, QuotaV2, RestartPolicyV2, RuntimeKindV2,
    RuntimeV2Error, ScopeKindV2, ScopeV2, ServiceContractV2, TrustKindV2,
    VOLATILE_SCHEMA_EXTENSION_KEY,
};

struct HealthyModule;

#[async_trait]
impl PluginModuleRuntimeV2 for HealthyModule {
    async fn apply(
        &self,
        _context: &mut ContextV2,
        _config: &BTreeMap<String, Value>,
    ) -> Result<(), RuntimeV2Error> {
        Ok(())
    }
}

struct FailingModule;

#[async_trait]
impl PluginModuleRuntimeV2 for FailingModule {
    async fn apply(
        &self,
        _context: &mut ContextV2,
        _config: &BTreeMap<String, Value>,
    ) -> Result<(), RuntimeV2Error> {
        Err(RuntimeV2Error::Module(
            "simulated optional plugin crash".into(),
        ))
    }
}

fn empty_quota() -> QuotaV2 {
    QuotaV2 {
        max_wasm_fuel: None,
        max_wasm_memory_bytes: None,
        max_wall_time_ms: None,
        max_concurrent_calls: None,
        max_output_bytes: None,
        max_network_requests_per_minute: None,
        max_storage_bytes: None,
        max_monthly_usd_micros: None,
    }
}

fn contract_with_volatile_log_level() -> (PluginContractV2, String) {
    let config_schema: JsonSchemaV2 = serde_json::from_value(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "log_level": {
                "type": "string",
                "enum": ["info", "debug", "warn"],
                VOLATILE_SCHEMA_EXTENSION_KEY: true
            },
            "bind_mode": {
                "type": "string"
            }
        }
    }))
    .expect("schema map");
    let contract = PluginContractV2 {
        services: ServiceContractV2 {
            provides: vec![],
            requires: vec![],
        },
        events: EventContractsV2 {
            emits: vec![],
            handles: vec![],
        },
        config_schema,
    };
    let digest = plugin_contract_digest_v2(&contract).expect("contract digest");
    (contract, digest)
}

fn test_snapshot_and_catalog() -> (ProfileSnapshotV2, String, String, String) {
    let (core_contract, core_digest) = contract_with_volatile_log_level();
    let (opt_contract, opt_digest) = contract_with_volatile_log_level();
    let mut catalog = json!({
        "schema_version": 2,
        "modules": [
            {
                "plugin_id": "test-plugin",
                "plugin_version": "1.0.0",
                "module_ref": "builtin://test/core",
                "entrypoint": "core",
                "artifact_digest": "sha256:0000000000000000000000000000000000000000000000000000000000000001",
                "artifact_source": "builtin://test/core",
                "targets": ["rust-server"],
                "contract": core_contract,
                "contract_digest": core_digest
            },
            {
                "plugin_id": "test-plugin",
                "plugin_version": "1.0.0",
                "module_ref": "builtin://test/optional-addon",
                "entrypoint": "optional",
                "artifact_digest": "sha256:0000000000000000000000000000000000000000000000000000000000000002",
                "artifact_source": "builtin://test/optional-addon",
                "targets": ["rust-server"],
                "contract": opt_contract,
                "contract_digest": opt_digest
            }
        ]
    });
    let canonical = serde_jcs::to_vec(&catalog).expect("canonical catalog");
    let catalog_digest = format!("sha256:{:x}", Sha256::digest(canonical));
    catalog["catalog_digest"] = json!(catalog_digest);

    let snapshot = ProfileSnapshotV2 {
        schema_version: 2,
        profile_id: "test-profile".into(),
        generation: 1,
        digest: "sha256:test".into(),
        manifests: vec![PluginManifestV2 {
            schema_version: 2,
            plugin_id: "test-plugin".into(),
            version: "1.0.0".into(),
            runtime: RuntimeKindV2::RustNative,
            trust: TrustKindV2::Builtin,
            modules: vec![
                PluginModuleV2 {
                    module_ref: "builtin://test/core".into(),
                    entrypoint: "core".into(),
                    artifact: ArtifactReferenceV2 {
                        digest: "sha256:0000000000000000000000000000000000000000000000000000000000000001".into(),
                        source: "builtin://test/core".into(),
                        provenance: None,
                        signature: None,
                    },
                    targets: vec![DataPlaneTargetV2::RustServer],
                    contract: core_contract,
                    contract_digest: core_digest.clone(),
                },
                PluginModuleV2 {
                    module_ref: "builtin://test/optional-addon".into(),
                    entrypoint: "optional".into(),
                    artifact: ArtifactReferenceV2 {
                        digest: "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
                        source: "builtin://test/optional-addon".into(),
                        provenance: None,
                        signature: None,
                    },
                    targets: vec![DataPlaneTargetV2::RustServer],
                    contract: opt_contract,
                    contract_digest: opt_digest.clone(),
                },
            ],
            permissions: vec![],
            quotas: empty_quota(),
        }],
        entries: vec![
            ProfileEntryV2 {
                entry_id: "core-entry".into(),
                parent_entry_id: None,
                plugin_ref: "test-plugin".into(),
                module_ref: "builtin://test/core".into(),
                enabled: true,
                config: BTreeMap::from([
                    ("log_level".into(), json!("info")),
                    ("bind_mode".into(), json!("static")),
                ]),
                inject: BTreeMap::new(),
                isolate: BTreeMap::new(),
                scope: ScopeV2 {
                    kind: ScopeKindV2::Root,
                    tenant_id: None,
                    project_id: None,
                    session_id: None,
                },
                permissions: vec![],
                quotas: empty_quota(),
                restart_policy: RestartPolicyV2::HotGeneration,
            },
            ProfileEntryV2 {
                entry_id: "optional-entry".into(),
                parent_entry_id: Some("core-entry".into()),
                plugin_ref: "test-plugin".into(),
                module_ref: "builtin://test/optional-addon".into(),
                enabled: true,
                config: BTreeMap::from([("log_level".into(), json!("info"))]),
                inject: BTreeMap::new(),
                isolate: BTreeMap::new(),
                scope: ScopeV2 {
                    kind: ScopeKindV2::Root,
                    tenant_id: None,
                    project_id: None,
                    session_id: None,
                },
                permissions: vec![],
                quotas: empty_quota(),
                restart_policy: RestartPolicyV2::HotGeneration,
            },
        ],
    };

    (snapshot, catalog.to_string(), core_digest, opt_digest)
}

#[test]
fn optional_entry_failure_degrades_generation_while_required_fails_closed() {
    block_on(async {
        let (snapshot, catalog, core_digest, opt_digest) = test_snapshot_and_catalog();
        let loader = LoaderV2::for_target_with_catalog_json(
            DataPlaneTargetV2::RustServer,
            [
                PluginDefinitionV2 {
                    module_ref: "builtin://test/core".into(),
                    contract_digest: core_digest,
                    module: Arc::new(HealthyModule),
                },
                PluginDefinitionV2 {
                    module_ref: "builtin://test/optional-addon".into(),
                    contract_digest: opt_digest,
                    module: Arc::new(FailingModule),
                },
            ],
            catalog,
        );

        let err = loader
            .stage(snapshot.clone())
            .await
            .err()
            .expect("required entry failure must reject generation");
        assert_eq!(err.code(), "module_failed");

        let policies = BTreeMap::from([("optional-entry".to_string(), FailurePolicyV2::Optional)]);
        let gen = loader
            .stage_with_policies(snapshot, &policies)
            .await
            .expect("optional entry failure must degrade instead of NACK");
        assert_eq!(gen.publication_status(), PublicationStatusV2::Degraded);
        assert_eq!(gen.phases().len(), 1);
        assert_eq!(gen.degraded_entries().len(), 1);
        assert_eq!(gen.degraded_entries()[0].entry_id, "optional-entry");
    });
}

#[test]
fn volatile_config_updates_live_without_disrupting_active_leases() {
    block_on(async {
        let (mut snapshot, catalog, core_digest, opt_digest) = test_snapshot_and_catalog();
        snapshot.entries.pop();
        let loader = LoaderV2::for_target_with_catalog_json(
            DataPlaneTargetV2::RustServer,
            [
                PluginDefinitionV2 {
                    module_ref: "builtin://test/core".into(),
                    contract_digest: core_digest,
                    module: Arc::new(HealthyModule),
                },
                PluginDefinitionV2 {
                    module_ref: "builtin://test/optional-addon".into(),
                    contract_digest: opt_digest,
                    module: Arc::new(HealthyModule),
                },
            ],
            catalog,
        );

        let gen = loader.stage(snapshot).await.expect("stage generation");
        assert_eq!(gen.publication_status(), PublicationStatusV2::Ready);

        let manager = GenerationManagerV2::new();
        manager.publish(Arc::clone(&gen)).await;
        let lease = manager
            .acquire()
            .expect("active lease during config update");

        let notified = Arc::new(AtomicUsize::new(0));
        let notified_cb = Arc::clone(&notified);
        gen.on_volatile_config_change(Arc::new(move |entry_id, cfg| {
            if entry_id == "core-entry" && cfg.get("log_level") == Some(&json!("debug")) {
                notified_cb.fetch_add(1, Ordering::SeqCst);
            }
        }));

        let updated = gen
            .apply_volatile_config(
                "core-entry",
                BTreeMap::from([("log_level".into(), json!("debug"))]),
            )
            .expect("volatile key must update live");
        assert_eq!(updated.get("log_level"), Some(&json!("debug")));
        assert_eq!(
            gen.live_config("core-entry")
                .and_then(|c| c.get("log_level").cloned()),
            Some(json!("debug"))
        );
        assert_eq!(notified.load(Ordering::SeqCst), 1);

        let non_volatile = gen
            .apply_volatile_config(
                "core-entry",
                BTreeMap::from([("bind_mode".into(), json!("dynamic"))]),
            )
            .expect_err("non-volatile key must be rejected");
        assert_eq!(non_volatile.code(), "non_volatile_config_key");

        let invalid_val = gen
            .apply_volatile_config(
                "core-entry",
                BTreeMap::from([("log_level".into(), json!("trace"))]),
            )
            .expect_err("invalid enum value must be rejected");
        assert_eq!(invalid_val.code(), "invalid_module_config");

        lease
            .release()
            .await
            .expect("lease remains valid and releases cleanly");
        manager.close().await;
    });
}
