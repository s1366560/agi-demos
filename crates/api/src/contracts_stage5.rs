//! Stage 5 (v0.7) wire contracts exported strictly via `ts-rs`:
//! Runtime Capabilities, Multi-Workspace Switching, Agent-First Audit Log,
//! KV-Cache Telemetry Summary, and Session Memory Distillation.

use agistack_harness::{AuditEntry, DistillOutcome, TelemetrySummary};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::state::{HostCapabilitiesSnapshot, WorkspaceInfoSnapshot, WorkspaceSwitchOutcome};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CapabilitiesStatusDto {
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
    pub lsp_command: Option<String>,
    pub detected_languages: Vec<String>,
    pub docker_available: bool,
    pub sandbox_backend: String,
    pub browser_mounted: bool,
    pub cua_mounted: bool,
    pub vector_index_enabled: bool,
    pub dynamic_providers: Vec<String>,
}

impl From<HostCapabilitiesSnapshot> for CapabilitiesStatusDto {
    fn from(s: HostCapabilitiesSnapshot) -> Self {
        Self {
            lsp_active: s.lsp_active,
            lsp_language: s.lsp_language,
            lsp_command: s.lsp_command,
            detected_languages: s.detected_languages,
            docker_available: s.docker_available,
            sandbox_backend: s.sandbox_backend,
            browser_mounted: s.browser_mounted,
            cua_mounted: s.cua_mounted,
            vector_index_enabled: s.vector_index_enabled,
            dynamic_providers: s.dynamic_providers,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceInfoDto {
    pub current_root: String,
    pub recent_workspaces: Vec<String>,
}

impl From<WorkspaceInfoSnapshot> for WorkspaceInfoDto {
    fn from(s: WorkspaceInfoSnapshot) -> Self {
        Self {
            current_root: s.current_root,
            recent_workspaces: s.recent_workspaces,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SwitchWorkspaceRequest {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SwitchWorkspaceResponse {
    pub current_root: String,
    pub recent_workspaces: Vec<String>,
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
}

impl From<WorkspaceSwitchOutcome> for SwitchWorkspaceResponse {
    fn from(o: WorkspaceSwitchOutcome) -> Self {
        Self {
            current_root: o.current_root,
            recent_workspaces: o.recent_workspaces,
            skills_count: o.skills_count,
            workflows_count: o.workflows_count,
            rules_count: o.rules_count,
            lsp_active: o.lsp_active,
            lsp_language: o.lsp_language,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AuditEntryDto {
    pub id: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub agent_id: String,
    pub tool_name: String,
    pub verdict: String,
    pub rationale: String,
    #[ts(type = "number")]
    pub latency_ms: u64,
    #[ts(type = "Record<string, unknown>")]
    pub payload: Value,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<AuditEntry> for AuditEntryDto {
    fn from(e: AuditEntry) -> Self {
        Self {
            id: e.id,
            kind: e.kind,
            session_id: e.session_id,
            agent_id: e.agent_id,
            tool_name: e.tool_name,
            verdict: e.verdict,
            rationale: e.rationale,
            latency_ms: e.latency_ms,
            payload: e.payload,
            created_at_ms: e.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TelemetrySummaryDto {
    pub total_sessions: usize,
    pub total_turns: u32,
    #[ts(type = "number")]
    pub prompt_tokens: u64,
    #[ts(type = "number")]
    pub completion_tokens: u64,
    #[ts(type = "number")]
    pub cached_tokens: u64,
    #[ts(type = "number")]
    pub cache_write_tokens: u64,
    pub kv_cache_hit_rate: f64,
    pub audit_events_count: usize,
    pub dynamic_providers: Vec<String>,
}

impl From<TelemetrySummary> for TelemetrySummaryDto {
    fn from(s: TelemetrySummary) -> Self {
        Self {
            total_sessions: s.total_sessions,
            total_turns: s.total_turns,
            prompt_tokens: s.prompt_tokens,
            completion_tokens: s.completion_tokens,
            cached_tokens: s.cached_tokens,
            cache_write_tokens: s.cache_write_tokens,
            kv_cache_hit_rate: s.kv_cache_hit_rate,
            audit_events_count: s.audit_events_count,
            dynamic_providers: s.dynamic_providers,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct DistillSessionResponse {
    pub session_id: String,
    pub memories_saved: usize,
    pub graph_edges_upserted: usize,
    pub skipped: bool,
    pub rationale: String,
    #[ts(type = "number")]
    pub latency_ms: u64,
}

impl From<DistillOutcome> for DistillSessionResponse {
    fn from(o: DistillOutcome) -> Self {
        Self {
            session_id: o.session_id,
            memories_saved: o.memories_saved,
            graph_edges_upserted: o.graph_edges_upserted,
            skipped: o.skipped,
            rationale: o.rationale,
            latency_ms: o.latency_ms,
        }
    }
}
