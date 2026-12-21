//! Periodic idle-state sweeper reclaiming evicted `SessionSlot`s and their
//! companion per-session in-memory caches (`FsObservationPolicy`,
//! `RepeatToolReminderPolicy`, expired `ApprovalLedger` items, and settled
//! `SubagentCoordinator` trees).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::runtime::HarnessRuntime;

/// Summary of entries reclaimed by a single [`HarnessRuntime::evict_idle_state`] pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdleSweepReport {
    pub evicted_slots: usize,
    pub pruned_approvals: usize,
    pub pruned_subagent_trees: usize,
}

impl HarnessRuntime {
    /// Run a single idle-state reclamation pass across slots, fs observations,
    /// repeat-tool streaks, expired approvals, and settled subagent trees.
    pub async fn evict_idle_state(&self) -> IdleSweepReport {
        let before: BTreeSet<String> = self.actors.active_session_ids().await.into_iter().collect();
        let evicted_slots = self.actors.evict_idle_slots().await;
        let after: BTreeSet<String> = self.actors.active_session_ids().await.into_iter().collect();

        for sid in before.difference(&after) {
            self.fs_observations.clear_session(sid);
            self.repeat_tool_policy.clear_session(sid);
            self.subagents.prune_settled_tree(sid);
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let ttl_ms = i64::try_from(self.config.approval_ttl_ms).unwrap_or(i64::MAX);
        let pruned_approvals = if ttl_ms > 0 {
            self.approvals.prune_expired_pending(now_ms, ttl_ms)
        } else {
            0
        };
        let pruned_subagent_trees = self.subagents.prune_idle_trees(&after);

        IdleSweepReport {
            evicted_slots,
            pruned_approvals,
            pruned_subagent_trees,
        }
    }

    /// Spawn a lightweight background sweeper task tied to `shutdown` that
    /// periodically runs [`Self::evict_idle_state`].
    pub fn spawn_idle_sweeper(
        self: &Arc<Self>,
        interval: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval.max(Duration::from_secs(5)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                if *shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    res = shutdown.changed() => {
                        if res.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let report = runtime.evict_idle_state().await;
                        if report.evicted_slots > 0
                            || report.pruned_approvals > 0
                            || report.pruned_subagent_trees > 0
                        {
                            tracing::debug!(
                                evicted_slots = report.evicted_slots,
                                pruned_approvals = report.pruned_approvals,
                                pruned_subagent_trees = report.pruned_subagent_trees,
                                "idle harness state sweep reclaimed memory"
                            );
                        }
                    }
                }
            }
        })
    }
}
