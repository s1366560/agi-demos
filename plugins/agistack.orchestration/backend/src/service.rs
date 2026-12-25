//! First-class orchestration services: GoalService, JobsService, ScheduleService,
//! and TeamTaskBoard tool coordination.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::ports::session_document::{SessionDocumentError, SessionDocumentPort};
use agistack_core::ports::{CoreError, CoreResult, SchedulePort, ScheduledTriggerInfo, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_schedule::ScheduleSpec;
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// GoalService (session-scoped active goal projected into runtime reminders)
// ---------------------------------------------------------------------------

use crate::{GoalStore, ManagedSchedule, SchedulePersistencePort, SessionGoal};
#[derive(Default)]
struct GoalState {
    goals: BTreeMap<String, SessionGoal>,
    persistence: Option<Arc<dyn GoalStore>>,
}

#[derive(Default, Clone)]
pub struct GoalService {
    pub(crate) documents: Option<Arc<dyn SessionDocumentPort>>,
    inner: Arc<RwLock<GoalState>>,
}

impl GoalService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(&self, store: Arc<dyn GoalStore>) -> CoreResult<()> {
        let rows = store.load_goals()?;
        if let Ok(mut guard) = self.inner.write() {
            for (sid, g) in rows {
                guard.goals.insert(sid, g);
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub(crate) async fn read_goal(
        &self,
        sid: &str,
        tenant: &str,
    ) -> Result<Option<SessionGoal>, SessionDocumentError> {
        match &self.documents {
            Some(store) => Ok(store.read_as(tenant, sid).await?.1),
            None => Ok(self.get_goal(sid)),
        }
    }

    pub(crate) async fn write_goal(
        &self,
        sid: &str,
        tenant: &str,
        goal: &SessionGoal,
    ) -> Result<bool, SessionDocumentError> {
        let Some(store) = &self.documents else {
            return self
                .set_goal_for_tenant(sid, tenant, goal.clone())
                .map_err(|_| SessionDocumentError::Unavailable);
        };
        let (revision, _) = store.read_as::<SessionGoal>(tenant, sid).await?;
        store.write(tenant, sid, revision, goal).await?;
        Ok(true)
    }

    pub fn set_goal(&self, session_id: &str, goal: SessionGoal) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(store) = &guard.persistence {
                let _ = store.save_goal(session_id, &goal);
            }
            guard.goals.insert(session_id.to_string(), goal);
        }
    }

    pub fn set_goal_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        goal: SessionGoal,
    ) -> CoreResult<bool> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("goal service lock poisoned".into()))?;
        if let Some(store) = &guard.persistence {
            let written = store.save_goal_for_tenant(session_id, expected_tenant, &goal)?;
            if !written {
                return Ok(false);
            }
        }
        guard.goals.insert(session_id.to_string(), goal);
        Ok(true)
    }

    pub fn get_goal(&self, session_id: &str) -> Option<SessionGoal> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.goals.get(session_id).cloned())
    }

    pub fn clear_goal(&self, session_id: &str) -> bool {
        if let Ok(mut guard) = self.inner.write() {
            let removed = guard.goals.remove(session_id).is_some();
            if let Some(store) = &guard.persistence {
                let _ = store.delete_goal(session_id);
            }
            removed
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// JobsService (managed background jobs with status & cancellation)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundJobInfo {
    pub job_id: String,
    pub session_id: String,
    pub label: String,
    pub status: JobStatus,
    pub output_preview: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

const MAX_JOBS: usize = 1024;

#[derive(Default, Clone)]
pub struct JobsService {
    jobs: Arc<RwLock<BTreeMap<String, BackgroundJobInfo>>>,
}

impl JobsService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_job(&self, session_id: &str, label: impl Into<String>) -> BackgroundJobInfo {
        let now = Utc::now().timestamp_millis();
        let info = BackgroundJobInfo {
            job_id: format!("job-{}", Uuid::new_v4()),
            session_id: session_id.to_string(),
            label: label.into(),
            status: JobStatus::Running,
            output_preview: String::new(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        if let Ok(mut guard) = self.jobs.write() {
            if guard.len() >= MAX_JOBS {
                let mut terminal: Vec<(i64, String)> = guard
                    .iter()
                    .filter(|(_, j)| j.status != JobStatus::Running)
                    .map(|(id, j)| (j.updated_at_ms, id.clone()))
                    .collect();
                terminal.sort_by_key(|(ts, _)| *ts);
                let excess = guard.len().saturating_sub(MAX_JOBS - 1);
                for (_, old_id) in terminal.into_iter().take(excess) {
                    guard.remove(&old_id);
                }
            }
            guard.insert(info.job_id.clone(), info.clone());
        }
        info
    }

    pub fn list_all(&self) -> Vec<BackgroundJobInfo> {
        self.jobs
            .read()
            .map(|g| {
                let mut rows: Vec<BackgroundJobInfo> = g.values().cloned().collect();
                rows.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));
                rows
            })
            .unwrap_or_default()
    }

    pub fn settle_job(&self, job_id: &str, status: JobStatus, preview: impl Into<String>) -> bool {
        if let Ok(mut guard) = self.jobs.write() {
            if let Some(job) = guard.get_mut(job_id) {
                job.status = status;
                job.output_preview = preview.into().chars().take(1024).collect();
                job.updated_at_ms = Utc::now().timestamp_millis();
                return true;
            }
        }
        false
    }

    pub(crate) fn issues_for_session(
        &self,
        session_id: &str,
    ) -> CoreResult<Vec<agistack_orchestration_contracts::JobIssueDto>> {
        let jobs = self
            .jobs
            .read()
            .map_err(|_| CoreError::Storage("job state unavailable".into()))?;
        Ok(jobs
            .values()
            .filter(|job| job.session_id == session_id && job.status == JobStatus::Failed)
            .map(|job| agistack_orchestration_contracts::JobIssueDto {
                job_id: job.job_id.clone(),
                session_id: job.session_id.clone(),
                status: "failed".into(),
                created_at_ms: job.created_at_ms,
            })
            .collect())
    }

    pub fn list_for_session(&self, session_id: &str) -> Vec<BackgroundJobInfo> {
        self.jobs
            .read()
            .map(|g| {
                g.values()
                    .filter(|j| j.session_id == session_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn get(&self, job_id: &str) -> Option<BackgroundJobInfo> {
        self.jobs.read().ok().and_then(|g| g.get(job_id).cloned())
    }

    /// Evict all background jobs associated with `session_id`.
    pub fn clear_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.jobs.write() {
            guard.retain(|_, job| job.session_id != session_id);
        }
    }
}

// ---------------------------------------------------------------------------
// ScheduleService (7-kind DST-safe schedule registry implementing SchedulePort)
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
pub struct ScheduleService {
    pub(crate) records: Arc<RwLock<BTreeMap<String, ManagedSchedule>>>,
    pub(crate) store: Option<Arc<dyn SchedulePersistencePort>>,
    pub(crate) ledger: Option<Arc<dyn crate::ScheduleLedger>>,
    pub(crate) authority: crate::schedules::authority::Authority,
    pub(crate) revision: Option<crate::schedules::ledger::Revision>,
}

impl ScheduleService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_persistence(store: Arc<dyn SchedulePersistencePort>) -> CoreResult<Self> {
        let mut map = BTreeMap::new();
        for rec in store.load_schedules()? {
            map.insert(rec.id.clone(), rec);
        }
        Ok(Self {
            records: Arc::new(RwLock::new(map)),
            store: Some(store),
            ..Self::default()
        })
    }

    pub fn create(
        &self,
        scope_id: &str,
        title: String,
        prompt: String,
        mut spec: ScheduleSpec,
    ) -> CoreResult<ManagedSchedule> {
        let now = Utc::now();
        if let ScheduleSpec::RRule {
            dtstart_utc,
            dtstart_ms,
            ..
        } = &mut spec
        {
            if dtstart_utc.is_none() && dtstart_ms.is_none() {
                *dtstart_ms = Some(now.timestamp_millis());
            }
        }
        let next = spec
            .next_fire_after(now)
            .map_err(|e| CoreError::Plan(format!("invalid schedule: {e}")))?
            .map(|dt| dt.timestamp_millis());
        let record = ManagedSchedule {
            id: format!("sched-{}", Uuid::new_v4()),
            scope_id: scope_id.to_string(),
            title,
            prompt,
            spec,
            next_fire_at_ms: next,
            active: next.is_some(),
        };
        if let Some(store) = &self.store {
            store.save_schedule(&record)?;
        }
        if let Ok(mut guard) = self.records.write() {
            guard.insert(record.id.clone(), record.clone());
        }
        Ok(record)
    }

    pub fn due_schedules(&self, now_ms: i64) -> Vec<ManagedSchedule> {
        self.records
            .read()
            .map(|g| {
                g.values()
                    .filter(|r| r.active && r.next_fire_at_ms.is_some_and(|t| t <= now_ms))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn mark_fired(&self, id: &str, observed_ms: i64) -> Option<ManagedSchedule> {
        let due = self.records.read().ok()?.get(id)?.next_fire_at_ms?;
        self.claim_occurrence(id, due, observed_ms)
    }

    pub(crate) fn claim_occurrence(
        &self,
        id: &str,
        expected_due: i64,
        observed_ms: i64,
    ) -> Option<ManagedSchedule> {
        let mut guard = self.records.write().ok()?;
        let rec = guard.get_mut(id)?;
        let due = rec.next_fire_at_ms?;
        if !rec.active || due != expected_due || due > observed_ms {
            return None;
        }
        let next = next_after_occurrence(&rec.spec, observed_ms)?;
        if let Some(store) = &self.store {
            // A lost claim, a concurrent cancellation or a failed write must
            // never authorize dispatch. Keep transient storage failures retryable.
            if !store.claim_schedule_fire(id, due, next, observed_ms).ok()? {
                guard.remove(id);
                return None;
            }
        }
        rec.next_fire_at_ms = next;
        rec.active = next.is_some();
        Some(rec.clone())
    }

    /// Cancel a schedule persistently (`active = false`, `next_fire_at_ms = None`)
    /// and evict it from the in-memory registry so it is never listed or fired again.
    pub fn purge_schedule(&self, scope_id: &str, schedule_id: &str) -> CoreResult<bool> {
        let removed = {
            let mut guard = self
                .records
                .write()
                .map_err(|_| CoreError::Storage("schedule lock poisoned".into()))?;
            if guard
                .get(schedule_id)
                .is_some_and(|rec| rec.scope_id == scope_id)
            {
                guard.remove(schedule_id);
                true
            } else {
                false
            }
        };
        if removed {
            if let Some(store) = &self.store {
                let _ = store.cancel_schedule(schedule_id, Utc::now().timestamp_millis());
            }
        }
        Ok(removed)
    }

    /// Remove previously purged schedule IDs from the in-memory map (e.g. on restart hydration).
    pub fn evict_ids(&self, ids: &[String]) {
        if let Ok(mut guard) = self.records.write() {
            for id in ids {
                guard.remove(id);
            }
        }
    }

    /// List all non-evicted schedules with their `scope_id` for tenant-wide filtering.
    pub fn list_all_schedules(&self) -> CoreResult<Vec<(String, ScheduledTriggerInfo)>> {
        let guard = self
            .records
            .read()
            .map_err(|_| CoreError::Storage("schedule lock poisoned".into()))?;
        Ok(guard
            .values()
            .map(|r| {
                (
                    r.scope_id.clone(),
                    ScheduledTriggerInfo {
                        id: r.id.clone(),
                        title: r.title.clone(),
                        kind: r.spec.kind_name().to_string(),
                        next_fire_at_ms: r.next_fire_at_ms,
                        active: r.active,
                    },
                )
            })
            .collect())
    }
}

/// Due timestamps are persisted at millisecond precision. An anchor may
/// have a nanosecond fraction, so advance past the entire claimed millisecond.
pub(crate) fn next_after_occurrence(spec: &ScheduleSpec, observed_ms: i64) -> Option<Option<i64>> {
    if spec.is_one_shot() {
        return Some(None);
    }
    let observed = chrono::DateTime::<Utc>::from_timestamp_millis(observed_ms)?
        .checked_add_signed(chrono::Duration::nanoseconds(999_999))?;
    let next = spec
        .next_fire_after(observed)
        .ok()?
        .map(|t| t.timestamp_millis());
    next.is_none_or(|t| t > observed_ms).then_some(next)
}

pub(crate) fn parse_schedule_create_payload(
    payload: Value,
) -> CoreResult<(String, String, ScheduleSpec)> {
    #[derive(Deserialize)]
    struct CanonicalArgs {
        title: String,
        #[serde(default)]
        prompt: Option<String>,
        spec: ScheduleSpec,
    }

    let value = if payload.get("spec").is_none() {
        crate::policy::process("schedule.create", crate::policy::schedule_input(payload))
            .map_err(|e| CoreError::Plan(e.into()))?
    } else {
        payload
    };
    let args: CanonicalArgs = serde_json::from_value(value)
        .map_err(|e| CoreError::Plan(format!("invalid schedule payload: {e}")))?;
    let prompt = args.prompt.unwrap_or_else(|| args.title.clone());
    Ok((args.title, prompt, args.spec))
}

#[async_trait]
impl SchedulePort for ScheduleService {
    async fn list_schedules(&self, scope_id: &str) -> CoreResult<Vec<ScheduledTriggerInfo>> {
        let guard = self
            .records
            .read()
            .map_err(|_| CoreError::Storage("schedule lock poisoned".into()))?;
        Ok(guard
            .values()
            .filter(|r| r.scope_id == scope_id)
            .map(|r| ScheduledTriggerInfo {
                id: r.id.clone(),
                title: r.title.clone(),
                kind: r.spec.kind_name().to_string(),
                next_fire_at_ms: r.next_fire_at_ms,
                active: r.active,
            })
            .collect())
    }

    async fn create_schedule(
        &self,
        scope_id: &str,
        payload: Value,
    ) -> CoreResult<ScheduledTriggerInfo> {
        let (title, prompt, spec) = parse_schedule_create_payload(payload)?;
        let rec = self.create(scope_id, title, prompt, spec)?;
        Ok(ScheduledTriggerInfo {
            id: rec.id,
            title: rec.title,
            kind: rec.spec.kind_name().to_string(),
            next_fire_at_ms: rec.next_fire_at_ms,
            active: rec.active,
        })
    }

    async fn cancel_schedule(&self, scope_id: &str, schedule_id: &str) -> CoreResult<bool> {
        let mut guard = self
            .records
            .write()
            .map_err(|_| CoreError::Storage("schedule lock poisoned".into()))?;
        let Some(rec) = guard
            .get_mut(schedule_id)
            .filter(|rec| rec.scope_id == scope_id)
        else {
            return Ok(false);
        };
        if let Some(store) = &self.store {
            if !store.cancel_schedule(schedule_id, Utc::now().timestamp_millis())? {
                return Ok(false);
            }
        }
        rec.active = false;
        rec.next_fire_at_ms = None;
        Ok(true)
    }
}

/// Exposes `goal_set`, `goal_get`, `jobs_list`, `schedule_create`, `schedule_list`, `schedule_cancel`.
pub struct OrchestrationTools {
    session_id: String,
    goals: GoalService,
    jobs: JobsService,
    schedules: ScheduleService,
}

impl OrchestrationTools {
    pub fn new(
        session_id: impl Into<String>,
        goals: GoalService,
        jobs: JobsService,
        schedules: ScheduleService,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            goals,
            jobs,
            schedules,
        }
    }
}

#[async_trait]
impl ToolHost for OrchestrationTools {
    fn list_tools(&self) -> Vec<String> {
        vec![
            "goal_set".into(),
            "goal_get".into(),
            "jobs_list".into(),
            "schedule_create".into(),
            "schedule_list".into(),
            "schedule_cancel".into(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            "goal_set" => Some(ToolDefinition::new(
                "goal_set",
                "Set or update the session's active goal and acceptance criteria.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "acceptance_criteria": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            "goal_get" => Some(ToolDefinition::new(
                "goal_get",
                "Read the session's current active goal.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            "jobs_list" => Some(ToolDefinition::new(
                "jobs_list",
                "List background jobs registered for this session.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            "schedule_create" => Some(ToolDefinition::new(
                "schedule_create",
                "Create a DST-safe reminder or recurring schedule (after/at/every/daily/weekly/cron/rrule).",
                json!({
                    "type": "object",
                    "required": ["title", "prompt", "spec"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "prompt": { "type": "string", "minLength": 1 },
                        "spec": { "type": "object" }
                    }
                }),
            )),
            "schedule_list" => Some(ToolDefinition::new(
                "schedule_list",
                "List active and past schedules for this session.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            "schedule_cancel" => Some(ToolDefinition::new(
                "schedule_cancel",
                "Cancel an active schedule by id.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["schedule_id"],
                    "properties": { "schedule_id": { "type": "string", "minLength": 1 } }
                }),
            )),
            _ => None,
        }
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        match name {
            "goal_get" | "jobs_list" | "schedule_list" => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
            }
            "goal_set" | "schedule_cancel" => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::safe_control()
            }
            "schedule_create" => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::workspace_write()
            }
            _ => agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let v: Value = serde_json::from_str(input_json)
            .map_err(|e| CoreError::ToolRejected(format!("invalid JSON: {e}")))?;
        match tool {
            "goal_set" => {
                let title = v
                    .get("title")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::ToolRejected("missing title".into()))?
                    .to_string();
                let acceptance_criteria = v
                    .get("acceptance_criteria")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let goal = SessionGoal {
                    title,
                    acceptance_criteria,
                    updated_at_ms: Utc::now().timestamp_millis(),
                };
                self.goals.set_goal(&self.session_id, goal.clone());
                Ok(serde_json::to_string(&goal).unwrap_or_default())
            }
            "goal_get" => {
                let goal = self.goals.get_goal(&self.session_id);
                Ok(serde_json::to_string(&goal).unwrap_or_else(|_| "null".into()))
            }
            "jobs_list" => {
                let jobs = self.jobs.list_for_session(&self.session_id);
                Ok(serde_json::to_string(&jobs).unwrap_or_else(|_| "[]".into()))
            }
            "schedule_create" => {
                let info = self.schedules.create_schedule(&self.session_id, v).await?;
                Ok(serde_json::to_string(&info).unwrap_or_default())
            }
            "schedule_list" => {
                let list = self.schedules.list_schedules(&self.session_id).await?;
                Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()))
            }
            "schedule_cancel" => {
                let id = v
                    .get("schedule_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::ToolRejected("missing schedule_id".into()))?;
                let ok = self.schedules.cancel_schedule(&self.session_id, id).await?;
                Ok(json!({ "cancelled": ok }).to_string())
            }
            _ => Err(CoreError::ToolRejected(format!(
                "unknown orchestration tool: {tool}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::tool_pipeline::ToolRiskMetadata;

    #[test]
    fn attention_only_exposes_failed_jobs_in_the_requested_session() {
        let jobs = JobsService::new();
        jobs.register_job("current", "starting");
        let failed = jobs.register_job("current", "private label");
        let other = jobs.register_job("other", "private label");
        for id in [&failed.job_id, &other.job_id] {
            assert!(jobs.settle_job(id, JobStatus::Failed, "private output"));
        }
        let rows = jobs.issues_for_session("current").unwrap();
        assert_eq!(
            serde_json::to_value(rows).unwrap(),
            json!([{
                "session_id":"current","job_id":failed.job_id,"created_at_ms":failed.created_at_ms,"status":"failed"
            }])
        );
        assert!(jobs.settle_job(&failed.job_id, JobStatus::Completed, "done"));
        assert!(jobs.issues_for_session("current").unwrap().is_empty());
    }

    #[test]
    fn orchestration_tools_classify_schedule_create_as_workspace_write() {
        let tools = OrchestrationTools::new(
            "s1",
            GoalService::new(),
            JobsService::new(),
            ScheduleService::new(),
        );
        assert_eq!(
            tools.tool_risk("schedule_create"),
            ToolRiskMetadata::workspace_write()
        );
        assert_eq!(
            tools.tool_risk("schedule_list"),
            ToolRiskMetadata::read_only()
        );
        assert_eq!(
            tools.tool_risk("schedule_cancel"),
            ToolRiskMetadata::safe_control()
        );
        assert_eq!(
            tools.tool_risk("goal_set"),
            ToolRiskMetadata::safe_control()
        );
        assert_eq!(
            tools.tool_risk("unknown_orch"),
            ToolRiskMetadata::fail_closed()
        );
    }
}

#[cfg(test)]
mod occurrence_tests {
    use super::*;

    #[test]
    fn stale_tick_never_claims_a_different_occurrence() {
        let service = ScheduleService::new();
        let item = service
            .create(
                "session",
                "daily".into(),
                "go".into(),
                ScheduleSpec::Every {
                    every_seconds: 600,
                    anchor_utc: Utc::now(),
                },
            )
            .unwrap();
        let first = item.next_fire_at_ms.unwrap();
        let second = service
            .claim_occurrence(&item.id, first, first)
            .unwrap()
            .next_fire_at_ms
            .unwrap();
        assert!(service.claim_occurrence(&item.id, first, second).is_none());
        assert!(service.claim_occurrence(&item.id, second, second).is_some());
    }
}
