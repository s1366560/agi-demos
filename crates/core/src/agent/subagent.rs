//! Unified SubagentSeam: spawn, zero-copy prefix fork, external backends,
//! hierarchical slash-path addressing, depth/capacity limits, cascading cancellation,
//! cold resume, and SubagentSettled receipts (ADR-0017).

use std::collections::{BTreeMap, BTreeSet};

use crate::agent::loop_driver::{
    AgentLoopDriver, LoopCancellation, NoopLoopHook, StaticToolStepProvider, TurnRunOptions,
    DEFAULT_MAX_PARALLEL_TOOL_CALLS,
};
use crate::agent::projections::enqueue_session_input;
use crate::agent::session::{
    ContentBlock, InboxTarget, MessageSource, QueuedInput, SessionEventPayload, SessionLog,
    SessionSeq, SubagentCatalogEntry, TurnEndReason,
};
use crate::agent::tool_pipeline::ToolStep;
use crate::ports::{CoreError, CoreResult};

pub use crate::agent::subagent_types::{
    ChildTurnRequest, SubagentActivationSpec, SubagentCapabilities, SubagentCapacity, SubagentMode,
    SubagentProvider, SubagentRecord, SubagentRecordSummary, SubagentSettleRequest,
    SubagentSettledEvent, SubagentStatus,
};

/// Manages the hierarchical tree of subagents rooted at `"lead"`.
#[derive(Debug, Clone)]
pub struct SubagentTree {
    lead_session_id: String,
    records: BTreeMap<String, SubagentRecord>,
    seq: u64,
    capacity_limit: usize,
    max_depth: u32,
    root_cancel: LoopCancellation,
}

impl SubagentTree {
    pub const DEFAULT_CAPACITY_LIMIT: usize = 8;
    pub const DEFAULT_MAX_DEPTH: u32 = 6;

    pub fn new(lead_session_id: impl Into<String>) -> Self {
        Self {
            lead_session_id: lead_session_id.into(),
            records: BTreeMap::new(),
            seq: 0,
            capacity_limit: Self::DEFAULT_CAPACITY_LIMIT,
            max_depth: Self::DEFAULT_MAX_DEPTH,
            root_cancel: LoopCancellation::new(),
        }
    }

    pub fn with_capacity_limit(mut self, limit: usize) -> Self {
        self.capacity_limit = limit.max(1);
        self
    }

    pub fn with_max_depth(mut self, max_depth: u32) -> Self {
        self.max_depth = max_depth.max(1);
        self
    }

    pub fn max_depth(&self) -> u32 {
        self.max_depth
    }

    pub fn root_cancel(&self) -> &LoopCancellation {
        &self.root_cancel
    }

    pub fn link_root_cancel(&self, parent_cancel: &LoopCancellation) {
        parent_cancel.link_child(&self.root_cancel);
    }

    pub fn depth_of_path(path: &str) -> u32 {
        path.split('/').count().saturating_sub(1) as u32
    }

    pub fn capacity(&self) -> SubagentCapacity {
        let running = self
            .records
            .values()
            .filter(|rec| rec.status == SubagentStatus::Active)
            .count();
        SubagentCapacity {
            running,
            limit: self.capacity_limit,
        }
    }

    fn ensure_capacity(&self) -> CoreResult<()> {
        let cap = self.capacity();
        if cap.running >= cap.limit {
            return Err(CoreError::Plan(format!(
                "subagent capacity reached: running={} limit={}",
                cap.running, cap.limit
            )));
        }
        Ok(())
    }

    fn ensure_depth(&self, path: &str) -> CoreResult<()> {
        let depth = Self::depth_of_path(path);
        if depth > self.max_depth {
            return Err(CoreError::Plan(format!(
                "subagent depth limit exceeded: depth={depth} limit={}",
                self.max_depth
            )));
        }
        Ok(())
    }

    pub fn lead_session_id(&self) -> &str {
        &self.lead_session_id
    }

    pub fn resolve(&self, slash_path: &str) -> Option<&SubagentRecord> {
        self.records.get(slash_path)
    }

    pub fn resolve_mut(&mut self, slash_path: &str) -> Option<&mut SubagentRecord> {
        self.records.get_mut(slash_path)
    }

