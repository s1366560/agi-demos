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

pub type ConcurrencyPredicate = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// Immutable snapshot of tools declared for one model step (ADR-0016).
#[derive(Clone, Default)]
pub struct ToolStep {
    definitions: BTreeMap<String, ToolDefinition>,
    concurrency_safe: BTreeMap<String, bool>,
    concurrency_predicates: BTreeMap<String, ConcurrencyPredicate>,
    tool_presenters: BTreeMap<String, Arc<dyn ToolPresenter>>,
}

impl std::fmt::Debug for ToolStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolStep")
            .field("definitions", &self.definitions)
            .field("concurrency_safe", &self.concurrency_safe)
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
            concurrency_predicates: BTreeMap::new(),
            tool_presenters: BTreeMap::new(),
        }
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
    calls: &'a [ToolCallSpec],
    step: &ToolStep,
) -> Vec<(ToolExecutionMode, Vec<&'a ToolCallSpec>)> {
    let mut batches: Vec<(ToolExecutionMode, Vec<&'a ToolCallSpec>)> = Vec::new();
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

/// Async around-dispatch middleware (`tools/execute`) wrapping `host.call_with_content`.
/// Enables cooperative timeouts, tracing spans, metrics, and circuit breakers.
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

#[derive(Clone)]
pub struct ToolExecutionPipeline {
    pre_policies: Vec<Arc<dyn PreExecutePolicy>>,
    guards: Vec<Arc<dyn ToolGuard>>,
    around_middlewares: Vec<Arc<dyn AroundExecuteMiddleware>>,
    post_policies: Vec<Arc<dyn PostExecutePolicy>>,
    presenters: Vec<Arc<dyn ToolPresenter>>,
    approval: Option<Arc<dyn ApprovalPort>>,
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
            around_middlewares: Vec::new(),
            post_policies: Vec::new(),
            presenters: Vec::new(),
            approval: None,
            spill_config,
        }
    }

    pub fn add_pre_policy(&mut self, policy: Arc<dyn PreExecutePolicy>) {
        self.pre_policies.push(policy);
    }

    pub fn add_guard(&mut self, guard: Arc<dyn ToolGuard>) {
        self.guards.push(guard);
    }

    pub fn add_around_middleware(&mut self, middleware: Arc<dyn AroundExecuteMiddleware>) {
        self.around_middlewares.push(middleware);
    }

    pub fn add_post_policy(&mut self, policy: Arc<dyn PostExecutePolicy>) {
        self.post_policies.push(policy);
    }

    pub fn add_presenter(&mut self, presenter: Arc<dyn ToolPresenter>) {
        self.presenters.push(presenter);
    }

    pub fn set_approval_port(&mut self, approval: Arc<dyn ApprovalPort>) {
        self.approval = Some(approval);
    }

    pub fn present_pending_call(&self, name: &str, args: &Value) -> ToolCardView {
        self.present_pending_call_for_step(None, name, args)
    }

    pub fn present_pending_call_for_step(
        &self,
        step: Option<&ToolStep>,
        name: &str,
        args: &Value,
    ) -> ToolCardView {
        if let Some(p) = step.and_then(|s| s.presenter_for(name)) {
            if let Some(view) = p.present_call(name, args) {
                return view;
            }
        }
        for presenter in &self.presenters {
            if let Some(view) = presenter.present_call(name, args) {
                return view;
            }
        }
        ToolCardView::Generic {
            title: name.to_string(),
            summary: None,
        }
    }

    fn present_result_view(
        &self,
        step: &ToolStep,
        name: &str,
        args: &Value,
        output: &str,
        is_error: bool,
    ) -> Option<ToolCardView> {
        if let Some(p) = step.presenter_for(name) {
            if let Some(view) = p.present_result(name, args, output, is_error) {
                return Some(view);
            }
        }
        self.presenters
            .iter()
            .find_map(|p| p.present_result(name, args, output, is_error))
    }

    fn dispatch_with_middlewares<'a>(
        &'a self,
        index: usize,
        view: &'a ToolExecutionView,
        host: &'a dyn ToolHost,
        raw_args_str: &'a str,
    ) -> futures::future::BoxFuture<'a, crate::ports::CoreResult<ToolResult>> {
        Box::pin(async move {
            if index >= self.around_middlewares.len() {
                return host.call_with_content(&view.name, raw_args_str).await;
            }
            let mw = Arc::clone(&self.around_middlewares[index]);
            let next: ToolExecuteNext<'_> = Box::new(move || {
                self.dispatch_with_middlewares(index + 1, view, host, raw_args_str)
            });
            mw.around(view, next).await
        })
    }

    async fn settle_outcome(
        &self,
        view: &ToolExecutionView,
        step: &ToolStep,
        mut outcome: ToolPipelineOutcome,
        presentation_text: &str,
    ) -> ToolPipelineOutcome {
        if outcome.meta.is_none() {
            if let Some(card) = self.present_result_view(
                step,
                &view.name,
                &view.arguments,
                presentation_text,
                outcome.is_error,
            ) {
                outcome.meta = serde_json::to_value(card).ok();
            }
        }
        for post in &self.post_policies {
            outcome = post.transform(view, outcome).await;
        }
        outcome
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
        let parsed: Value = match serde_json::from_str(&call.raw_arguments) {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("invalid JSON tool arguments: {e}");
                let view = ToolExecutionView {
                    session_id: session_id.to_string(),
                    call_id: call.call_id.clone(),
                    root_call_id: call.call_id.clone(),
                    parent_token,
                    token: next_token(),
                    name: call.name.clone(),
                    arguments: Arc::new(Value::Null),
                };
                let outcome = self.err_outcome(call, "ToolArgsError", "INVALID_ARGS", msg.clone());
                return self.settle_outcome(&view, step, outcome, &msg).await;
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

        if step.get(&call.name).is_none() {
            let msg = format!("unknown or undeclared tool for this step: {}", call.name);
            let outcome = self.err_outcome(call, "UnknownTool", "UNKNOWN_TOOL", msg.clone());
            return self.settle_outcome(&view, step, outcome, &msg).await;
        }

        for policy in &self.pre_policies {
            let decision = match policy.evaluate(&view).await {
                PreToolDecision::Ask { reason } => match &self.approval {
                    Some(port) => port.request_approval(&view, &reason).await,
                    None => PreToolDecision::Ask { reason },
                },
                other => other,
            };
            match decision {
                PreToolDecision::Allow => {}
                PreToolDecision::Deny { reason, code } => {
                    let outcome = self.err_outcome(call, "PolicyError", &code, reason.clone());
                    return self.settle_outcome(&view, step, outcome, &reason).await;
                }
                PreToolDecision::Ask { reason } => {
                    let outcome = self.err_outcome(
                        call,
                        "ApprovalError",
                        "APPROVAL_REQUIRED",
                        reason.clone(),
                    );
                    return self.settle_outcome(&view, step, outcome, &reason).await;
                }
                PreToolDecision::Cancel => {
                    let msg = "tool execution cancelled before dispatch".to_string();
                    let outcome = self.err_outcome(
                        call,
                        "AbortError",
                        "ABORTED_BEFORE_DISPATCH",
                        msg.clone(),
                    );
                    return self.settle_outcome(&view, step, outcome, &msg).await;
                }
            }
        }

        for guard in &self.guards {
            if let Some(denial) = guard.check(&view) {
                let outcome =
                    self.err_outcome(call, "GuardError", &denial.code, denial.reason.clone());
                return self
                    .settle_outcome(&view, step, outcome, &denial.reason)
                    .await;
            }
        }

        let raw_args_str = view.arguments.to_string();
        let (outcome, present_text) = match self
            .dispatch_with_middlewares(0, &view, host, &raw_args_str)
            .await
        {
            Ok(result) => {
                let text_copy = result.output_json.clone();
                let out = self
                    .finalize_success(session_id, call, step, &view.arguments, result, spill)
                    .await;
                (out, text_copy)
            }
            Err(err) => {
                let err_text = err.to_string();
                let out = self.err_outcome(call, "ToolError", "EXECUTION_FAILED", err_text.clone());
                (out, err_text)
            }
        };

        self.settle_outcome(&view, step, outcome, &present_text)
            .await
    }

    async fn finalize_success(
        &self,
        session_id: &str,
        call: &ToolCallSpec,
        step: &ToolStep,
        parsed_args: &Value,
        result: ToolResult,
        spill: Option<&dyn SpillStorePort>,
    ) -> ToolPipelineOutcome {
        let mut content = if let Some(spill_store) = spill {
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
                Ok(ToolText::Inline(text)) => vec![ContentBlock::Text { text }],
                Err(_) => {
                    // Fail-safe truncation: never leak unbounded raw bytes if spill storage fails.
                    let max_bytes = self.spill_config.max_inline_bytes.max(128);
                    let mut end = result.output_json.len().min(max_bytes);
                    while end > 0 && !result.output_json.is_char_boundary(end) {
                        end -= 1;
                    }
                    let omitted = result.output_json.len().saturating_sub(end);
                    let preview = format!(
                        "{}\n[spill unavailable; {} bytes truncated]",
                        &result.output_json[..end],
                        omitted
                    );
                    vec![ContentBlock::Text { text: preview }]
                }
            }
        } else {
            vec![ContentBlock::Text {
                text: result.output_json.clone(),
            }]
        };

        // Preserve non-text media attachments returned by vision/browser/CUA tools.
        for media in result.media {
            content.push(ContentBlock::ImageRef {
                media_id: media.artifact_path,
                mime_type: media.mime_type,
                offloaded: false,
            });
        }

        let card = self
            .present_result_view(step, &call.name, parsed_args, &result.output_json, false)
            .unwrap_or_else(|| ToolCardView::Generic {
                title: call.name.clone(),
                summary: Some(format!("{} bytes", result.output_json.len())),
            });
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
