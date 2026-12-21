//! Canonical harness wire events, runtime configuration, and platform clock.

use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::agent::projections::{AssistantStreamFrame, SessionProjectionsSnapshot};
use agistack_core::agent::session::SessionEventEnvelope;
use agistack_core::ports::Clock;
use serde::{Deserialize, Serialize};

use crate::guards::PermissionPreset;
use crate::runtime::actor_registry::{DEFAULT_MAX_CACHED_SLOTS, DEFAULT_SLOT_IDLE_TTL_SECS};

/// The ONLY 3 canonical wire event frames emitted by the unified AGI Stack harness
/// (zero legacy 171-event `ws_compat` bridge).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "wire", rename_all = "snake_case")]
pub enum HarnessEvent {
    SessionEvent {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        event: SessionEventEnvelope,
    },
    StreamFrame {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        frame: AssistantStreamFrame,
    },
    Projection {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        snapshot: SessionProjectionsSnapshot,
    },
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn timer_ms(&self, millis: u64) -> Option<futures::future::BoxFuture<'_, ()>> {
        Some(Box::pin(tokio::time::sleep(
            std::time::Duration::from_millis(millis),
        )))
    }
}

/// Configuration for [`crate::HarnessRuntime`].
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    pub default_provider: String,
    pub default_model: String,
    pub default_preset_id: String,
    pub default_permission_preset: PermissionPreset,
    pub default_tool_timeout_ms: u64,
    pub max_steps_per_turn: u32,
    pub max_parallel_tool_calls: usize,
    pub max_active_subagents: usize,
    pub max_subagent_depth: u32,
    pub max_cached_slots: usize,
    pub slot_idle_ttl_secs: u64,
    pub compaction: CompactionPolicy,
    pub use_llm_compaction_summarizer: bool,
    pub concurrency_safe_tools: Vec<String>,
    pub default_workspace_root: Option<std::path::PathBuf>,
    pub session_lease_ttl_ms: i64,
    pub auto_wakeup_on_subagent_settle: bool,
    pub max_turn_tokens: u64,
    pub max_turn_cost_micro_usd: u64,
    pub max_turn_wall_ms: u64,
    pub approval_ttl_ms: u64,
    pub approval_inline_park_timeout_ms: Option<u64>,
    pub subagent_wall_timeout_ms: u64,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            default_provider: "openai".into(),
            default_model: "gpt-4o".into(),
            default_preset_id: "builtin:all-access".into(),
            default_permission_preset: PermissionPreset::FullAccess,
            default_tool_timeout_ms: 30_000,
            max_steps_per_turn: 99_999,
            max_parallel_tool_calls: 8,
            max_active_subagents:
                agistack_core::agent::subagent::SubagentTree::DEFAULT_CAPACITY_LIMIT,
            max_subagent_depth: agistack_core::agent::subagent::SubagentTree::DEFAULT_MAX_DEPTH,
            max_cached_slots: DEFAULT_MAX_CACHED_SLOTS,
            slot_idle_ttl_secs: DEFAULT_SLOT_IDLE_TTL_SECS,
            compaction: CompactionPolicy::default(),
            use_llm_compaction_summarizer: true,
            concurrency_safe_tools: vec![
                "read".into(),
                "list".into(),
                "glob".into(),
                "grep".into(),
                "lsp".into(),
                "goal_get".into(),
                "jobs_list".into(),
                "schedule_list".into(),
                "team_task_list".into(),
                "list_subagents".into(),
                "wait_subagent".into(),
                "memory_search".into(),
                "graph_query".into(),
                "todo_read".into(),
                "load_skill".into(),
                "read_skill_resource".into(),
                "session_search".into(),
                "plugin_market".into(),
                "runtime_inspect".into(),
            ],
            default_workspace_root: None,
            session_lease_ttl_ms: 30_000,
            auto_wakeup_on_subagent_settle: false,
            max_turn_tokens: 0,
            max_turn_cost_micro_usd: 0,
            max_turn_wall_ms: 0,
            approval_ttl_ms: 24 * 60 * 60 * 1_000,
            approval_inline_park_timeout_ms: None,
            subagent_wall_timeout_ms: 0,
        }
    }
}
