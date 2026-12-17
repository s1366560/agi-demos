//! SQLite-backed schedule fixture used for scheduler restart tests.
use agistack_core::ports::{CoreError, CoreResult};
use agistack_orchestration_contracts::{ManagedSchedule, SchedulePersistencePort};
use agistack_schedule::ScheduleSpec;
use agistack_storage_sqlite::{SqliteScheduleStore, StoredScheduleRow};
use chrono::Utc;
use serde_json::json;

pub(super) struct SqliteSchedulePortAdapter(pub(super) SqliteScheduleStore);

impl SchedulePersistencePort for SqliteSchedulePortAdapter {
    fn save_schedule(&self, record: &ManagedSchedule) -> CoreResult<()> {
        let now_ms = Utc::now().timestamp_millis();
        let payload_json = serde_json::to_string(&json!({
            "prompt": record.prompt,
            "spec": record.spec,
        }))
        .map_err(|e| CoreError::Storage(e.to_string()))?;
        self.0.upsert(&StoredScheduleRow {
            id: record.id.clone(),
            scope_id: record.scope_id.clone(),
            title: record.title.clone(),
            kind: record.spec.kind_name().to_string(),
            payload_json,
            next_fire_at_ms: record.next_fire_at_ms,
            active: record.active,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
    }

    fn load_schedules(&self) -> CoreResult<Vec<ManagedSchedule>> {
        let mut out = Vec::new();
        for row in self.0.list_all()? {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&row.payload_json) {
                if let (Some(prompt), Ok(spec)) = (
                    val.get("prompt").and_then(|v| v.as_str()),
                    serde_json::from_value::<ScheduleSpec>(val["spec"].clone()),
                ) {
                    out.push(ManagedSchedule {
                        id: row.id,
                        scope_id: row.scope_id,
                        title: row.title,
                        prompt: prompt.to_string(),
                        spec,
                        next_fire_at_ms: row.next_fire_at_ms,
                        active: row.active,
                    });
                }
            }
        }
        Ok(out)
    }

    fn cancel_schedule(&self, id: &str, now_ms: i64) -> CoreResult<bool> {
        self.0.cancel(id, now_ms)
    }

    fn claim_schedule_fire(
        &self,
        id: &str,
        expected_due_ms: i64,
        next_fire_at_ms: Option<i64>,
        now_ms: i64,
    ) -> CoreResult<bool> {
        self.0
            .claim_fire(id, expected_due_ms, next_fire_at_ms, now_ms)
    }
}
