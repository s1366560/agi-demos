//! Administrative reclamation of expired or idle UI leases blocking upgrades.
use serde::{Deserialize, Serialize};

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiLeaseReclaimReport {
    pub reclaimed_expired: usize,
    pub reclaimed_idle: usize,
    pub remaining: usize,
}

impl PluginManager {
    /// Reclaim expired UI leases and, when `idle_ms` is specified, active leases
    /// (optionally filtered by `plugin_id`) whose `last_active_at_ms` age meets
    /// or exceeds `idle_ms`.
    pub async fn reclaim_ui_leases(
        &self,
        plugin_id: Option<&str>,
        idle_ms: Option<u64>,
    ) -> Result<UiLeaseReclaimReport, UiLeaseError> {
        if let Some(id) = plugin_id {
            if !agistack_runtime::is_valid_plugin_id(id) {
                return Err(UiLeaseError::Invalid);
            }
        }
        let _guard = self.lock_lease_profile().await?;
        let report = self.ui_leases.mutate_raw_synced(
            || UiLeaseError::Unavailable,
            |rows| {
                let now = now_ms()?;
                let mut reclaimed_expired = 0usize;
                let mut reclaimed_idle = 0usize;
                rows.retain(|_, row| {
                    if row.expires_at_ms <= now {
                        reclaimed_expired += 1;
                        return false;
                    }
                    if let Some(threshold) = idle_ms {
                        let matches_plugin = plugin_id.is_none_or(|id| row.pins.contains_key(id));
                        let last_active = if row.last_active_at_ms > 0 {
                            row.last_active_at_ms
                        } else {
                            row.expires_at_ms.saturating_sub(TTL_MS)
                        };
                        if matches_plugin && now.saturating_sub(last_active) >= threshold {
                            reclaimed_idle += 1;
                            return false;
                        }
                    }
                    true
                });
                let dirty = reclaimed_expired > 0 || reclaimed_idle > 0;
                Ok((
                    dirty,
                    UiLeaseReclaimReport {
                        reclaimed_expired,
                        reclaimed_idle,
                        remaining: rows.len(),
                    },
                ))
            },
        )?;
        if report.reclaimed_expired > 0 || report.reclaimed_idle > 0 {
            self.logs.record(
                "info",
                "ui_leases",
                plugin_id,
                None,
                format!(
                    "Reclaimed {} expired and {} idle UI lease(s)",
                    report.reclaimed_expired, report.reclaimed_idle
                ),
                serde_json::json!({
                    "reclaimed_expired": report.reclaimed_expired,
                    "reclaimed_idle": report.reclaimed_idle,
                    "remaining": report.remaining,
                    "idle_ms": idle_ms,
                }),
            );
        }
        Ok(report)
    }
}
