//! Tenant-fenced query, wait, cancellation, and session-delete cleanup
//! operations on [`SubagentCoordinator`].

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::subagent::{
    SubagentMode, SubagentRecordSummary, SubagentSettledEvent, SubagentStatus, SubagentTree,
};
use agistack_core::ports::{CoreError, CoreResult};

use crate::runtime::subagent_coordinator::{CoordinatorState, SubagentCoordinator};
use crate::runtime::subagent_storage::{await_settled_watch, settled_event_from_record};
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

impl SubagentCoordinator {
    pub fn list_for_session(&self, session_id: &str) -> Vec<SubagentRecordSummary> {
        self.list_for_session_for_tenant(session_id, None)
    }

    pub fn list_for_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> Vec<SubagentRecordSummary> {
        let Ok(guard) = self.state.lock() else {
            return Vec::new();
        };
        let root_id = guard.root_for_tenant(session_id, expected_tenant);
        let Some(managed) = guard.trees.get(root_id) else {
            return Vec::new();
        };
        if let Some(exp) = expected_tenant {
            if managed.tenant_id != normalize_tenant_id(exp) {
                return Vec::new();
            }
        }
        let caller_path = managed
            .tree
            .path_for_session_id(session_id)
            .unwrap_or("lead");
        managed
            .tree
            .summaries()
            .into_iter()
            .filter(|rec| SubagentTree::is_ancestor_of(caller_path, &rec.path))
            .collect()
    }

    pub fn depth_for_session(&self, session_id: &str) -> u32 {
        self.depth_for_session_for_tenant(session_id, None)
    }

    pub fn depth_for_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> u32 {
        let Ok(guard) = self.state.lock() else {
            return 0;
        };
        let root_id = guard.root_for_tenant(session_id, expected_tenant);
        let Some(managed) = guard.trees.get(root_id) else {
            return 0;
        };
        if let Some(exp) = expected_tenant {
            if managed.tenant_id != normalize_tenant_id(exp) {
                return 0;
            }
        }
        let path = managed
            .tree
            .path_for_session_id(session_id)
            .unwrap_or("lead");
        SubagentTree::depth_of_path(path)
    }

    fn resolve_target_path(tree: &SubagentTree, target: &str) -> Option<String> {
        if tree.resolve(target).is_some() {
            return Some(target.to_string());
        }
        tree.lookup_by_session_id(target).map(|r| r.path.clone())
    }

