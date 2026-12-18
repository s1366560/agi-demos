//! A project-private aggregate, shared by all instances of the schedule
//! adapter. The guest cannot supply the partition, access other journals or
//! weaken the commit-time activation and permission fence.
use agistack_runtime::journal::AggregateLedger as ScheduleLedger;
use agistack_runtime::{
    journal::{JournalBatch, JournalEntry, JournalScope},
    RuntimeResult, ScopedJournalPort,
};
use async_trait::async_trait;
use std::sync::Arc;

type Check = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct ScheduleJournal {
    port: Arc<dyn ScopedJournalPort>,
    project: String,
}
impl ScheduleJournal {
    pub fn new(port: Arc<dyn ScopedJournalPort>, project: String) -> Self {
        Self { port, project }
    }
    fn scope(&self, check: Check) -> JournalScope {
        JournalScope {
            plugin: "agistack.orchestration:schedules".into(),
            tenant: self.project.clone(),
            user: "scheduler".into(),
            check,
        }
    }
}
#[async_trait]
impl ScheduleLedger for ScheduleJournal {
    fn shared(&self) -> bool {
        self.port.shared_scheduling()
    }
    async fn load(&self) -> RuntimeResult<Option<(i64, String)>> {
        self.port.load(self.scope(Arc::new(|| true))).await
    }
    async fn commit(
        &self,
        expected_revision: i64,
        body: String,
        receipt: Option<(String, String)>,
        check: Check,
    ) -> RuntimeResult<bool> {
        let append = receipt
            .into_iter()
            .map(|(item, body)| JournalEntry {
                category: "dispatch".into(),
                seq: expected_revision + 1,
                channel: "schedule".into(),
                item,
                body,
            })
            .collect();
        self.port
            .compare_and_append(
                self.scope(check),
                JournalBatch {
                    expected_revision,
                    body,
                    append,
                    ..JournalBatch::default()
                },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_storage_pg::PgStore;

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn pg_schedule_clients_cannot_claim_the_same_occurrence_or_revive_old_revision() {
        let url = std::env::var("TEST_DATABASE_URL").unwrap();
        let a = PgStore::connect(&url, 2).await.unwrap();
        a.migrate().await.unwrap();
        let b = PgStore::connect(&url, 2).await.unwrap();
        let project = uuid::Uuid::new_v4().to_string();
        let x = ScheduleJournal::new(Arc::new(a.journal()), project.clone());
        let y = ScheduleJournal::new(Arc::new(b.journal()), project);
        let live = || Arc::new(|| true) as Check;
        let (rx, ry) = tokio::join!(
            x.commit(0, "outbox:a".into(), None, live()),
            y.commit(0, "outbox:b".into(), None, live()),
        );
        assert_ne!(rx.unwrap(), ry.unwrap());
        let snapshot = x.load().await.unwrap().unwrap();
        assert_eq!(snapshot.0, 1);
        assert_eq!(y.load().await.unwrap().unwrap(), snapshot);
        assert!(x
            .commit(1, "retired".into(), None, Arc::new(|| false))
            .await
            .is_err());
        assert!(y
            .commit(
                1,
                "done".into(),
                Some(("occ".into(), "receipt".into())),
                live()
            )
            .await
            .unwrap());
        assert!(!x.commit(1, "stale".into(), None, live()).await.unwrap());
        assert_eq!(x.load().await.unwrap(), Some((2, "done".into())));
        assert!(
            ScheduleJournal::new(Arc::new(a.journal()), uuid::Uuid::new_v4().to_string())
                .load()
                .await
                .unwrap()
                .is_none()
        );
    }
}