    pub fn path_for_session_id(&self, session_id: &str) -> Option<&str> {
        if session_id == self.lead_session_id {
            return Some("lead");
        }
        self.records
            .values()
            .find(|rec| rec.child_session_id == session_id)
            .map(|rec| rec.path.as_str())
    }

    pub fn lookup_by_session_id(&self, child_session_id: &str) -> Option<&SubagentRecord> {
        self.records
            .values()
            .find(|rec| rec.child_session_id == child_session_id)
    }

    /// Generate a valid, unique slash-path segment under `parent_path` derived from `preferred`.
    pub fn allocate_unique_segment(&self, parent_path: &str, preferred: &str) -> String {
        let cleaned: String = preferred
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let trimmed = cleaned.trim_matches('-');
        let base = if trimmed.is_empty() || trimmed == "lead" {
            "worker"
        } else {
            trimmed
        };
        let parent = parent_path.trim().trim_end_matches('/');
        let parent = if parent.is_empty() { "lead" } else { parent };
        let direct = format!("{parent}/{base}");
        if !self.records.contains_key(&direct) {
            return base.to_string();
        }
        let mut suffix = 2u64;
        loop {
            let candidate = format!("{base}-{suffix}");
            if !self.records.contains_key(&format!("{parent}/{candidate}")) {
                return candidate;
            }
            suffix += 1;
        }
    }

    pub fn catalog(&self) -> Vec<SubagentCatalogEntry> {
        self.records
            .values()
            .map(SubagentRecord::to_catalog_entry)
            .collect()
    }

    pub fn summaries(&self) -> Vec<SubagentRecordSummary> {
        self.records
            .values()
            .map(SubagentRecord::to_summary)
            .collect()
    }

    /// True when `caller_path` is `"lead"` or a strict slash-path ancestor of
    /// `target_path` (e.g. `"lead/planner"` -> `"lead/planner/coder-1"`, while
    /// `"lead/a"` is NOT an ancestor of `"lead/ab"` or `"lead/b"`).
    pub fn is_ancestor_of(caller_path: &str, target_path: &str) -> bool {
        let caller = caller_path.trim().trim_end_matches('/');
        let target = target_path.trim().trim_end_matches('/');
        if caller.is_empty() || target.is_empty() || caller == target {
            return false;
        }
        target
            .strip_prefix(caller)
            .is_some_and(|rest| rest.starts_with('/'))
    }

    /// Enforce fail-closed ancestor ownership before controlling, executing, or
    /// settling a subagent node (ADR-0017).
    pub fn require_ancestor_authority(
        &self,
        caller_path: &str,
        target_path: &str,
    ) -> CoreResult<()> {
        if !self.records.contains_key(target_path) {
            return Err(CoreError::Plan(format!(
                "unknown subagent path: {target_path}"
            )));
        }
        if !Self::is_ancestor_of(caller_path, target_path) {
            return Err(CoreError::Plan(format!(
                "subagent authority denied: {caller_path} is not an ancestor of {target_path}"
            )));
        }
        Ok(())
    }

    fn make_child_cancel(
        &self,
        parent_path: &str,
        parent_cancel: Option<&LoopCancellation>,
    ) -> LoopCancellation {
        let child = if parent_path == "lead" {
            self.root_cancel.child()
        } else if let Some(parent_rec) = self.records.get(parent_path) {
            parent_rec.cancellation.child()
        } else {
            self.root_cancel.child()
        };
        if let Some(pc) = parent_cancel {
            pc.link_child(&child);
        }
        child
    }

