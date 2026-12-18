//! Shared by the service factory. Visibility follows the caller's activation
//! table, even during preparation, rollback and disposal of an older mount.
use crate::{ProjectRulesCatalog, SkillCatalog};
use agistack_plugin_sdk::native::{
    package_dir, package_owner, RuntimeError, RuntimeResult, ScopedHostApi,
};
use agistack_skills_rules_contracts::{
    TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR, TOPIC_SKILLS_MOUNT_DIR,
    TOPIC_SKILLS_UNMOUNT_DIR,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Skills,
    Rules,
}
type Handle = (String, u64, Kind);

#[derive(Default, Clone)]
pub(super) struct Mounts(Arc<Mutex<BTreeMap<Handle, PathBuf>>>);

impl Mounts {
    fn remove(&self, key: &Handle) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key)
            .is_some()
    }

    pub fn register(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        for (kind, open, close) in [
            (
                Kind::Skills,
                TOPIC_SKILLS_MOUNT_DIR,
                TOPIC_SKILLS_UNMOUNT_DIR,
            ),
            (Kind::Rules, TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR),
        ] {
            let mounts = self.clone();
            let api = host.clone();
            host.events_handle(
                open,
                Arc::new(move |env| {
                    let mounts = mounts.clone();
                    let api = api.clone();
                    Box::pin(async move {
                        let owner = package_owner(&env)?;
                        let dir = package_dir(&env)?;
                        let activation = api
                            .execution_activation(owner)
                            .filter(|id| Some(*id) == env.payload["mount_id"].as_u64())
                            .ok_or_else(|| {
                                RuntimeError::Other("invalid package activation".into())
                            })?;
                        let key = (owner.to_owned(), activation, kind);
                        let mut rows = mounts.0.lock().unwrap_or_else(|e| e.into_inner());
                        if rows.contains_key(&key) {
                            return Err(RuntimeError::Other("duplicate package directory".into()));
                        }
                        let cleanup = mounts.clone();
                        let handle = key.clone();
                        api.on_activation_dispose(owner, activation, move || {
                            cleanup.remove(&handle);
                        })?;
                        rows.insert(key, dir);
                        Ok(json!({"mounted":true,"mount_id":activation}))
                    })
                }),
            )?;
            let mounts = self.clone();
            host.events_handle(
                close,
                Arc::new(move |env| {
                    let mounts = mounts.clone();
                    Box::pin(async move {
                        let owner = package_owner(&env)?;
                        let id = env.payload["mount_id"]
                            .as_u64()
                            .ok_or_else(|| RuntimeError::Other("missing mount handle".into()))?;
                        Ok(json!({"unmounted":mounts.remove(&(owner.to_owned(),id,kind))}))
                    })
                }),
            )?;
        }
        Ok(())
    }
    fn selected(&self, api: &ScopedHostApi, kind: Kind) -> Vec<(String, PathBuf)> {
        let rows = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        rows.into_iter()
            .filter_map(|((id, instance, k), path)| {
                (kind == k && api.execution_activation(&id) == Some(instance)).then_some((id, path))
            })
            .collect()
    }
    pub fn skills(
        &self,
        api: &ScopedHostApi,
        base: &SkillCatalog,
        roots: &[PathBuf],
    ) -> SkillCatalog {
        base.with_mounts(roots, self.selected(api, Kind::Skills))
    }
    pub fn rules(
        &self,
        api: &ScopedHostApi,
        base: &ProjectRulesCatalog,
        roots: &[PathBuf],
    ) -> ProjectRulesCatalog {
        base.with_mounts(roots, self.selected(api, Kind::Rules))
    }
}
