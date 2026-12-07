//! Frozen-argument ToolExecutionPipeline, monotonic ToolGuard, ToolStep, and
//! declarative ToolCallView / ToolResultView cards (ADR-0016, ADR-0018).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::session::{ContentBlock, ToolCallSpec, ToolErrorInfo};
use crate::agent::spill::{spill_if_needed, SpillStorePort, ToolText, MAX_INLINE_BYTES};
use crate::ports::{CoreError, ToolHost, ToolResult};
use crate::tool_definition::ToolDefinition;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolExecutionToken(pub u64);

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_token() -> ToolExecutionToken {
    ToolExecutionToken(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed))
}

/// Immutable snapshot of tools declared for one model step (ADR-0016).
#[derive(Debug, Clone, Default)]
pub struct ToolStep {
    definitions: BTreeMap<String, ToolDefinition>,
    concurrency_safe: BTreeMap<String, bool>,
}

impl ToolStep {
    pub fn from_definitions(defs: Vec<ToolDefinition>, concurrency_safe_names: &[&str]) -> Self {
        let mut map = BTreeMap::new();
        let mut safe = BTreeMap::new();
        for def in defs {
            safe.insert(
                def.name.clone(),
                concurrency_safe_names.contains(&def.name.as_str()),
            );
            map.insert(def.name.clone(), def);
        }
        Self {
            definitions: map,
            concurrency_safe: safe,
        }
    }

    pub fn get(&self, name: &str) -> Option<&ToolDefinition> {
        self.definitions.get(name)
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.definitions.keys().cloned().collect()
    }

