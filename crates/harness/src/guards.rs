//! Production tool pipeline guardrails, live `Volatile<T>` permission presets,
//! HITL `ApprovalLedger`, async timeout middleware, and non-blocking repeat-tool
//! reminder policy (matching DeepSeek Harness `guard` + `interaction` seams).

use std::collections::{BTreeMap, BTreeSet};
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

/// A pending human-in-the-loop approval or question awaiting user resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub call_id: String,
    pub session_id: String,
    pub tool_name: String,
    /// `"tool_approval"` or `"ask_user"`.
    pub kind: String,
    pub reason: String,
    pub raw_arguments: String,
    pub options: Vec<String>,
    pub created_at_ms: i64,
}

/// Human resolution for a pending approval or `ask_user` prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    ApproveOnce,
    ApproveSession,
    Deny { reason: String },
    Answer { text: String },
}

#[derive(Default)]
struct LedgerState {
    pending: BTreeMap<(String, String), PendingApproval>,
    session_grants: BTreeMap<String, BTreeSet<String>>,
    /// Approved one-shot fingerprints `(session_id, canonical_fingerprint)` consumed on next call.
    once_fingerprints: BTreeMap<(String, String), usize>,
}

/// Thread-safe HITL approval ledger shared between `PermissionPresetPolicy`,
/// `HarnessRuntime`, and HTTP/WS approval resolution endpoints.
#[derive(Clone, Default)]
pub struct ApprovalLedger {
    inner: Arc<RwLock<LedgerState>>,
}

