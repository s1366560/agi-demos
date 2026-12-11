//! Extended `HarnessRuntime` operations for Phase 2 & Phase 3:
//! Plan approval/resume, FTS5 cross-session search, session fork lineage,
//! Markdown/JSONL export, and declarative Workflow execution (`WorkflowExecutorPort`).

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_core::agent::loop_driver::LoopTurnResult;
use agistack_core::agent::ptc::{PtcQuota, PtcRequest, ToolPtcDispatch};
use agistack_core::agent::session::{
    ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionMetaUpdate,
    SessionPersistencePort, SessionSeq,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::composite_tools::CompositeToolHost;
use crate::plan_todo::PlanDocument;
use crate::session_actor::HarnessRuntime;
use crate::workflows::{WorkflowExecutorPort, WorkflowRunResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReloadSummary {
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchHit {
    pub session_id: String,
    pub seq: u64,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLineage {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub inherited_event_count: u64,
    pub ancestors: Vec<String>,
    pub children: Vec<String>,
}

pub(crate) fn normalize_tenant_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Wrapper implementing [`SessionPersistencePort`] that fences every write
/// (including mid-turn `SyncedSessionJournal` flushes and Stage-1/Stage-2
/// compaction writes) to `expected_tenant`.
pub(crate) struct TenantScopedPersistence {
    inner: Arc<dyn SessionPersistencePort>,
    expected_tenant: String,
}

impl TenantScopedPersistence {
    pub(crate) fn new(inner: Arc<dyn SessionPersistencePort>, expected_tenant: &str) -> Self {
        Self {
            inner,
            expected_tenant: normalize_tenant_id(expected_tenant),
        }
    }
}

#[async_trait]
impl SessionPersistencePort for TenantScopedPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.inner
            .append_events_for_tenant(session_id, &self.expected_tenant, events)
            .await
    }

    async fn append_events_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        if normalize_tenant_id(expected_tenant) != self.expected_tenant {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
        self.inner
            .append_events_for_tenant(session_id, &self.expected_tenant, events)
            .await
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner.load_events(session_id).await
    }

    async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: SessionSeq,
        end_seq_exclusive: Option<SessionSeq>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner
            .load_events_range(session_id, start_seq, end_seq_exclusive)
            .await
    }

    async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        self.inner.read_header(session_id).await
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        Err(CoreError::Storage(format!(
            "untyped write_header disallowed for tenant-scoped session '{}'",
            header.session_id
        )))
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.inner.list_session_ids().await
    }

    async fn rename_session(&self, session_id: &str, title: &str, now_ms: u64) -> CoreResult<bool> {
        self.inner
            .rename_session_for_tenant(session_id, &self.expected_tenant, title, now_ms)
            .await
    }

    async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        self.inner
            .update_session_meta_for_tenant(session_id, &self.expected_tenant, update, now_ms)
            .await
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        self.inner
            .delete_session_for_tenant(session_id, &self.expected_tenant)
            .await
    }
}

fn build_session_header_for_tenant(
    session_id: &str,
    tenant_id: &str,
    title: Option<String>,
    agent_preset: Option<String>,
    workspace_root: Option<String>,
) -> SessionHeader {
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let normalized_tenant = normalize_tenant_id(tenant_id);
    SessionHeader {
        session_id: session_id.to_string(),
        tenant_id: normalized_tenant,
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset,
        title,
        workspace_root,
        pinned: false,
        archived: false,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    }
}

impl HarnessRuntime {
    pub async fn list_session_headers(&self) -> CoreResult<Vec<SessionHeader>> {
        self.persistence.list_session_headers().await
    }

