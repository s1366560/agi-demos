//! Production tool pipeline guardrails, live `Volatile<T>` permission presets,
//! async timeout + cancellation middleware, and cleanable repeat-tool reminder policy.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_core::agent::session::ContentBlock;
use agistack_core::agent::tool_pipeline::{
    AroundExecuteMiddleware, PostExecutePolicy, PreExecutePolicy, PreToolDecision, ToolExecuteNext,
    ToolExecutionView, ToolPipelineOutcome,
};
use agistack_core::ports::{CoreError, CoreResult, ToolResult};
use agistack_runtime::Volatile;
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub use crate::runtime::approval_broker::{
    canonical_fingerprint, canonical_fingerprint_value, ApprovalBroker, ApprovalDecision,
    ApprovalLedger, ApprovalProjectionNotifier, PendingApproval,
};

pub const ASK_USER_TOOL: &str = "ask_user";

/// Live permission tier controlling pre-execution tool gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionPreset {
    ReadOnly,
    WorkspaceWrite,
    #[default]
    FullAccess,
}

impl PermissionPreset {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_only" | "readonly" => Some(Self::ReadOnly),
            "workspace_write" | "workspacewrite" => Some(Self::WorkspaceWrite),
            "full_access" | "fullaccess" => Some(Self::FullAccess),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }
}

/// Live `Volatile<PermissionPreset>` pre-execution policy with HITL ledger integration.
pub struct PermissionPresetPolicy {
    preset: Arc<Volatile<PermissionPreset>>,
    ledger: ApprovalLedger,
}

impl PermissionPresetPolicy {
    pub fn new(preset: Arc<Volatile<PermissionPreset>>, ledger: ApprovalLedger) -> Self {
        Self { preset, ledger }
    }
}

#[async_trait]
impl PreExecutePolicy for PermissionPresetPolicy {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        // `ask_user` always suspends for explicit human response regardless of permission preset.
        if exec.name == ASK_USER_TOOL {
            let question = exec
                .arguments
                .get("question")
                .and_then(Value::as_str)
                .unwrap_or("Input required from user")
                .to_string();
            let options = exec
                .arguments
                .get("options")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            self.ledger.stage_pending(PendingApproval {
                call_id: exec.call_id.clone(),
                session_id: exec.session_id.clone(),
                tool_name: exec.name.clone(),
                kind: "ask_user".into(),
                reason: question.clone(),
                raw_arguments: exec.arguments.to_string(),
                options,
                created_at_ms: Utc::now().timestamp_millis(),
            });
            return PreToolDecision::Ask { reason: question };
        }

        let current = *self.preset.get();
        match current {
            PermissionPreset::FullAccess => PreToolDecision::Allow,
            PermissionPreset::ReadOnly => {
                if exec.risk.mutating || exec.risk.elevated {
                    PreToolDecision::Deny {
                        code: "PERMISSION_READ_ONLY".into(),
                        reason: format!(
                            "tool '{}' is blocked under read_only permission preset",
                            exec.name
                        ),
                    }
                } else {
                    PreToolDecision::Allow
                }
            }
            PermissionPreset::WorkspaceWrite => {
                if exec.risk.elevated {
                    if exec.risk.host_consent_surface {
                        return PreToolDecision::Allow;
                    }
                    if self.ledger.is_granted_and_consume(
                        &exec.session_id,
                        &exec.name,
                        &exec.arguments,
                    ) {
                        return PreToolDecision::Allow;
                    }
                    let reason = format!(
                        "Approval required to run '{}' under workspace_write preset",
                        exec.name
                    );
                    self.ledger.stage_pending(PendingApproval {
                        call_id: exec.call_id.clone(),
                        session_id: exec.session_id.clone(),
                        tool_name: exec.name.clone(),
                        kind: "tool_approval".into(),
                        reason: reason.clone(),
                        raw_arguments: exec.arguments.to_string(),
                        options: vec![
                            "Approve once".into(),
                            "Approve for session".into(),
                            "Deny".into(),
                        ],
                        created_at_ms: Utc::now().timestamp_millis(),
                    });
                    PreToolDecision::Ask { reason }
                } else {
                    PreToolDecision::Allow
                }
            }
        }
    }
}

