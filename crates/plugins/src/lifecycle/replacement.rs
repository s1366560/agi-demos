//! Quiesce only the affected dependency graph. Waiting outside the profile
//! transaction leaves disable, revoke, and cancellation available.
use std::time::Duration;

use agistack_runtime::{upgrade::Replacement, HostKernel, PluginManifestV2};

use crate::task_queue::TaskContext;

struct Previous {
    manifest: PluginManifestV2,
    grants: Vec<String>,
}

pub(super) struct Quiescence<'a> {
    kernel: &'a HostKernel,
    target: String,
    affected: Vec<String>,
    previous: Vec<Previous>,
    guard: Option<Replacement>,
    verified: bool,
}

impl<'a> Quiescence<'a> {
    pub(super) async fn acquire(
        manager: &'a crate::manager::PluginManager,
        target: &str,
        sha256: &str,
        ctx: &TaskContext,
    ) -> Result<Self, String> {
        let kernel = &manager.kernel;
        let affected = kernel.context().plugin_registry().teardown_order(target);
        let previous = affected
            .iter()
            .filter_map(|id| {
                Some(Previous {
                    manifest: kernel.active_manifest(id)?,
                    grants: kernel.permissions().plugin_grants(id),
                })
            })
            .collect();
        let guard = kernel
            .events()
            .begin_recoverable_replacement(
                &affected,
                super::restart::issuer(manager, target, sha256),
            )
            .map_err(|e| e.to_string())?;
        let state = Self {
            kernel,
            target: target.into(),
            affected,
            previous,
            guard: Some(guard),
            verified: true,
        };
        if state.guard.as_ref().is_some_and(|guard| !guard.ready()) {
            ctx.report(
                46,
                "waiting_for_checkpoint",
                Some("Waiting for active operations to persist a safe checkpoint".into()),
            );
            tokio::time::timeout(Duration::from_secs(30), async {
                while state.guard.as_ref().is_some_and(|guard| !guard.ready()) {
                    ctx.check_cancelled()?;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Ok::<_, String>(())
            })
            .await
            .map_err(|_| "plugin busy, previous package retained, retry later".to_string())??;
        }
        Ok(state)
    }

    pub(super) fn revalidate(&self) -> Result<(), String> {
        if self.matches(false) {
            Ok(())
        } else {
            Err("plugin graph or grants changed while waiting for a checkpoint".into())
        }
    }

    fn matches(&self, replaced: bool) -> bool {
        let registry = self.kernel.context().plugin_registry();
        self.affected == registry.teardown_order(&self.target)
            && self
                .affected
                .iter()
                .filter(|row| self.kernel.active_manifest(row).is_some())
                .count()
                == self.previous.len()
            && self.previous.iter().all(|old| {
                let id = &old.manifest.id;
                registry.is_active(id)
                    && self.kernel.permissions().plugin_grants(id) == old.grants
                    && self.kernel.active_manifest(id).is_some_and(|mut current| {
                        if replaced && self.target == *id {
                            current.version.clone_from(&old.manifest.version);
                            current.description.clone_from(&old.manifest.description);
                            current.ui.clone_from(&old.manifest.ui);
                        }
                        current == old.manifest
                            && current.dependencies.iter().all(|d| {
                                d.optional || self.kernel.is_dependency_satisfied(&d.target)
                            })
                    })
            })
    }

    pub(super) fn start_swap(&mut self) {
        self.verified = false;
    }

    pub(super) fn restored(&mut self) {
        self.verified = true;
    }

    pub(super) fn published(mut self) {
        if let Some(guard) = self.guard.take() {
            guard.finish(self.matches(true));
        }
    }
}

impl Drop for Quiescence<'_> {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            guard.finish(self.verified && self.matches(false));
        }
    }
}