    /// Atomically validate capacity & depth, register a managed subagent with a
    /// caller-chosen `child_session_id` (e.g. `sub-<12hex>`), link cascading
    /// cancellation, and return `(slash_path, catalog_entry, child_cancel)`.
    pub fn activate_managed(
        &mut self,
        parent_session_id: impl Into<String>,
        child_session_id: impl Into<String>,
        spec: SubagentActivationSpec,
        inherited_event_count: usize,
        parent_cancel: Option<&LoopCancellation>,
    ) -> CoreResult<(String, SubagentCatalogEntry, LoopCancellation)> {
        self.ensure_capacity()?;
        let name = spec.name.trim();
        if name.is_empty() || name.contains('/') || name == "lead" {
            return Err(CoreError::Plan(format!("invalid subagent segment: {name}")));
        }
        let parent_path = spec
            .parent_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or("lead")
            .to_string();
        if parent_path != "lead" && !self.records.contains_key(&parent_path) {
            return Err(CoreError::Plan(format!(
                "unknown parent subagent path: {parent_path}"
            )));
        }
        let path = format!("{parent_path}/{name}");
        self.ensure_depth(&path)?;
        if self.records.contains_key(&path) {
            return Err(CoreError::Plan(format!("duplicate subagent path: {path}")));
        }
        if spec.mode == SubagentMode::External
            && spec
                .external_backend
                .as_deref()
                .is_none_or(|b| b.trim().is_empty())
        {
            return Err(CoreError::Plan(
                "external subagent requires external_backend".into(),
            ));
        }

        let child_id = child_session_id.into();
        let child_cancel = self.make_child_cancel(&parent_path, parent_cancel);
        let rec = SubagentRecord {
            path: path.clone(),
            child_session_id: child_id.clone(),
            parent_path,
            parent_session_id: parent_session_id.into(),
            label: spec.label,
            mode: spec.mode,
            status: SubagentStatus::Active,
            inherited_event_count,
            preset_id: spec.preset_id,
            external_backend: spec.external_backend,
            capabilities: spec.capabilities,
            session: SessionLog::new(&child_id),
            summary: None,
            stop_reason: None,
            cancellation: child_cancel.clone(),
        };
        let entry = rec.to_catalog_entry();
        self.records.insert(path.clone(), rec);
        Ok((path, entry, child_cancel))
    }

    pub fn set_inherited_event_count(&mut self, target_path: &str, count: usize) {
        if let Some(rec) = self.records.get_mut(target_path) {
            rec.inherited_event_count = count;
        }
    }

    /// Roll back a reserved slot if child session creation fails prior to task launch.
    pub fn rollback_activation(&mut self, target_path: &str) -> bool {
        if let Some(rec) = self.records.remove(target_path) {
            rec.cancellation.cancel();
            true
        } else {
            false
        }
    }

    /// Release the active slot for a pause, failure, or confirmed completion.
    pub fn settle_detached(
        &mut self,
        target_path: &str,
        summary: impl Into<String>,
        stop_reason: impl Into<String>,
        failed: bool,
    ) -> CoreResult<SubagentSettledEvent> {
        let summary = summary.into();
        let stop_reason = stop_reason.into();
        let rec = self
            .records
            .get_mut(target_path)
            .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {target_path}")))?;
        rec.status = if SubagentSettledEvent::is_pause(&stop_reason) {
            SubagentStatus::AwaitingHuman
        } else if failed {
            SubagentStatus::Failed
        } else {
            SubagentStatus::Settled
        };
        rec.summary = Some(summary.clone());
        rec.stop_reason = Some(stop_reason.clone());
        Ok(SubagentSettledEvent {
            path: target_path.to_string(),
            child_session_id: rec.child_session_id.clone(),
            parent_path: rec.parent_path.clone(),
            summary,
            stop_reason,
            failed,
        })
    }

    /// Enforce ancestor authority and cancel `target_path` plus all strict descendants.
    /// Returns cancelled `child_session_id`s.
    pub fn cancel_subtree(&self, caller_path: &str, target_path: &str) -> CoreResult<Vec<String>> {
        self.require_ancestor_authority(caller_path, target_path)?;
        let mut cancelled_ids = Vec::new();
        for (path, rec) in &self.records {
            if path == target_path || Self::is_ancestor_of(target_path, path) {
                rec.cancellation.cancel();
                cancelled_ids.push(rec.child_session_id.clone());
            }
        }
        Ok(cancelled_ids)
    }

    /// Cancel every record in the tree and its root cancellation handle.
    pub fn cancel_all(&self) -> Vec<String> {
        self.root_cancel.cancel();
        let mut ids = Vec::with_capacity(self.records.len());
        for rec in self.records.values() {
            rec.cancellation.cancel();
            ids.push(rec.child_session_id.clone());
        }
        ids
    }

