use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult};
use chrono::Utc;

use crate::{ExecutionMode, PersistedPlanState, PlanDocument, PlanStatus, TodoItem};

/// A host supplies only the current profile's plan and todo store. Tenant
/// checks and writes must share a single persistence transaction.
pub trait PlanPersistencePort: Send + Sync {
    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>>;
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()>;
    fn save_plan_state_for_tenant(
        &self,
        state: &PersistedPlanState,
        tenant: &str,
    ) -> CoreResult<bool>;
    fn delete_plan_state(&self, session_id: &str) -> CoreResult<()>;

    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>>;
    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()>;
    fn save_todos_for_tenant(
        &self,
        session_id: &str,
        tenant: &str,
        items: &[TodoItem],
    ) -> CoreResult<bool>;
    fn delete_todos(&self, session_id: &str) -> CoreResult<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettlePlanOutcome {
    Settled(PlanDocument),
    NoSubmittedPlan,
    SessionOwnershipMismatch,
}

#[derive(Default)]
struct PlanState {
    modes: BTreeMap<String, ExecutionMode>,
    plans: BTreeMap<String, PlanDocument>,
    persistence: Option<Arc<dyn PlanPersistencePort>>,
}

#[derive(Clone, Default)]
pub struct PlanService {
    inner: Arc<RwLock<PlanState>>,
}

impl PlanService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(&self, store: Arc<dyn PlanPersistencePort>) -> CoreResult<()> {
        let rows = store.load_plan_states()?;
        if let Ok(mut guard) = self.inner.write() {
            for row in rows {
                guard.modes.insert(row.session_id.clone(), row.mode);
                if let Some(doc) = row.plan {
                    guard.plans.insert(row.session_id, doc);
                }
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn mode(&self, session_id: &str) -> ExecutionMode {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.modes.get(session_id).copied())
            .unwrap_or(ExecutionMode::Execute)
    }

    pub fn set_mode(&self, session_id: &str, mode: ExecutionMode) {
        if let Ok(mut guard) = self.inner.write() {
            guard.modes.insert(session_id.to_string(), mode);
            let plan = guard.plans.get(session_id).cloned();
            if let Some(store) = &guard.persistence {
                let _ = store.save_plan_state(&PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan,
                    updated_at_ms: Utc::now().timestamp_millis(),
                });
            }
        }
    }

