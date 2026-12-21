//! Deterministic offline fallback model used ONLY when no external provider
//! API key is configured (e.g., keyless smoke tests or offline local dev).

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, StepRoute, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
    TokenUsage,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;

pub struct LocalEchoModel;

#[async_trait]
impl SurfaceModelPort for LocalEchoModel {
    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let last_user = messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::User)
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        let reply = format!(
            "[agistack local-dev model ({}/{})] Received: {}",
            header.provider, header.model, last_user
        );
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: reply.clone(),
            }],
            tool_calls: Vec::new(),
            stream: vec![CompactStreamFrame::TextDelta { text: reply }],
            usage: Some(TokenUsage {
                prompt_tokens: 16,
                completion_tokens: 16,
                cached_tokens: 0,
                cache_write_tokens: 0,
            }),
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }

    async fn stream_attempt(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
        route: &StepRoute,
    ) -> CoreResult<ModelStepOutput> {
        if route.supervisor_target.is_some() {
            return Err(CoreError::Llm("SUPERVISOR_ROUTE_UNAVAILABLE".into()));
        }
        // Runtime reminders share the user role. Only the originating log
        // can distinguish them from user-authored markup with identical text.
        let input = request
            .messages
            .iter()
            .rev()
            .find(|message| Some(message.seq) == route.last_input_seq)
            .map(std::slice::from_ref)
            .unwrap_or_default();
        let mut scoped = request.clone();
        scoped.messages = input;
        self.stream_step(&scoped, on_frame, cancel).await
    }

    async fn stream_step(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        _cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        let out = self.generate_step(request.header, request.messages).await?;
        for delta in &out.stream {
            on_frame(delta.clone());
        }
        Ok(out)
    }
}