    /// Execute one real turn inside a spawned, forked, or external subagent and
    /// settle its deterministic `SubagentSettled` receipt into `parent` (ADR-0017).
    pub async fn execute_child_turn(
        &mut self,
        parent: &mut SessionLog,
        req: ChildTurnRequest<'_>,
    ) -> CoreResult<SubagentSettledEvent> {
        self.require_ancestor_authority(req.caller_path, req.target_path)?;
        let (mode, child_id, capabilities, parent_session_id, child_cancel) = {
            let rec = self.records.get(req.target_path).ok_or_else(|| {
                CoreError::Plan(format!("unknown subagent path: {}", req.target_path))
            })?;
            if !rec.status.can_execute() {
                return Err(CoreError::Plan(format!(
                    "cannot execute paused or terminal subagent: {}",
                    req.target_path
                )));
            }
            (
                rec.mode,
                rec.child_session_id.clone(),
                rec.capabilities.clone(),
                rec.parent_session_id.clone(),
                rec.cancellation.clone(),
            )
        };
        if parent.id() != parent_session_id {
            return Err(CoreError::Plan(format!(
                "subagent {} belongs to parent session {parent_session_id}, not {}",
                req.target_path,
                parent.id()
            )));
        }

        let now = req.clock.now_ms().max(0) as u64;
        let (summary, stop_reason, failed) = if mode == SubagentMode::External {
            let provider = req.external_provider.ok_or_else(|| {
                CoreError::Plan("external subagent requires a configured SubagentProvider".into())
            })?;
            match provider
                .run_external_cancellable(
                    &child_id,
                    &req.prompt,
                    &capabilities,
                    Some(&child_cancel),
                )
                .await
            {
                Ok((summary, reason)) => (summary, reason, false),
                Err(err) => (err.to_string(), "provider_error".to_string(), true),
            }
        } else {
            let allowed: BTreeSet<&str> = capabilities
                .allowed_tools
                .iter()
                .map(String::as_str)
                .collect();
            let filtered_defs: Vec<_> = req
                .base_tool_step
                .tool_names()
                .into_iter()
                .filter(|name| allowed.contains(name.as_str()))
                .filter_map(|name| req.base_tool_step.get(&name).cloned())
                .collect();
            let safe_names: Vec<String> = filtered_defs
                .iter()
                .filter(|d| req.base_tool_step.is_concurrency_safe(&d.name))
                .map(|d| d.name.clone())
                .collect();
            let safe_refs: Vec<&str> = safe_names.iter().map(String::as_str).collect();
            let mut child_step = ToolStep::from_definitions(filtered_defs.clone(), &safe_refs);
            for d in &filtered_defs {
                child_step =
                    child_step.with_risk(d.name.clone(), req.base_tool_step.risk_for(&d.name));
            }
            let max_steps = if capabilities.max_steps == 0 {
                6
            } else {
                capabilities.max_steps
            };

            let rec = self.records.get_mut(req.target_path).ok_or_else(|| {
                CoreError::Plan(format!("unknown subagent path: {}", req.target_path))
            })?;
            rec.status = SubagentStatus::Active;
            enqueue_session_input(
                &mut rec.session,
                InboxTarget::NextTurn,
                QueuedInput {
                    message_id: format!("{child_id}-input-{now}"),
                    content: req.prompt,
                    source: MessageSource::AgentMessage {
                        sender_session_id: parent.id().to_string(),
                    },
                },
                now,
            )?;
            let driver = AgentLoopDriver {
                model: req.model,
                tools: req.tools,
                pipeline: req.pipeline,
                spill: req.spill,
                hooks: &NoopLoopHook,
                clock: req.clock,
                supervisor: None,
                max_steps_per_turn: max_steps,
            };
            let provider = StaticToolStepProvider(&child_step);
            match driver
                .run_turn_with_options(
                    &mut rec.session,
                    TurnRunOptions {
                        turn: 1,
                        header: req.header,
                        tool_step_provider: &provider,
                        budget: req.budget,
                        cancel: Some(&child_cancel),
                        max_parallel_tool_calls: DEFAULT_MAX_PARALLEL_TOOL_CALLS,
                        generation_digest: "",
                        context_window: None,
                    },
                )
                .await
            {
                Ok(res) => {
                    let failed = res.reason != TurnEndReason::Completed;
                    if res.reason == TurnEndReason::AwaitingHuman {
                        return self.settle_detached(req.target_path, "", "awaiting_human", false);
                    }
                    let summary = res
                        .final_text
                        .unwrap_or_else(|| format!("subagent {} finished", req.target_path));
                    let stop = format!("{:?}", res.reason).to_lowercase();
                    (summary, stop, failed)
                }
                Err(err) => (err.to_string(), "error".to_string(), true),
            }
        };

        let settle_ts = req.clock.now_ms().max(0) as u64;
        self.settle(
            parent,
            SubagentSettleRequest {
                target_path: req.target_path,
                message_id: format!("{child_id}-settled-{settle_ts}"),
                summary,
                stop_reason,
                failed,
                timestamp_ms: settle_ts,
            },
        )
    }