    pub async fn read_session_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        self.persistence.read_header(session_id).await
    }

    pub async fn create_session_header(
        &self,
        sid: &str,
        title: Option<String>,
        preset: Option<String>,
        ws: Option<String>,
    ) -> CoreResult<()> {
        self.create_session_header_for_tenant(sid, "default", title, preset, ws)
            .await
    }

    pub async fn create_session_header_for_tenant(
        &self,
        sid: &str,
        tenant: &str,
        title: Option<String>,
        preset: Option<String>,
        ws: Option<String>,
    ) -> CoreResult<()> {
        let hdr = build_session_header_for_tenant(sid, tenant, title, preset, ws);
        self.persistence.write_header(&hdr).await
    }

    pub async fn create_session_header_if_absent_for_tenant(
        &self,
        sid: &str,
        tenant: &str,
        title: Option<String>,
        preset: Option<String>,
        ws: Option<String>,
    ) -> CoreResult<bool> {
        if self.persistence.read_header(sid).await?.is_some() {
            return Ok(false);
        }
        let (slot, _turn_guard) = self.acquire_live_slot(sid).await;
        let hdr = build_session_header_for_tenant(sid, tenant, title, preset, ws);
        let res = self.persistence.create_header_if_absent(&hdr).await;
        if !matches!(res, Ok(true))
            && self
                .persistence
                .read_header(sid)
                .await
                .ok()
                .flatten()
                .is_none()
        {
            self.evict_slot_if_current(sid, &slot).await;
        }
        res
    }

    pub async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
    ) -> CoreResult<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.persistence
            .update_session_meta(session_id, update, now_ms)
            .await
    }

    pub async fn update_session_meta_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        update: &SessionMetaUpdate,
    ) -> CoreResult<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.persistence
            .update_session_meta_for_tenant(session_id, expected_tenant, update, now_ms)
            .await
    }

    pub async fn rename_session(&self, session_id: &str, title: &str) -> CoreResult<bool> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Plan("session title cannot be empty".into()));
        }
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.persistence
            .rename_session(session_id, trimmed, now_ms)
            .await
    }

    pub async fn rename_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: &str,
    ) -> CoreResult<bool> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Plan("session title cannot be empty".into()));
        }
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.persistence
            .rename_session_for_tenant(session_id, expected_tenant, trimmed, now_ms)
            .await
    }

    /// Acquire the live per-session turn lock serialized against active turns and deletes.
    pub async fn session_turn_lock(&self, session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let (_slot, guard) = self.acquire_live_slot(session_id).await;
        guard
    }

    pub(crate) async fn evict_slot_if_current(
        &self,
        session_id: &str,
        slot: &Arc<crate::runtime_types::SessionSlot>,
    ) {
        let mut slots = self.slots.lock().await;
        if slots
            .get(session_id)
            .is_some_and(|cur| Arc::ptr_eq(cur, slot))
        {
            slots.remove(session_id);
        }
    }

    async fn clear_session_runtime_state(
        &self,
        session_id: &str,
        slot: &Arc<crate::runtime_types::SessionSlot>,
    ) {
        self.plans.remove_session(session_id);
        self.todos.remove_session(session_id);
        self.deliverables.remove_session(session_id);
        self.goals.clear_goal(session_id);
        self.audit.remove_session(session_id);
        self.approvals.clear_session(session_id);
        slot.pending_steers.lock().await.clear();
    }

    async fn publish_session_deleted(&self, session_id: &str, tenant_id: &str) {
        if let Some(bus) = &self.event_bus {
            let normalized = normalize_tenant_id(tenant_id);
            let principal = crate::event_bridge::session_tool_principal(&normalized, session_id);
            let env = agistack_runtime::EventEnvelope::new(
                crate::event_contracts::TOPIC_AGENT_SESSION_DELETED,
                "agistack.agent-runtime",
                &principal,
                serde_json::json!({
                    "session_id": session_id,
                    "tenant_id": normalized,
                }),
            );
            bus.publish(env).await;
        }
    }

    pub async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        self.cancel_session(session_id).await;
        let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
        let tenant_id = self
            .persistence
            .read_header(session_id)
            .await?
            .map(|h| normalize_tenant_id(&h.tenant_id))
            .unwrap_or_else(|| "default".to_string());
        self.approvals.clear_session(session_id);
        let removed = self.persistence.delete_session(session_id).await?;
        self.clear_session_runtime_state(session_id, &slot).await;
        if removed {
            self.publish_session_deleted(session_id, &tenant_id).await;
        }
        self.evict_slot_if_current(session_id, &slot).await;
        Ok(removed)
    }

    /// Cancel any active turn, acquire the per-session lock, and atomically delete
    /// `session_id` only if it is still owned by `expected_tenant`.
    pub async fn delete_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        let target = normalize_tenant_id(expected_tenant);
        match self.persistence.read_header(session_id).await? {
            Some(hdr) if normalize_tenant_id(&hdr.tenant_id) == target => {}
            _ => return Ok(false),
        }
        self.cancel_session_for_tenant(session_id, &target).await;
        let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
        let removed = self
            .persistence
            .delete_session_for_tenant(session_id, &target)
            .await?;
        if removed {
            self.clear_session_runtime_state(session_id, &slot).await;
            self.publish_session_deleted(session_id, &target).await;
            self.evict_slot_if_current(session_id, &slot).await;
        } else if self.persistence.read_header(session_id).await?.is_none() {
            self.evict_slot_if_current(session_id, &slot).await;
        }
        Ok(removed)
    }

    /// Hot-reload `.agents/skills/`, `.agents/workflows/`, and `AGENTS.md` /
    /// `.agistack/rules/*.md` live from disk without restarting the host.
    pub fn reload_workspace_extensions(&self) -> WorkspaceReloadSummary {
        let skills_count = self.skills.reload();
        let workflows_count = self.workflows.reload();
        let rules_count = self.project_rules.reload();
        WorkspaceReloadSummary {
            skills_count,
            workflows_count,
            rules_count,
        }
    }

    /// Approve or reject the current session's submitted plan. When approved,
    /// switches mode back to `ExecutionMode::Execute` and immediately resumes
    /// execution with a continuation turn; when rejected, sends revision feedback.
    pub async fn approve_plan_and_resume(
        &self,
        session_id: &str,
        approve: bool,
        feedback: Option<&str>,
    ) -> CoreResult<(PlanDocument, LoopTurnResult)> {
        let doc = self.plans.settle_plan(session_id, approve).ok_or_else(|| {
            CoreError::Plan(format!("no submitted plan for session '{session_id}'"))
        })?;

        let extra = feedback
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" Feedback: {s}"))
            .unwrap_or_default();

        let prompt = if approve {
            format!(
                "[Plan Approved v{}] User approved plan '{}'. Session switched to Execute mode. Proceed with implementation now.{}",
                doc.version, doc.title, extra
            )
        } else {
            format!(
                "[Plan Revision Requested v{}] User rejected plan '{}'. Remain in Plan mode and revise the plan.{}",
                doc.version, doc.title, extra
            )
        };

        let turn = self.send_message(session_id, &prompt, None).await?;
        Ok((doc, turn))
    }

    /// Full-text search across all persisted sessions (SQLite FTS5 when backed by SQLite).
    pub async fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let hits = self
            .persistence
            .search_sessions(trimmed, limit.clamp(1, 100))
            .await?;
        Ok(hits
            .into_iter()
            .map(|(session_id, seq, snippet)| SessionSearchHit {
                session_id,
                seq,
                snippet,
            })
            .collect())
    }

    /// Full-text search restricted to persisted sessions owned by `tenant_id`.
    pub async fn search_sessions_for_tenant(
        &self,
        query: &str,
        tenant_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let target_tenant = normalize_tenant_id(tenant_id);
        let hits = self
            .persistence
            .search_sessions_for_tenant(trimmed, &target_tenant, limit.clamp(1, 100))
            .await?;
        Ok(hits
            .into_iter()
            .map(|(session_id, seq, snippet)| SessionSearchHit {
                session_id,
                seq,
                snippet,
            })
            .collect())
    }

    /// Compute same-tenant parent chain (`ancestors`) and direct fork/subagent `children`.
    pub async fn session_lineage(&self, session_id: &str) -> CoreResult<SessionLineage> {
        self.session_lineage_scoped(session_id, None).await
    }

    /// Tenant-fenced variant of [`Self::session_lineage`] rejecting concurrent delete/reclaim.
    pub async fn session_lineage_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<SessionLineage> {
        self.session_lineage_scoped(session_id, Some(expected_tenant))
            .await
    }

    async fn session_lineage_scoped(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SessionLineage> {
        let header = match expected_tenant {
            Some(t) => Some(self.verify_session_tenant(session_id, t).await?),
            None => self.persistence.read_header(session_id).await?,
        };
        let Some(hdr) = header else {
            return Ok(SessionLineage {
                session_id: session_id.to_string(),
                parent_session_id: None,
                inherited_event_count: 0,
                ancestors: Vec::new(),
                children: Vec::new(),
            });
        };
        let root_tenant = normalize_tenant_id(&hdr.tenant_id);

        let mut ancestors = Vec::new();
        let mut seen = BTreeSet::from([session_id.to_string()]);
        let mut cursor = hdr.parent_session_id.clone();
        while let Some(pid) = cursor {
            if !seen.insert(pid.clone()) {
                break;
            }
            let Some(ph) = self.persistence.read_header(&pid).await? else {
                break;
            };
            if normalize_tenant_id(&ph.tenant_id) != root_tenant {
                break;
            }
            ancestors.push(pid);
            cursor = ph.parent_session_id;
        }

        let mut children: Vec<String> = self
            .persistence
            .list_session_headers()
            .await?
            .into_iter()
            .filter(|h| {
                h.session_id != session_id
                    && h.parent_session_id.as_deref() == Some(session_id)
                    && normalize_tenant_id(&h.tenant_id) == root_tenant
            })
            .map(|h| h.session_id)
            .collect();
        children.sort();

        Ok(SessionLineage {
            session_id: session_id.to_string(),
            parent_session_id: hdr.parent_session_id,
            inherited_event_count: hdr.inherited_event_count,
            ancestors,
            children,
        })
    }

    /// Export a session's event journal as readable Markdown (`"md"`) or raw
    /// append-only JSON Lines (`"jsonl"`).
    pub async fn export_session(
        &self,
        session_id: &str,
        format: &str,
    ) -> CoreResult<(String, String)> {
        let log = self.load_session(session_id).await?;
        match format.trim().to_ascii_lowercase().as_str() {
            "jsonl" | "ndjson" => {
                let mut out = String::new();
                for ev in log.iter_events() {
                    let line = serde_json::to_string(ev)
                        .map_err(|e| CoreError::Storage(format!("serialize event: {e}")))?;
                    out.push_str(&line);
                    out.push('\n');
                }
                Ok(("application/x-ndjson; charset=utf-8".into(), out))
            }
            _ => {
                let mut md = format!("# AGI Stack Session `{session_id}`\n\n");
                for ev in log.iter_events() {
                    match &ev.payload {
                        SessionEventPayload::SystemMessage { content, .. } => {
                            md.push_str(&format!("## System\n\n{}\n\n", render_blocks_md(content)));
                        }
                        SessionEventPayload::UserMessage { content, .. } => {
                            md.push_str(&format!("## User\n\n{}\n\n", render_blocks_md(content)));
                        }
                        SessionEventPayload::AssistantMessage {
                            content,
                            tool_calls,
                            ..
                        } => {
                            md.push_str("## Assistant\n\n");
                            let text = render_blocks_md(content);
                            if !text.is_empty() {
                                md.push_str(&format!("{text}\n\n"));
                            }
                            for tc in tool_calls {
                                md.push_str(&format!(
                                    "- Tool Call `{}` (`{}`): `{}`\n",
                                    tc.name, tc.call_id, tc.raw_arguments
                                ));
                            }
                            if !tool_calls.is_empty() {
                                md.push('\n');
                            }
                        }
                        SessionEventPayload::ToolResult {
                            call_id,
                            content,
                            is_error,
                            ..
                        } => {
                            let tag = if *is_error { "ERROR" } else { "OK" };
                            md.push_str(&format!(
                                "### Tool Result `{call_id}` [{tag}]\n\n```text\n{}\n```\n\n",
                                render_blocks_md(content)
                            ));
                        }
                        _ => {}
                    }
                }
                Ok(("text/markdown; charset=utf-8".into(), md))
            }
        }
    }

    /// Execute a registered declarative workflow against `session_id`.
    pub async fn run_workflow(
        &self,
        workflow_id: &str,
        session_id: &str,
    ) -> CoreResult<WorkflowRunResult> {
        self.workflows.run(workflow_id, session_id, self).await
    }

    /// Rebind workspace-scoped extensions (`SkillCatalog`, `WorkflowService`,
    /// `ProjectRulesCatalog`) to `new_root` live and log an audit record.
    pub fn switch_workspace(&self, new_root: &std::path::Path) -> WorkspaceReloadSummary {
        let skills_count = self.skills.set_workspace_root(new_root);
        let workflows_count = self.workflows.set_workspace_root(new_root);
        let rules_count = self.project_rules.set_workspace_root(new_root);
        self.audit.record(crate::audit_log::AuditRecordInput {
            kind: "workspace_switch".into(),
            session_id: None,
            agent_id: "runtime".into(),
            tool_name: "workspace_switch".into(),
            verdict: new_root.to_string_lossy().into_owned(),
            rationale: format!(
                "Switched workspace root ({skills_count} skills, {workflows_count} workflows, {rules_count} project rules)."
            ),
            latency_ms: 0,
            payload: serde_json::json!({
                "path": new_root.to_string_lossy(),
                "skills_count": skills_count,
                "workflows_count": workflows_count,
                "rules_count": rules_count,
            }),
        });
        WorkspaceReloadSummary {
            skills_count,
            workflows_count,
            rules_count,
        }
    }
}

