//! Extended `HarnessRuntime` operations for Phase 2 & Phase 3:
//! Plan approval/resume, FTS5 cross-session search, session fork lineage,
//! Markdown/JSONL export, and declarative Workflow execution (`WorkflowExecutorPort`).

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_core::agent::ptc::{PtcQuota, PtcRequest, ToolPtcDispatch};
use agistack_core::agent::session::{
    ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionMetaUpdate,
    SessionPersistencePort, SessionSeq, SessionWorkspaceBinding,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::composite_tools::CompositeToolHost;
use crate::runtime::actor_registry::SlotLockGuard;
use crate::runtime::HarnessRuntime;
use agistack_workflows_contracts::WorkflowExecutorPort;

/// Opaque RAII guard holding a session's live turn lock and waking waiting
/// idle inbox flushers automatically on drop.
pub struct SessionTurnLockGuard {
    _guard: SlotLockGuard,
}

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
        visibility: Default::default(),
        session_id: session_id.to_string(),
        tenant_id: normalized_tenant,
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset,
        title,
        workspace_root,
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    }
}

impl HarnessRuntime {
    pub(crate) fn spill_for_tenant(
        &self,
        tenant_id: &str,
    ) -> CoreResult<Option<Arc<dyn SpillStorePort>>> {
        let Some(base) = &self.spill else {
            return Ok(None);
        };
        let norm = normalize_tenant_id(tenant_id);
        match base.scoped_for_tenant(&norm)? {
            Some(scoped) => Ok(Some(scoped)),
            None => Ok(Some(Arc::clone(base))),
        }
    }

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
        self.persistence.write_header(&hdr).await?;
        if let Some(ws_root) = hdr
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.fs_observations
                .set_session_workspace(sid, std::path::PathBuf::from(ws_root));
        }
        Ok(())
    }

    pub async fn open_private_session(
        &self,
        sid: &str,
        tenant: &str,
        plugin_id: &str,
        user_id: &str,
    ) -> CoreResult<()> {
        self.open_private_session_with_workspace(sid, tenant, plugin_id, user_id, None, None)
            .await
    }

    /// The calling plugin verifies membership with the workspace authority.
    /// Pin that exact selection atomically with plugin-private visibility.
    pub async fn open_private_session_with_workspace(
        &self,
        sid: &str,
        tenant: &str,
        plugin_id: &str,
        user_id: &str,
        managed_root: Option<&str>,
        binding: Option<SessionWorkspaceBinding>,
    ) -> CoreResult<()> {
        use agistack_core::agent::session::SessionVisibility;
        let mut header = build_session_header_for_tenant(sid, tenant, None, None, None);
        if let Some(managed) = managed_root {
            if binding.is_some() {
                return Err(CoreError::Plan(
                    "conflicting private session workspaces".into(),
                ));
            }
            let root =
                crate::validate_session_workspace_root_syntax(managed).map_err(CoreError::Plan)?;
            header.workspace_root = Some(root);
        }
        if let Some(selected) = binding {
            if !selected.is_no_workspace() {
                let root = &selected
                    .folders
                    .first()
                    .ok_or_else(|| CoreError::Plan("empty workspace binding".into()))?
                    .path;
                self.resolve_turn_workspace(tenant, Some(root), Some(&selected))
                    .await?;
                header.workspace_root = Some(root.clone());
            }
            header.workspace_binding = Some(selected);
        }
        header.visibility = SessionVisibility::PluginPrivate {
            plugin_id: plugin_id.into(),
            user_id: user_id.into(),
        };
        let (_slot, _guard) = self.acquire_live_slot(sid).await;
        if !self.persistence.create_header_if_absent(&header).await? {
            let existing = self.persistence.read_header(sid).await?;
            if !existing.is_some_and(|h| {
                h.tenant_id == header.tenant_id
                    && h.visibility == header.visibility
                    && h.workspace_root == header.workspace_root
                    && h.workspace_binding == header.workspace_binding
            }) {
                return Err(CoreError::Storage("session unavailable".into()));
            }
        }
        if let Some(root) = &header.workspace_root {
            self.observe_session_workspace(sid, root, header.workspace_binding.as_ref());
        }
        Ok(())
    }

    pub async fn create_session_header_if_absent_for_tenant(
        &self,
        sid: &str,
        tenant: &str,
        title: Option<String>,
        preset: Option<String>,
        ws: Option<String>,
    ) -> CoreResult<bool> {
        let hdr = build_session_header_for_tenant(sid, tenant, title, preset, ws);
        self.create_session_header_once(hdr).await
    }

    /// Install a provider-authorized desktop selection atomically with the header.
    pub async fn create_bound_session_if_absent(
        &self,
        sid: &str,
        tenant: &str,
        title: Option<String>,
        preset: Option<String>,
        binding: SessionWorkspaceBinding,
    ) -> CoreResult<bool> {
        let primary = binding
            .folders
            .first()
            .ok_or_else(|| CoreError::Plan("empty workspace binding".into()))?;
        if normalize_tenant_id(tenant) != "default" {
            return Err(CoreError::Plan("desktop workspace unavailable".into()));
        }
        let mut hdr =
            build_session_header_for_tenant(sid, tenant, title, preset, Some(primary.path.clone()));
        hdr.workspace_binding = Some(binding);
        self.create_session_header_once(hdr).await
    }

    async fn create_session_header_once(&self, hdr: SessionHeader) -> CoreResult<bool> {
        let sid = &hdr.session_id;
        if self.persistence.read_header(sid).await?.is_some() {
            return Ok(false);
        }
        let (slot, _turn_guard) = self.acquire_live_slot(sid).await;
        let res = self.persistence.create_header_if_absent(&hdr).await;
        if matches!(res, Ok(true)) {
            if let Some(ws_root) = hdr
                .workspace_root
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.observe_session_workspace(sid, ws_root, hdr.workspace_binding.as_ref());
            }
            return Ok(true);
        }
        if self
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
    pub async fn session_turn_lock(&self, session_id: &str) -> SessionTurnLockGuard {
        let (_slot, guard) = self.acquire_live_slot(session_id).await;
        SessionTurnLockGuard { _guard: guard }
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
        let header = self.persistence.read_header(session_id).await?;
        if self.event_bus.is_some() && header.is_none() {
            self.evict_slot_if_current(session_id, &slot).await;
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        }
        let session_tenant_id = header
            .as_ref()
            .map(|h| normalize_tenant_id(&h.tenant_id))
            .unwrap_or_else(|| "default".to_string());
        let ptc_spill = self.spill_for_tenant(&session_tenant_id)?;
        let session = self.load_session(session_id).await?;
        let mut composite = CompositeToolHost::new(session_id, session, Arc::clone(&self.pipeline));
        for provider in self.all_tool_providers() {
            composite = composite.with_provider(provider);
        }
        if let Some(spill) = &ptc_spill {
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
            ptc_spill.as_deref(),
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

#[cfg(test)]
#[path = "ptc_spill_tests.rs"]
mod ptc_spill_tests;
