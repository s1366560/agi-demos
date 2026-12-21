use super::*;
use agistack_runtime::{
    journal::{DueKey, JournalBatch, JournalEntry, JournalQuery, JournalRetention, JournalScope},
    RuntimeError, RuntimeResult, ScopedJournalPort,
};

struct Remote {
    pinned: Option<String>,
}

#[async_trait::async_trait]
impl ScopedJournalPort for Remote {
    fn shared_scheduling(&self) -> bool {
        true
    }
    async fn policy_in_use(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        artifact: &str,
    ) -> RuntimeResult<bool> {
        assert_eq!(plugin, ID);
        assert_eq!(spec.category, "demo.run");
        Ok(self
            .pinned
            .as_deref()
            .ok_or_else(|| RuntimeError::Other("offline".into()))?
            == artifact)
    }
    async fn prepare_policies(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        retire: &[String],
        _: Option<&str>,
        _: &str,
    ) -> RuntimeResult<bool> {
        // A competing host committed after preflight.
        if self.pinned.as_deref() == Some("late-pin") {
            assert!(!retire.is_empty());
            return Ok(false);
        }
        for digest in retire {
            if self.policy_in_use(plugin, spec, digest).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    async fn settle_policies(
        &self,
        _: &str,
        _: &JournalRetention,
        _: &str,
        _: bool,
    ) -> RuntimeResult<()> {
        Ok(())
    }
    async fn load(&self, _: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        unreachable!()
    }
    async fn page(&self, _: JournalScope, _: JournalQuery) -> RuntimeResult<Vec<JournalEntry>> {
        unreachable!()
    }
    async fn due(&self, _: &str, _: i64, _: Option<DueKey>) -> RuntimeResult<Vec<DueKey>> {
        unreachable!()
    }
    async fn compare_and_append(&self, _: JournalScope, _: JournalBatch) -> RuntimeResult<bool> {
        unreachable!()
    }
}

#[tokio::test]
async fn remote_policy_pin_or_unknown_blocks_eviction_and_uninstall() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let service = Durable(paired_manifest(SERVICE), Default::default());
    let pm = paired_manager(root, &service);
    let key = publisher(root, &pm);
    let install = |version: &str| {
        let mut m = service.0.clone();
        m.version = version.into();
        pm.enqueue_install(package(root, &m, &key)).unwrap()
    };
    for version in ["1.0.0", "2.0.0"] {
        let task = pm
            .tasks()
            .wait_for(&install(version).id, 10000)
            .await
            .unwrap();
        assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    }
    let before = pm.parallel_entry(ID).unwrap();
    let first = pm.release_view(ID).unwrap().previous_artifact.unwrap();
    for pinned in [Some(first), None, Some("late-pin".into())] {
        pm.kernel().attach_journal_port(Arc::new(Remote { pinned }));
        let task = pm
            .tasks()
            .wait_for(&install("3.0.0").id, 10000)
            .await
            .unwrap();
        assert_eq!(task.status, PluginTaskStatus::Failed, "{task:?}");
        let uninstall = pm.enqueue_uninstall(ID).unwrap();
        let task = pm.tasks().wait_for(&uninstall.id, 10000).await.unwrap();
        assert_eq!(task.status, PluginTaskStatus::Failed, "{task:?}");
        assert_eq!(pm.parallel_entry(ID).unwrap(), before);
    }
    pm.kernel().attach_journal_port(Arc::new(Remote {
        pinned: Some("finished".into()),
    }));
    let task = pm
        .tasks()
        .wait_for(&install("3.0.0").id, 10000)
        .await
        .unwrap();
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
}

#[tokio::test]
async fn journal_transition_waits_for_retained_policies_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut latest = paired_manifest(SERVICE);
    latest
        .permissions
        .required
        .push("storage:journal:self".into());
    let service = Durable(latest.clone(), Default::default());
    let prior = service.legacy_guest_contract("cloud", "0.9.0").unwrap();
    let pm = paired_manager(root, &service);
    let key = publisher(root, &pm);
    let install = pm.enqueue_install(package(root, &prior, &key)).unwrap();
    let done = pm.tasks().wait_for(&install.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let original = pm.parallel_entry(ID).unwrap();
    let candidate = package(root, &latest, &key);
    let upgrade = || async {
        let review = pm
            .inspect_spec(&candidate.spec)
            .await
            .unwrap()
            .update_review
            .unwrap();
        assert_eq!(review.missing_permissions, ["storage:journal:self"]);
        let request = PluginUpdateRequest {
            expected_sha256: Some(review.expected_sha256.clone()),
            ..Default::default()
        };
        let task = pm.enqueue_confirmed_update(ID, request, review).unwrap();
        pm.tasks().wait_for(&task.id, 10000).await.unwrap()
    };
    service.1.lock().unwrap().waiting = true;
    let blocked = upgrade().await;
    assert_eq!(blocked.status, PluginTaskStatus::Failed);
    assert!(blocked.error.unwrap().contains("parallel_slots_busy"));
    assert_eq!(pm.parallel_entry(ID).unwrap(), original);
    service.1.lock().unwrap().waiting = false;
    let done = upgrade().await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let current = pm.parallel_entry(ID).unwrap();
    // Never expose the retained guest to a new activation's journal grant.
    let old = pm.ledger.read().unwrap().parallel[ID]
        .previous
        .clone()
        .unwrap();
    assert!(pm
        .open_session_predecessor(&latest, &old)
        .unwrap()
        .is_none());
    drop(pm);
    let pm = paired_manager(root, &service);
    pm.bootstrap_all(&[]).await;
    assert!(pm.runtime().plugin_registry().is_active(ID));
    let rollback = || async {
        let task = pm.enqueue_rollback(ID, current.1).unwrap();
        pm.tasks().wait_for(&task.id, 10000).await.unwrap()
    };
    for pinned in [current.0.as_str(), "late-pin"] {
        pm.kernel().attach_journal_port(Arc::new(Remote {
            pinned: Some(pinned.into()),
        }));
        let blocked = rollback().await;
        assert_eq!(blocked.status, PluginTaskStatus::Failed, "{blocked:?}");
        assert!(blocked.error.unwrap().contains("parallel_slots_busy"));
        assert_eq!(pm.parallel_entry(ID).unwrap(), current);
    }
    pm.kernel().attach_journal_port(Arc::new(Remote {
        pinned: Some("unused".into()),
    }));
    let restored = rollback().await;
    assert_eq!(restored.status, PluginTaskStatus::Done, "{restored:?}");
    assert_eq!(pm.parallel_entry(ID).unwrap().0, original.0);
    assert_eq!(pm.manifest_for(ID).unwrap(), prior);
}
