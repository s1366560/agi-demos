//! The 12 real Capability Seams of AGI Stack.
//!
//! Every seam binds a stable identifier to a real, behavior-bearing trait —
//! zero nominal wrappers, zero CRUD-only facades, zero duplicated registries.
//! Both cloud (`--profile cloud`) and desktop (`--profile desktop`) mount the
//! exact same 12 seams with profile-selected concrete adapters.

use agistack_core::agent::compaction::CompactionSummarizerPort;
use agistack_core::agent::doom_loop::SupervisorPort;
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::ptc::PtcRuntimePort;
use agistack_core::agent::session::{EpochHeader, SessionPersistencePort};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::subagent::SubagentProvider;
use agistack_core::agent::tool_pipeline::ApprovalPort;
use agistack_core::ports::{
    ContainerRuntime, CoreResult, GraphStore, MemoryRepository, ToolHost, VectorIndexPort,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::SeamKey;

/// Metadata descriptor for inspecting the 12 canonical capability seams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamDescriptor {
    pub id: &'static str,
    pub purpose: &'static str,
}

/// Static + dynamic system prompt contributor (KV-cache friendly split).
///
/// `static_prefix` is rendered once into the immutable leading `SystemMessage`
/// for maximum prompt-cache hit rate. `runtime_reminder` emits change-only
/// trailing `<system-reminder>` text when dynamic context (cwd, active tasks,
/// active preset) changes.
#[async_trait]
pub trait SystemPromptPort: Send + Sync {
    async fn static_prefix(&self, session_id: &str, header: &EpochHeader) -> CoreResult<String>;

    async fn runtime_reminder(
        &self,
        _session_id: &str,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<Option<String>> {
        Ok(None)
    }
}

/// Unified Memory + Knowledge Graph capability facade exposed on `MemoryGraphSeam`.
pub trait MemoryGraphPort: Send + Sync {
    fn memories(&self) -> &dyn MemoryRepository;
    fn vectors(&self) -> &dyn VectorIndexPort;
    fn graph(&self) -> &dyn GraphStore;
}

/// Unified schedule service port exposed on `ScheduleSeam`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTriggerInfo {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub next_fire_at_ms: Option<i64>,
    pub active: bool,
}

#[async_trait]
pub trait SchedulePort: Send + Sync {
    async fn list_schedules(&self, scope_id: &str) -> CoreResult<Vec<ScheduledTriggerInfo>>;
    async fn create_schedule(
        &self,
        scope_id: &str,
        spec: Value,
    ) -> CoreResult<ScheduledTriggerInfo>;
    async fn cancel_schedule(&self, scope_id: &str, schedule_id: &str) -> CoreResult<bool>;
}

// ---------------------------------------------------------------------------
// The 12 Canonical Capability Seam Keys
// ---------------------------------------------------------------------------

/// 1. Event-sourced session log persistence (`SessionPersistencePort`).
pub struct SessionSeam;
impl SeamKey for SessionSeam {
    const ID: &'static str = "seam.session";
    type Service = dyn SessionPersistencePort;
}

/// 2. Multi-turn streaming LLM inference (`SurfaceModelPort`).
pub struct ModelSeam;
impl SeamKey for ModelSeam {
    const ID: &'static str = "seam.model";
    type Service = dyn SurfaceModelPort;
}

/// 3. KV-cache-stable static system prompt & change-only runtime reminders.
pub struct SystemPromptSeam;
impl SeamKey for SystemPromptSeam {
    const ID: &'static str = "seam.system_prompt";
    type Service = dyn SystemPromptPort;
}

/// 4. Composite tool execution surface (`ToolHost`).
pub struct ToolsSeam;
impl SeamKey for ToolsSeam {
    const ID: &'static str = "seam.tools";
    type Service = dyn ToolHost;
}

/// 5. Interactive HITL & policy approval (`ApprovalPort`).
pub struct ApprovalSeam;
impl SeamKey for ApprovalSeam {
    const ID: &'static str = "seam.approval";
    type Service = dyn ApprovalPort;
}

/// 6. Content-addressed tool output spill store (`SpillStorePort`).
pub struct SpillSeam;
impl SeamKey for SpillSeam {
    const ID: &'static str = "seam.spill";
    type Service = dyn SpillStorePort;
}

