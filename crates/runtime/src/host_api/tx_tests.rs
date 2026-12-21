use std::sync::atomic::Ordering;
use std::sync::Arc;

use async_trait::async_trait;

use super::{ActiveManifestEntry, HostKernel, ScopedHostApi, ZeroPrivilegePlugin};
use crate::context::RuntimeResult;
use crate::effect::EffectStack;
use crate::manifest::PluginManifestV2;

struct DummyPlugin {
    manifest: PluginManifestV2,
}

#[async_trait]
impl ZeroPrivilegePlugin for DummyPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, _host: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}

fn manifest_v(id: &str, version: &str) -> PluginManifestV2 {
    let mut m = PluginManifestV2::new(
        id,
        id,
        version,
        crate::manifest::PluginRuntimeKind::Declarative,
    );
    m.schema_version = "2.1".into();
    m.runtime.parallel = true;
    m
}

#[test]
fn active_manifests_survive_concurrent_batch_and_guard_removal_by_registration_id() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("tx-active-manifests");

        // Mount plugin.a v1.0.0.
        let a_v1 = Arc::new(DummyPlugin {
            manifest: manifest_v("plugin.a", "1.0.0"),
        });
        kernel.mount_plugin(a_v1, None, None).await.unwrap();
        assert_eq!(
            kernel.active_manifest("plugin.a").map(|m| m.version),
            Some("1.0.0".to_string())
        );

        // Open a lifecycle batch for plugin.a and replace it with v2.0.0 in draft.
        let batch = kernel.defer_lifecycle(["plugin.a"].into_iter()).unwrap();
        batch.preserve_executions("plugin.a").unwrap();
        let a_v2 = Arc::new(DummyPlugin {
            manifest: manifest_v("plugin.a", "2.0.0"),
        });
        batch
            .view()
            .run(async {
                batch.retire_provider(&a_v2.manifest).unwrap();
                kernel.mount_plugin(a_v2, None, None).await.unwrap();
            })
            .await;

        // Simulate a concurrent non-transactional active_manifests edit outside the draft.
        let b_reg_id = kernel.next_manifest_id.fetch_add(1, Ordering::Relaxed) + 1;
        let b_entry = ActiveManifestEntry {
            registration_id: b_reg_id,
            manifest: manifest_v("plugin.b", "1.0.0"),
        };
        kernel.active_manifests.edit(|guard| {
            guard.insert("plugin.b".into(), b_entry.clone());
        });

        // Commit batch: BOTH plugin.a v2.0.0 AND plugin.b v1.0.0 must be active.
        batch.commit().await;
        assert_eq!(
            kernel.active_manifest("plugin.a").map(|m| m.version),
            Some("2.0.0".to_string())
        );
        assert_eq!(
            kernel.active_manifest("plugin.b").map(|m| m.version),
            Some("1.0.0".to_string())
        );

        // Verify a stale disposer for an older registration_id cannot remove a newer entry.
        let fx_old = EffectStack::new();
        let old_id = kernel.next_manifest_id.fetch_add(1, Ordering::Relaxed) + 1;
        let old_entry = ActiveManifestEntry {
            registration_id: old_id,
            manifest: manifest_v("plugin.c", "1.0.0"),
        };
        kernel.active_manifests.edit(|guard| {
            guard.insert("plugin.c".into(), old_entry.clone());
        });
        let manifests_old = Arc::clone(&kernel.active_manifests);
        fx_old.push_registration(move || {
            manifests_old.edit(|guard| {
                if guard
                    .get("plugin.c")
                    .is_some_and(|cur| cur.registration_id == old_id)
                {
                    guard.remove("plugin.c");
                }
            });
        });

        let new_id = kernel.next_manifest_id.fetch_add(1, Ordering::Relaxed) + 1;
        let new_entry = ActiveManifestEntry {
            registration_id: new_id,
            manifest: manifest_v("plugin.c", "2.0.0"),
        };
        kernel.active_manifests.edit(|guard| {
            guard.insert("plugin.c".into(), new_entry.clone());
        });

        // Disposing the older registration_id leaves v2.0.0 intact.
        fx_old.dispose().await;
        assert_eq!(
            kernel.active_manifest("plugin.c").map(|m| m.version),
            Some("2.0.0".to_string())
        );

        // Also verify non-transactional edit survives LifecycleBatch::rollback.
        let batch2 = kernel.defer_lifecycle(["plugin.a"].into_iter()).unwrap();
        let d_id = kernel.next_manifest_id.fetch_add(1, Ordering::Relaxed) + 1;
        let d_entry = ActiveManifestEntry {
            registration_id: d_id,
            manifest: manifest_v("plugin.d", "1.0.0"),
        };
        kernel.active_manifests.edit(|guard| {
            guard.insert("plugin.d".into(), d_entry.clone());
        });
        batch2.rollback().await;
        assert_eq!(
            kernel.active_manifest("plugin.d").map(|m| m.version),
            Some("1.0.0".to_string())
        );
    });
}