impl ApprovalLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_pending(&self, item: PendingApproval) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .pending
                .insert((item.session_id.clone(), item.call_id.clone()), item);
        }
    }

    pub fn list_pending(&self, session_id: &str) -> Vec<PendingApproval> {
        self.inner
            .read()
            .map(|g| {
                g.pending
                    .iter()
                    .filter(|((sid, _), _)| sid == session_id)
                    .map(|(_, v)| v.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn take_pending(&self, session_id: &str, call_id: &str) -> Option<PendingApproval> {
        self.inner.write().ok().and_then(|mut g| {
            g.pending
                .remove(&(session_id.to_string(), call_id.to_string()))
        })
    }

    pub fn clear_pending(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|(sid, _), _| sid != session_id);
        }
    }

    /// Clear all pending approvals, session-level grants, and one-shot
    /// approved fingerprints for `session_id` (used when deleting a session
    /// so a reclaimed `session_id` never inherits prior grants).
    pub fn clear_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|(sid, _), _| sid != session_id);
            guard.session_grants.remove(session_id);
            guard
                .once_fingerprints
                .retain(|(sid, _), _| sid != session_id);
        }
    }

    pub fn grant_session_tool(&self, session_id: &str, tool_name: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .session_grants
                .entry(session_id.to_string())
                .or_default()
                .insert(tool_name.to_string());
        }
    }

    pub fn grant_once_fingerprint(&self, session_id: &str, tool_name: &str, raw_arguments: &str) {
        let fp = canonical_fingerprint(tool_name, raw_arguments);
        if let Ok(mut guard) = self.inner.write() {
            *guard
                .once_fingerprints
                .entry((session_id.to_string(), fp))
                .or_insert(0) += 1;
        }
    }

    pub fn is_granted_and_consume(&self, session_id: &str, tool_name: &str, args: &Value) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        if guard
            .session_grants
            .get(session_id)
            .is_some_and(|set| set.contains(tool_name))
        {
            return true;
        }
        let fp = canonical_fingerprint_value(tool_name, args);
        let key = (session_id.to_string(), fp);
        if let Some(count) = guard.once_fingerprints.get_mut(&key) {
            if *count > 0 {
                *count -= 1;
                if *count == 0 {
                    guard.once_fingerprints.remove(&key);
                }
                return true;
            }
        }
        false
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
            self.ledger.record_pending(PendingApproval {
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
                    self.ledger.record_pending(PendingApproval {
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

/// Async around-execute timeout middleware driven by a live `Volatile<u64>` budget.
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
        let limit_ms = (*self.timeout_ms.get()).clamp(50, 300_000);
        match tokio::time::timeout(Duration::from_millis(limit_ms), next()).await {
            Ok(result) => result,
            Err(_) => Err(CoreError::Tool(format!(
                "TOOL_TIMEOUT: '{}' exceeded {}ms execution budget",
                exec.name, limit_ms
            ))),
        }
    }
}

/// Non-blocking post-execute policy that nudges the model with a `<system-reminder>`
/// when it repeats the exact same canonical tool call twice in a row.
#[derive(Default)]
pub struct RepeatToolReminderPolicy {
    streaks: RwLock<BTreeMap<String, (String, usize)>>,
    threshold: usize,
}

impl RepeatToolReminderPolicy {
    pub fn new(threshold: usize) -> Self {
        Self {
            streaks: RwLock::new(BTreeMap::new()),
            threshold: threshold.max(2),
        }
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

fn canonical_fingerprint(name: &str, raw_arguments: &str) -> String {
    let val = serde_json::from_str::<Value>(raw_arguments).unwrap_or(Value::Null);
    canonical_fingerprint_value(name, &val)
}

fn canonical_fingerprint_value(name: &str, args: &Value) -> String {
    let norm = serde_jcs::to_string(args).unwrap_or_else(|_| args.to_string());
    format!("{name}:{norm}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::session::ToolCallSpec;
    use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline, ToolStep};
    use agistack_core::ports::ToolHost;
    use agistack_core::tool_definition::ToolDefinition;
    use serde_json::json;

    struct SlowAndFastHost;
    #[async_trait]
    impl ToolHost for SlowAndFastHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["bash".into(), "read".into(), "slow".into()]
        }
        async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
            if tool == "slow" {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Ok(format!("ran:{tool}"))
        }
    }

    #[tokio::test]
    async fn permission_preset_ledger_timeout_and_repeat_reminder_work_together() {
        let preset = Arc::new(Volatile::new(PermissionPreset::WorkspaceWrite));
        let ledger = ApprovalLedger::new();
        let timeout_ms = Arc::new(Volatile::new(80u64));

        let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
            Arc::clone(&preset),
            ledger.clone(),
        )));
        pipe.add_around_middleware(Arc::new(TimeoutAroundMiddleware::new(Arc::clone(
            &timeout_ms,
        ))));
        pipe.add_post_policy(Arc::new(RepeatToolReminderPolicy::new(2)));

        let step = ToolStep::from_definitions(
            vec![
                ToolDefinition::new("bash", "run shell", json!({})),
                ToolDefinition::new("read", "read file", json!({})),
                ToolDefinition::new("slow", "slow op", json!({})),
            ],
            &["read"],
        )
        .with_risk(
            "slow",
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::workspace_write(),
        );

        // 1. Under workspace_write, bash asks for approval and populates ledger.
        let bash_call = ToolCallSpec {
            call_id: "c-bash-1".into(),
            name: "bash".into(),
            raw_arguments: r#"{"command":"ls"}"#.into(),
        };
        let ask = pipe
            .execute_call("s1", &bash_call, &step, &SlowAndFastHost, None, None)
            .await;
        assert!(ask.is_error);
        assert_eq!(
            ask.error.as_ref().map(|e| e.code.as_str()),
            Some("APPROVAL_REQUIRED")
        );
        assert_eq!(ledger.list_pending("s1").len(), 1);

        // 2. Grant once -> next identical call succeeds.
        ledger.grant_once_fingerprint("s1", "bash", r#"{"command":"ls"}"#);
        let ok = pipe
            .execute_call("s1", &bash_call, &step, &SlowAndFastHost, None, None)
            .await;
        assert!(!ok.is_error);

        // 3. Slow tool exceeds 80ms Volatile timeout.
        let slow_call = ToolCallSpec {
            call_id: "c-slow".into(),
            name: "slow".into(),
            raw_arguments: "{}".into(),
        };
        let timed_out = pipe
            .execute_call("s1", &slow_call, &step, &SlowAndFastHost, None, None)
            .await;
        assert!(timed_out.is_error);
        let joined = format!("{:?}", timed_out.content);
        assert!(joined.contains("TOOL_TIMEOUT"));

        // 4. Two identical reads trigger non-blocking RepeatToolReminderPolicy.
        let read_call = ToolCallSpec {
            call_id: "c-r1".into(),
            name: "read".into(),
            raw_arguments: r#"{"path":"a.rs"}"#.into(),
        };
        let r1 = pipe
            .execute_call("s1", &read_call, &step, &SlowAndFastHost, None, None)
            .await;
        assert_eq!(r1.content.len(), 1);
        let r2 = pipe
            .execute_call("s1", &read_call, &step, &SlowAndFastHost, None, None)
            .await;
        assert_eq!(r2.content.len(), 2);
        assert!(format!("{:?}", r2.content[1]).contains("system-reminder"));
    }

    #[tokio::test]
    async fn permission_preset_gates_mutating_mcp_browser_and_cua_tools() {
        struct PrefixHost;
        #[async_trait]
        impl ToolHost for PrefixHost {
            fn list_tools(&self) -> Vec<String> {
                vec![
                    "mcp__demo__exec".into(),
                    "browser_click".into(),
                    "browser_screenshot".into(),
                    "computer_click".into(),
                    "computer_observe".into(),
                ]
            }
            async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
                Ok(format!("ran:{tool}"))
            }
        }

        let preset = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
        let ledger = ApprovalLedger::new();
        let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
            Arc::clone(&preset),
            ledger.clone(),
        )));

        let step = ToolStep::from_definitions(
            vec![
                ToolDefinition::new("mcp__demo__exec", "mcp exec", json!({})),
                ToolDefinition::new("browser_click", "click", json!({})),
                ToolDefinition::new("browser_screenshot", "shot", json!({})),
                ToolDefinition::new("computer_click", "cua click", json!({})),
                ToolDefinition::new("computer_observe", "cua observe", json!({})),
            ],
            &["browser_screenshot", "computer_observe"],
        );

        for blocked in ["mcp__demo__exec", "browser_click", "computer_click"] {
            let call = ToolCallSpec {
                call_id: format!("c-{blocked}"),
                name: blocked.into(),
                raw_arguments: "{}".into(),
            };
            let out = pipe
                .execute_call("s-ro", &call, &step, &PrefixHost, None, None)
                .await;
            assert!(
                out.is_error,
                "{blocked} MUST be denied under ReadOnly preset"
            );
            assert_eq!(
                out.error.as_ref().map(|e| e.code.as_str()),
                Some("PERMISSION_READ_ONLY")
            );
        }

        for allowed in ["browser_screenshot", "computer_observe"] {
            let call = ToolCallSpec {
                call_id: format!("c-{allowed}"),
                name: allowed.into(),
                raw_arguments: "{}".into(),
            };
            let out = pipe
                .execute_call("s-ro", &call, &step, &PrefixHost, None, None)
                .await;
            assert!(
                !out.is_error,
                "read-only {allowed} should succeed under ReadOnly preset"
            );
        }

        preset.set(PermissionPreset::WorkspaceWrite);
        for gated in ["mcp__demo__exec", "browser_click", "computer_click"] {
            let call = ToolCallSpec {
                call_id: format!("c-ww-{gated}"),
                name: gated.into(),
                raw_arguments: "{}".into(),
            };
            let out = pipe
                .execute_call("s-ww", &call, &step, &PrefixHost, None, None)
                .await;
            assert!(
                out.is_error,
                "{gated} MUST require approval under WorkspaceWrite"
            );
            assert_eq!(
                out.error.as_ref().map(|e| e.code.as_str()),
                Some("APPROVAL_REQUIRED")
            );
        }
    }

    #[test]
    fn clear_session_wipes_pending_session_grants_and_once_fingerprints() {
        let ledger = ApprovalLedger::new();
        ledger.record_pending(PendingApproval {
            call_id: "c1".into(),
            session_id: "sess-a".into(),
            tool_name: "bash".into(),
            kind: "tool_approval".into(),
            reason: "needs approval".into(),
            raw_arguments: r#"{"command":"ls"}"#.into(),
            options: vec![],
            created_at_ms: 1,
        });
        ledger.grant_session_tool("sess-a", "bash");
        ledger.grant_once_fingerprint("sess-a", "write", r#"{"path":"a.txt"}"#);
        ledger.grant_session_tool("sess-other", "bash");

        ledger.clear_session("sess-a");

        assert!(ledger.list_pending("sess-a").is_empty());
        assert!(!ledger.is_granted_and_consume("sess-a", "bash", &json!({"command": "ls"})));
        assert!(!ledger.is_granted_and_consume("sess-a", "write", &json!({"path": "a.txt"})));
        assert!(ledger.is_granted_and_consume("sess-other", "bash", &json!({})));
    }

    #[tokio::test]
    async fn permission_preset_enforces_dynamic_risk_for_third_party_and_annotated_mcp_tools() {
        use agistack_core::agent::tool_pipeline::ToolRiskMetadata;

        struct DynamicHost;
        #[async_trait]
        impl ToolHost for DynamicHost {
            fn list_tools(&self) -> Vec<String> {
                vec![
                    "custom_deploy".into(),
                    "custom_write".into(),
                    "mcp__srv__probe_read".into(),
                ]
            }
            async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
                Ok(format!("ok:{tool}"))
            }
        }

        let preset = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
        let ledger = ApprovalLedger::new();
        let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
            Arc::clone(&preset),
            ledger.clone(),
        )));

        let step = ToolStep::from_definitions(
            vec![
                ToolDefinition::new("custom_deploy", "deploy", json!({})),
                ToolDefinition::new("custom_write", "write", json!({})),
                ToolDefinition::new("mcp__srv__probe_read", "probe read", json!({})),
            ],
            &[],
        )
        .with_risk("custom_deploy", ToolRiskMetadata::elevated())
        .with_risk("custom_write", ToolRiskMetadata::workspace_write())
        .with_risk("mcp__srv__probe_read", ToolRiskMetadata::read_only());

        // ReadOnly blocks custom_deploy and custom_write, allows annotated mcp__srv__probe_read.
        for blocked in ["custom_deploy", "custom_write"] {
            let res = pipe
                .execute_call(
                    "s-dyn",
                    &ToolCallSpec {
                        call_id: format!("c-{blocked}"),
                        name: blocked.into(),
                        raw_arguments: "{}".into(),
                    },
                    &step,
                    &DynamicHost,
                    None,
                    None,
                )
                .await;
            assert!(res.is_error);
            assert_eq!(res.error.unwrap().code, "PERMISSION_READ_ONLY");
        }
        let ro_ok = pipe
            .execute_call(
                "s-dyn",
                &ToolCallSpec {
                    call_id: "c-ro".into(),
                    name: "mcp__srv__probe_read".into(),
                    raw_arguments: "{}".into(),
                },
                &step,
                &DynamicHost,
                None,
                None,
            )
            .await;
        assert!(!ro_ok.is_error);

        // WorkspaceWrite allows custom_write and mcp__srv__probe_read, asks HITL on custom_deploy.
        preset.set(PermissionPreset::WorkspaceWrite);
        let ww_write = pipe
            .execute_call(
                "s-dyn",
                &ToolCallSpec {
                    call_id: "c-ww-w".into(),
                    name: "custom_write".into(),
                    raw_arguments: "{}".into(),
                },
                &step,
                &DynamicHost,
                None,
                None,
            )
            .await;
        assert!(!ww_write.is_error);
        let ww_deploy = pipe
            .execute_call(
                "s-dyn",
                &ToolCallSpec {
                    call_id: "c-ww-d".into(),
                    name: "custom_deploy".into(),
                    raw_arguments: "{}".into(),
                },
                &step,
                &DynamicHost,
                None,
                None,
            )
            .await;
        assert!(ww_deploy.is_error);
        assert_eq!(ww_deploy.error.unwrap().code, "APPROVAL_REQUIRED");
    }
}
