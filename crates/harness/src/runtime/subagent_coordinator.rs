//! Managed `SubagentCoordinator`: wires `agistack_core::SubagentTree` into
//! `HarnessRuntime` with bounded capacity/depth, non-blocking background execution,
//! cascading `LoopCancellation`, panic-safe settlement, and pluggable `SubagentProvider`s.

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, RwLock};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::subagent::{
    SubagentActivationSpec, SubagentCapabilities, SubagentMode, SubagentProvider,
    SubagentSettledEvent, SubagentStatus, SubagentTree,
};
use agistack_core::ports::{CoreError, CoreResult};
use futures::FutureExt;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::runtime::subagent_storage::{
    active_spawn_outcome, await_settled_watch, delete_orphan_child_session, deliver_parent_receipt,
    execute_managed_child, prepare_child_storage, resolve_parent_spawn_context,
    settled_spawn_outcome, ChildExecSpec, ChildStorageInit,
};
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;
use crate::subagent_tools::{SubagentSpawnOutcome, SubagentSpawnRequest};

pub(super) struct ManagedTree {
    pub(super) tree_gen: u64,
    pub(super) mutation_gen: u64,
    pub(super) tenant_id: String,
    pub(super) tree: SubagentTree,
}

impl ManagedTree {
    pub(super) fn matches_child(&self, tree_gen: u64, path: &str, child_session_id: &str) -> bool {
        self.tree_gen == tree_gen
            && self
                .tree
                .resolve(path)
                .is_some_and(|rec| rec.child_session_id == child_session_id)
    }
}

#[derive(Default)]
pub(super) struct CoordinatorState {
    pub(super) next_tree_gen: u64,
    pub(super) trees: BTreeMap<String, ManagedTree>,
    pub(super) session_to_root: BTreeMap<String, String>,
    pub(super) settled_channels: BTreeMap<String, Arc<watch::Sender<Option<SubagentSettledEvent>>>>,
    pub(super) join_handles: BTreeMap<String, JoinHandle<()>>,
}

impl CoordinatorState {
    pub(super) fn root_for<'a>(&'a self, session_id: &'a str) -> &'a str {
        self.session_to_root
            .get(session_id)
            .map(String::as_str)
            .unwrap_or(session_id)
    }

    pub(super) fn root_for_tenant<'a>(
        &'a self,
        session_id: &'a str,
        expected_tenant: Option<&str>,
    ) -> &'a str {
        let Some(exp) = expected_tenant else {
            return self.root_for(session_id);
        };
        let target = normalize_tenant_id(exp);
        if let Some(mapped) = self.session_to_root.get(session_id) {
            if self
                .trees
                .get(mapped.as_str())
                .is_some_and(|m| m.tenant_id == target)
            {
                return mapped.as_str();
            }
        }
        if self
            .trees
            .get(session_id)
            .is_some_and(|m| m.tenant_id == target)
        {
            return session_id;
        }
        if self.trees.contains_key(session_id) {
            session_id
        } else {
            self.root_for(session_id)
        }
    }

    pub(super) fn remove_child_entries(&mut self, child_session_id: &str) {
        self.session_to_root.remove(child_session_id);
        self.settled_channels.remove(child_session_id);
        self.join_handles.remove(child_session_id);
    }

    pub(super) fn remove_child_entries_for_root(&mut self, root_id: &str, child_session_id: &str) {
        if self
            .session_to_root
            .get(child_session_id)
            .map(String::as_str)
            == Some(root_id)
        {
            self.session_to_root.remove(child_session_id);
        }
        self.settled_channels.remove(child_session_id);
        self.join_handles.remove(child_session_id);
    }

    pub(super) fn evict_tree(&mut self, root_id: &str) -> Vec<(String, String)> {
        let mut active_cids = Vec::new();
        if let Some(managed) = self.trees.remove(root_id) {
            let owner_tenant = managed.tenant_id.clone();
            for rec in managed.tree.summaries() {
                if rec.status == SubagentStatus::Active {
                    if let Some(full) = managed.tree.resolve(&rec.path) {
                        full.cancellation.cancel();
                        if full.mode != SubagentMode::External {
                            active_cids.push((rec.child_session_id.clone(), owner_tenant.clone()));
                        }
                    }
                }
                self.remove_child_entries_for_root(root_id, &rec.child_session_id);
            }
        }
        active_cids
    }
}