    pub fn spawn(
        &mut self,
        parent: &mut SessionLog,
        spec: SubagentActivationSpec,
        timestamp_ms: u64,
    ) -> CoreResult<String> {
        let (path, parent_path, child_id) = self.prepare_slot(&spec, SubagentMode::Spawn)?;
        let cancellation = self.make_child_cancel(&parent_path, None);
        let session = SessionLog::new(&child_id);
        let rec = SubagentRecord {
            path: path.clone(),
            child_session_id: child_id,
            parent_path,
            parent_session_id: parent.id().to_string(),
            label: spec.label,
            mode: SubagentMode::Spawn,
            status: SubagentStatus::Active,
            inherited_event_count: 0,
            preset_id: spec.preset_id,
            external_backend: None,
            capabilities: spec.capabilities,
            session,
            summary: None,
            stop_reason: None,
            cancellation,
        };
        self.commit_record(parent, rec, timestamp_ms)?;
        Ok(path)
    }

    /// Zero-copy prefix fork at a closed parent turn boundary.
    pub fn fork(
        &mut self,
        parent: &mut SessionLog,
        spec: SubagentActivationSpec,
        boundary_seq: SessionSeq,
        timestamp_ms: u64,
    ) -> CoreResult<String> {
        let (path, parent_path, child_id) = self.prepare_slot(&spec, SubagentMode::Fork)?;
        let cancellation = self.make_child_cancel(&parent_path, None);
        let child_session = parent.fork(&child_id, Some(boundary_seq), timestamp_ms)?;
        let inherited_event_count = child_session.inherited_event_count() as usize;
        let rec = SubagentRecord {
            path: path.clone(),
            child_session_id: child_id,
            parent_path,
            parent_session_id: parent.id().to_string(),
            label: spec.label,
            mode: SubagentMode::Fork,
            status: SubagentStatus::Active,
            inherited_event_count,
            preset_id: spec.preset_id,
            external_backend: None,
            capabilities: spec.capabilities,
            session: child_session,
            summary: None,
            stop_reason: None,
            cancellation,
        };
        self.commit_record(parent, rec, timestamp_ms)?;
        Ok(path)
    }

    pub fn register_external(
        &mut self,
        parent: &mut SessionLog,
        spec: SubagentActivationSpec,
        timestamp_ms: u64,
    ) -> CoreResult<String> {
        let backend = spec
            .external_backend
            .clone()
            .filter(|b| !b.trim().is_empty())
            .ok_or_else(|| CoreError::Plan("external subagent requires external_backend".into()))?;
        let (path, parent_path, child_id) = self.prepare_slot(&spec, SubagentMode::External)?;
        let cancellation = self.make_child_cancel(&parent_path, None);
        let session = SessionLog::new(&child_id);
        let rec = SubagentRecord {
            path: path.clone(),
            child_session_id: child_id,
            parent_path,
            parent_session_id: parent.id().to_string(),
            label: spec.label,
            mode: SubagentMode::External,
            status: SubagentStatus::Active,
            inherited_event_count: 0,
            preset_id: spec.preset_id,
            external_backend: Some(backend),
            capabilities: spec.capabilities,
            session,
            summary: None,
            stop_reason: None,
            cancellation,
        };
        self.commit_record(parent, rec, timestamp_ms)?;
        Ok(path)
    }

    pub fn mark_idle(&mut self, slash_path: &str) -> CoreResult<()> {
        let rec = self
            .records
            .get_mut(slash_path)
            .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {slash_path}")))?;
        if !rec.status.can_execute() {
            return Err(CoreError::Plan(format!(
                "cannot mark paused or terminal subagent idle: {slash_path}"
            )));
        }
        rec.status = SubagentStatus::Idle;
        Ok(())
    }