    pub fn set_mode_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        mode: ExecutionMode,
    ) -> CoreResult<bool> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("plan service lock poisoned".into()))?;
        let plan = guard.plans.get(session_id).cloned();
        if let Some(store) = &guard.persistence {
            let written = store.save_plan_state_for_tenant(
                &PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan,
                    updated_at_ms: Utc::now().timestamp_millis(),
                },
                expected_tenant,
            )?;
            if !written {
                return Ok(false);
            }
        }
        guard.modes.insert(session_id.to_string(), mode);
        Ok(true)
    }

    pub fn submit_plan(
        &self,
        session_id: &str,
        title: String,
        content_markdown: String,
    ) -> PlanDocument {
        let now_ms = Utc::now().timestamp_millis();
        if let Ok(mut guard) = self.inner.write() {
            let next_ver = guard
                .plans
                .get(session_id)
                .map_or(1, |prev| prev.version + 1);
            let doc = PlanDocument {
                session_id: session_id.to_string(),
                version: next_ver,
                title,
                content_markdown,
                status: PlanStatus::PendingApproval,
                updated_at_ms: now_ms,
            };
            let mode = guard
                .modes
                .get(session_id)
                .copied()
                .unwrap_or(ExecutionMode::Execute);
            guard.plans.insert(session_id.to_string(), doc.clone());
            if let Some(store) = &guard.persistence {
                let _ = store.save_plan_state(&PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan: Some(doc.clone()),
                    updated_at_ms: now_ms,
                });
            }
            doc
        } else {
            PlanDocument {
                session_id: session_id.to_string(),
                version: 1,
                title,
                content_markdown,
                status: PlanStatus::PendingApproval,
                updated_at_ms: now_ms,
            }
        }
    }

    pub fn submit_plan_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: String,
        content_markdown: String,
    ) -> CoreResult<Option<PlanDocument>> {
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("plan service lock poisoned".into()))?;
        let next_ver = guard
            .plans
            .get(session_id)
            .map_or(1, |prev| prev.version + 1);
        let doc = PlanDocument {
            session_id: session_id.to_string(),
            version: next_ver,
            title,
            content_markdown,
            status: PlanStatus::PendingApproval,
            updated_at_ms: now_ms,
        };
        let mode = guard
            .modes
            .get(session_id)
            .copied()
            .unwrap_or(ExecutionMode::Execute);
        if let Some(store) = &guard.persistence {
            let written = store.save_plan_state_for_tenant(
                &PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan: Some(doc.clone()),
                    updated_at_ms: now_ms,
                },
                expected_tenant,
            )?;
            if !written {
                return Ok(None);
            }
        }
        guard.plans.insert(session_id.to_string(), doc.clone());
        Ok(Some(doc))
    }

    pub fn get_plan(&self, session_id: &str) -> Option<PlanDocument> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.plans.get(session_id).cloned())
    }

    pub fn settle_plan(&self, session_id: &str, approve: bool) -> Option<PlanDocument> {
        let mut guard = self.inner.write().ok()?;
        let doc = guard.plans.get_mut(session_id)?;
        doc.status = if approve {
            PlanStatus::Approved
        } else {
            PlanStatus::Rejected
        };
        doc.updated_at_ms = Utc::now().timestamp_millis();
        let out = doc.clone();
        if approve {
            guard
                .modes
                .insert(session_id.to_string(), ExecutionMode::Execute);
        }
        let mode = guard
            .modes
            .get(session_id)
            .copied()
            .unwrap_or(ExecutionMode::Execute);
        if let Some(store) = &guard.persistence {
            let _ = store.save_plan_state(&PersistedPlanState {
                session_id: session_id.to_string(),
                mode,
                plan: Some(out.clone()),
                updated_at_ms: out.updated_at_ms,
            });
        }
        Some(out)
    }

    pub fn settle_plan_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        approve: bool,
    ) -> CoreResult<SettlePlanOutcome> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("plan service lock poisoned".into()))?;
        let Some(existing) = guard.plans.get(session_id).cloned() else {
            return Ok(SettlePlanOutcome::NoSubmittedPlan);
        };
        let mut updated = existing;
        updated.status = if approve {
            PlanStatus::Approved
        } else {
            PlanStatus::Rejected
        };
        updated.updated_at_ms = Utc::now().timestamp_millis();
        let next_mode = if approve {
            ExecutionMode::Execute
        } else {
            guard
                .modes
                .get(session_id)
                .copied()
                .unwrap_or(ExecutionMode::Execute)
        };
        if let Some(store) = &guard.persistence {
            let written = store.save_plan_state_for_tenant(
                &PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode: next_mode,
                    plan: Some(updated.clone()),
                    updated_at_ms: updated.updated_at_ms,
                },
                expected_tenant,
            )?;
            if !written {
                return Ok(SettlePlanOutcome::SessionOwnershipMismatch);
            }
        }
        guard.plans.insert(session_id.to_string(), updated.clone());
        if approve {
            guard
                .modes
                .insert(session_id.to_string(), ExecutionMode::Execute);
        }
        Ok(SettlePlanOutcome::Settled(updated))
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.modes.remove(session_id);
            guard.plans.remove(session_id);
            if let Some(store) = &guard.persistence {
                let _ = store.delete_plan_state(session_id);
            }
        }
    }
}

#[derive(Default)]
struct TodoState {
    items: BTreeMap<String, Vec<TodoItem>>,
    persistence: Option<Arc<dyn PlanPersistencePort>>,
}

#[derive(Clone, Default)]
pub struct TodoService {
    inner: Arc<RwLock<TodoState>>,
}

impl TodoService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(&self, store: Arc<dyn PlanPersistencePort>) -> CoreResult<()> {
        let rows = store.load_todos()?;
        if let Ok(mut guard) = self.inner.write() {
            for (sid, list) in rows {
                guard.items.insert(sid, list);
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn replace(&self, session_id: &str, todos: Vec<TodoItem>) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(store) = &guard.persistence {
                let _ = store.save_todos(session_id, &todos);
            }
            guard.items.insert(session_id.to_string(), todos);
        }
    }

    pub fn replace_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        todos: Vec<TodoItem>,
    ) -> CoreResult<bool> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("todo service lock poisoned".into()))?;
        if let Some(store) = &guard.persistence {
            let written = store.save_todos_for_tenant(session_id, expected_tenant, &todos)?;
            if !written {
                return Ok(false);
            }
        }
        guard.items.insert(session_id.to_string(), todos);
        Ok(true)
    }

    pub fn list(&self, session_id: &str) -> Vec<TodoItem> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.items.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.items.remove(session_id);
            if let Some(store) = &guard.persistence {
                let _ = store.delete_todos(session_id);
            }
        }
    }
}