struct SubagentSettlement<'a> {
    root_id: &'a str,
    tree_gen: u64,
    path: &'a str,
    child_session_id: &'a str,
    parent_session_id: &'a str,
    expected_tenant: Option<&'a str>,
    summary: String,
    stop_reason: String,
    failed: bool,
}

/// Manages per-root [`SubagentTree`] state, background tasks, cascading
/// cancellations, and external [`SubagentProvider`] backends.
pub(crate) struct SubagentCoordinator {
    pub(super) state: Mutex<CoordinatorState>,
    external_providers: RwLock<BTreeMap<String, Arc<dyn SubagentProvider>>>,
    capacity_limit: usize,
    max_depth: u32,
}

impl SubagentCoordinator {
    pub fn new(capacity_limit: usize, max_depth: u32) -> Self {
        Self {
            state: Mutex::new(CoordinatorState::default()),
            external_providers: RwLock::new(BTreeMap::new()),
            capacity_limit: capacity_limit.max(1),
            max_depth: max_depth.max(1),
        }
    }

    pub fn register_provider(&self, provider: Arc<dyn SubagentProvider>) {
        if let Ok(mut guard) = self.external_providers.write() {
            guard.insert(provider.provider_name().to_string(), provider);
        }
    }

    pub fn get_provider(&self, name: &str) -> Option<Arc<dyn SubagentProvider>> {
        self.external_providers
            .read()
            .ok()
            .and_then(|g| g.get(name).cloned())
    }

