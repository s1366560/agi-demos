//! Process activity belongs to one published activation, independent of the
//! plugin's fiber state. Only aggregate counters and protocol codes leave here.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agistack_runtime::{RuntimeResult, ScopedHostApi};

use crate::fiber_bridge::PluginExecutionView;

#[derive(Clone, Default)]
pub(crate) struct ProcessDiagnostics(Arc<Mutex<BTreeMap<String, Published>>>);

struct Published {
    owner: ScopedHostApi,
    stats: ProcessStats,
}

impl ProcessDiagnostics {
    pub(crate) fn mount(&self, host: &ScopedHostApi) -> RuntimeResult<ProcessStats> {
        let stats = ProcessStats::default();
        let rows = Arc::downgrade(&self.0);
        let id = host.plugin_id().to_owned();
        let retiring = stats.clone();
        host.effects().push_sync(move || {
            if let Some(rows) = rows.upgrade() {
                let mut rows = rows.lock().unwrap_or_else(|e| e.into_inner());
                if rows
                    .get(&id)
                    .is_some_and(|row| Arc::ptr_eq(&row.stats.0, &retiring.0))
                {
                    rows.remove(&id);
                }
            }
        });

        // A rolled back draft never takes over diagnostics. Check ownership
        // again under the map lock in case another commit raced this callback.
        let rows = self.clone();
        let entry = Published {
            owner: host.clone(),
            stats: stats.clone(),
        };
        host.on_published(move || async move {
            let mut rows = rows.0.lock().unwrap_or_else(|e| e.into_inner());
            if entry.owner.is_current() {
                rows.insert(entry.owner.plugin_id().to_owned(), entry);
            }
        })?;
        Ok(stats)
    }

    pub(crate) fn snapshot(&self, id: &str) -> Option<PluginExecutionView> {
        let rows = self.0.lock().ok()?;
        let row = rows.get(id)?;
        // The old worker may still serve a pinned request after cutover.
        if row.owner.has_published_replacement() || !row.owner.is_current() {
            return None;
        }
        let stats = row.stats.clone();
        drop(rows);
        Some(stats.snapshot())
    }

    pub(crate) fn native_promotions(&self, id: &str) -> u64 {
        let Ok(rows) = self.0.lock() else {
            return 0;
        };
        let Some(row) = rows.get(id) else {
            return 0;
        };
        if row.owner.has_published_replacement() || !row.owner.is_current() {
            return 0;
        }
        let stats = row.stats.clone();
        drop(rows);
        stats.native_promotions()
    }
}

// Prefer active workers in the row summary. Report the last error separately
// even when another tenant is still running.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Phase {
    Failed,
    Stopping,
    Starting,
    Running,
}

#[derive(Default)]
struct Activity {
    tenants: BTreeMap<String, Phase>,
    start_count: u64,
    native_promotions: u64,
    last_start_reason: Option<&'static str>,
    pending: Option<(String, Instant)>,
    last_start_ms: Option<u64>,
    last_error: Option<&'static str>,
}

#[derive(Clone, Default)]
pub(crate) struct ProcessStats(Arc<Mutex<Activity>>);

impl ProcessStats {
    pub(crate) fn starting(&self, tenant: &str, reason: &str) {
        let mut activity = self.0.lock().unwrap_or_else(|e| e.into_inner());
        activity.tenants.insert(tenant.into(), Phase::Starting);
        activity.start_count = activity.start_count.saturating_add(1);
        activity.last_start_reason = match reason {
            "request" => Some("request"),
            "restart" => Some("restart"),
            _ => None,
        };
        activity.pending = Some((tenant.into(), Instant::now()));
        activity.last_start_ms = None;
    }

    pub(crate) fn running(&self, tenant: &str) {
        self.transition(tenant, Some(Phase::Running), None);
    }

    pub(crate) fn promoted(&self) {
        let mut activity = self.0.lock().unwrap_or_else(|e| e.into_inner());
        activity.native_promotions = activity.native_promotions.saturating_add(1);
    }

    pub(crate) fn record_timeout(&self) {
        let mut activity = self.0.lock().unwrap_or_else(|e| e.into_inner());
        activity.last_error = Some("timeout");
    }

    pub(crate) fn stopping(&self, tenant: &str) {
        self.transition(tenant, Some(Phase::Stopping), None);
    }

    pub(crate) fn dormant(&self, tenant: &str) {
        self.transition(tenant, None, None);
    }

    pub(crate) fn failed(&self, tenant: &str, code: &str) {
        let code = match code {
            "start_failed" => "start_failed",
            "worker_exited" => "worker_exited",
            "restart_limit" => "restart_limit",
            "timeout" => "timeout",
            "protocol_error" => "protocol_error",
            _ => "worker_error",
        };
        self.transition(tenant, Some(Phase::Failed), Some(code));
    }

    fn transition(&self, tenant: &str, phase: Option<Phase>, error: Option<&'static str>) {
        let mut activity = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(phase) = phase {
            activity.tenants.insert(tenant.into(), phase);
        } else {
            activity.tenants.remove(tenant);
        }
        if let Some(error) = error {
            activity.last_error = Some(error);
        }
        if let Some((_, started)) = activity
            .pending
            .take_if(|(owner, _)| owner.as_str() == tenant)
        {
            let ms = started.elapsed().as_millis();
            activity.last_start_ms = Some(u64::try_from(ms).unwrap_or(u64::MAX));
        }
    }

    fn native_promotions(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .native_promotions
    }

    fn snapshot(&self) -> PluginExecutionView {
        let activity = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let state = match activity.tenants.values().max() {
            Some(Phase::Running) => "running",
            Some(Phase::Starting) => "starting",
            Some(Phase::Stopping) => "stopping",
            Some(Phase::Failed) => "failed",
            None => "dormant",
        };
        PluginExecutionView {
            state: state.into(),
            start_count: activity.start_count,
            last_start_reason: activity.last_start_reason.map(str::to_owned),
            last_start_ms: activity.last_start_ms,
            last_error: activity.last_error.map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests;
