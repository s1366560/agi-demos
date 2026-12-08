//! Unified SubagentSeam: spawn, zero-copy prefix fork, external backends,
//! hierarchical slash-path addressing, cold resume, and SubagentSettled receipts
//! (ADR-0017).

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::projections::enqueue_session_input;
use crate::agent::session::{
    ContentBlock, InboxTarget, MessageSource, QueuedInput, SessionEventPayload, SessionLog,
    SessionSeq, SubagentCatalogEntry,
};
use crate::ports::{CoreError, CoreResult};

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
mod tests {
    use super::*;
    use crate::agent::projections::fold_session_inbox;
    use crate::agent::session::{SurfaceOp, TurnEndReason};

    #[test]
    fn subagent_tree_supports_fork_slash_paths_cold_resume_and_settlement() {
        let mut parent = SessionLog::new("lead-1");
        parent
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "u1".into(),
                    content: vec![ContentBlock::Text {
                        text: "audit crate".into(),
                    }],
                    source: MessageSource::User,
                },
                1,
                Some(SurfaceOp::Append),
                vec![],
                "",
                false,
            )
            .unwrap();
        let boundary = parent
            .append(
                SessionEventPayload::TurnEnd {
                    turn: 1,
                    reason: TurnEndReason::Completed,
                },
                2,
                None,
                vec![],
                "",
                false,
            )
            .unwrap();

        let mut tree = SubagentTree::new("lead-1");
        let planner = tree
            .spawn(
                &mut parent,
                SubagentActivationSpec {
                    name: "planner".into(),
                    label: "Planner".into(),
                    mode: SubagentMode::Spawn,
                    parent_path: None,
                    preset_id: Some("architect".into()),
                    boundary_seq: None,
                    external_backend: None,
                    capabilities: SubagentCapabilities::default(),
                },
                3,
            )
            .unwrap();
        assert_eq!(planner, "lead/planner");

        let boundary_seq = boundary.seq;
        let coder = tree
            .fork(
                &mut parent,
                SubagentActivationSpec {
                    name: "coder-1".into(),
                    label: "Coder".into(),
                    mode: SubagentMode::Fork,
                    parent_path: Some("lead/planner".into()),
                    preset_id: None,
                    boundary_seq: Some(boundary_seq),
                    external_backend: None,
                    capabilities: SubagentCapabilities::default(),
                },
                boundary_seq,
                4,
            )
            .unwrap();
        assert_eq!(coder, "lead/planner/coder-1");
        assert_eq!(tree.resolve(&coder).unwrap().inherited_event_count, 2);

        tree.mark_idle(&coder).unwrap();
        let resumed = tree
            .send_message(
                "lead/planner",
                &coder,
                "m-resume",
                vec![ContentBlock::Text {
                    text: "continue task".into(),
                }],
                5,
            )
            .unwrap();
        assert!(resumed);
        assert_eq!(tree.resolve(&coder).unwrap().status, SubagentStatus::Active);

        let settled = tree
            .settle(
                &mut parent,
                &coder,
                "m-done",
                "patched module",
                "completed",
                false,
                6,
            )
            .unwrap();
        assert_eq!(settled.parent_path, "lead/planner");
        assert_eq!(
            tree.resolve(&coder).unwrap().status,
            SubagentStatus::Settled
        );
        let inbox = fold_session_inbox(&parent).unwrap();
        assert!(matches!(
            inbox.next_turn[0].source,
            MessageSource::SubagentSettled { .. }
        ));
        assert_eq!(tree.catalog().len(), 2);
    }
}