#[async_trait]
impl WorkflowExecutorPort for HarnessRuntime {
    async fn run_agent_prompt(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> CoreResult<String> {
        let res = self.send_message(session_id, prompt, preset_id).await?;
        Ok(res
            .final_text
            .unwrap_or_else(|| format!("turn {} completed", res.turn)))
    }

    async fn run_ptc_script(
        &self,
        session_id: &str,
        program_id: &str,
        source: &str,
        allowed_tools: &[String],
    ) -> CoreResult<String> {
        let ptc = self
            .ptc
            .as_ref()
            .ok_or_else(|| CoreError::Tool("PTC WASM runtime is not configured".into()))?;
        let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
        if self.event_bus.is_some() && self.persistence.read_header(session_id).await?.is_none() {
            self.evict_slot_if_current(session_id, &slot).await;
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        }
        let session = self.load_session(session_id).await?;
        let mut composite = CompositeToolHost::new(session_id, session, Arc::clone(&self.pipeline));
        for provider in self.all_tool_providers() {
            composite = composite.with_provider(provider);
        }
        if let Some(spill) = &self.spill {
            composite = composite.with_spill(Arc::clone(spill));
        }

        let safe_refs: Vec<&str> = self
            .config
            .concurrency_safe_tools
            .iter()
            .map(String::as_str)
            .collect();
        let tool_step = composite.build_tool_step(&safe_refs)?;
        let req = PtcRequest {
            program_id: program_id.to_string(),
            source: source.to_string(),
            input: serde_json::json!({}),
            allowed_tools: allowed_tools.to_vec(),
            quota: PtcQuota::default(),
        };
        let dispatch = ToolPtcDispatch::new(
            session_id,
            self.pipeline.as_ref(),
            &tool_step,
            &composite,
            self.spill.as_deref(),
            &req.allowed_tools,
            req.quota.max_tool_calls,
        );
        let outcome = ptc.execute(&req, &dispatch).await?;
        Ok(serde_json::to_string(&outcome.output).unwrap_or_default())
    }

    fn request_gate_approval(&self, session_id: &str, gate_id: &str, prompt: &str) -> String {
        let call_id = format!(
            "wf-gate-{}-{}",
            gate_id,
            &Uuid::new_v4().simple().to_string()[..8]
        );
        self.approvals
            .record_pending(crate::guards::PendingApproval {
                call_id: call_id.clone(),
                session_id: session_id.to_string(),
                tool_name: "workflow_approval_gate".into(),
                kind: "approval".into(),
                reason: prompt.to_string(),
                raw_arguments: serde_json::json!({ "gate_id": gate_id, "prompt": prompt })
                    .to_string(),
                options: vec!["Approve".into(), "Deny".into()],
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            });
        call_id
    }
}

fn render_blocks_md(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.clone()),
            ContentBlock::Thinking { redacted: true, .. } => {
                Some("<details><summary>Redacted thinking</summary></details>".into())
            }
            ContentBlock::Thinking { text, .. } if text.trim().is_empty() => None,
            ContentBlock::Thinking { text, .. } => Some(format!(
                "<details>\n<summary>Thinking</summary>\n\n{text}\n\n</details>"
            )),
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => Some(format!(
                "![attachment:{media_id} ({mime_type}, offloaded={offloaded})]"
            )),
            ContentBlock::SpillPreview {
                spill_id,
                preview,
                total_lines,
                ..
            } => Some(format!(
                "[Spill {spill_id}, {total_lines} lines]\n{preview}"
            )),
        })
        .collect::<Vec<_>>()
        .join("\n")
}