/// Async around-execute timeout + cooperative cancellation middleware driven by
/// a live `Volatile<u64>` budget and `ToolExecutionView::cancel`.
pub struct TimeoutAroundMiddleware {
    timeout_ms: Arc<Volatile<u64>>,
}

impl TimeoutAroundMiddleware {
    pub fn new(timeout_ms: Arc<Volatile<u64>>) -> Self {
        Self { timeout_ms }
    }
}

#[async_trait]
impl AroundExecuteMiddleware for TimeoutAroundMiddleware {
    async fn around(
        &self,
        exec: &ToolExecutionView,
        next: ToolExecuteNext<'_>,
    ) -> CoreResult<ToolResult> {
        let configured = *self.timeout_ms.get();
        let is_long_running_tool = matches!(
            exec.name.as_str(),
            "spawn_subagent"
                | "wait_subagent"
                | "bash"
                | "run_command"
                | "exec"
                | "run_code"
                | "workflow_run"
        );
        // Preserve explicit short test timeouts (< 5s), while allowing production
        // long-running orchestration/shell tools to run up to 30 minutes instead of
        // being killed at the 30s/300s short-tool ceiling.
        let limit_ms = if is_long_running_tool && configured >= 5_000 {
            configured.clamp(600_000, 1_800_000)
        } else {
            configured.clamp(50, 300_000)
        };
        let token = CancellationToken::new();
        let _guard = exec.cancel.as_ref().map(|c| {
            let t = token.clone();
            c.on_cancel_guard(move || t.cancel())
        });
        if token.is_cancelled() {
            return Err(CoreError::Cancelled(format!(
                "TOOL_CANCELLED: '{}' cancelled before execution",
                exec.name
            )));
        }
        tokio::select! {
            biased;
            _ = token.cancelled() => Err(CoreError::Cancelled(format!(
                "TOOL_CANCELLED: '{}' cancelled while executing",
                exec.name
            ))),
            res = tokio::time::timeout(Duration::from_millis(limit_ms), next()) => {
                match res {
                    Ok(result) => result,
                    Err(_) => Err(CoreError::ToolTimeout(format!(
                        "'{}' exceeded {}ms execution budget",
                        exec.name, limit_ms
                    ))),
                }
            }
        }
    }
}

/// Non-blocking post-execute policy that nudges the model with a `<system-reminder>`
/// when it repeats the exact same canonical tool call consecutively.
#[derive(Clone)]
pub struct RepeatToolReminderPolicy {
    streaks: Arc<RwLock<BTreeMap<String, (String, usize)>>>,
    threshold: usize,
}

impl Default for RepeatToolReminderPolicy {
    fn default() -> Self {
        Self::new(2)
    }
}

impl RepeatToolReminderPolicy {
    pub fn new(threshold: usize) -> Self {
        Self {
            streaks: Arc::new(RwLock::new(BTreeMap::new())),
            threshold: threshold.max(2),
        }
    }

    pub fn clear_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.streaks.write() {
            guard.remove(session_id);
        }
    }

    pub fn tracked_sessions_len(&self) -> usize {
        self.streaks.read().map(|g| g.len()).unwrap_or(0)
    }
}

#[async_trait]
impl PostExecutePolicy for RepeatToolReminderPolicy {
    async fn transform(
        &self,
        exec: &ToolExecutionView,
        mut outcome: ToolPipelineOutcome,
    ) -> ToolPipelineOutcome {
        let fp = canonical_fingerprint_value(&exec.name, &exec.arguments);
        let streak = if let Ok(mut guard) = self.streaks.write() {
            let entry = guard
                .entry(exec.session_id.clone())
                .or_insert_with(|| (String::new(), 0));
            if entry.0 == fp {
                entry.1 += 1;
            } else {
                entry.0 = fp;
                entry.1 = 1;
            }
            entry.1
        } else {
            1
        };

        if streak >= self.threshold {
            outcome.content.push(ContentBlock::Text {
                text: format!(
                    "<system-reminder>You invoked '{}' with identical arguments {} times consecutively. Re-examine the previous output or try a different action.</system-reminder>",
                    exec.name, streak
                ),
            });
        }
        outcome
    }
}

#[cfg(test)]
#[path = "guards_tests.rs"]
mod tests;
