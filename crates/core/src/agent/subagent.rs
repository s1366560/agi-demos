//! Unified SubagentSeam: spawn, zero-copy prefix fork, external backends,
//! hierarchical slash-path addressing, cold resume, and SubagentSettled receipts
//! (ADR-0017).

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::doom_loop::CostBudget;
use crate::agent::loop_driver::{AgentLoopDriver, NoopLoopHook, SurfaceModelPort};
use crate::agent::projections::enqueue_session_input;
use crate::agent::session::{
    ContentBlock, EpochHeader, InboxTarget, MessageSource, QueuedInput, SessionEventPayload,
    SessionLog, SessionSeq, SubagentCatalogEntry, TurnEndReason,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
use crate::ports::{Clock, CoreError, CoreResult, ToolHost};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCapacity {
    pub running: usize,
    pub limit: usize,
}

#[async_trait]
pub trait SubagentProvider: Send + Sync {
    fn provider_name(&self) -> &str;
    async fn run_external(
        &self,
        child_session_id: &str,
        prompt: &[ContentBlock],
        capabilities: &SubagentCapabilities,
    ) -> CoreResult<(String, String)>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentMode {
    Spawn,
    Fork,
    External,
}

impl SubagentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Fork => "fork",
            Self::External => "external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Active,
    Idle,
    Settled,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCapabilities {
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub max_steps: u32,
    #[serde(default)]
    pub writable_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentActivationSpec {
    pub name: String,
    pub label: String,
    pub mode: SubagentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary_seq: Option<SessionSeq>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_backend: Option<String>,
    #[serde(default)]
    pub capabilities: SubagentCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSettledEvent {
    pub path: String,
    pub child_session_id: String,
    pub parent_path: String,
    pub summary: String,
    pub stop_reason: String,
    pub failed: bool,
}

#[derive(Debug, Clone)]
pub struct SubagentRecord {
    pub path: String,
    pub child_session_id: String,
    pub parent_path: String,
    pub parent_session_id: String,
    pub label: String,
    pub mode: SubagentMode,
    pub status: SubagentStatus,
    pub inherited_event_count: usize,
    pub preset_id: Option<String>,
    pub external_backend: Option<String>,
    pub capabilities: SubagentCapabilities,
    pub session: SessionLog,
    pub summary: Option<String>,
    pub stop_reason: Option<String>,
}

impl SubagentRecord {
    pub fn to_catalog_entry(&self) -> SubagentCatalogEntry {
        SubagentCatalogEntry {
            child_session_id: self.child_session_id.clone(),
            parent_session_id: self.parent_session_id.clone(),
            name: self.path.clone(),
            mode: self.mode.as_str().to_string(),
            label: self.label.clone(),
        }
    }
}

/// Manages the hierarchical tree of subagents rooted at `"lead"`.
#[derive(Debug, Clone)]
pub struct SubagentTree {
    lead_session_id: String,
    records: BTreeMap<String, SubagentRecord>,
    seq: u64,
    capacity_limit: usize,
}

impl SubagentTree {
    pub const DEFAULT_CAPACITY_LIMIT: usize = 8;

    pub fn new(lead_session_id: impl Into<String>) -> Self {
        Self {
            lead_session_id: lead_session_id.into(),
            records: BTreeMap::new(),
            seq: 0,
            capacity_limit: Self::DEFAULT_CAPACITY_LIMIT,
        }
    }

    pub fn with_capacity_limit(mut self, limit: usize) -> Self {
        self.capacity_limit = limit.max(1);
        self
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

    pub fn lead_session_id(&self) -> &str {
        &self.lead_session_id
    }

    pub fn resolve(&self, slash_path: &str) -> Option<&SubagentRecord> {
        self.records.get(slash_path)
    }

    pub fn resolve_mut(&mut self, slash_path: &str) -> Option<&mut SubagentRecord> {
        self.records.get_mut(slash_path)
    }

    pub fn catalog(&self) -> Vec<SubagentCatalogEntry> {
        self.records
            .values()
            .map(SubagentRecord::to_catalog_entry)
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

    /// Execute one real turn inside a spawned, forked, or external subagent and
    /// settle its deterministic `SubagentSettled` receipt into `parent` (ADR-0017).
    ///
    /// For `Spawn`/`Fork`, drives `AgentLoopDriver` on the child's own `SessionLog`
    /// with a fail-closed `ToolStep` restricted to `capabilities.allowed_tools` and
    /// `capabilities.max_steps`. For `External`, delegates to `external_provider`.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_child_turn(
        &mut self,
        caller_path: &str,
        parent: &mut SessionLog,
        target_path: &str,
        prompt: Vec<ContentBlock>,
        header: &EpochHeader,
        model: &dyn SurfaceModelPort,
        tools: &dyn ToolHost,
        pipeline: &ToolExecutionPipeline,
        base_tool_step: &ToolStep,
        spill: Option<&dyn SpillStorePort>,
        external_provider: Option<&dyn SubagentProvider>,
        clock: &dyn Clock,
        budget: CostBudget,
    ) -> CoreResult<SubagentSettledEvent> {
        self.require_ancestor_authority(caller_path, target_path)?;
        let (mode, child_id, capabilities, parent_session_id) = {
            let rec = self
                .records
                .get(target_path)
                .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {target_path}")))?;
            if matches!(rec.status, SubagentStatus::Settled | SubagentStatus::Failed) {
                return Err(CoreError::Plan(format!(
                    "cannot execute terminal subagent: {target_path}"
                )));
            }
            (
                rec.mode,
                rec.child_session_id.clone(),
                rec.capabilities.clone(),
                rec.parent_session_id.clone(),
            )
        };
        if parent.id() != parent_session_id {
            return Err(CoreError::Plan(format!(
                "subagent {target_path} belongs to parent session {parent_session_id}, not {}",
                parent.id()
            )));
        }

        let now = clock.now_ms().max(0) as u64;
        let (summary, stop_reason, failed) = if mode == SubagentMode::External {
            let provider = external_provider.ok_or_else(|| {
                CoreError::Plan("external subagent requires a configured SubagentProvider".into())
            })?;
            match provider
                .run_external(&child_id, &prompt, &capabilities)
                .await
            {
                Ok((summary, reason)) => (summary, reason, false),
                Err(err) => (err.to_string(), "provider_error".to_string(), true),
            }
        } else {
            // Fail-closed tool narrowing: child only sees explicitly allowed tools.
            let allowed: BTreeSet<&str> = capabilities
                .allowed_tools
                .iter()
                .map(String::as_str)
                .collect();
            let filtered_defs: Vec<_> = base_tool_step
                .tool_names()
                .into_iter()
                .filter(|name| allowed.contains(name.as_str()))
                .filter_map(|name| base_tool_step.get(&name).cloned())
                .collect();
            let safe_names: Vec<String> = filtered_defs
                .iter()
                .filter(|d| base_tool_step.is_concurrency_safe(&d.name))
                .map(|d| d.name.clone())
                .collect();
            let safe_refs: Vec<&str> = safe_names.iter().map(String::as_str).collect();
            let mut child_step = ToolStep::from_definitions(filtered_defs.clone(), &safe_refs);
            for d in &filtered_defs {
                child_step = child_step.with_risk(d.name.clone(), base_tool_step.risk_for(&d.name));
            }
            let max_steps = if capabilities.max_steps == 0 {
                6
            } else {
                capabilities.max_steps
            };

            let rec = self
                .records
                .get_mut(target_path)
                .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {target_path}")))?;
            rec.status = SubagentStatus::Active;
            enqueue_session_input(
                &mut rec.session,
                InboxTarget::NextTurn,
                QueuedInput {
                    message_id: format!("{child_id}-input-{now}"),
                    content: prompt,
                    source: MessageSource::AgentMessage {
                        sender_session_id: parent.id().to_string(),
                    },
                },
                now,
            )?;
            let driver = AgentLoopDriver {
                model,
                tools,
                pipeline,
                spill,
                hooks: &NoopLoopHook,
                clock,
                supervisor: None,
                max_steps_per_turn: max_steps,
            };
            match driver
                .run_turn(&mut rec.session, 1, header, &child_step, budget)
                .await
            {
                Ok(res) => {
                    let failed = matches!(
                        res.reason,
                        TurnEndReason::Error | TurnEndReason::Refusal | TurnEndReason::Aborted
                    );
                    let summary = res
                        .final_text
                        .unwrap_or_else(|| format!("subagent {target_path} finished"));
                    let stop = format!("{:?}", res.reason).to_lowercase();
                    (summary, stop, failed)
                }
                Err(err) => (err.to_string(), "error".to_string(), true),
            }
        };

        let settle_ts = clock.now_ms().max(0) as u64;
        self.settle(
            parent,
            target_path,
            format!("{child_id}-settled-{settle_ts}"),
            summary,
            stop_reason,
            failed,
            settle_ts,
        )
    }

    pub fn spawn(
        &mut self,
        parent: &mut SessionLog,
        spec: SubagentActivationSpec,
        timestamp_ms: u64,
    ) -> CoreResult<String> {
        let (path, parent_path, child_id) = self.prepare_slot(&spec, SubagentMode::Spawn)?;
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
        };
        self.commit_record(parent, rec, timestamp_ms)?;
        Ok(path)
    }

    pub fn mark_idle(&mut self, slash_path: &str) -> CoreResult<()> {
        let rec = self
            .records
            .get_mut(slash_path)
            .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {slash_path}")))?;
        if matches!(rec.status, SubagentStatus::Settled | SubagentStatus::Failed) {
            return Err(CoreError::Plan(format!(
                "cannot mark terminal subagent idle: {slash_path}"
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
            if matches!(rec.status, SubagentStatus::Settled | SubagentStatus::Failed) {
                return Err(CoreError::Plan(format!(
                    "cannot message settled subagent: {target_path}"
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
    #[allow(clippy::too_many_arguments)]
    pub fn settle(
        &mut self,
        parent: &mut SessionLog,
        target_path: &str,
        message_id: impl Into<String>,
        summary: impl Into<String>,
        stop_reason: impl Into<String>,
        failed: bool,
        timestamp_ms: u64,
    ) -> CoreResult<SubagentSettledEvent> {
        let summary = summary.into();
        let stop_reason = stop_reason.into();
        let rec = self
            .records
            .get_mut(target_path)
            .ok_or_else(|| CoreError::Plan(format!("unknown subagent path: {target_path}")))?;
        if parent.id() != rec.parent_session_id {
            return Err(CoreError::Plan(format!(
                "subagent {target_path} belongs to parent session {}, not {}",
                rec.parent_session_id,
                parent.id()
            )));
        }
        rec.status = if failed {
            SubagentStatus::Failed
        } else {
            SubagentStatus::Settled
        };
        rec.summary = Some(summary.clone());
        rec.stop_reason = Some(stop_reason.clone());
        let child_id = rec.child_session_id.clone();
        let parent_path = rec.parent_path.clone();

        enqueue_session_input(
            parent,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: message_id.into(),
                content: vec![ContentBlock::Text {
                    text: summary.clone(),
                }],
                source: MessageSource::SubagentSettled {
                    sender_session_id: child_id.clone(),
                    summary: summary.clone(),
                    stop_reason: stop_reason.clone(),
                },
            },
            timestamp_ms,
        )?;

        Ok(SubagentSettledEvent {
            path: target_path.to_string(),
            child_session_id: child_id,
            parent_path,
            summary,
            stop_reason,
            failed,
        })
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
