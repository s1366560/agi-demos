//! Public types, risk metadata, `ToolStep`, and extension traits for `ToolExecutionPipeline`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::loop_driver::LoopCancellation;
use crate::agent::session::{ContentBlock, ToolErrorInfo};
use crate::agent::spill::{SpillStorePort, MAX_INLINE_BYTES};
use crate::ports::{ToolHost, ToolResult};
use crate::tool_definition::ToolDefinition;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolExecutionToken(pub u64);

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_token() -> ToolExecutionToken {
    ToolExecutionToken(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed))
}

pub type ConcurrencyPredicate = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// Structural risk classification for a tool (ADR-0016).
///
/// Defaults fail-closed (`read_only: false, mutating: true, elevated: true`) so
/// unannotated or unknown tools never bypass `ReadOnly`, `WorkspaceWrite`, or Plan Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRiskMetadata {
    pub read_only: bool,
    pub mutating: bool,
    pub elevated: bool,
    #[serde(default)]
    pub host_consent_surface: bool,
}

impl Default for ToolRiskMetadata {
    fn default() -> Self {
        Self::fail_closed()
    }
}

impl ToolRiskMetadata {
    pub const fn fail_closed() -> Self {
        Self {
            read_only: false,
            mutating: true,
            elevated: true,
            host_consent_surface: false,
        }
    }

    pub const fn read_only() -> Self {
        Self {
            read_only: true,
            mutating: false,
            elevated: false,
            host_consent_surface: false,
        }
    }

    pub const fn workspace_write() -> Self {
        Self {
            read_only: false,
            mutating: true,
            elevated: false,
            host_consent_surface: false,
        }
    }

    pub const fn elevated() -> Self {
        Self {
            read_only: false,
            mutating: true,
            elevated: true,
            host_consent_surface: false,
        }
    }

    /// Non-mutating, non-elevated session/UI control tool (e.g. `submit_plan`, `todo_write`, `ask_user`).
    pub const fn safe_control() -> Self {
        Self {
            read_only: false,
            mutating: false,
            elevated: false,
            host_consent_surface: false,
        }
    }
}

/// Immutable snapshot of tools declared for one model step (ADR-0016).
#[derive(Clone, Default)]
pub struct ToolStep {
    definitions: BTreeMap<String, ToolDefinition>,
    concurrency_safe: BTreeMap<String, bool>,
    risk: BTreeMap<String, ToolRiskMetadata>,
    concurrency_predicates: BTreeMap<String, ConcurrencyPredicate>,
    tool_presenters: BTreeMap<String, Arc<dyn ToolPresenter>>,
}