    pub async fn spawn_managed(
        self: &Arc<Self>,
        runtime: &Arc<HarnessRuntime>,
        req: SubagentSpawnRequest,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SubagentSpawnOutcome> {
        self.spawn_until(runtime, req, expected_tenant, None).await
    }

    async fn spawn_until(
        self: &Arc<Self>,
        runtime: &Arc<HarnessRuntime>,
        req: SubagentSpawnRequest,
        expected_tenant: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> CoreResult<SubagentSpawnOutcome> {
        let parent_session_id = req.parent_session_id.clone();
        let external_provider = if req.mode == SubagentMode::External {
            let backend = req
                .external_backend
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .ok_or_else(|| {
                    CoreError::Plan("external subagent requires external_backend".into())
                })?;
            let prov = self.get_provider(backend).ok_or_else(|| {
                CoreError::Plan(format!("unknown external subagent provider '{backend}'"))
            })?;
            Some(prov)
        } else {
            None
        };

        let ctx = resolve_parent_spawn_context(
            runtime,
            &parent_session_id,
            &req,
            expected_tenant,
            self.max_depth,
        )
        .await?;

        if ctx
            .active_parent_cancel
            .as_ref()
            .is_some_and(|c| c.is_cancelled())
        {
            return Err(CoreError::Cancelled(
                "cancelled before child dispatch".into(),
            ));
        }
        // Both the authorized event route and the native tool enter here.
        // A change to wait mode or call ID does not authorize another child.
        if let Some(mut prior) = super::subagent_storage::previous_spawn(&ctx.parent_log, &req)? {
            if let Some(tenant) = expected_tenant {
                runtime
                    .verify_session_tenant(&parent_session_id, tenant)
                    .await?;
            }
            if prior.status == "unknown"
                && self
                    .list_for_session_for_tenant(&parent_session_id, expected_tenant)
                    .iter()
                    .any(|child| {
                        child.child_session_id == prior.child_session_id
                            && child.status == SubagentStatus::Active
                    })
            {
                prior.status = "active".into();
                prior.reason = "running".into();
            }
            return Ok(prior);
        }

        let child_session_id = format!("sub-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let preferred_name = req
            .role
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("worker");
        let label = req
            .role
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| ctx.resolved_preset.clone());
        let caller_tenant = ctx
            .child_expected_tenant
            .clone()
            .unwrap_or_else(|| "default".to_string());

        let (root_id, tree_gen, path, child_cancel, child_depth, settled_rx) = loop {
            let mismatch: Option<(String, u64, u64)> = {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| CoreError::Harness("subagent coordinator lock poisoned".into()))?;
                let root_id = guard
                    .session_to_root
                    .get(&parent_session_id)
                    .filter(|mapped| {
                        guard
                            .trees
                            .get(mapped.as_str())
                            .is_some_and(|existing| existing.tenant_id == caller_tenant)
                    })
                    .cloned()
                    .unwrap_or_else(|| parent_session_id.clone());
                if let Some(existing) = guard
                    .trees
                    .get(&root_id)
                    .filter(|existing| existing.tenant_id != caller_tenant)
                {
                    Some((root_id, existing.tree_gen, existing.mutation_gen))
                } else {
                    let inserted_new = !guard.trees.contains_key(&root_id);
                    if inserted_new {
                        guard.next_tree_gen = guard.next_tree_gen.saturating_add(1);
                        let next_gen = guard.next_tree_gen;
                        guard.trees.insert(
                            root_id.clone(),
                            ManagedTree {
                                tree_gen: next_gen,
                                mutation_gen: 0,
                                tenant_id: caller_tenant.clone(),
                                tree: SubagentTree::new(&root_id)
                                    .with_capacity_limit(self.capacity_limit)
                                    .with_max_depth(self.max_depth),
                            },
                        );
                    }
                    let managed = guard.trees.get_mut(&root_id).expect("inserted above");
                    let tree_gen = managed.tree_gen;
                    let parent_path = managed
                        .tree
                        .path_for_session_id(&parent_session_id)
                        .unwrap_or("lead")
                        .to_string();
                    let parent_depth = ctx
                        .active_spawn_policy
                        .map(|p| p.current_depth)
                        .unwrap_or_else(|| SubagentTree::depth_of_path(&parent_path))
                        .max(SubagentTree::depth_of_path(&parent_path));
                    let next_depth = parent_depth.saturating_add(1);
                    if next_depth > ctx.parent_max_depth {
                        if inserted_new {
                            guard.trees.remove(&root_id);
                        }
                        return Err(CoreError::Plan(format!(
                            "subagent depth limit exceeded: depth={next_depth} limit={}",
                            ctx.parent_max_depth
                        )));
                    }
                    let segment = managed
                        .tree
                        .allocate_unique_segment(&parent_path, preferred_name);
                    let spec = SubagentActivationSpec {
                        name: segment,
                        label: label.clone(),
                        mode: req.mode,
                        parent_path: Some(parent_path),
                        preset_id: Some(ctx.resolved_preset.clone()),
                        boundary_seq: None,
                        external_backend: req.external_backend.clone(),
                        capabilities: SubagentCapabilities {
                            allowed_tools: req.allowed_tools.clone(),
                            max_steps: req.max_steps,
                            writable_scopes: req.writable_scopes.clone(),
                        },
                    };
                    let (path, _entry, child_cancel) = match managed.tree.activate_managed(
                        &parent_session_id,
                        &child_session_id,
                        spec,
                        0,
                        ctx.active_parent_cancel.as_ref(),
                    ) {
                        Ok(res) => res,
                        Err(err) => {
                            if inserted_new {
                                guard.trees.remove(&root_id);
                            }
                            return Err(err);
                        }
                    };
                    managed.mutation_gen = managed.mutation_gen.saturating_add(1);
                    let child_depth = SubagentTree::depth_of_path(&path);
                    if req.mode != SubagentMode::External {
                        guard
                            .session_to_root
                            .insert(child_session_id.clone(), root_id.clone());
                    }
                    let (tx, rx) = watch::channel(None);
                    guard
                        .settled_channels
                        .insert(child_session_id.clone(), Arc::new(tx));
                    break (root_id, tree_gen, path, child_cancel, child_depth, rx);
                }
            };

            if let Some((root_id, obs_tree_gen, obs_mutation_gen)) = mismatch {
                runtime
                    .verify_session_tenant(&parent_session_id, &caller_tenant)
                    .await?;
                if root_id != parent_session_id {
                    runtime
                        .verify_session_tenant(&root_id, &caller_tenant)
                        .await?;
                }
                let stale_children = {
                    let mut guard = self.state.lock().map_err(|_| {
                        CoreError::Harness("subagent coordinator lock poisoned".into())
                    })?;
                    if guard.trees.get(&root_id).is_some_and(|existing| {
                        existing.tree_gen == obs_tree_gen
                            && existing.mutation_gen == obs_mutation_gen
                            && existing.tenant_id != caller_tenant
                    }) {
                        guard.evict_tree(&root_id)
                    } else {
                        Vec::new()
                    }
                };
                for (cid, tree_tenant) in &stale_children {
                    runtime
                        .cancel_single_session_slot_for_tenant(cid, Some(tree_tenant))
                        .await;
                }
            }
        };

        if req.mode != SubagentMode::External {
            let prep_res = prepare_child_storage(
                runtime,
                ChildStorageInit {
                    parent_session_id: &parent_session_id,
                    child_session_id: &child_session_id,
                    parent_log: &ctx.parent_log,
                    mode: req.mode,
                    expected_tenant,
                    child_expected_tenant: ctx.child_expected_tenant.as_deref(),
                    resolved_preset: &ctx.resolved_preset,
                    prompt: &req.prompt,
                    inherited_workspace: ctx.inherited_workspace.as_deref(),
                    workspace_binding: ctx.workspace_binding.as_ref(),
                },
            )
            .await;
            match prep_res {
                Ok(inherited_count) => {
                    let still_alive = self.state.lock().ok().is_some_and(|mut g| {
                        let parent_alive = parent_session_id == root_id
                            || g.session_to_root
                                .get(&parent_session_id)
                                .map(String::as_str)
                                == Some(root_id.as_str());
                        if child_cancel.is_cancelled() || !parent_alive {
                            return false;
                        }
                        g.trees.get_mut(&root_id).is_some_and(|m| {
                            let ok = m.matches_child(tree_gen, &path, &child_session_id);
                            if ok {
                                m.tree.set_inherited_event_count(&path, inherited_count);
                            }
                            ok
                        })
                    });
                    if !still_alive {
                        child_cancel.cancel();
                        self.rollback(&root_id, tree_gen, &path, &child_session_id);
                        runtime.fs_observations.clear_session(&child_session_id);
                        delete_orphan_child_session(
                            runtime,
                            &child_session_id,
                            expected_tenant.is_some(),
                            &caller_tenant,
                        )
                        .await;
                        return Err(CoreError::Storage(format!(
                            "session '{parent_session_id}' was deleted"
                        )));
                    }
                }
                Err(err) => {
                    self.rollback(&root_id, tree_gen, &path, &child_session_id);
                    return Err(err);
                }
            }
        } else {
            if let Some(exp) = expected_tenant {
                if let Err(err) = runtime.verify_session_tenant(&parent_session_id, exp).await {
                    self.rollback(&root_id, tree_gen, &path, &child_session_id);
                    return Err(err);
                }
            }
            let still_alive = self.state.lock().ok().is_some_and(|g| {
                let parent_alive = parent_session_id == root_id
                    || g.session_to_root
                        .get(&parent_session_id)
                        .map(String::as_str)
                        == Some(root_id.as_str());
                !child_cancel.is_cancelled()
                    && parent_alive
                    && g.trees
                        .get(&root_id)
                        .is_some_and(|m| m.matches_child(tree_gen, &path, &child_session_id))
            });
            if !still_alive {
                child_cancel.cancel();
                self.rollback(&root_id, tree_gen, &path, &child_session_id);
                return Err(CoreError::Storage(format!(
                    "session '{parent_session_id}' was deleted"
                )));
            }
        }

        let (coord, rt_bg) = (Arc::clone(self), Arc::clone(runtime));
        let (bg_root, bg_path) = (root_id.clone(), path.clone());
        let (bg_child_id, bg_parent_id) = (child_session_id.clone(), parent_session_id.clone());
        let bg_tenant = ctx.child_expected_tenant.clone();
        let exec_spec = ChildExecSpec {
            external_provider,
            child_session_id: bg_child_id.clone(),
            parent_session_id: bg_parent_id.clone(),
            path: bg_path.clone(),
            expected_tenant: bg_tenant.clone(),
            preset_id: ctx.resolved_preset.clone(),
            prompt: req.prompt.clone(),
            depth: child_depth,
            allowed_tools: req.allowed_tools.clone(),
            max_steps: req.max_steps,
            writable_scopes: req.writable_scopes.clone(),
            cancel: child_cancel.clone(),
        };

        let (outcome_tx, outcome_rx) = tokio::sync::oneshot::channel::<(u32, u32)>();
        let handle = tokio::spawn(async move {
            // A nested spawn can already be deep in the parent tool call.
            // Keep the child turn's state off that stack when spawning it.
            let (summary, stop_reason, failed, turn, steps_executed) =
                Box::pin(execute_managed_child(&rt_bg, exec_spec)).await;

            let _ = outcome_tx.send((turn, steps_executed));
            coord
                .finish_and_deliver_receipt(
                    &rt_bg,
                    SubagentSettlement {
                        root_id: &bg_root,
                        tree_gen,
                        path: &bg_path,
                        child_session_id: &bg_child_id,
                        parent_session_id: &bg_parent_id,
                        expected_tenant: bg_tenant.as_deref(),
                        summary,
                        stop_reason,
                        failed,
                    },
                )
                .await;
        });

        let still_alive = self
            .state
            .lock()
            .map(|mut g| {
                let parent_alive = parent_session_id == root_id
                    || g.session_to_root
                        .get(&parent_session_id)
                        .map(String::as_str)
                        == Some(root_id.as_str());
                let active = g.trees.get(&root_id).and_then(|m| {
                    m.matches_child(tree_gen, &path, &child_session_id)
                        .then(|| {
                            m.tree
                                .resolve(&path)
                                .is_some_and(|r| r.status == SubagentStatus::Active)
                        })
                });
                if active == Some(true) {
                    g.join_handles.insert(child_session_id.clone(), handle);
                }
                active.is_some() && parent_alive && !child_cancel.is_cancelled()
            })
            .unwrap_or(false);
        if !still_alive {
            child_cancel.cancel();
        }

        if !req.wait {
            return Ok(active_spawn_outcome(
                child_session_id,
                path,
                ctx.resolved_preset,
            ));
        }

        // If the parent's `spawn_subagent(wait=true)` tool future is dropped
        // (e.g. tool timeout or caller abort), cancel the child subagent immediately
        // instead of leaking a detached zombie subagent.
        struct CancelChildOnDrop {
            cancel: LoopCancellation,
            armed: bool,
        }
        impl Drop for CancelChildOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    self.cancel.cancel();
                }
            }
        }
        let mut drop_guard = CancelChildOnDrop {
            cancel: child_cancel.clone(),
            armed: true,
        };
        let wait = await_settled_watch(settled_rx, ctx.active_parent_cancel.as_ref());
        let settled_opt = crate::runtime::turn_quota::await_with_parent_yield(
            &parent_session_id,
            Some(&caller_tenant),
            ctx.active_parent_cancel.as_ref(),
            async {
                match deadline {
                    None => wait.await.map(Some),
                    Some(until) => match tokio::time::timeout_at(until, wait).await {
                        Ok(result) => result.map(Some),
                        Err(_) => {
                            // Only the watch expires. The child has a durable identity
                            // and keeps its own cancellation, limits and settlement.
                            drop_guard.armed = false;
                            Ok(None)
                        }
                    },
                }
            },
        )
        .await?;
        let Some(settled) = settled_opt else {
            return Ok(active_spawn_outcome(
                child_session_id,
                path,
                ctx.resolved_preset,
            ));
        };
        drop_guard.armed = false;
        let (turn, steps_executed) = outcome_rx.await.unwrap_or((1, 0));
        Ok(settled_spawn_outcome(
            child_session_id,
            path,
            ctx.resolved_preset,
            turn,
            steps_executed,
            settled,
        ))
    }

    fn rollback(&self, root_id: &str, tree_gen: u64, path: &str, child_session_id: &str) {
        if let Ok(mut guard) = self.state.lock() {
            let remove_empty = guard.trees.get_mut(root_id).is_some_and(|managed| {
                if managed.matches_child(tree_gen, path, child_session_id) {
                    managed.tree.rollback_activation(path);
                    managed.tree.summaries().is_empty()
                } else {
                    false
                }
            });
            if remove_empty {
                guard.trees.remove(root_id);
            }
            guard.remove_child_entries_for_root(root_id, child_session_id);
        }
    }

    async fn finish_and_deliver_receipt(
        &self,
        runtime: &Arc<HarnessRuntime>,
        settlement: SubagentSettlement<'_>,
    ) {
        let SubagentSettlement {
            root_id,
            tree_gen,
            path,
            child_session_id,
            parent_session_id,
            expected_tenant,
            summary,
            stop_reason,
            failed,
        } = settlement;
        let settled_and_tx = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            let matches = guard
                .trees
                .get(root_id)
                .is_some_and(|managed| managed.matches_child(tree_gen, path, child_session_id));
            if !matches {
                guard.remove_child_entries_for_root(root_id, child_session_id);
                return;
            }
            let settled = guard.trees.get_mut(root_id).and_then(|managed| {
                managed
                    .tree
                    .settle_detached(path, summary, stop_reason, failed)
                    .ok()
            });
            let tx = settled
                .as_ref()
                .and_then(|ev| guard.settled_channels.get(&ev.child_session_id).cloned());
            if let Some(ref ev) = settled {
                guard.join_handles.remove(&ev.child_session_id);
            }
            settled.map(|ev| (ev, tx))
        };

        if let Some((settled, tx)) = settled_and_tx {
            // Strict happens-before: deliver receipt into parent inbox / storage BEFORE
            // publishing on the watch channel so `wait_subagent` and `spawn_subagent(wait: true)`
            // observe persisted receipts immediately with zero race window.
            let _ = AssertUnwindSafe(deliver_parent_receipt(
                runtime,
                parent_session_id,
                expected_tenant,
                &settled,
            ))
            .catch_unwind()
            .await;
            if let Some(tx) = tx {
                let _ = tx.send_replace(Some(settled));
            }
        }
    }

    /// Reclaim a subagent tree for an evicted idle session strictly when zero children remain active.
    pub(crate) fn prune_settled_tree(&self, root_id: &str) -> usize {
        let Ok(mut guard) = self.state.lock() else {
            return 0;
        };
        let is_fully_settled = guard.trees.get(root_id).is_some_and(|managed| {
            managed
                .tree
                .summaries()
                .iter()
                .all(|rec| rec.status != SubagentStatus::Active)
        });
        if !is_fully_settled {
            return 0;
        }
        let child_ids: Vec<String> = guard
            .trees
            .remove(root_id)
            .map(|m| {
                m.tree
                    .summaries()
                    .into_iter()
                    .map(|r| r.child_session_id)
                    .collect()
            })
            .unwrap_or_default();
        for cid in &child_ids {
            guard.remove_child_entries_for_root(root_id, cid);
        }
        child_ids.len().max(1)
    }

    /// Prune finished `JoinHandle` entries and any settled trees whose root is not in `active_roots`.
    pub(crate) fn prune_idle_trees(
        &self,
        active_roots: &std::collections::BTreeSet<String>,
    ) -> usize {
        let Ok(mut guard) = self.state.lock() else {
            return 0;
        };
        guard.join_handles.retain(|_, handle| !handle.is_finished());
        let removable: Vec<String> = guard
            .trees
            .iter()
            .filter(|(root_id, managed)| {
                !active_roots.contains(root_id.as_str())
                    && managed
                        .tree
                        .summaries()
                        .iter()
                        .all(|rec| rec.status != SubagentStatus::Active)
            })
            .map(|(root_id, _)| root_id.clone())
            .collect();
        let mut pruned = 0usize;
        for root_id in removable {
            if let Some(managed) = guard.trees.remove(&root_id) {
                for rec in managed.tree.summaries() {
                    guard.remove_child_entries_for_root(&root_id, &rec.child_session_id);
                }
                pruned += 1;
            }
        }
        pruned
    }
}

impl HarnessRuntime {
    /// Finish a bounded tool request without losing a launched child when
    /// supervision takes longer than the caller's transport deadline.
    pub async fn spawn_subagent_until(
        self: &Arc<Self>,
        req: SubagentSpawnRequest,
        tenant: &str,
        deadline: tokio::time::Instant,
    ) -> CoreResult<SubagentSpawnOutcome> {
        self.subagents
            .spawn_until(self, req, Some(tenant), Some(deadline))
            .await
    }
}