    pub fn is_concurrency_safe(&self, name: &str) -> bool {
        self.concurrency_safe.get(name).copied().unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionMode {
    Parallel,
    Exclusive,
}

/// Partition pending tool calls into rolling parallel batches separated by exclusive barriers.
pub fn partition_tool_batch<'a>(
    calls: &'a [ToolCallSpec],
    step: &ToolStep,
) -> Vec<(ToolExecutionMode, Vec<&'a ToolCallSpec>)> {
    let mut batches: Vec<(ToolExecutionMode, Vec<&'a ToolCallSpec>)> = Vec::new();
    for call in calls {
        if step.is_concurrency_safe(&call.name) {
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
    /// Deep-frozen parsed arguments: policy and guards inspect this read-only.
    pub arguments: Arc<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolDecision {
    Allow,
    Deny { reason: String, code: String },
    Ask { reason: String },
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

pub struct ToolExecutionPipeline {
    pre_policies: Vec<Arc<dyn PreExecutePolicy>>,
    guards: Vec<Arc<dyn ToolGuard>>,
    spill_config: SpillPolicyConfig,
}

impl Default for ToolExecutionPipeline {
    fn default() -> Self {
        Self::new(SpillPolicyConfig::default())
    }
}

impl ToolExecutionPipeline {
    pub fn new(spill_config: SpillPolicyConfig) -> Self {
        Self {
            pre_policies: Vec::new(),
            guards: Vec::new(),
            spill_config,
        }
    }

    pub fn add_pre_policy(&mut self, policy: Arc<dyn PreExecutePolicy>) {
        self.pre_policies.push(policy);
    }

    pub fn add_guard(&mut self, guard: Arc<dyn ToolGuard>) {
        self.guards.push(guard);
    }

    pub async fn execute_call(
        &self,
        session_id: &str,
        call: &ToolCallSpec,
        step: &ToolStep,
        host: &dyn ToolHost,
        spill: Option<&dyn SpillStorePort>,
        parent_token: Option<ToolExecutionToken>,
    ) -> ToolPipelineOutcome {
        if step.get(&call.name).is_none() {
            return self.err_outcome(
                call,
                "UnknownTool",
                "UNKNOWN_TOOL",
                format!("unknown or undeclared tool for this step: {}", call.name),
            );
        }

        let parsed: Value = match serde_json::from_str(&call.raw_arguments) {
            Ok(v) => v,
            Err(e) => {
                return self.err_outcome(
                    call,
                    "ToolArgsError",
                    "INVALID_ARGS",
                    format!("invalid JSON tool arguments: {e}"),
                );
            }
        };

        let view = ToolExecutionView {
            session_id: session_id.to_string(),
            call_id: call.call_id.clone(),
            root_call_id: call.call_id.clone(),
            parent_token,
            token: next_token(),
            name: call.name.clone(),
            arguments: Arc::new(parsed),
        };

        for policy in &self.pre_policies {
            match policy.evaluate(&view).await {
                PreToolDecision::Allow => {}
                PreToolDecision::Deny { reason, code } => {
                    return self.err_outcome(call, "PolicyError", &code, reason);
                }
                PreToolDecision::Ask { reason } => {
                    return self.err_outcome(call, "ApprovalError", "APPROVAL_REQUIRED", reason);
                }
                PreToolDecision::Cancel => {
                    return self.err_outcome(
                        call,
                        "AbortError",
                        "ABORTED_BEFORE_DISPATCH",
                        "tool execution cancelled before dispatch".to_string(),
                    );
                }
            }
        }

        for guard in &self.guards {
            if let Some(denial) = guard.check(&view) {
                return self.err_outcome(call, "GuardError", &denial.code, denial.reason);
            }
        }

        let raw_args_str = view.arguments.to_string();
        match host.call_with_content(&call.name, &raw_args_str).await {
            Ok(result) => self.finalize_success(session_id, call, result, spill).await,
            Err(err) => self.err_outcome(call, "ToolError", "EXECUTION_FAILED", err.to_string()),
        }
    }

    async fn finalize_success(
        &self,
        session_id: &str,
        call: &ToolCallSpec,
        result: ToolResult,
        spill: Option<&dyn SpillStorePort>,
    ) -> ToolPipelineOutcome {
        let content = if let Some(spill_store) = spill {
            let spill_id = format!("spill-{}", call.call_id);
            match spill_if_needed(
                spill_store,
                session_id,
                &spill_id,
                &result.output_json,
                self.spill_config.max_inline_bytes,
            )
            .await
            {
                Ok(ToolText::Spilled {
                    spill_id,
                    total_bytes,
                    head,
                    tail,
                    omitted_bytes,
                }) => {
                    let preview = format!("{head}\n… [{omitted_bytes} bytes omitted] …\n{tail}");
                    vec![ContentBlock::SpillPreview {
                        spill_id,
                        preview,
                        total_lines: result.output_json.lines().count(),
                        total_bytes,
                    }]
                }
                _ => vec![ContentBlock::Text {
                    text: result.output_json.clone(),
                }],
            }
        } else {
            vec![ContentBlock::Text {
                text: result.output_json.clone(),
            }]
        };

        let card = ToolCardView::Generic {
            title: call.name.clone(),
            summary: Some(format!("{} bytes", result.output_json.len())),
        };
        let meta = serde_json::to_value(card).ok();

        ToolPipelineOutcome {
            call_id: call.call_id.clone(),
            name: call.name.clone(),
            is_error: false,
            content,
            error: None,
            meta,
        }
    }

    fn err_outcome(
        &self,
        call: &ToolCallSpec,
        name: &str,
        code: &str,
        message: String,
    ) -> ToolPipelineOutcome {
        ToolPipelineOutcome {
            call_id: call.call_id.clone(),
            name: call.name.clone(),
            is_error: true,
            content: vec![ContentBlock::Text {
                text: message.clone(),
            }],
            error: Some(ToolErrorInfo {
                name: name.to_string(),
                code: code.to_string(),
                reason: Some(message),
            }),
            meta: None,
        }
    }
}

pub fn serialize_core_error(err: &CoreError) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::CoreResult;

    struct DenyDeleteGuard;
    impl ToolGuard for DenyDeleteGuard {
        fn check(&self, exec: &ToolExecutionView) -> Option<ToolGuardDenial> {
            (exec.name == "delete_file").then(|| ToolGuardDenial {
                reason: "destructive delete blocked by guard".into(),
                code: "GUARD_DENIED".into(),
            })
        }
    }

    struct AllowAllPolicy;
    #[async_trait]
    impl PreExecutePolicy for AllowAllPolicy {
        async fn evaluate(&self, _exec: &ToolExecutionView) -> PreToolDecision {
            PreToolDecision::Allow
        }
    }

    struct EchoHost;
    #[async_trait]
    impl ToolHost for EchoHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["read".into(), "write".into()]
        }
        async fn call(&self, _tool: &str, input_json: &str) -> CoreResult<String> {
            Ok(input_json.to_string())
        }
    }

    #[test]
    fn monotonic_guard_denies_even_when_policy_allows_and_partitions_batches() {
        let step = ToolStep::from_definitions(
            vec![
                ToolDefinition::new("read", "read", serde_json::json!({})),
                ToolDefinition::new("grep", "grep", serde_json::json!({})),
                ToolDefinition::new("delete_file", "del", serde_json::json!({})),
            ],
            &["read", "grep"],
        );
        let calls = vec![
            ToolCallSpec {
                call_id: "c1".into(),
                name: "read".into(),
                raw_arguments: "{}".into(),
            },
            ToolCallSpec {
                call_id: "c2".into(),
                name: "grep".into(),
                raw_arguments: "{}".into(),
            },
            ToolCallSpec {
                call_id: "c3".into(),
                name: "delete_file".into(),
                raw_arguments: "{}".into(),
            },
        ];
        let batches = partition_tool_batch(&calls, &step);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].0, ToolExecutionMode::Parallel);
        assert_eq!(batches[0].1.len(), 2);
        assert_eq!(batches[1].0, ToolExecutionMode::Exclusive);

        let mut pipe = ToolExecutionPipeline::default();
        pipe.add_pre_policy(Arc::new(AllowAllPolicy));
        pipe.add_guard(Arc::new(DenyDeleteGuard));

        let res = futures::executor::block_on(
            pipe.execute_call("s1", &calls[2], &step, &EchoHost, None, None),
        );
        assert!(res.is_error);
        assert_eq!(res.error.unwrap().code, "GUARD_DENIED");
    }
}
