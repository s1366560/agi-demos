//! Deterministic offline fallback model used ONLY when no external provider
//! API key is configured (e.g., keyless smoke tests or offline local dev).

use async_trait::async_trait;
use memstack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use memstack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
    TokenUsage,
};
use memstack_core::ports::CoreResult;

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
            "[memstack local-dev model ({}/{})] Received: {}",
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
        })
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