/// 7. Context compaction summarizer (`CompactionSummarizerPort`).
pub struct CompactionSeam;
impl SeamKey for CompactionSeam {
    const ID: &'static str = "seam.compaction";
    type Service = dyn CompactionSummarizerPort;
}

/// 8. Sandboxed Programmatic Tool Calling (`PtcRuntimePort`).
pub struct PtcSeam;
impl SeamKey for PtcSeam {
    const ID: &'static str = "seam.ptc";
    type Service = dyn PtcRuntimePort;
}

/// 9. Execution sandbox / container provisioning (`ContainerRuntime`).
pub struct SandboxSeam;
impl SeamKey for SandboxSeam {
    const ID: &'static str = "seam.sandbox";
    type Service = dyn ContainerRuntime;
}

/// 10. Memory, vector retrieval, and knowledge graph (`MemoryGraphPort`).
pub struct MemoryGraphSeam;
impl SeamKey for MemoryGraphSeam {
    const ID: &'static str = "seam.memory_graph";
    type Service = dyn MemoryGraphPort;
}

/// 11. External subagent / multi-agent team supervisor (`SubagentProvider` / `SupervisorPort`).
pub struct SubagentTeamSeam;
impl SeamKey for SubagentTeamSeam {
    const ID: &'static str = "seam.subagent_team";
    type Service = dyn SubagentProvider;
}

/// 11b. Agent-First runtime supervisor verdict port (`SupervisorPort`).
pub struct SupervisorSeam;
impl SeamKey for SupervisorSeam {
    const ID: &'static str = "seam.supervisor";
    type Service = dyn SupervisorPort;
}

/// 12. Civil-time DST-safe scheduler (`SchedulePort`).
pub struct ScheduleSeam;
impl SeamKey for ScheduleSeam {
    const ID: &'static str = "seam.schedule";
    type Service = dyn SchedulePort;
}

/// Complete catalog of the 12 canonical capability seams.
pub const CANONICAL_SEAMS: &[SeamDescriptor] = &[
    SeamDescriptor {
        id: SessionSeam::ID,
        purpose: "Append-only event-sourced session persistence",
    },
    SeamDescriptor {
        id: ModelSeam::ID,
        purpose: "Native multi-turn streaming LLM execution",
    },
    SeamDescriptor {
        id: SystemPromptSeam::ID,
        purpose: "KV-cache-stable system prompt and runtime context reminder",
    },
    SeamDescriptor {
        id: ToolsSeam::ID,
        purpose: "Composite built-in, MCP, LSP, and PTC tool execution",
    },
    SeamDescriptor {
        id: ApprovalSeam::ID,
        purpose: "Monotonic tool-policy and human-in-the-loop approval",
    },
    SeamDescriptor {
        id: SpillSeam::ID,
        purpose: "Content-addressed spill storage for large tool outputs",
    },
    SeamDescriptor {
        id: CompactionSeam::ID,
        purpose: "Two-stage context compaction and prefix-reusing summarization",
    },
    SeamDescriptor {
        id: PtcSeam::ID,
        purpose: "Zero-ambient-authority WASM Programmatic Tool Calling",
    },
    SeamDescriptor {
        id: SandboxSeam::ID,
        purpose: "OS-confined or Docker-hardened execution sandboxing",
    },
    SeamDescriptor {
        id: MemoryGraphSeam::ID,
        purpose: "Semantic memory, vector search, and knowledge graph store",
    },
    SeamDescriptor {
        id: SubagentTeamSeam::ID,
        purpose: "Hierarchical subagent tree and team orchestration",
    },
    SeamDescriptor {
        id: ScheduleSeam::ID,
        purpose: "DST-safe civil-time reminder and recurring task scheduler",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_seams_catalog_has_twelve_unique_ids() {
        assert_eq!(CANONICAL_SEAMS.len(), 12);
        let mut unique = std::collections::BTreeSet::new();
        for seam in CANONICAL_SEAMS {
            assert!(unique.insert(seam.id), "duplicate seam id {}", seam.id);
        }
    }
}
