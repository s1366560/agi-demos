//! Frozen-argument ToolExecutionPipeline, monotonic ToolGuard, ToolStep, and
//! declarative ToolCallView / ToolResultView cards (ADR-0016, ADR-0018).

mod policy;
mod types;

pub use policy::ToolPolicyDecision;

pub use types::{
    partition_tool_batch, ApprovalPort, AroundExecuteMiddleware, ConcurrencyPredicate,
    PostExecutePolicy, PreExecutePolicy, PreToolDecision, SpillPolicyConfig, ToolCallContext,
    ToolCardView, ToolExecuteNext, ToolExecutionMode, ToolExecutionToken, ToolExecutionView,
    ToolGuard, ToolGuardDenial, ToolPipelineOutcome, ToolPresenter, ToolRiskMetadata, ToolStep,
};

use std::sync::Arc;

use serde_json::Value;

use crate::agent::loop_driver::LoopCancellation;
use crate::agent::session::{ContentBlock, ToolCallSpec, ToolEffect, ToolErrorInfo};
use crate::agent::spill::{spill_if_needed, SpillStorePort, ToolText};
use crate::ports::{CoreError, ToolHost, ToolResult};

use types::next_token;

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
                return host
                    .call_with_cancel(
                        &view.call_id,
                        &view.name,
                        raw_args_str,
                        view.cancel.as_ref(),
                    )
                    .await;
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
        let failure = outcome.error.clone();
        for post in &self.post_policies {
            outcome = post.transform(view, outcome).await;
        }
        outcome.call_id.clone_from(&view.call_id);
        outcome.name.clone_from(&view.name);
        // Post policies can redact output and presentation but cannot promote
        // a failure to success or remove evidence of a possible side effect.
        if let Some(original) = failure {
            outcome.is_error = true;
            let error = outcome.error.get_or_insert_with(|| original.clone());
            error.effect = original.effect;
            error.code = original.code;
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
        self.execute_call_with_context(
            ToolCallContext {
                session_id,
                step,
                host,
                spill,
                parent_token,
                cancel: None,
            },
            call,
        )
        .await
    }

    pub async fn execute_call_with_context(
        &self,
        ctx: ToolCallContext<'_>,
        call: &ToolCallSpec,
    ) -> ToolPipelineOutcome {
        self.execute_with_recovery(ctx, call, None).await
    }

    pub(crate) async fn execute_with_recovery(
        &self,
        ctx: ToolCallContext<'_>,
        call: &ToolCallSpec,
        blocked: Option<&'static str>,
    ) -> ToolPipelineOutcome {
        self.execute_or_settle(ctx, call, blocked, None, None).await
    }

    pub(crate) async fn execute_or_settle(
        &self,
        ctx: ToolCallContext<'_>,
        call: &ToolCallSpec,
        blocked: Option<&'static str>,
        verified: Option<String>,
        dispatch: Option<crate::agent::loop_driver::effects::EffectDispatch<'_>>,
    ) -> ToolPipelineOutcome {
        let risk = ctx.step.risk_for(&call.name);
        let parsed = serde_json::from_str(&call.raw_arguments);
        let parse_error = parsed
            .as_ref()
            .err()
            .map(|e| format!("invalid JSON tool arguments: {e}"));
        let view = ToolExecutionView {
            session_id: ctx.session_id.to_string(),
            call_id: call.call_id.clone(),
            root_call_id: call.call_id.clone(),
            parent_token: ctx.parent_token,
            token: next_token(),
            name: call.name.clone(),
            risk,
            arguments: Arc::new(parsed.unwrap_or(Value::Null)),
            cancel: ctx.cancel.cloned(),
        };

        if let Some(text) = verified {
            let outcome = ToolPipelineOutcome {
                call_id: call.call_id.clone(),
                name: call.name.clone(),
                is_error: false,
                content: vec![ContentBlock::Text { text: text.clone() }],
                error: None,
                meta: None,
            };
            return self.settle_outcome(&view, ctx.step, outcome, &text).await;
        }

        if let Some(code) = blocked {
            let reason = match code {
                "TOOL_CALL_INTERRUPTED" => {
                    "Previous call was interrupted. Verify the result before repeating."
                }
                "TOOL_ALREADY_COMPLETED" => "This action succeeded before resumption. Use the original result and continue without repeating it.",
                "TOOL_PROVIDER_CHANGED" => "The original tool provider cannot be verified. No action was taken.",
                "TOOL_CANCELLED" => "Tool execution cancelled before dispatch.",
                "TOOL_BATCH_SKIPPED" => "Tool batch stopped before dispatch.",
                _ => "Previous tool outcome is unknown. Check its result before repeating.",
            };
            let mut out = self.err_outcome(call, "ToolCallRecovery", code, reason.into());
            if code == "TOOL_CALL_INTERRUPTED" {
                if let Some(err) = out.error.as_mut() {
                    err.effect = Some(ToolEffect::Unknown);
                }
            }
            return self.settle_outcome(&view, ctx.step, out, reason).await;
        }

        if let Some(msg) = parse_error {
            let outcome = self.err_outcome(call, "ToolArgsError", "INVALID_ARGS", msg.clone());
            return self.settle_outcome(&view, ctx.step, outcome, &msg).await;
        }
        if ctx.step.get(&call.name).is_none() {
            let msg = format!("unknown or undeclared tool for this step: {}", call.name);
            let outcome = self.err_outcome(call, "UnknownTool", "UNKNOWN_TOOL", msg.clone());
            return self.settle_outcome(&view, ctx.step, outcome, &msg).await;
        }

        if ctx.cancel.is_some_and(LoopCancellation::is_cancelled) {
            let msg = "tool execution cancelled by user".to_string();
            let outcome = self.err_outcome(call, "AbortError", "TOOL_CANCELLED", msg.clone());
            return self.settle_outcome(&view, ctx.step, outcome, &msg).await;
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
                    return self.settle_outcome(&view, ctx.step, outcome, &reason).await;
                }
                PreToolDecision::Ask { reason } => {
                    let outcome = self.err_outcome(
                        call,
                        "ApprovalError",
                        "APPROVAL_REQUIRED",
                        reason.clone(),
                    );
                    return self.settle_outcome(&view, ctx.step, outcome, &reason).await;
                }
                PreToolDecision::Respond { output_json } => {
                    let text_copy = output_json.clone();
                    let out = self
                        .finalize_success(
                            ctx.session_id,
                            call,
                            ctx.step,
                            &view.arguments,
                            ToolResult::text(output_json),
                            ctx.spill,
                        )
                        .await;
                    return self.settle_outcome(&view, ctx.step, out, &text_copy).await;
                }
                PreToolDecision::Cancel => {
                    let msg = "tool execution cancelled before dispatch".to_string();
                    let outcome = self.err_outcome(
                        call,
                        "AbortError",
                        "ABORTED_BEFORE_DISPATCH",
                        msg.clone(),
                    );
                    return self.settle_outcome(&view, ctx.step, outcome, &msg).await;
                }
            }
        }

        for guard in &self.guards {
            if let Some(denial) = guard.check(&view) {
                let outcome =
                    self.err_outcome(call, "GuardError", &denial.code, denial.reason.clone());
                return self
                    .settle_outcome(&view, ctx.step, outcome, &denial.reason)
                    .await;
            }
        }

        if ctx.cancel.is_some_and(LoopCancellation::is_cancelled) {
            let msg = "tool execution cancelled by user".to_string();
            let outcome = self.err_outcome(call, "AbortError", "TOOL_CANCELLED", msg.clone());
            return self.settle_outcome(&view, ctx.step, outcome, &msg).await;
        }

        let verified_read =
            risk == ToolRiskMetadata::read_only() && ctx.host.guarantees_read_only(&call.name);
        let read_provider = verified_read.then(|| ctx.host.dispatch_provider(&call.name));
        let raw_args_str = view.arguments.to_string();
        let work = self.dispatch_with_middlewares(0, &view, ctx.host, &raw_args_str);
        let mut result = match dispatch {
            Some(dispatch) => dispatch.run(&ctx, call, work).await,
            None => work.await,
        };
        // Remote annotations and timeout strings do not authorize re-dispatch.
        // The invocation remains under the same cancellation and provider fences.
        if verified_read && matches!(result, Err(CoreError::ToolTimeout(_))) {
            let message = "Read timed out before completion";
            let failure = self.err_outcome(call, "ToolError", "TOOL_TIMEOUT", message.into());
            let settled = self.settle_outcome(&view, ctx.step, failure, message).await;
            if ctx.cancel.is_some_and(LoopCancellation::is_cancelled)
                || !ctx.host.guarantees_read_only(&call.name)
                || read_provider.as_ref().is_none_or(|provider| {
                    provider.is_empty() || *provider != ctx.host.dispatch_provider(&call.name)
                })
            {
                return settled;
            }
            for guard in &self.guards {
                if let Some(denial) = guard.check(&view) {
                    let denied =
                        self.err_outcome(call, "GuardError", &denial.code, denial.reason.clone());
                    return self
                        .settle_outcome(&view, ctx.step, denied, &denial.reason)
                        .await;
                }
            }
            result = self
                .dispatch_with_middlewares(0, &view, ctx.host, &raw_args_str)
                .await;
        }
        let (outcome, present_text) = match result {
            Ok(result) => {
                let text_copy = result.output_json.clone();
                let out = self
                    .finalize_success(
                        ctx.session_id,
                        call,
                        ctx.step,
                        &view.arguments,
                        result,
                        ctx.spill,
                    )
                    .await;
                (out, text_copy)
            }
            Err(err) => {
                let err_text = err.to_string();
                let (err_name, code) = if err.is_cancelled() {
                    ("AbortError", "TOOL_CANCELLED")
                } else {
                    (
                        "ToolError",
                        extract_structured_tool_error_code(&err_text).unwrap_or("EXECUTION_FAILED"),
                    )
                };
                let mut out = self.err_outcome(call, err_name, code, err_text.clone());
                if !verified_read && !matches!(err, CoreError::ToolRejected(_)) {
                    if let Some(e) = out.error.as_mut() {
                        e.effect = Some(ToolEffect::Unknown);
                    }
                }
                (out, err_text)
            }
        };

        self.settle_outcome(&view, ctx.step, outcome, &present_text)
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
                effect: Some(ToolEffect::None),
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