impl std::fmt::Debug for ToolStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolStep")
            .field("definitions", &self.definitions)
            .field("concurrency_safe", &self.concurrency_safe)
            .field("risk", &self.risk)
            .field(
                "predicate_tools",
                &self.concurrency_predicates.keys().collect::<Vec<_>>(),
            )
            .field(
                "presenter_tools",
                &self.tool_presenters.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ToolStep {
    pub fn from_definitions(defs: Vec<ToolDefinition>, concurrency_safe_names: &[&str]) -> Self {
        let mut map = BTreeMap::new();
        let mut safe = BTreeMap::new();
        let mut risk = BTreeMap::new();
        for def in defs {
            let is_safe = concurrency_safe_names.contains(&def.name.as_str());
            safe.insert(def.name.clone(), is_safe);
            risk.insert(
                def.name.clone(),
                if is_safe {
                    ToolRiskMetadata::read_only()
                } else {
                    ToolRiskMetadata::fail_closed()
                },
            );
            map.insert(def.name.clone(), def);
        }
        Self {
            definitions: map,
            concurrency_safe: safe,
            risk,
            concurrency_predicates: BTreeMap::new(),
            tool_presenters: BTreeMap::new(),
        }
    }

    pub fn with_risk(mut self, name: impl Into<String>, risk: ToolRiskMetadata) -> Self {
        self.risk.insert(name.into(), risk);
        self
    }

    pub fn with_risk_map(mut self, risk: BTreeMap<String, ToolRiskMetadata>) -> Self {
        self.risk.extend(risk);
        self
    }

    pub fn risk_for(&self, name: &str) -> ToolRiskMetadata {
        self.risk
            .get(name)
            .copied()
            .unwrap_or_else(ToolRiskMetadata::fail_closed)
    }

    /// Attach an argument-aware `is_concurrency_safe(args)` classifier for a tool.
    /// Overrides the static name flag for that tool (ADR-0016).
    pub fn with_concurrency_predicate<F>(mut self, name: impl Into<String>, predicate: F) -> Self
    where
        F: Fn(&Value) -> bool + Send + Sync + 'static,
    {
        self.concurrency_predicates
            .insert(name.into(), Arc::new(predicate));
        self
    }

    /// Attach a tool-owned `ToolPresenter` that takes precedence over global fallbacks.
    pub fn with_presenter(
        mut self,
        name: impl Into<String>,
        presenter: Arc<dyn ToolPresenter>,
    ) -> Self {
        self.tool_presenters.insert(name.into(), presenter);
        self
    }

    pub fn get(&self, name: &str) -> Option<&ToolDefinition> {
        self.definitions.get(name)
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.definitions.values().cloned().collect()
    }

    pub fn presenter_for(&self, name: &str) -> Option<&Arc<dyn ToolPresenter>> {
        self.tool_presenters.get(name)
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.definitions.keys().cloned().collect()
    }

    pub fn is_concurrency_safe(&self, name: &str) -> bool {
        self.concurrency_safe.get(name).copied().unwrap_or(false)
    }

    pub fn is_concurrency_safe_for(&self, name: &str, args: &Value) -> bool {
        if let Some(pred) = self.concurrency_predicates.get(name) {
            return pred(args);
        }
        self.is_concurrency_safe(name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionMode {
    Parallel,
    Exclusive,
}

/// Partition pending tool calls into rolling parallel batches separated by exclusive barriers.
/// Uses argument-aware `is_concurrency_safe_for(name, parsed_args)` when arguments parse as JSON;
/// unparseable arguments default to `Exclusive` (fail-closed).
pub fn partition_tool_batch<'a>(
    calls: &'a [crate::agent::session::ToolCallSpec],
    step: &ToolStep,
) -> Vec<(
    ToolExecutionMode,
    Vec<&'a crate::agent::session::ToolCallSpec>,
)> {
    let mut batches: Vec<(
        ToolExecutionMode,
        Vec<&'a crate::agent::session::ToolCallSpec>,
    )> = Vec::new();
    for call in calls {
        let safe = serde_json::from_str::<Value>(&call.raw_arguments)
            .map(|parsed| step.is_concurrency_safe_for(&call.name, &parsed))
            .unwrap_or(false);
        if safe {
            if let Some((ToolExecutionMode::Parallel, group)) = batches.last_mut() {
                group.push(call);
            } else {
                batches.push((ToolExecutionMode::Parallel, vec![call]));
            }
        } else {
            batches.push((ToolExecutionMode::Exclusive, vec![call]));
        }
    }
    batches
}

#[derive(Debug, Clone)]
pub struct ToolExecutionView {
    pub session_id: String,
    pub call_id: String,
    pub root_call_id: String,
    pub parent_token: Option<ToolExecutionToken>,
    pub token: ToolExecutionToken,
    pub name: String,
    pub risk: ToolRiskMetadata,
    /// Deep-frozen parsed arguments: policy and guards inspect this read-only.
    pub arguments: Arc<Value>,
    /// Cooperative turn cancellation handle propagated into approval, around-middleware, and host.
    pub cancel: Option<LoopCancellation>,
}

/// Borrowed execution context passed to `ToolExecutionPipeline::execute_call_with_context`.
#[derive(Clone, Copy)]
pub struct ToolCallContext<'a> {
    pub session_id: &'a str,
    pub step: &'a ToolStep,
    pub host: &'a dyn ToolHost,
    pub spill: Option<&'a dyn SpillStorePort>,
    pub parent_token: Option<ToolExecutionToken>,
    pub cancel: Option<&'a LoopCancellation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolDecision {
    Allow,
    Deny {
        reason: String,
        code: String,
    },
    Ask {
        reason: String,
    },
    /// Inline response settling an interactive tool (e.g. `ask_user`) directly through
    /// `finalize_success` (spill + presenter + post_policies) without dispatching to `ToolHost`.
    Respond {
        output_json: String,
    },
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolGuardDenial {
    pub reason: String,
    pub code: String,
}

/// Monotonic pre-dispatch guard: returns `Some(denial)` or `None`; never grants permission.
pub trait ToolGuard: Send + Sync {
    fn check(&self, exec: &ToolExecutionView) -> Option<ToolGuardDenial>;
}

#[async_trait]
pub trait PreExecutePolicy: Send + Sync {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision;
}

/// Async around-dispatch middleware (`tools/execute`) wrapping `host.call_with_cancel`.
/// Enables cooperative timeouts, cancellation racing, tracing spans, metrics, and circuit breakers.
pub type ToolExecuteNext<'a> = Box<
    dyn FnOnce() -> futures::future::BoxFuture<'a, crate::ports::CoreResult<ToolResult>>
        + Send
        + 'a,
>;

#[async_trait]
pub trait AroundExecuteMiddleware: Send + Sync {
    async fn around(
        &self,
        exec: &ToolExecutionView,
        next: ToolExecuteNext<'_>,
    ) -> crate::ports::CoreResult<ToolResult>;
}

/// Pluggable post-execution policy (`tools/post-execute`) for redaction,
/// metadata enrichment, or content transforms after execution settles.
#[async_trait]
pub trait PostExecutePolicy: Send + Sync {
    async fn transform(
        &self,
        exec: &ToolExecutionView,
        outcome: ToolPipelineOutcome,
    ) -> ToolPipelineOutcome;
}

/// Host approval seam invoked when a `PreExecutePolicy` returns `PreToolDecision::Ask`.
#[async_trait]
pub trait ApprovalPort: Send + Sync {
    async fn request_approval(&self, exec: &ToolExecutionView, reason: &str) -> PreToolDecision;
}

/// Pure, side-effect-free UI presenter for declarative tool cards (ADR-0018).
pub trait ToolPresenter: Send + Sync {
    fn present_call(&self, _name: &str, _args: &Value) -> Option<ToolCardView> {
        None
    }

    fn present_result(
        &self,
        _name: &str,
        _args: &Value,
        _output_json: &str,
        _is_error: bool,
    ) -> Option<ToolCardView> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "card", rename_all = "snake_case")]
pub enum ToolCardView {
    Generic {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    Diff {
        title: String,
        path: String,
        added_lines: usize,
        removed_lines: usize,
    },
    Terminal {
        title: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    Search {
        title: String,
        query: String,
        hit_count: usize,
    },
    McpApp {
        title: String,
        app_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpillPolicyConfig {
    pub max_inline_bytes: usize,
}

impl Default for SpillPolicyConfig {
    fn default() -> Self {
        Self {
            max_inline_bytes: MAX_INLINE_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPipelineOutcome {
    pub call_id: String,
    pub name: String,
    pub is_error: bool,
    pub content: Vec<ContentBlock>,
    pub error: Option<ToolErrorInfo>,
    pub meta: Option<Value>,
}