    /// Route an inter-agent message to `target_path`, cold-resuming `Idle`
    /// children and preserving `MessageSource::AgentMessage`.
    pub fn send_message(
        &mut self,
        from_session_id: &str,
        target_path: &str,
        message_id: impl Into<String>,
        content: Vec<ContentBlock>,
        timestamp_ms: u64,
    ) -> CoreResult<bool> {
        let cold_resumed = {
            let rec = self
                .records
                .get(target_path)
                .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {target_path}")))?;
            if !rec.status.can_execute() {
                return Err(CoreError::Plan(format!(
                    "cannot message paused or terminal subagent: {target_path}"
                )));
            }
            rec.status == SubagentStatus::Idle
        };
        if cold_resumed {
            self.ensure_capacity()?;
        }
        let rec = self
            .records
            .get_mut(target_path)
            .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {target_path}")))?;
        rec.status = SubagentStatus::Active;
        enqueue_session_input(
            &mut rec.session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: message_id.into(),
                content,
                source: MessageSource::AgentMessage {
                    sender_session_id: from_session_id.to_string(),
                },
            },
            timestamp_ms,
        )?;
        Ok(cold_resumed)
    }

    /// Settle a child subagent and emit a deterministic `SubagentSettled`
    /// receipt into `parent`'s inbox.
    pub fn settle(
        &mut self,
        parent: &mut SessionLog,
        req: SubagentSettleRequest<'_>,
    ) -> CoreResult<SubagentSettledEvent> {
        {
            let rec = self.records.get(req.target_path).ok_or_else(|| {
                CoreError::Plan(format!("unknown subagent path: {}", req.target_path))
            })?;
            if parent.id() != rec.parent_session_id {
                return Err(CoreError::Plan(format!(
                    "subagent {} belongs to parent session {}, not {}",
                    req.target_path,
                    rec.parent_session_id,
                    parent.id()
                )));
            }
        }
        let settled =
            self.settle_detached(req.target_path, req.summary, req.stop_reason, req.failed)?;
        if settled.waiting() {
            return Ok(settled);
        }
        enqueue_session_input(
            parent,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: req.message_id,
                content: vec![ContentBlock::Text {
                    text: settled.summary.clone(),
                }],
                source: MessageSource::SubagentSettled {
                    sender_session_id: settled.child_session_id.clone(),
                    summary: settled.summary.clone(),
                    stop_reason: settled.stop_reason.clone(),
                },
            },
            req.timestamp_ms,
        )?;
        Ok(settled)
    }

    fn prepare_slot(
        &mut self,
        spec: &SubagentActivationSpec,
        expected_mode: SubagentMode,
    ) -> CoreResult<(String, String, String)> {
        self.ensure_capacity()?;
        if spec.mode != expected_mode {
            return Err(CoreError::Plan(format!(
                "subagent spec mode mismatch: expected {}, got {}",
                expected_mode.as_str(),
                spec.mode.as_str()
            )));
        }
        let name = spec.name.trim();
        if name.is_empty() || name.contains('/') || name == "lead" {
            return Err(CoreError::Plan(format!("invalid subagent segment: {name}")));
        }
        let parent_path = spec
            .parent_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or("lead")
            .to_string();
        if parent_path != "lead" && !self.records.contains_key(&parent_path) {
            return Err(CoreError::Plan(format!(
                "unknown parent subagent path: {parent_path}"
            )));
        }
        let path = format!("{parent_path}/{name}");
        self.ensure_depth(&path)?;
        if self.records.contains_key(&path) {
            return Err(CoreError::Plan(format!("duplicate subagent path: {path}")));
        }
        self.seq += 1;
        let child_id = format!("{}-sub-{}", self.lead_session_id, self.seq);
        Ok((path, parent_path, child_id))
    }

    fn commit_record(
        &mut self,
        parent: &mut SessionLog,
        rec: SubagentRecord,
        timestamp_ms: u64,
    ) -> CoreResult<()> {
        let entry = rec.to_catalog_entry();
        self.records.insert(rec.path.clone(), rec);
        parent.append(
            SessionEventPayload::SubagentCatalogAdded { entry },
            timestamp_ms,
            None,
            vec![],
            "",
            false,
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "subagent_tests.rs"]
mod tests;