pub(crate) fn extract_structured_tool_error_code(err_text: &str) -> Option<&'static str> {
    let mut trimmed = err_text.trim();
    loop {
        if let Some(rest) = trimmed.strip_prefix("tool error:") {
            trimmed = rest.trim();
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("runtime error:") {
            trimmed = rest.trim();
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("cancelled:") {
            trimmed = rest.trim();
            continue;
        }
        break;
    }
    let prefix = trimmed.split(':').next()?.trim();
    match prefix {
        "FS_NOT_OBSERVED" => Some("FS_NOT_OBSERVED"),
        "FS_STALE_VERSION" => Some("FS_STALE_VERSION"),
        "FS_NOT_FOUND" => Some("FS_NOT_FOUND"),
        "FS_ALREADY_EXISTS" => Some("FS_ALREADY_EXISTS"),
        "FS_PERMISSION_DENIED" => Some("FS_PERMISSION_DENIED"),
        "FS_PATH_ESCAPE" => Some("FS_PATH_ESCAPE"),
        "FS_EDIT_NOT_FOUND" => Some("FS_EDIT_NOT_FOUND"),
        "FS_AMBIGUOUS_EDIT" => Some("FS_AMBIGUOUS_EDIT"),
        "FS_PATCH_MISMATCH" => Some("FS_PATCH_MISMATCH"),
        "FS_IO_ERROR" => Some("FS_IO_ERROR"),
        "TOOL_TIMEOUT" => Some("TOOL_TIMEOUT"),
        "TOOL_CANCELLED" => Some("TOOL_CANCELLED"),
        "PATH_ESCAPE_DENIED" => Some("PATH_ESCAPE_DENIED"),
        "SYMLINK_ESCAPE_DENIED" => Some("SYMLINK_ESCAPE_DENIED"),
        "SYMLINK_WRITE_DENIED" => Some("SYMLINK_WRITE_DENIED"),
        _ => None,
    }
}

#[cfg(test)]
#[path = "tool_pipeline_tests.rs"]
mod tests;
