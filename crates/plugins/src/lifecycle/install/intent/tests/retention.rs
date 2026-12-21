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