    pub async fn wait_subagent_for_tenant(
        &self,
        caller_session_id: &str,
        target: &str,
        cancel: Option<&LoopCancellation>,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SubagentSettledEvent> {
        let rx_or_settled = {
            let guard = self
                .state
                .lock()
                .map_err(|_| CoreError::Harness("subagent coordinator lock poisoned".into()))?;
            let root_id = guard.root_for_tenant(caller_session_id, expected_tenant);
            let managed = guard.trees.get(root_id).ok_or_else(|| {
                CoreError::Plan(format!(
                    "no subagent tree for session '{caller_session_id}'"
                ))
            })?;
            if let Some(exp) = expected_tenant {
                if managed.tenant_id != normalize_tenant_id(exp) {
                    return Err(CoreError::Storage(format!(
                        "session '{caller_session_id}' tenant ownership changed"
                    )));
                }
            }
            let tree = &managed.tree;
            let caller_path = tree
                .path_for_session_id(caller_session_id)
                .unwrap_or("lead");
            let target_path = Self::resolve_target_path(tree, target)
                .ok_or_else(|| CoreError::Plan(format!("unknown subagent target '{target}'")))?;
            tree.require_ancestor_authority(caller_path, &target_path)?;
            let rec = tree
                .resolve(&target_path)
                .ok_or_else(|| CoreError::Plan(format!("unknown subagent path '{target_path}'")))?;
            // Check settled_channels BEFORE rec.status so callers arriving between
            // settle_detached and deliver_parent_receipt completion wait for receipt persistence.
            if let Some(tx) = guard.settled_channels.get(&rec.child_session_id) {
                if let Some(ev) = tx.borrow().clone() {
                    Ok(ev)
                } else {
                    Err(tx.subscribe())
                }
            } else if matches!(rec.status, SubagentStatus::Settled | SubagentStatus::Failed) {
                Ok(settled_event_from_record(rec))
            } else {
                return Err(CoreError::Plan(format!(
                    "subagent '{}' has no active settlement channel",
                    rec.child_session_id
                )));
            }
        };

        match rx_or_settled {
            Ok(settled) => Ok(settled),
            Err(rx) => {
                crate::runtime::turn_quota::await_with_parent_yield(
                    caller_session_id,
                    expected_tenant,
                    cancel,
                    await_settled_watch(rx, cancel),
                )
                .await
            }
        }
    }

    pub async fn cancel_subagent_for_tenant(
        &self,
        runtime: &HarnessRuntime,
        caller_session_id: &str,
        target: &str,
        expected_tenant: Option<&str>,
    ) -> CoreResult<Vec<String>> {
        let (tree_tenant, cancelled_ids, slot_cancel_ids) = {
            let guard = self
                .state
                .lock()
                .map_err(|_| CoreError::Harness("subagent coordinator lock poisoned".into()))?;
            let root_id = guard.root_for_tenant(caller_session_id, expected_tenant);
            let managed = guard.trees.get(root_id).ok_or_else(|| {
                CoreError::Plan(format!(
                    "no subagent tree for session '{caller_session_id}'"
                ))
            })?;
            if let Some(exp) = expected_tenant {
                if managed.tenant_id != normalize_tenant_id(exp) {
                    return Err(CoreError::Storage(format!(
                        "session '{caller_session_id}' tenant ownership changed"
                    )));
                }
            }
            let tree = &managed.tree;
            let caller_path = tree
                .path_for_session_id(caller_session_id)
                .unwrap_or("lead");
            let target_path = Self::resolve_target_path(tree, target)
                .ok_or_else(|| CoreError::Plan(format!("unknown subagent target '{target}'")))?;
            let cancelled_ids = tree.cancel_subtree(caller_path, &target_path)?;
            let slot_cancel_ids: Vec<String> = cancelled_ids
                .iter()
                .filter(|cid| {
                    tree.lookup_by_session_id(cid).is_some_and(|rec| {
                        rec.mode != SubagentMode::External && rec.status == SubagentStatus::Active
                    })
                })
                .cloned()
                .collect();
            (managed.tenant_id.clone(), cancelled_ids, slot_cancel_ids)
        };
        for cid in &slot_cancel_ids {
            runtime
                .cancel_single_session_slot_for_tenant(cid, Some(&tree_tenant))
                .await;
        }
        Ok(cancelled_ids)
    }

    fn collect_active_descendants_locked(
        guard: &CoordinatorState,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> (Vec<String>, Vec<(String, String)>) {
        let root_id = guard.root_for_tenant(session_id, expected_tenant);
        let Some(managed) = guard.trees.get(root_id) else {
            return (Vec::new(), Vec::new());
        };
        if let Some(exp) = expected_tenant {
            if managed.tenant_id != normalize_tenant_id(exp) {
                return (Vec::new(), Vec::new());
            }
        }
        let caller_path = if session_id == root_id {
            Some("lead")
        } else {
            managed.tree.path_for_session_id(session_id)
        };
        let Some(caller_path) = caller_path else {
            return (Vec::new(), Vec::new());
        };
        let owner_tenant = managed.tenant_id.clone();
        let mut all_ids = Vec::new();
        let mut slot_cancels = Vec::new();
        for rec in managed.tree.summaries() {
            if rec.status == SubagentStatus::Active
                && SubagentTree::is_ancestor_of(caller_path, &rec.path)
            {
                if let Some(full) = managed.tree.resolve(&rec.path) {
                    full.cancellation.cancel();
                    if full.mode != SubagentMode::External {
                        slot_cancels.push((rec.child_session_id.clone(), owner_tenant.clone()));
                    }
                }
                all_ids.push(rec.child_session_id);
            }
        }
        (all_ids, slot_cancels)
    }

    async fn cancel_descendants_inner(
        &self,
        runtime: &HarnessRuntime,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> Vec<String> {
        let (ids, slot_cancels) = self
            .state
            .lock()
            .map(|g| Self::collect_active_descendants_locked(&g, session_id, expected_tenant))
            .unwrap_or_default();
        for (cid, tree_tenant) in &slot_cancels {
            runtime
                .cancel_single_session_slot_for_tenant(cid, Some(tree_tenant))
                .await;
        }
        ids
    }

    pub async fn cancel_descendants_of(
        &self,
        runtime: &HarnessRuntime,
        session_id: &str,
    ) -> Vec<String> {
        self.cancel_descendants_inner(runtime, session_id, None)
            .await
    }

    pub async fn cancel_descendants_of_for_tenant(
        &self,
        runtime: &HarnessRuntime,
        session_id: &str,
        expected_tenant: &str,
    ) -> Vec<String> {
        self.cancel_descendants_inner(runtime, session_id, Some(expected_tenant))
            .await
    }

    pub async fn on_session_deleted_for_tenant(
        &self,
        runtime: &HarnessRuntime,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) {
        let norm_expected = expected_tenant.map(normalize_tenant_id);
        let slot_cancels = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            let (_, mut slot_cancels) = Self::collect_active_descendants_locked(
                &guard,
                session_id,
                norm_expected.as_deref(),
            );
            let should_remove_tree = guard.trees.get(session_id).is_some_and(|managed| {
                norm_expected
                    .as_deref()
                    .is_none_or(|exp| managed.tenant_id == exp)
            });
            if should_remove_tree {
                for item in guard.evict_tree(session_id) {
                    if !slot_cancels.contains(&item) {
                        slot_cancels.push(item);
                    }
                }
            }
            let can_clean_self = guard
                .session_to_root
                .get(session_id)
                .is_some_and(|root_id| {
                    norm_expected.as_deref().is_none_or(|exp| {
                        guard
                            .trees
                            .get(root_id)
                            .is_none_or(|managed| managed.tenant_id == exp)
                    })
                });
            if can_clean_self {
                guard.remove_child_entries(session_id);
            }
            slot_cancels
        };
        for (cid, tree_tenant) in &slot_cancels {
            runtime
                .cancel_single_session_slot_for_tenant(cid, Some(tree_tenant))
                .await;
        }
    }
}

impl HarnessRuntime {
    /// Return live subagents merged with persisted child subagent lineage from
    /// durable session headers and `SubagentCatalogAdded` events so lineage survives restarts.
    pub async fn list_subagents_for_tenant_durable(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> Vec<SubagentRecordSummary> {
        let mut out = self
            .subagents
            .list_for_session_for_tenant(session_id, expected_tenant);
        let mut seen: std::collections::BTreeSet<String> =
            out.iter().map(|r| r.child_session_id.clone()).collect();
        let norm_expected = expected_tenant.map(normalize_tenant_id);

        if let Ok(headers) = self.persistence.list_session_headers().await {
            for hdr in headers {
                if hdr.parent_session_id.as_deref() != Some(session_id) {
                    continue;
                }
                if let Some(exp) = norm_expected.as_deref() {
                    if normalize_tenant_id(&hdr.tenant_id) != exp {
                        continue;
                    }
                }
                if !seen.insert(hdr.session_id.clone()) {
                    continue;
                }
                let label = hdr.title.clone().unwrap_or_else(|| hdr.session_id.clone());
                out.push(SubagentRecordSummary {
                    path: format!("lead/{}", hdr.session_id),
                    child_session_id: hdr.session_id,
                    parent_path: "lead".to_string(),
                    parent_session_id: session_id.to_string(),
                    label,
                    mode: SubagentMode::Spawn,
                    status: SubagentStatus::Settled,
                    depth: 1,
                    inherited_event_count: 0,
                    preset_id: None,
                    external_backend: None,
                    summary: None,
                    stop_reason: None,
                });
            }
        }

        if let Ok(session) = self.load_session(session_id).await {
            for ev in session.iter_events() {
                if let agistack_core::agent::session::SessionEventPayload::SubagentCatalogAdded {
                    entry,
                } = &ev.payload
                {
                    if entry.parent_session_id != session_id
                        || !seen.insert(entry.child_session_id.clone())
                    {
                        continue;
                    }
                    let mode = match entry.mode.as_str() {
                        "external" => SubagentMode::External,
                        "fork" => SubagentMode::Fork,
                        _ => SubagentMode::Spawn,
                    };
                    out.push(SubagentRecordSummary {
                        path: format!("lead/{}", entry.name),
                        child_session_id: entry.child_session_id.clone(),
                        parent_path: "lead".to_string(),
                        parent_session_id: entry.parent_session_id.clone(),
                        label: entry.label.clone(),
                        mode,
                        status: SubagentStatus::Settled,
                        depth: 1,
                        inherited_event_count: 0,
                        preset_id: None,
                        external_backend: None,
                        summary: None,
                        stop_reason: None,
                    });
                }
            }
        }

        out
    }

    pub async fn wait_subagent(
        &self,
        caller_session_id: &str,
        target: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<SubagentSettledEvent> {
        self.wait_subagent_for_tenant(caller_session_id, target, cancel, None)
            .await
    }

    pub async fn wait_subagent_for_tenant(
        &self,
        caller_session_id: &str,
        target: &str,
        cancel: Option<&LoopCancellation>,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SubagentSettledEvent> {
        let active_cancel = if cancel.is_none() {
            match expected_tenant {
                Some(exp) => {
                    self.active_cancel_token_for_tenant(caller_session_id, exp)
                        .await
                }
                None => self.active_cancel_token(caller_session_id).await,
            }
        } else {
            None
        };
        let token = cancel.or(active_cancel.as_ref());
        let result = self
            .subagents
            .wait_subagent_for_tenant(caller_session_id, target, token, expected_tenant)
            .await;
        if matches!(result, Err(CoreError::Plan(_)))
            && !token.is_some_and(LoopCancellation::is_cancelled)
        {
            if let Some(receipt) = self
                .stored_child_receipt(caller_session_id, target, expected_tenant)
                .await?
            {
                return Ok(receipt);
            }
        }
        result
    }

    pub async fn cancel_subagent(
        &self,
        caller_session_id: &str,
        target: &str,
    ) -> CoreResult<Vec<String>> {
        self.cancel_subagent_for_tenant(caller_session_id, target, None)
            .await
    }

    pub async fn cancel_subagent_for_tenant(
        &self,
        caller_session_id: &str,
        target: &str,
        expected_tenant: Option<&str>,
    ) -> CoreResult<Vec<String>> {
        if let Some(id) = self
            .end_paused_subagent(caller_session_id, target, expected_tenant)
            .await?
        {
            return Ok(vec![id]);
        }
        self.subagents
            .cancel_subagent_for_tenant(self, caller_session_id, target, expected_tenant)
            .await
    }
}
